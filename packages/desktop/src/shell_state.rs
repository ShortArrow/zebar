use std::{
  collections::HashMap,
  io::Write,
  sync::{Arc, Mutex},
};

use anyhow::{bail, Context};
use serde::{Deserialize, Serialize, Serializer};
use shell_util::{
  Buffer, ChildProcess, ChildProcessEvent, CommandOptions, ProcessId,
  Shell, ShellExecOutput,
};
use tauri::{AppHandle, Emitter};
use tokio::sync::{mpsc, oneshot};

use crate::widget_factory::{WidgetFactory, WidgetState};

/// Handle for managing a spawned child process.
#[derive(Debug)]
pub struct ProcessHandle {
  /// Pack of the widget that started the process.
  pack_id: String,
  write_tx: mpsc::UnboundedSender<Buffer>,
  kill_tx: oneshot::Sender<()>,
  _event_task: tokio::task::JoinHandle<()>,
}

/// The running processes that widgets have started.
#[derive(Debug, Default)]
struct StartedProcesses(HashMap<ProcessId, ProcessHandle>);

impl StartedProcesses {
  /// Returns an error if a widget of another pack than `pack_id` started
  /// the process.
  fn check_owner(
    &self,
    pack_id: &str,
    pid: ProcessId,
  ) -> anyhow::Result<()> {
    match self.0.get(&pid) {
      Some(handle) if handle.pack_id != pack_id => {
        bail!("Process {pid} was started by another widget pack.")
      }
      _ => Ok(()),
    }
  }

  /// Writes data to the standard input of a process.
  ///
  /// Does nothing if there is no such process or it has ended. Returns an
  /// error if a widget of another pack than `pack_id` started it.
  fn write(
    &self,
    pack_id: &str,
    pid: ProcessId,
    buffer: Buffer,
  ) -> anyhow::Result<()> {
    self.check_owner(pack_id, pid)?;

    if let Some(handle) = self.0.get(&pid) {
      // Sending only fails if the process has already ended.
      let _ = handle.write_tx.send(buffer);
    }

    Ok(())
  }

  /// Terminates a process.
  ///
  /// Does nothing if there is no such process or it has ended. Returns an
  /// error if a widget of another pack than `pack_id` started it.
  fn kill(&mut self, pack_id: &str, pid: ProcessId) -> anyhow::Result<()> {
    self.check_owner(pack_id, pid)?;

    if let Some(handle) = self.0.remove(&pid) {
      // Sending only fails if the process has already ended.
      let _ = handle.kill_tx.send(());
    }

    Ok(())
  }
}

/// Hands the events of `child` to `emit`, and passes on what widgets write
/// to it and their request to stop it, until the process has ended.
async fn run_process(
  mut child: ChildProcess,
  mut write_rx: mpsc::UnboundedReceiver<Buffer>,
  mut kill_rx: oneshot::Receiver<()>,
  emit: impl Fn(ChildProcessEvent),
) {
  let (stdin_tx, mut stdin_error_rx) = spawn_stdin_writer(&mut child);
  let mut is_stopped = false;

  loop {
    tokio::select! {
      // Process events from the child.
      event = child.events().recv() => match event {
        Some(event) => emit(event),
        None => break,
      },

      // Process write requests.
      Some(buffer) = write_rx.recv() => {
        let _ = stdin_tx.send(buffer);
      }

      Some(err) = stdin_error_rx.recv() => {
        emit(ChildProcessEvent::Error(format!("Write error: {}", err)));
      }

      // Kill the process when signal is received.
      _ = &mut kill_rx, if !is_stopped => {
        is_stopped = true;

        if let Err(err) = child.kill() {
          emit(ChildProcessEvent::Error(format!("Kill error: {}", err)));
        }
      }
    }
  }
}

/// Starts a thread that writes to the standard input of `child`, since a
/// write blocks for as long as the process does not read.
///
/// Returns where to send the data, and the errors of the writes. The
/// thread ends when the sender is dropped and no write is blocked.
fn spawn_stdin_writer(
  child: &mut ChildProcess,
) -> (
  std::sync::mpsc::Sender<Buffer>,
  mpsc::UnboundedReceiver<std::io::Error>,
) {
  let (stdin_tx, stdin_rx) = std::sync::mpsc::channel::<Buffer>();
  let (error_tx, error_rx) = mpsc::unbounded_channel();

  if let Some(mut stdin) = child.take_stdin() {
    std::thread::spawn(move || {
      for buffer in stdin_rx {
        if let Err(err) = stdin.write_all(buffer.as_bytes()) {
          let _ = error_tx.send(err);
        }
      }
    });
  }

  (stdin_tx, error_rx)
}

