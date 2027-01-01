//! Which window may call which command, checked against the capabilities
//! compiled into the app.

use tauri::{
  ipc::{CallbackFn, InvokeBody, InvokeResponseBody},
  test::{get_ipc_response, mock_builder, MockRuntime, INVOKE_KEY},
  webview::InvokeRequest,
  App, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
};

use crate::app_commands::APP_COMMANDS;

/// Origin the asset server serves widgets from.
const WIDGET_ORIGIN: &str = "http://127.0.0.1:6124/";

/// Origin of the bundled settings UI. Tauri serves it over HTTP on
/// Windows.
#[cfg(windows)]
const SETTINGS_ORIGIN: &str = "http://tauri.localhost/";
#[cfg(not(windows))]
const SETTINGS_ORIGIN: &str = "tauri://localhost";

/// Commands the `zebar` client library calls from a widget.
const WIDGET_COMMANDS: &[&str] = &[
  "start_widget",
  "start_widget_preset",
  "listen_provider",
  "unlisten_provider",
  "call_provider_function",
  "set_always_on_top",
  "set_skip_taskbar",
  "shell_exec",
  "shell_spawn",
  "shell_write",
  "shell_kill",
];

/// Commands the settings UI calls.
const SETTINGS_COMMANDS: &[&str] = &[
  "widget_packs",
  "widget_states",
  "start_widget_preset",
  "stop_widget_preset",
  "update_widget_config",
  "create_widget_pack",
  "update_widget_pack",
  "delete_widget_pack",
  "create_widget_config",
  "delete_widget_config",
  "install_widget_pack",
  "start_preview_widget",
  "stop_all_preview_widgets",
];

/// Builds the app with its real capabilities and a handler that accepts
/// every command, so that a rejection can only come from the ACL.
fn app_with_real_capabilities() -> App<MockRuntime> {
  mock_builder()
    .invoke_handler(|invoke| {
      invoke.resolver.resolve(());
      true
    })
    .build(tauri::generate_context!())
    .expect("Failed to build the mock app.")
}

fn widget_window(app: &App<MockRuntime>) -> WebviewWindow<MockRuntime> {
  WebviewWindowBuilder::new(
    app,
    "widget-1",
    WebviewUrl::External(WIDGET_ORIGIN.parse().unwrap()),
  )
  .build()
  .expect("Failed to build the widget window.")
}

fn settings_window(app: &App<MockRuntime>) -> WebviewWindow<MockRuntime> {
  WebviewWindowBuilder::new(
    app,
    "settings",
    WebviewUrl::App("index.html".into()),
  )
  .build()
  .expect("Failed to build the settings window.")
}

fn response(
  window: &WebviewWindow<MockRuntime>,
  origin: &str,
  command: &str,
) -> Result<InvokeResponseBody, serde_json::Value> {
  get_ipc_response(
    window,
    InvokeRequest {
      cmd: command.into(),
      callback: CallbackFn(0),
      error: CallbackFn(1),
      url: origin.parse().unwrap(),
      body: InvokeBody::default(),
      headers: Default::default(),
      invoke_key: INVOKE_KEY.to_string(),
    },
  )
}

fn is_allowed(
  window: &WebviewWindow<MockRuntime>,
  origin: &str,
  command: &str,
) -> bool {
  response(window, origin, command).is_ok()
}

/// Whether the ACL rejected the command. A command the ACL lets through
/// can still fail later, for example on the arguments it was given.
fn is_rejected_by_acl(
  window: &WebviewWindow<MockRuntime>,
  origin: &str,
  command: &str,
) -> bool {
  response(window, origin, command)
    .err()
    .is_some_and(|error| error.to_string().contains("not allowed"))
}

fn allowed_commands(
  window: &WebviewWindow<MockRuntime>,
  origin: &str,
) -> Vec<&'static str> {
  APP_COMMANDS
    .iter()
    .copied()
    .filter(|command| is_allowed(window, origin, command))
    .collect()
}

