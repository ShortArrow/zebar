use std::future::Future;

/// Runs the app to its end on a runtime of its own.
pub fn run<F: Future>(app: F) -> F::Output {
  let runtime = tokio::runtime::Builder::new_multi_thread()
    .enable_all()
    .build()
    .expect("Failed to start the async runtime.");

  runtime.block_on(app)
}