/// Payload for events emitted by spawned child processes.
///
/// Sent to the client via the `shell-emit` event.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellEmission {
  pid: ProcessId,
  #[serde(serialize_with = "serialize_event")]
  event: ChildProcessEvent,
}

/// Serializes an event, with the exit code of a terminated process also
/// under `exitCode`. The client library declares that name, while `code`
/// is the one that has been sent so far.
fn serialize_event<S: Serializer>(
  event: &ChildProcessEvent,
  serializer: S,
) -> Result<S::Ok, S::Error> {
  let mut sent =
    serde_json::to_value(event).map_err(serde::ser::Error::custom)?;

  if let ChildProcessEvent::Terminated(status) = event {
    sent["data"]["exitCode"] = status.code.into();
  }

  sent.serialize(serializer)
}

/// Arguments for a shell command.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum ShellCommandArgs {
  String(String),
  Array(Vec<String>),
}

impl From<ShellCommandArgs> for Vec<String> {
  fn from(val: ShellCommandArgs) -> Self {
    match val {
      ShellCommandArgs::String(args) => {
        args.split(' ').map(String::from).collect()
      }
      ShellCommandArgs::Array(args) => args,
    }
  }
}

impl From<ShellCommandArgs> for String {
  fn from(val: ShellCommandArgs) -> Self {
    match val {
      ShellCommandArgs::String(args) => args,
      ShellCommandArgs::Array(args) => args.join(" "),
    }
  }
}

/// Manages the state and lifecycle of shell processes.
#[derive(Debug)]
pub struct ShellState {
  app_handle: AppHandle,
  children: Arc<Mutex<StartedProcesses>>,
  widget_factory: Arc<WidgetFactory>,
}

impl ShellState {
  /// Creates a new `ShellState` instance.
  pub fn new(
    app_handle: &AppHandle,
    widget_factory: Arc<WidgetFactory>,
  ) -> Self {
    Self {
      children: Arc::default(),
      app_handle: app_handle.clone(),
      widget_factory,
    }
  }

  /// Executes a command as a child process.
  ///
  /// Validates widget's shell privileges before executing the command.
  pub async fn exec(
    &self,
    widget_id: &str,
    program: &str,
    args: ShellCommandArgs,
    options: &CommandOptions,
  ) -> anyhow::Result<ShellExecOutput> {
    let widget = self.widget(widget_id).await?;
    Self::check_shell_privilege(&widget, program, args.clone())?;

    let args_vec: Vec<String> = args.into();
    let output = Shell::exec(program, &args_vec, options).await?;

    Ok(output)
  }

  /// Spawns a new child process.
  ///
  /// Validates widget's shell privileges before spawning the process.
  /// Shell events are emitted to the given widget.
  pub async fn spawn(
    &self,
    widget_id: &str,
    program: &str,
    args: ShellCommandArgs,
    options: &CommandOptions,
  ) -> anyhow::Result<ProcessId> {
    let widget = self.widget(widget_id).await?;
    Self::check_shell_privilege(&widget, program, args.clone())?;

    let args_vec: Vec<String> = args.into();
    let child = Shell::spawn(program, &args_vec, options)?;
    let app_handle = self.app_handle.clone();
    let widget_id = widget_id.to_string();
    let pid = child.pid();

    // Create channels for write and kill signals.
    let (write_tx, write_rx) = mpsc::unbounded_channel::<Buffer>();
    let (kill_tx, kill_rx) = oneshot::channel();

    // Set up event handling.
    let event_task =
      tokio::spawn(run_process(child, write_rx, kill_rx, move |event| {
        let _ = app_handle.emit_to(
          widget_id.clone(),
          "shell-emit",
          ShellEmission { pid, event },
        );
      }));

    self.children.lock().unwrap().0.insert(
      pid,
      ProcessHandle {
        pack_id: widget.pack_id,
        write_tx,
        kill_tx,
        _event_task: event_task,
      },
    );

    Ok(pid)
  }

