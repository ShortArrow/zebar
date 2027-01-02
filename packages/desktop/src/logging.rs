use std::{io, path::Path};

use tracing::{info, Level, Subscriber};
use tracing_subscriber::{
  filter::Targets,
  fmt::{self, MakeWriter},
  layer::SubscriberExt,
  util::SubscriberInitExt,
  Layer,
};

use crate::repeat_limit::ErrorsOnceAMinute;

/// Logs to stdout from `stdout_level` up, and errors to `errors.log` in
/// `config_dir` as well, equal ones once a minute.
pub fn setup_logging(
  stdout_level: Level,
  config_dir: &Path,
) -> anyhow::Result<()> {
  install(
    stdout_level,
    io::stdout,
    tracing_appender::rolling::never(config_dir, "errors.log"),
  )?;

  info!("Starting with log level {:?}.", stdout_level.to_string());

  Ok(())
}

/// Makes the two outputs the ones of the whole process, for records of the
/// `log` crate too, which most libraries write. Fails if the process has
/// its outputs already.
fn install(
  stdout_level: Level,
  stdout: impl for<'a> MakeWriter<'a> + Send + Sync + 'static,
  error_log: impl for<'a> MakeWriter<'a> + Send + Sync + 'static,
) -> anyhow::Result<()> {
  subscriber(stdout_level, stdout, error_log).try_init()?;

  Ok(())
}

/// Lets records from `stdout_level` up through, but of rocket warnings and
/// errors only: below them, it writes the URL of each request, which may
/// hold the token of a widget.
fn stdout_filter(stdout_level: Level) -> Targets {
  Targets::new()
    .with_default(stdout_level)
    .with_target("rocket", stdout_level.min(Level::WARN))
}

fn subscriber(
  stdout_level: Level,
  stdout: impl for<'a> MakeWriter<'a> + Send + Sync + 'static,
  error_log: impl for<'a> MakeWriter<'a> + Send + Sync + 'static,
) -> impl Subscriber + Send + Sync {
  tracing_subscriber::registry()
    .with(
      fmt::Layer::new()
        .with_writer(stdout)
        .with_filter(stdout_filter(stdout_level)),
    )
    .with(
      fmt::Layer::new()
        .with_writer(error_log)
        .with_filter(ErrorsOnceAMinute::default()),
    )
}

#[cfg(test)]
mod tests {
  use std::{
    env,
    io::{self, Write},
    process::Command,
    sync::{Arc, Mutex},
  };

  use tracing::Level;
  use tracing_subscriber::fmt::MakeWriter;

  use super::{install, subscriber};

  #[derive(Clone, Default)]
  struct CapturedLog(Arc<Mutex<Vec<u8>>>);

  impl CapturedLog {
    /// Number of times that `text` was written.
    fn count_of(&self, text: &str) -> usize {
      String::from_utf8_lossy(&self.0.lock().unwrap())
        .matches(text)
        .count()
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

  /// Runs the test named `name` of this module in a process of its own.
  /// Returns whether this is that process.
  fn is_alone(name: &str) -> bool {
    const ALONE: &str = "ZEBAR_TEST_ALONE";

    if env::var_os(ALONE).is_some() {
      return true;
    }

    let output = Command::new(env::current_exe().unwrap())
      .args(["--exact", &format!("logging::tests::{name}")])
      .env(ALONE, "1")
      .output()
      .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);

    assert!(output.status.success(), "{text}");
    assert!(text.contains("1 passed"), "{text}");
    false
  }

  /// A process takes its outputs once, and the asset server of other tests
  /// takes those of the `log` crate.
  #[test]
  fn errors_of_the_app_and_of_libraries_reach_the_error_log() {
    if !is_alone("errors_of_the_app_and_of_libraries_reach_the_error_log")
    {
      return;
    }

    let stdout = CapturedLog::default();
    let error_log = CapturedLog::default();
    install(Level::DEBUG, stdout.clone(), error_log.clone()).unwrap();

    tracing::error!("an error of the app");
    log::error!("an error of a library");
    log::warn!("a warning of a library");

    assert_eq!(error_log.count_of("an error of the app"), 1);
    assert_eq!(error_log.count_of("an error of a library"), 1);
    assert_eq!(error_log.count_of("a warning of a library"), 0);

    log::info!(target: "rocket::server", "GET /init?token=secret");
    log::warn!(target: "rocket::launch", "Rocket has launched");

    assert_eq!(stdout.count_of("a warning of a library"), 1);
    assert_eq!(stdout.count_of("token=secret"), 0);
    assert_eq!(stdout.count_of("Rocket has launched"), 1);
  }

  #[test]
  fn equal_errors_in_a_row_are_one_line_of_the_error_log() {
    let stdout = CapturedLog::default();
    let error_log = CapturedLog::default();
    let outputs =
      subscriber(Level::INFO, stdout.clone(), error_log.clone());

    tracing::subscriber::with_default(outputs, || {
      for _ in 0..100 {
        tracing::error!("the browser is gone");
        tracing::error!(widget = 1, "the widget is gone");
      }
      tracing::error!(widget = 2, "the widget is gone");
    });

    assert_eq!(error_log.count_of("the browser is gone"), 1);
    assert_eq!(error_log.count_of("the widget is gone"), 2);
    assert_eq!(stdout.count_of("the browser is gone"), 100);
  }
}
