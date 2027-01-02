use std::{io, path::Path};

use tracing::{info, Level};
use tracing_subscriber::{
  fmt::{self, writer::MakeWriterExt, MakeWriter},
  layer::SubscriberExt,
};

/// Logs to stdout from `stdout_level` up, and errors to `errors.log` in
/// `config_dir` as well.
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

/// Makes the two outputs the ones of the whole process. Fails if the
/// process has its outputs already.
fn install(
  stdout_level: Level,
  stdout: impl for<'a> MakeWriter<'a> + Send + Sync + 'static,
  error_log: impl for<'a> MakeWriter<'a> + Send + Sync + 'static,
) -> anyhow::Result<()> {
  let subscriber = tracing_subscriber::registry()
    .with(
      fmt::Layer::new().with_writer(stdout.with_max_level(stdout_level)),
    )
    .with(
      fmt::Layer::new()
        .with_writer(error_log.with_max_level(Level::ERROR)),
    );

  tracing::subscriber::set_global_default(subscriber)?;

  Ok(())
}
