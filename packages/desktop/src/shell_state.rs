use std::{
  collections::{HashMap, HashSet},
  future::Future,
  io::Write,
  sync::{Arc, Mutex},
};

use anyhow::{bail, Context};
use serde::{Deserialize, Serialize, Serializer};
use shell_util::{
  Buffer, ChildKiller, ChildProcess, ChildProcessEvent, CommandOptions,
  ProcessId, Shell, ShellExecOutput,
};
use tauri::{AppHandle, Emitter};
use tokio::sync::{
  broadcast::{self, error::RecvError},
  mpsc,
};
use tracing::warn;

use crate::widget_factory::{WidgetFactory, WidgetState};

/// Options of a command that a widget starts.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SpawnOptions {
  #[serde(flatten)]
  command: CommandOptions,

  /// Whether the process is stopped when the widget or the app closes.
  ///
  /// Only the widget can tell a helper, which is of no use without it,
  /// from an app that it opens for the user. Processes run on by default.
  stop_with_widget: bool,
}

/// Handle for managing a spawned child process.
#[derive(Debug)]
pub struct ProcessHandle {
  /// Pack of the widget that started the process.
  pack_id: String,
  write_tx: mpsc::UnboundedSender<Buffer>,
  killer: ChildKiller,
  /// ID of the widget whose close stops the process, if any.
  stops_with: Option<String>,
}

impl ProcessHandle {
  /// Terminates the process. A failure is only logged, since a widget that
  /// stops a process does not expect one.
  fn stop(&self, pid: ProcessId) {
    if let Err(err) = self.killer.kill() {
      warn!("Failed to stop process {pid}: {err}");
    }
  }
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
      handle.stop(pid);
    }

    Ok(())
  }

  /// IDs of the widgets whose close stops a process.
  fn awaited_widgets(&self) -> HashSet<String> {
    self
      .0
      .values()
      .filter_map(|handle| handle.stops_with.clone())
      .collect()
  }

  /// Terminates the processes that stop with a widget for which
  /// `is_closed` returns `true`.
  fn stop_with_widgets(&mut self, is_closed: impl Fn(&str) -> bool) {
    self.0.retain(|pid, handle| {
      if !handle.stops_with.as_deref().is_some_and(&is_closed) {
        return true;
      }

      handle.stop(*pid);
      false
    });
  }
}

/// Runs `stop` each time a widget has closed, until the app no longer
/// tells of closes.
///
/// A lost notice still counts, so `stop` has to look up what has closed.
async fn on_widgets_closed<F: Future<Output = ()>>(
  mut close_rx: broadcast::Receiver<String>,
  stop: impl Fn() -> F,
) {
  while !matches!(close_rx.recv().await, Err(RecvError::Closed)) {
    stop().await;
  }
}

/// Terminates the processes that stop with a widget that is not among
/// the `open_widgets`.
async fn stop_with_closed_widgets<T>(
  children: &Mutex<StartedProcesses>,
  open_widgets: impl Future<Output = HashMap<String, T>>,
) {
  // Read before the open widgets, so that a widget that opens in between
  // does not count as closed.
  let awaited = children.lock().unwrap().awaited_widgets();
  let open = open_widgets.await;

  children.lock().unwrap().stop_with_widgets(|widget_id| {
    awaited.contains(widget_id) && !open.contains_key(widget_id)
  });
}