  /// Writes data to the standard input of a running process that a widget
  /// of the same pack started.
  pub async fn write(
    &self,
    widget_id: &str,
    pid: ProcessId,
    buffer: Buffer,
  ) -> anyhow::Result<()> {
    let pack_id = self.widget(widget_id).await?.pack_id;

    self.children.lock().unwrap().write(&pack_id, pid, buffer)
  }

  /// Terminates a running process that a widget of the same pack started.
  pub async fn kill(
    &self,
    widget_id: &str,
    pid: ProcessId,
  ) -> anyhow::Result<()> {
    let pack_id = self.widget(widget_id).await?.pack_id;

    self.children.lock().unwrap().kill(&pack_id, pid)
  }

  /// Returns the state of an open widget.
  async fn widget(&self, widget_id: &str) -> anyhow::Result<WidgetState> {
    self
      .widget_factory
      .state_by_id(widget_id)
      .await
      .with_context(|| format!("Widget with ID '{widget_id}' not found."))
  }

  /// Validates whether a widget has privilege to execute a program with
  /// given arguments.
  ///
  /// Returns an error if widget does not have privilege.
  fn check_shell_privilege(
    widget: &WidgetState,
    program: &str,
    args: ShellCommandArgs,
  ) -> anyhow::Result<()> {
    let args_str: String = args.into();
    let shell_privileges = &widget.config.privileges.shell_commands;

    // Check if any privilege matches the program.
    let program_privileges: Vec<_> = shell_privileges
      .iter()
      .filter(|privilege| privilege.program == program)
      .collect();

    if program_privileges.is_empty() {
      bail!("No shell privileges found for program '{program}'.");
    }

    for privilege in program_privileges {
      // Allow empty args if args regex is also empty.
      if privilege.args_regex.is_empty() {
        if args_str.is_empty() {
          return Ok(());
        }

        continue;
      }

      // Check if args match the regex pattern.
      if let Ok(re) = regex::Regex::new(&privilege.args_regex) {
        if re.is_match(&args_str) {
          return Ok(());
        }
      }
    }

    bail!(
      "Arguments '{}' are not allowed for program '{}'. Check widget's shell privileges.",
      args_str,
      program
    )
  }
}

