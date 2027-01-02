use std::{
  collections::HashMap,
  io::Cursor,
  path::{Path, PathBuf},
  sync::LazyLock,
};

use rocket::{
  fs::NamedFile,
  http::{ContentType, Cookie, CookieJar, Header, SameSite, Status},
  request::{FromRequest, Outcome},
  response::{self, Redirect, Responder, Response},
  Request,
};
use tokio::{
  sync::Mutex,
  task::{self, JoinHandle},
};
use uuid::Uuid;

use crate::common::{glob_util, PathExt};

/// Port for the localhost asset server.
const ASSET_SERVER_PORT: u16 = 6124;

/// Map of tokens to their corresponding path and file patterns.
static ASSET_SERVER_TOKENS: LazyLock<Mutex<HashMap<String, TokenAccess>>> =
  LazyLock::new(|| Mutex::new(HashMap::new()));

/// Access information for a given token.
#[derive(Clone, Debug)]
struct TokenAccess {
  /// Base directory for the token.
  base_dir: PathBuf,

  /// File patterns for accessible files.
  file_patterns: Vec<String>,
}

/// The asset server that widgets load their files from.
static ASSET_SERVER: LazyLock<AssetServer> =
  LazyLock::new(|| AssetServer::new(ASSET_SERVER_PORT));

/// Starts the asset server unless it is already running.
pub async fn ensure_asset_server() -> anyhow::Result<()> {
  ASSET_SERVER.ensure_running().await
}

/// A localhost asset server on a fixed port, run as a background task.
struct AssetServer {
  port: u16,

  /// The task running the server, once it has been started.
  task: Mutex<Option<JoinHandle<()>>>,
}

impl AssetServer {
  fn new(port: u16) -> Self {
    Self {
      port,
      task: Mutex::new(None),
    }
  }

  /// Starts the server in the background unless it is already running.
  ///
  /// Binding the port happens in the background task, so a port that is
  /// already in use is logged by that task rather than returned here; the
  /// task then ends, and the next call starts the server again.
  async fn ensure_running(&self) -> anyhow::Result<()> {
    let mut task = self.task.lock().await;

    let is_running = task.as_ref().is_some_and(|task| !task.is_finished());

    if !is_running {
      *task = Some(launch(self.port).await?);
    }

    Ok(())
  }
}

async fn launch(port: u16) -> anyhow::Result<JoinHandle<()>> {
  // Disable Rocket's built-in signal handling (`ctrlc` and Unix
  // `signals`). By default Rocket listens for SIGTERM/SIGINT and
  // performs a graceful HTTP-server shutdown — but because the signal
  // handler *replaces* the OS default, the rest of the process (Tauri)
  // stays alive. This leaves a zombie process that holds the
  // single-instance lock, preventing a fresh Zebar from starting.
  //
  // With signal handling disabled, SIGTERM/SIGINT fall through to the
  // OS default (process termination), which is the desired behavior
  // when Zebar is managed by an external process (e.g. GlazeWM).
  let figment = rocket::Config::figment()
    .merge(("port", port))
    .merge(("shutdown.ctrlc", false));

  #[cfg(unix)]
  let figment = figment.merge(("shutdown.signals", Vec::<String>::new()));

  let rocket = rocket::build()
    .configure(figment)
    .mount("/", routes![sw_js, normalize_css, init, serve]);

  // Test if the server can start (this doesn't block).
  let rocket = rocket.ignite().await.map_err(|err| {
    anyhow::anyhow!("Asset server failed to initialize: {:?}", err)
  })?;

  // Now launch it in the background.
  Ok(task::spawn(async move {
    if let Err(err) = rocket.launch().await {
      error!("Asset server failed during runtime: {:?}", err);
    }
  }))
}

