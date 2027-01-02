use std::{future::Future, panic, sync::Once, thread};

use tokio::runtime::{Builder, Runtime};

/// Runs the app to its end on a runtime of its own.
///
/// Once logging is set up, every panic is logged as an error. A panic that
/// leaves the app ends it; one inside a spawned task ends only that task.
/// Blocking tasks that still run at the end, such as providers, are left
/// behind and do not keep this function from returning.
pub fn run<F: Future>(app: F) -> F::Output {
  log_panics();

  let runtime = Builder::new_multi_thread()
    .enable_all()
    .build()
    .expect("Failed to start the async runtime.");

  AppRuntime(Some(runtime)).block_on(app)
}

/// A runtime that does not wait for its blocking tasks when it is dropped,
/// which is also how a panic leaves it.
struct AppRuntime(Option<Runtime>);

impl AppRuntime {
  fn block_on<F: Future>(&self, future: F) -> F::Output {
    self
      .0
      .as_ref()
      .expect("The runtime is there until the drop.")
      .block_on(future)
  }
}

impl Drop for AppRuntime {
  fn drop(&mut self) {
    if let Some(runtime) = self.0.take() {
      runtime.shutdown_background();
    }
  }
}

/// Logs every panic from now on, before the hook that was there runs.
fn log_panics() {
  static INSTALL: Once = Once::new();

  INSTALL.call_once(|| {
    let previous_hook = panic::take_hook();

    panic::set_hook(Box::new(move |info| {
      let thread = thread::current();
      let name = thread.name().unwrap_or("<unnamed>");
      tracing::error!("Thread '{name}' {info}");

      previous_hook(info);
    }));
  });
}

#[cfg(test)]
mod tests {
  use std::{
    io::{self, Write},
    panic::{self, AssertUnwindSafe},
    sync::{
      atomic::{AtomicBool, Ordering},
      mpsc, Arc, Mutex,
    },
    thread,
    time::Duration,
  };

  use tokio::{sync::oneshot, task};
  use tracing::instrument::WithSubscriber;
  use tracing_subscriber::fmt::MakeWriter;

  use super::run;

  #[derive(Clone, Default)]
  struct CapturedLog(Arc<Mutex<Vec<u8>>>);

  impl CapturedLog {
    fn text(&self) -> String {
      String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
  }

  impl Write for CapturedLog {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
      self.0.lock().unwrap().extend_from_slice(buf);
      Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
      Ok(())
    }
  }

  impl<'a> MakeWriter<'a> for CapturedLog {
    type Writer = CapturedLog;

    fn make_writer(&'a self) -> Self::Writer {
      self.clone()
    }
  }

  /// A blocking task that runs until this is dropped, as a provider that
  /// nobody stops does for as long as the app lives.
  #[derive(Default)]
  struct EndlessProvider(Arc<AtomicBool>);

  impl EndlessProvider {
    /// Returns once the task runs.
    async fn start(&self) {
      let (started_tx, started_rx) = oneshot::channel();
      let is_dropped = self.0.clone();

      task::spawn_blocking(move || {
        let _ = started_tx.send(());
        while !is_dropped.load(Ordering::Relaxed) {
          thread::sleep(Duration::from_millis(20));
        }
      });

      started_rx.await.unwrap();
    }
  }

  impl Drop for EndlessProvider {
    fn drop(&mut self) {
      self.0.store(true, Ordering::Relaxed);
    }
  }

  /// Runs an app and returns what it came to, `Err` being a panic, and the
  /// errors it logged. Returns `None` if the app has not ended in time.
  fn outcome_of<T: Send + 'static>(
    app: impl FnOnce() -> T + Send + 'static,
  ) -> Option<(thread::Result<T>, String)> {
    let (outcome_tx, outcome_rx) = mpsc::channel();

    thread::spawn(move || {
      let log = CapturedLog::default();
      let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::ERROR)
        .with_ansi(false)
        .with_writer(log.clone())
        .finish();

      let result = tracing::subscriber::with_default(subscriber, || {
        panic::catch_unwind(AssertUnwindSafe(app))
      });

      let _ = outcome_tx.send((result, log.text()));
    });

    outcome_rx.recv_timeout(Duration::from_secs(5)).ok()
  }

  #[test]
  fn a_panic_ends_the_app_while_a_provider_runs() {
    let provider = Arc::new(EndlessProvider::default());
    let started = provider.clone();

    let outcome = outcome_of(move || {
      run(async move {
        started.start().await;
        panic!("boom in the app");
      })
    });

    let (result, _) = outcome.expect("The app still waits.");
    assert!(result.is_err());
    drop(provider);
  }

  #[test]
  fn an_app_that_returns_ends_while_a_provider_runs() {
    let provider = Arc::new(EndlessProvider::default());
    let started = provider.clone();

    let outcome = outcome_of(move || {
      run(async move {
        started.start().await;
        "ended"
      })
    });

    let (result, _) = outcome.expect("The app still waits.");
    assert_eq!(result.unwrap(), "ended");
    drop(provider);
  }

  #[test]
  fn a_panic_is_logged_with_its_message_and_place() {
    let (result, log) =
      outcome_of(|| run(async { panic!("boom in the app") })).unwrap();

    assert!(result.is_err());
    assert!(log.contains("boom in the app"), "log was: {log}");
    assert!(log.contains("app_runtime.rs:"), "log was: {log}");
  }

  #[test]
  fn a_panic_in_a_task_is_logged_and_leaves_the_app_running() {
    let (result, log) = outcome_of(|| {
      run(async {
        // The captured log belongs to this thread, so the task takes it
        // on.
        let task = task::spawn(
          async { panic!("boom in a task") }.with_current_subscriber(),
        );
        assert!(task.await.unwrap_err().is_panic());
        "still here"
      })
    })
    .unwrap();

    assert_eq!(result.unwrap(), "still here");
    assert!(log.contains("boom in a task"), "log was: {log}");
  }
}