impl Drop for ShellState {
  fn drop(&mut self) {
    let mut children = self.children.lock().unwrap();

    for (_, child) in children.0.drain() {
      let _ = child.kill_tx.send(());
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  type Receivers =
    (mpsc::UnboundedReceiver<Buffer>, oneshot::Receiver<()>);

  const PID: ProcessId = 42;

  /// A process that a widget of the pack `timer` started.
  fn started_by_timer() -> (StartedProcesses, Receivers) {
    let (write_tx, write_rx) = mpsc::unbounded_channel();
    let (kill_tx, kill_rx) = oneshot::channel();
    let mut processes = StartedProcesses::default();

    processes.0.insert(
      PID,
      ProcessHandle {
        pack_id: "timer".into(),
        write_tx,
        kill_tx,
        _event_task: tokio::spawn(async {}),
      },
    );

    (processes, (write_rx, kill_rx))
  }

  fn text(text: &str) -> Buffer {
    Buffer::Text(text.into())
  }

  #[tokio::test]
  async fn a_widget_writes_to_a_process_of_its_pack() {
    let (processes, (mut write_rx, _kill_rx)) = started_by_timer();

    processes.write("timer", PID, text("hi")).unwrap();

    assert_eq!(write_rx.try_recv(), Ok(text("hi")));
  }

  #[tokio::test]
  async fn a_widget_cannot_write_to_a_process_of_another_pack() {
    let (processes, (mut write_rx, _kill_rx)) = started_by_timer();

    assert!(processes.write("other", PID, text("hi")).is_err());
    assert!(write_rx.try_recv().is_err());
  }

  #[tokio::test]
  async fn a_widget_stops_a_process_of_its_pack() {
    let (mut processes, (_write_rx, mut kill_rx)) = started_by_timer();

    processes.kill("timer", PID).unwrap();

    assert_eq!(kill_rx.try_recv(), Ok(()));
  }

  #[tokio::test]
  async fn a_widget_cannot_stop_a_process_of_another_pack() {
    let (mut processes, (_write_rx, mut kill_rx)) = started_by_timer();

    assert!(processes.kill("other", PID).is_err());
    assert_eq!(
      kill_rx.try_recv(),
      Err(oneshot::error::TryRecvError::Empty)
    );

    // The pack that started it can still stop it.
    processes.kill("timer", PID).unwrap();
    assert_eq!(kill_rx.try_recv(), Ok(()));
  }

  #[tokio::test]
  async fn a_process_that_is_not_there_is_no_failure() {
    let (mut processes, _receivers) = started_by_timer();

    assert!(processes.write("timer", PID + 1, text("hi")).is_ok());
    assert!(processes.kill("timer", PID + 1).is_ok());
  }

  /// A command that runs for a while and does not read its input.
  struct Running {
    write_tx: mpsc::UnboundedSender<Buffer>,
    kill_tx: oneshot::Sender<()>,
    event_rx: mpsc::UnboundedReceiver<ChildProcessEvent>,
  }

  impl Running {
    fn start() -> Self {
      #[cfg(windows)]
      let (program, args) = ("ping", ["-n", "20", "127.0.0.1"].as_slice());
      #[cfg(not(windows))]
      let (program, args) = ("sleep", ["20"].as_slice());

      Self::start_program(program, args)
    }

    fn start_program(program: &str, args: &[&str]) -> Self {
      let child =
        Shell::spawn(program, args, &CommandOptions::default()).unwrap();
      let (write_tx, write_rx) = mpsc::unbounded_channel();
      let (kill_tx, kill_rx) = oneshot::channel();
      let (event_tx, event_rx) = mpsc::unbounded_channel();

      tokio::spawn(run_process(child, write_rx, kill_rx, move |event| {
        let _ = event_tx.send(event);
      }));

      Self {
        write_tx,
        kill_tx,
        event_rx,
      }
    }

    /// Stops the command and returns whether its end was told well before
    /// it would have ended by itself.
    async fn stop_is_told(mut self) -> bool {
      self.kill_tx.send(()).unwrap();

      let end = async {
        while let Some(event) = self.event_rx.recv().await {
          if matches!(event, ChildProcessEvent::Terminated(_)) {
            return true;
          }
        }
        false
      };

      tokio::time::timeout(std::time::Duration::from_secs(8), end)
        .await
        .unwrap_or(false)
    }
  }

  #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
  async fn the_end_of_a_stopped_process_is_told() {
    assert!(Running::start().stop_is_told().await);
  }

  #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
  async fn a_process_that_does_not_read_its_input_can_be_stopped() {
    let running = Running::start();

    // More than the pipe to the process holds.
    running.write_tx.send(text(&"x".repeat(1 << 20))).unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    assert!(running.stop_is_told().await);
  }

  #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
  async fn a_process_gets_what_is_written_to_it() {
    #[cfg(windows)]
    let (program, args) =
      ("cmd", ["/v:on", "/c", "set /p x=& echo got !x!"]);
    #[cfg(not(windows))]
    let (program, args) = ("sh", ["-c", "read x; echo got $x", ""]);

    let mut running = Running::start_program(program, &args);
    running.write_tx.send(text("hello\n")).unwrap();

    let mut output = String::new();
    let read_output = async {
      while let Some(event) = running.event_rx.recv().await {
        if let ChildProcessEvent::Stdout(Buffer::Text(line)) = event {
          output.push_str(&line);
        }
      }
    };
    let _ =
      tokio::time::timeout(std::time::Duration::from_secs(8), read_output)
        .await;

    assert!(output.contains("got hello"), "{output}");
  }

  #[tokio::test]
  async fn writing_to_a_process_that_has_ended_is_no_failure() {
    let (processes, (write_rx, _kill_rx)) = started_by_timer();
    drop(write_rx);

    assert!(processes.write("timer", PID, text("hi")).is_ok());
  }

  #[tokio::test]
  async fn stopping_a_process_that_has_ended_is_no_failure() {
    let (mut processes, (_write_rx, kill_rx)) = started_by_timer();
    drop(kill_rx);

    assert!(processes.kill("timer", PID).is_ok());
  }

  #[test]
  fn the_exit_code_is_told_under_both_names() {
    let emission = ShellEmission {
      pid: 1,
      event: ChildProcessEvent::Terminated(shell_util::ExitStatus {
        code: Some(3),
        success: false,
        signal: None,
      }),
    };

    let sent = serde_json::to_value(&emission).unwrap();

    assert_eq!(
      sent,
      serde_json::json!({
        "pid": 1,
        "event": {
          "type": "terminated",
          "data": {
            "exitCode": 3,
            "code": 3,
            "success": false,
            "signal": null,
          },
        },
      })
    );
  }
}