pub async fn create_init_url(
  parent_dir: &Path,
  html_path: &Path,
  file_patterns: Vec<String>,
) -> anyhow::Result<tauri::Url> {
  // Generate a unique token to identify requests from the widget to the
  // asset server.
  let token = upsert_or_get_token(parent_dir, file_patterns).await;

  let redirect = format!(
    "/{}",
    html_path.strip_prefix(parent_dir)?.to_unicode_string()
  );

  let url = tauri::Url::parse_with_params(
    &format!("http://127.0.0.1:{}/__zebar/init", ASSET_SERVER_PORT),
    [("token", &token), ("redirect", &redirect)],
  )?;

  Ok(url)
}

/// Returns an asset server token for a given directory.
///
/// If the directory does not have an existing token, a new one is
/// generated and inserted.
async fn upsert_or_get_token(
  directory: &Path,
  file_patterns: Vec<String>,
) -> String {
  let mut asset_server_tokens = ASSET_SERVER_TOKENS.lock().await;

  // Find existing token for this path.
  let found_token = asset_server_tokens
    .iter()
    .find(|(_, token)| token.base_dir == directory)
    .map(|(token, _)| token.clone());

  if let Some(token) = found_token {
    // Update the file patterns for the existing token.
    if let Some(access) = asset_server_tokens.get_mut(&token) {
      access.file_patterns = file_patterns;
    }

    token
  } else {
    let new_token = Uuid::new_v4().to_string();

    asset_server_tokens.insert(
      new_token.clone(),
      TokenAccess {
        base_dir: directory.to_path_buf(),
        file_patterns,
      },
    );

    new_token
  }
}

#[get("/__zebar/init?<token>&<redirect>")]
pub fn init(
  token: String,
  redirect: String,
  cookies: &CookieJar<'_>,
) -> Redirect {
  // Create a http-only cookie with the widget's token.
  cookies.add(
    Cookie::build(("ZEBAR_TOKEN", token))
      .http_only(true)
      .same_site(SameSite::Strict)
      .path("/"),
  );

  Redirect::to(redirect)
}

#[get("/__zebar/sw.js")]
pub fn sw_js() -> SwResponse {
  SwResponse(include_str!("../resources/sw.js"))
}

#[derive(Debug)]
pub struct SwResponse(&'static str);

#[rocket::async_trait]
impl<'r> Responder<'r, 'static> for SwResponse {
  fn respond_to(self, _: &'r Request<'_>) -> response::Result<'static> {
    Response::build()
      .header(Header::new("Content-Type", "text/javascript"))
      .header(Header::new("Service-Worker-Allowed", "/"))
      .sized_body(self.0.len(), Cursor::new(self.0))
      .ok()
  }
}

#[get("/__zebar/normalize.css")]
pub fn normalize_css() -> (ContentType, &'static str) {
  (ContentType::CSS, include_str!("../resources/normalize.css"))
}

#[rocket::get("/<path..>", rank = 100)]
pub async fn serve(
  path: Option<PathBuf>,
  token: ServerToken,
) -> Option<NamedFile> {
  // Retrieve access information for the corresponding token.
  let token_access =
    { ASSET_SERVER_TOKENS.lock().await.get(&token.0).cloned() }?;

  let relative_path = path.unwrap_or("index.html".into());
  let absolute_path = token_access
    .base_dir
    .join(relative_path.clone())
    .canonicalize_pretty()
    .ok()?;

  // Allow access if:
  // - The asset path is within the base directory.
  // - The asset path matches any of the file patterns of the widget pack.
  if !absolute_path.starts_with(&token_access.base_dir)
    || !glob_util::is_match(&relative_path, &token_access.file_patterns)
      .ok()?
  {
    tracing::warn!(
      "Asset path {} is inaccessable with token {:?}.",
      absolute_path.display(),
      token_access
    );

    return None;
  }

  // Attempt to open and serve the requested file. Currently returns HTML
  // `Content-Type` if not found.
  NamedFile::open(absolute_path).await.ok()
}

/// Token for identifying which directory is being accessed.
#[derive(Debug)]
pub struct ServerToken(pub String);