/// Hands the events of `child` to `emit`, and passes on what widgets write
/// to it, until the process has ended.
async fn run_process(
  mut child: ChildProcess,
  mut write_rx: mpsc::UnboundedReceiver<Buffer>,
  emit: impl Fn(ChildProcessEvent),
) {
  let (stdin_tx, mut stdin_error_rx) = spawn_stdin_writer(&mut child);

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

  /// Starts to terminate processes that stop with their widget when it
  /// closes.
  pub fn watch_widget_closes(&self) {
    let children = self.children.clone();
    let widget_factory = self.widget_factory.clone();
    let close_rx = widget_factory.close_tx.subscribe();

    tokio::spawn(async move {
      on_widgets_closed(close_rx, || {
        stop_with_closed_widgets(&children, widget_factory.states())
      })
      .await;
    });
  }

  /// Terminates the processes that stop with their widget, whether it is
  /// open or not. For when the app exits.
  pub fn stop_with_app(&self) {
    self.children.lock().unwrap().stop_with_widgets(|_| true);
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
    options: &SpawnOptions,
  ) -> anyhow::Result<ProcessId> {
    let widget = self.widget(widget_id).await?;
    Self::check_shell_privilege(&widget, program, args.clone())?;

    let args_vec: Vec<String> = args.into();
    let child = Shell::spawn(program, &args_vec, &options.command)?;
    let app_handle = self.app_handle.clone();
    let widget_id = widget_id.to_string();
    let stops_with = options.stop_with_widget.then(|| widget_id.clone());
    let pid = child.pid();

    let killer = child.killer();
    let (write_tx, write_rx) = mpsc::unbounded_channel::<Buffer>();

    // Set up event handling.
    tokio::spawn(run_process(child, write_rx, move |event| {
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
        killer,
        stops_with,
      },
    );

    // The widget may have closed while the process was started.
    stop_with_closed_widgets(&self.children, self.widget_factory.states())
      .await;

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

#[cfg(test)]
mod tests {
  use std::time::{Duration, Instant};

  use super::*;

  const PID: ProcessId = 42;

  /// Starts a command that runs for a while and does not read its input.
  fn start_long_command() -> ChildProcess {
    #[cfg(windows)]
    let (program, args) = ("ping", ["-n", "20", "127.0.0.1"].as_slice());
    #[cfg(not(windows))]
    let (program, args) = ("sleep", ["20"].as_slice());

    Shell::spawn(program, args, &CommandOptions::default()).unwrap()
  }

  /// Whether `child` ends well before it would have ended by itself.
  fn is_stopped(child: &mut ChildProcess) -> bool {
    let until = Instant::now() + Duration::from_secs(8);

    while Instant::now() < until {
      match child.events().try_recv() {
        Ok(ChildProcessEvent::Terminated(_)) => return true,
        Ok(_) => {}
        Err(_) => std::thread::sleep(Duration::from_millis(20)),
      }
    }

    false
  }

  /// Whether `child` is still running after a moment.
  fn is_running(child: &mut ChildProcess) -> bool {
    std::thread::sleep(Duration::from_millis(500));

    while let Ok(event) = child.events().try_recv() {
      if matches!(event, ChildProcessEvent::Terminated(_)) {
        return false;
      }
      std::thread::sleep(Duration::from_millis(20));
    }

    true
  }

  /// A process that a widget of the pack `timer` started.
  fn started_by_timer() -> (
    StartedProcesses,
    mpsc::UnboundedReceiver<Buffer>,
    ChildProcess,
  ) {
    let mut processes = StartedProcesses::default();
    let (write_rx, child) = start_in(&mut processes, PID, None);

    (processes, write_rx, child)
  }

  /// Adds a process that a widget of the pack `timer` started, and that
  /// stops with the widget `stops_with`.
  fn start_in(
    processes: &mut StartedProcesses,
    pid: ProcessId,
    stops_with: Option<&str>,
  ) -> (mpsc::UnboundedReceiver<Buffer>, ChildProcess) {
    let (write_tx, write_rx) = mpsc::unbounded_channel();
    let child = start_long_command();

    processes.0.insert(
      pid,
      ProcessHandle {
        pack_id: "timer".into(),
        write_tx,
        killer: child.killer(),
        stops_with: stops_with.map(Into::into),
      },
    );

    (write_rx, child)
  }

  fn text(text: &str) -> Buffer {
    Buffer::Text(text.into())
  }

  #[test]
  fn a_widget_writes_to_a_process_of_its_pack() {
    let (processes, mut write_rx, _child) = started_by_timer();

    processes.write("timer", PID, text("hi")).unwrap();

    assert_eq!(write_rx.try_recv(), Ok(text("hi")));
  }

  #[test]
  fn a_widget_cannot_write_to_a_process_of_another_pack() {
    let (processes, mut write_rx, _child) = started_by_timer();

    assert!(processes.write("other", PID, text("hi")).is_err());
    assert!(write_rx.try_recv().is_err());
  }

  #[test]
  fn a_widget_stops_a_process_of_its_pack() {
    let (mut processes, _write_rx, mut child) = started_by_timer();

    processes.kill("timer", PID).unwrap();

    assert!(is_stopped(&mut child));
  }

  #[test]
  fn a_widget_cannot_stop_a_process_of_another_pack() {
    let (mut processes, _write_rx, mut child) = started_by_timer();

    assert!(processes.kill("other", PID).is_err());
    assert!(is_running(&mut child));

    // The pack that started it can still stop it.
    processes.kill("timer", PID).unwrap();
    assert!(is_stopped(&mut child));
  }

  #[test]
  fn a_process_that_is_not_there_is_no_failure() {
    let (mut processes, _write_rx, _child) = started_by_timer();

    assert!(processes.write("timer", PID + 1, text("hi")).is_ok());
    assert!(processes.kill("timer", PID + 1).is_ok());
  }

  /// A command whose events are handed on by `run_process`.
  struct Running {
    write_tx: mpsc::UnboundedSender<Buffer>,
    killer: ChildKiller,
    event_rx: mpsc::UnboundedReceiver<ChildProcessEvent>,
  }

  impl Running {
    fn start() -> Self {
      Self::hand_on(start_long_command())
    }

    fn start_program(program: &str, args: &[&str]) -> Self {
      Self::hand_on(
        Shell::spawn(program, args, &CommandOptions::default()).unwrap(),
      )
    }

    fn hand_on(child: ChildProcess) -> Self {
      let killer = child.killer();
      let (write_tx, write_rx) = mpsc::unbounded_channel();
      let (event_tx, event_rx) = mpsc::unbounded_channel();

      tokio::spawn(run_process(child, write_rx, move |event| {
        let _ = event_tx.send(event);
      }));

      Self {
        write_tx,
        killer,
        event_rx,
      }
    }

    /// Stops the command and returns whether its end was told well before
    /// it would have ended by itself.
    async fn stop_is_told(mut self) -> bool {
      self.killer.kill().unwrap();

      let end = async {
        while let Some(event) = self.event_rx.recv().await {
          if matches!(event, ChildProcessEvent::Terminated(_)) {
            return true;
          }
        }
        false
      };

      tokio::time::timeout(Duration::from_secs(8), end)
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
    tokio::time::sleep(Duration::from_millis(500)).await;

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
      tokio::time::timeout(Duration::from_secs(8), read_output).await;

    assert!(output.contains("got hello"), "{output}");
  }

  #[test]
  fn writing_to_a_process_that_has_ended_is_no_failure() {
    let (processes, write_rx, _child) = started_by_timer();
    drop(write_rx);

    assert!(processes.write("timer", PID, text("hi")).is_ok());
  }

  #[test]
  fn stopping_a_process_that_has_ended_is_no_failure() {
    let (mut processes, _write_rx, mut child) = started_by_timer();
    child.kill().unwrap();
    assert!(is_stopped(&mut child));

    assert!(processes.kill("timer", PID).is_ok());

    // Also once nothing is left of it.
    let (mut processes, _write_rx, child) = started_by_timer();
    child.kill().unwrap();
    drop(child);
    assert!(processes.kill("timer", PID).is_ok());
  }

  #[test]
  fn a_helper_stops_with_its_widget_and_nothing_else_does() {
    let mut processes = StartedProcesses::default();
    let (_rx, mut helper) = start_in(&mut processes, 1, Some("widget-1"));
    let (_rx, mut app) = start_in(&mut processes, 2, None);
    let (_rx, mut other) = start_in(&mut processes, 3, Some("widget-2"));

    processes.stop_with_widgets(|widget_id| widget_id == "widget-1");

    assert!(is_stopped(&mut helper));
    assert!(is_running(&mut app));
    assert!(is_running(&mut other));
    assert_eq!(processes.awaited_widgets(), ["widget-2".into()].into());

    other.kill().unwrap();
    app.kill().unwrap();
  }

  #[test]
  fn helpers_stop_with_the_app_and_apps_run_on() {
    let mut processes = StartedProcesses::default();
    let (_rx, mut helper) = start_in(&mut processes, 1, Some("widget-1"));
    let (_rx, mut other) = start_in(&mut processes, 2, Some("widget-2"));
    let (_rx, mut app) = start_in(&mut processes, 3, None);

    processes.stop_with_widgets(|_| true);

    assert!(is_stopped(&mut helper));
    assert!(is_stopped(&mut other));
    assert!(is_running(&mut app));

    app.kill().unwrap();
  }

  #[tokio::test]
  async fn only_helpers_of_closed_widgets_are_stopped() {
    let children = Mutex::new(StartedProcesses::default());
    let start = |pid, widget_id| {
      start_in(&mut children.lock().unwrap(), pid, Some(widget_id)).1
    };
    let mut closed = start(1, "widget-1");
    let mut open = start(2, "widget-2");
    let mut opened_meanwhile = None;

    stop_with_closed_widgets(&children, async {
      let open = HashMap::from([("widget-2".to_string(), ())]);
      opened_meanwhile = Some(start(3, "widget-3"));
      open
    })
    .await;

    assert!(is_stopped(&mut closed));
    assert!(is_running(&mut open));
    assert!(is_running(opened_meanwhile.as_mut().unwrap()));

    children.lock().unwrap().stop_with_widgets(|_| true);
  }

  #[tokio::test]
  async fn a_close_is_acted_on_also_when_its_notice_was_lost() {
    let (close_tx, close_rx) = broadcast::channel(1);
    for widget_id in ["widget-1", "widget-2", "widget-3"] {
      close_tx.send(widget_id.to_string()).unwrap();
    }
    drop(close_tx);
    let stops = std::cell::Cell::new(0);

    on_widgets_closed(close_rx, || {
      stops.set(stops.get() + 1);
      async {}
    })
    .await;

    assert!(stops.get() > 0);
  }

  #[test]
  fn a_process_runs_on_unless_the_widget_says_otherwise() {
    let read = serde_json::from_value::<SpawnOptions>;

    let unsaid =
      read(serde_json::json!({ "cwd": "C:/", "clearEnv": true })).unwrap();
    assert!(!unsaid.stop_with_widget);
    assert_eq!(unsaid.command.cwd, Some("C:/".into()));
    assert!(unsaid.command.clear_env);

    let said = read(
      serde_json::json!({ "stopWithWidget": true, "encoding": "raw" }),
    )
    .unwrap();
    assert!(said.stop_with_widget);
    assert_eq!(said.command.encoding, shell_util::Encoding::Raw);
  }

  /// The calls that only run in the whole app.
  #[test]
  fn the_app_stops_helpers_on_a_close_and_on_exit() {
    let main = include_str!("main.rs");
    let exit = main.split("RunEvent::Exit =>").nth(1).unwrap();
    assert!(exit.split('}').next().unwrap().contains(".stop_with_app()"));
    assert!(main.contains("shell_state.watch_widget_closes();"));

    let shell_state = include_str!("shell_state.rs");
    let on_exit = shell_state.split("pub fn stop_with_app(").nth(1);
    let on_exit = on_exit.unwrap().split("\n  }").next().unwrap();
    assert!(on_exit.contains(".stop_with_widgets(|_| true)"));

    let spawn = shell_state.split("pub async fn spawn(").nth(1).unwrap();
    let insert = spawn.find(".insert(").unwrap();
    let check = spawn.find("stop_with_closed_widgets(").unwrap();
    assert!(insert < check && check < spawn.find("Ok(pid)").unwrap());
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
