use std::{
  collections::HashMap,
  sync::{Arc, Mutex},
};

use anyhow::{bail, Context};
use serde::{Deserialize, Serialize};
use shell_util::{
  Buffer, ChildProcessEvent, CommandOptions, ProcessId, Shell,
  ShellExecOutput,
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
  /// Does nothing if there is no such process. Returns an error if a
  /// widget of another pack than `pack_id` started it.
  fn write(
    &self,
    pack_id: &str,
    pid: ProcessId,
    buffer: Buffer,
  ) -> anyhow::Result<()> {
    self.check_owner(pack_id, pid)?;

    if let Some(handle) = self.0.get(&pid) {
      handle
        .write_tx
        .send(buffer)
        .context("Failed to send write command.")?;
    }

    Ok(())
  }

  /// Terminates a process.
  ///
  /// Does nothing if there is no such process. Returns an error if a
  /// widget of another pack than `pack_id` started it.
  fn kill(&mut self, pack_id: &str, pid: ProcessId) -> anyhow::Result<()> {
    self.check_owner(pack_id, pid)?;

    if let Some(handle) = self.0.remove(&pid) {
      handle
        .kill_tx
        .send(())
        .map_err(|_| anyhow::anyhow!("Failed to send kill command."))?;
    }

    Ok(())
  }
}

/// Payload for events emitted by spawned child processes.
///
/// Sent to the client via the `shell-emit` event.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellEmission {
  pid: ProcessId,
  event: ChildProcessEvent,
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
    let mut child = Shell::spawn(program, &args_vec, options)?;
    let app_handle = self.app_handle.clone();
    let widget_id = widget_id.to_string();
    let pid = child.pid();

    // Create channels for write and kill signals.
    let (write_tx, mut write_rx) = mpsc::unbounded_channel::<Buffer>();
    let (kill_tx, mut kill_rx) = oneshot::channel();

    // Set up event handling.
    let event_task = tokio::spawn(async move {
      loop {
        tokio::select! {
          // Process events from the child.
          Some(event) = child.events().recv() => {
            let _ = app_handle.emit_to(widget_id.clone(), "shell-emit", ShellEmission {
              pid,
              event,
            });
          }

          // Process write requests.
          Some(buffer) = write_rx.recv() => {
            if let Err(err) = child.write(buffer.as_bytes()) {
              let _ = app_handle.emit_to(widget_id.clone(), "shell-emit", ShellEmission {
                pid,
                event: ChildProcessEvent::Error(format!("Write error: {}", err)),
              });
            }
          }

          // Kill the process when signal is received.
          _ = &mut kill_rx => {
            let _ = child.kill();
            break;
          }
        }
      }
    });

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
}