#[rocket::async_trait]
impl<'r> FromRequest<'r> for ServerToken {
  type Error = anyhow::Error;

  async fn from_request(
    request: &'r Request<'_>,
  ) -> Outcome<Self, Self::Error> {
    let token = request.cookies().get("ZEBAR_TOKEN");

    match token {
      Some(token) => {
        Outcome::Success(ServerToken(token.value_trimmed().to_string()))
      }
      None => Outcome::Error((
        Status::Unauthorized,
        anyhow::anyhow!("Missing token for accessing directory."),
      )),
    }
  }
}

#[cfg(test)]
mod tests {
  use std::{net::TcpListener, time::Duration};

  use tokio::{
    net::TcpStream,
    time::{sleep, Instant},
  };

  use super::AssetServer;

  fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
      .unwrap()
      .local_addr()
      .unwrap()
      .port()
  }

  async fn accepts_connections(port: u16) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
      if TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
        return true;
      }
      sleep(Duration::from_millis(100)).await;
    }
    false
  }

  /// Whether `port` can be used again soon after its server is gone.
  async fn is_released(port: u16) -> bool {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
      if TcpListener::bind(("127.0.0.1", port)).is_ok() {
        return true;
      }
      sleep(Duration::from_millis(100)).await;
    }
    false
  }

  /// Starts a server with an open connection, runs `meanwhile`, then ends
  /// the server. Returns its port, the other end of the connection, which
  /// is still open, and the result of `meanwhile`.
  async fn end_server_after<T>(
    meanwhile: impl FnOnce() -> T,
  ) -> (u16, TcpStream, T) {
    let port = free_port();
    let server = AssetServer::new(port);
    server.ensure_running().await.unwrap();
    assert!(accepts_connections(port).await);
    let connection =
      TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    sleep(Duration::from_millis(300)).await;

    let result = meanwhile();

    server.task.lock().await.as_ref().unwrap().abort();
    wait_until_stopped(&server).await;

    (port, connection, result)
  }

  #[tokio::test(flavor = "multi_thread")]
  async fn the_port_is_free_once_the_server_has_ended() {
    let (port, _connection, ()) = end_server_after(|| {}).await;

    assert!(is_released(port).await);
  }

  #[cfg(windows)]
  #[tokio::test(flavor = "multi_thread")]
  async fn a_program_that_still_runs_does_not_hold_the_port() {
    let (port, _connection, mut program) = end_server_after(|| {
      std::process::Command::new("ping")
        .args(["-n", "20", "127.0.0.1"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap()
    })
    .await;

    let is_released = is_released(port).await;
    let still_runs = program.try_wait().unwrap().is_none();
    program.kill().unwrap();

    assert!(still_runs);
    assert!(is_released);
  }

  async fn wait_until_stopped(server: &AssetServer) {
    for _ in 0..50 {
      let stopped = server
        .task
        .lock()
        .await
        .as_ref()
        .is_some_and(|task| task.is_finished());
      if stopped {
        return;
      }
      sleep(Duration::from_millis(100)).await;
    }
    panic!("the asset server task did not stop");
  }

  #[tokio::test(flavor = "multi_thread")]
  async fn ensure_running_starts_again_after_the_port_was_taken() {
    let holder = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = holder.local_addr().unwrap().port();
    let server = AssetServer::new(port);

    server.ensure_running().await.unwrap();
    wait_until_stopped(&server).await;
    drop(holder);
    server.ensure_running().await.unwrap();

    assert!(accepts_connections(port).await);
  }

  #[tokio::test(flavor = "multi_thread")]
  async fn ensure_running_keeps_a_running_server() {
    let port = free_port();
    let server = AssetServer::new(port);

    server.ensure_running().await.unwrap();
    assert!(accepts_connections(port).await);
    server.ensure_running().await.unwrap();
    sleep(Duration::from_millis(500)).await;

    let task = server.task.lock().await;
    assert!(!task.as_ref().unwrap().is_finished());
  }
}