fn sorted(commands: &[&'static str]) -> Vec<&'static str> {
  let mut commands = commands.to_vec();
  commands.sort_unstable();
  commands
}

#[test]
fn widget_calls_only_the_client_library_commands() {
  let app = app_with_real_capabilities();
  let window = widget_window(&app);

  assert_eq!(
    sorted(&allowed_commands(&window, WIDGET_ORIGIN)),
    sorted(WIDGET_COMMANDS)
  );
}

#[test]
fn settings_ui_calls_only_the_commands_it_uses() {
  let app = app_with_real_capabilities();
  let window = settings_window(&app);

  assert_eq!(
    sorted(&allowed_commands(&window, SETTINGS_ORIGIN)),
    sorted(SETTINGS_COMMANDS)
  );
}

#[test]
fn widget_window_on_another_origin_calls_no_command() {
  let app = app_with_real_capabilities();
  let window = widget_window(&app);

  assert!(allowed_commands(&window, "https://example.com/").is_empty());
}

#[test]
fn widget_calls_the_window_and_event_commands_packs_rely_on() {
  let app = app_with_real_capabilities();
  let window = widget_window(&app);

  for command in [
    "plugin:window|set_effects",
    "plugin:window|hide",
    "plugin:window|close",
    "plugin:window|outer_size",
    "plugin:event|listen",
    "plugin:event|unlisten",
    "plugin:event|emit",
  ] {
    assert!(
      !is_rejected_by_acl(&window, WIDGET_ORIGIN, command),
      "{command} should be allowed"
    );
  }

  assert!(is_rejected_by_acl(
    &window,
    WIDGET_ORIGIN,
    "plugin:window|set_fullscreen"
  ));
}

#[test]
fn command_list_matches_the_registered_handlers() {
  let main_source = include_str!("main.rs");
  let handlers = main_source
    .split_once("generate_handler![")
    .and_then(|(_, rest)| rest.split_once(']'))
    .map(|(handlers, _)| handlers)
    .expect("`generate_handler!` not found in main.rs.");

  let registered: Vec<&str> = handlers
    .split(',')
    .map(|handler| handler.trim().trim_start_matches("commands::"))
    .filter(|handler| !handler.is_empty())
    .collect();

  assert_eq!(sorted(&registered), sorted(APP_COMMANDS));
}

/// Names of the arguments that the client library sends with `command`.
fn sent_arguments(command: &str) -> Vec<String> {
  let client =
    include_str!("../../client-api/src/desktop/desktop-commands.ts");
  let call = regex::Regex::new(&format!(
    r"'{command}'(?:,\s*(?:\{{([^}}]*)\}}|args))?,?\s*\)"
  ))
  .unwrap();

  let arguments = call
    .captures(client)
    .unwrap_or_else(|| panic!("{command} is not called by the client."))
    .get(1)
    .map_or("", |arguments| arguments.as_str());

  argument_names(arguments)
}

/// Names of the arguments that the handler of `command` takes from the
/// page, as the page has to spell them.
fn taken_arguments(command: &str) -> Vec<String> {
  arguments_of_handler(command, |_| true)
}

/// Those of `taken_arguments` that the page has to send.
fn required_arguments(command: &str) -> Vec<String> {
  arguments_of_handler(command, |line| !line.contains(": Option<"))
}

fn arguments_of_handler(
  command: &str,
  is_wanted: impl Fn(&str) -> bool,
) -> Vec<String> {
  let handlers = include_str!("commands.rs");
  let signature =
    regex::Regex::new(&format!(r"fn {command}\(([^)]*)\)")).unwrap();

  let parameters = signature
    .captures(handlers)
    .unwrap_or_else(|| panic!("{command} has no handler."))[1]
    .lines()
    .filter(|line| !line.contains("State<") && !line.contains(": Window"))
    .filter(|line| is_wanted(line))
    .collect::<String>();

  argument_names(&parameters)
}

/// The name before the `:` of each comma-separated item, in camel case
/// and sorted.
fn argument_names(items: &str) -> Vec<String> {
  let underscore = regex::Regex::new("_([a-z])").unwrap();

  let mut names: Vec<String> = items
    .split(',')
    .map(|item| item.split(':').next().unwrap_or_default().trim())
    .filter(|name| !name.is_empty())
    .map(|name| {
      underscore
        .replace_all(name, |found: &regex::Captures| {
          found[1].to_uppercase()
        })
        .into_owned()
    })
    .collect();

  names.sort_unstable();
  names
}

#[test]
fn widget_commands_take_the_arguments_the_client_library_sends() {
  for command in WIDGET_COMMANDS {
    // The client hands its own arguments on as one object.
    if *command == "listen_provider" {
      continue;
    }

    let sent = sent_arguments(command);
    let taken = taken_arguments(command);
    let required = required_arguments(command);

    assert!(sent.iter().all(|name| taken.contains(name)), "{command}");
    assert!(required.iter().all(|name| sent.contains(name)), "{command}");
  }
}

#[test]
fn shell_commands_take_the_process_id_under_both_names() {
  for command in ["shell_write", "shell_kill"] {
    let taken = taken_arguments(command);
    let sent = sent_arguments(command);
    assert!(sent.iter().any(|name| name == "processId"), "{command}");

    // `processId` is what the client library sends. Widgets that call the
    // app directly send `pid`, which used to be the only name that worked.
    for name in ["processId", "pid"] {
      assert!(taken.iter().any(|taken| taken == name), "{command} {name}");
    }
  }
}
