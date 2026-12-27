// No console window when the start task launches it.
#![cfg_attr(windows, windows_subsystem = "windows")]

use firecrawl_local::cloud::{Cloud, Surface};
use firecrawl_local::guard::NetworkPolicy;
use firecrawl_local::scrape::{BrowserMode, Engine, EngineConfig};
use firecrawl_local::serve::{self, ServeConfig};
use firecrawl_shared::api::Api;
use firecrawl_shared::children;
use firecrawl_shared::secrets::{self, Secrets};
use firecrawl_shared::server::Server;
use firecrawl_shared::tools::Toolbox;
use std::io::Write;
use std::net::Ipv4Addr;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

const DEFAULT_PORT: u16 = 8770;
const MAX_LOG_BYTES: u64 = 1024 * 1024;
/// How long after the last call the browser is closed. It starts again by
/// itself when a page needs it.
const BROWSER_IDLE: Duration = Duration::from_secs(5 * 60);
const BROWSER_CHECK: Duration = Duration::from_secs(3);
const HELP: &str = "firecrawl-shared serve [--port N]   answer MCP clients on http://127.0.0.1:N/mcp
firecrawl-shared store              encrypt FIRECRAWL_SHARED_TOKEN and, if set, FIRECRAWL_API_KEY for later starts";

/// Add a line to the log. Lines carry tool names and timings, never the
/// arguments, results or keys.
fn log(line: &str) {
  let Ok(folder) = secrets::folder() else { return };
  let _ = std::fs::create_dir_all(&folder);
  let path = folder.join("server.log");
  let full = std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_LOG_BYTES);
  if full {
    let _ = std::fs::rename(&path, folder.join("server.old.log"));
  }
  if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
    let _ = writeln!(file, "{} {line}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"));
  }
}

fn from_env(name: &str) -> Option<String> {
  std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

fn long_enough(secrets: Secrets) -> Result<Secrets, String> {
  if secrets.token.len() < secrets::MIN_TOKEN {
    return Err(format!("FIRECRAWL_SHARED_TOKEN must be at least {} characters.", secrets::MIN_TOKEN));
  }
  Ok(secrets)
}

fn read_secrets() -> Result<Secrets, String> {
  match (from_env("FIRECRAWL_API_KEY"), from_env("FIRECRAWL_SHARED_TOKEN")) {
    // A token alone does not hide a key that was stored earlier.
    (None, Some(_)) if secrets::stored() => secrets::load(),
    (api_key, Some(token)) => long_enough(Secrets { api_key, token }),
    _ => secrets::load(),
  }
}

fn store() -> Result<String, String> {
  let secrets = long_enough(Secrets {
    api_key: from_env("FIRECRAWL_API_KEY"),
    token: from_env("FIRECRAWL_SHARED_TOKEN").ok_or("Set FIRECRAWL_SHARED_TOKEN in the environment first.")?,
  })?;
  secrets::save(&secrets).map(|path| format!("Saved to {}", path.display()))
}

async fn listen(port: u16) -> Result<(tokio::net::TcpListener, std::net::SocketAddr), String> {
  let failed = |e| format!("could not listen on 127.0.0.1:{port}: {e}");
  let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await.map_err(failed)?;
  let addr = listener.local_addr().map_err(failed)?;
  Ok((listener, addr))
}

/// Ends on Ctrl-C, and on the signal service managers stop a program with.
/// Without the second one the browser would be left running.
async fn asked_to_stop() {
  #[cfg(unix)]
  if let Ok(mut terminate) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
    tokio::select! {
      _ = tokio::signal::ctrl_c() => {}
      _ = terminate.recv() => {}
    }
    return;
  }
  let _ = tokio::signal::ctrl_c().await;
}

/// Close the browser when nobody has called for a while, and forget one that
/// died: the engine would keep trying to use it, for every client.
async fn look_after_browser(engine: Arc<Engine>, server: Arc<Server>) {
  let mut closed_after = 0;
  let mut had_browser = false;
  loop {
    tokio::time::sleep(BROWSER_CHECK).await;
    let has_browser = children::running().is_some_and(|count| count > 0);
    // A browser that came and went between two looks shows only as a failed page.
    let lost = server.take_lost_browser();
    if !has_browser && (had_browser || lost) {
      // Nothing to do after a close from here; after a crash the next page
      // starts a new browser.
      engine.shutdown().await;
    }
    had_browser = has_browser;
    let calls = server.calls();
    if calls != closed_after && server.idle_for().is_some_and(|idle| idle >= BROWSER_IDLE) {
      engine.shutdown().await;
      closed_after = calls;
      let _ = tokio::task::spawn_blocking(firecrawl_local::mem::release_free_memory).await;
    }
  }
}

async fn run(port: u16) -> Result<(), String> {
  // The port comes first: a second copy stops here, before it does any work.
  let (listener, addr) = listen(port).await?;
  let secrets = read_secrets()?;
  if let Err(message) = children::end_with_this_process() {
    log(&message);
  }
  let engine = Arc::new(
    Engine::new(EngineConfig {
      policy: NetworkPolicy::AllowPrivate,
      user_agent: from_env("FIRECRAWL_LOCAL_USER_AGENT"),
      browser: BrowserMode::Auto,
    })
    .map_err(|e| e.to_string())?,
  );
  let (base, key, has_key) = match from_env("FIRECRAWL_SHARED_API_URL") {
    // A stand-in API, for tests.
    Some(base) => (base, secrets.api_key.clone(), secrets.api_key.is_some()),
    None => {
      // The engine answers on a port only this process knows the token for.
      let (inner, inner_addr) = listen(0).await?;
      let inner_token = uuid::Uuid::new_v4().simple().to_string() + &uuid::Uuid::new_v4().simple().to_string();
      let mut cloud = Cloud::from_env().with_surface(Surface::Mcp, None);
      if let Some(key) = secrets.api_key.clone() {
        cloud = cloud.with_key(key);
      }
      // Without a key of its own the engine uses the login the Firecrawl CLI
      // saved, when there is one.
      let has_key = cloud.has_key();
      let config = ServeConfig {
        addr: inner_addr,
        token: Some(inner_token.clone()),
        allowed_hosts: Vec::new(),
        cloud,
        use_client_key: false,
      };
      tokio::spawn(serve::serve_on(inner, engine.clone(), config, std::future::pending()));
      (format!("http://{inner_addr}"), Some(inner_token), has_key)
    }
  };
  tokio::spawn(engine.clone().trim_memory_when_idle());
  let server = Server::new(Toolbox::new(Api::new(&base, key)?, has_key), &secrets.token, addr.port(), log);
  tokio::spawn(look_after_browser(engine.clone(), server.clone()));
  let account = match (&secrets.api_key, has_key) {
    (Some(_), _) => "with a Firecrawl key",
    (None, true) => "with the login saved by the Firecrawl CLI",
    (None, false) => "without a Firecrawl key",
  };
  log(&format!(
    "started, version {}, pid {}, http://{addr}/mcp, {account}",
    env!("CARGO_PKG_VERSION"),
    std::process::id()
  ));
  let _ = writeln!(std::io::stdout(), "firecrawl-shared {} on http://{addr}/mcp, {account}", env!("CARGO_PKG_VERSION"));
  let served = axum::serve(listener, server.router()).with_graceful_shutdown(asked_to_stop());
  let result = served.await.map_err(|e| format!("server error: {e}"));
  engine.shutdown().await;
  result
}

fn main() -> ExitCode {
  let args: Vec<String> = std::env::args().skip(1).collect();
  let args: Vec<&str> = args.iter().map(String::as_str).collect();
  let port = match args.as_slice() {
    ["store"] => {
      return match store() {
        Ok(message) => {
          println!("{message}");
          ExitCode::SUCCESS
        }
        Err(message) => {
          eprintln!("{message}");
          ExitCode::FAILURE
        }
      }
    }
    ["serve"] => Some(DEFAULT_PORT),
    ["serve", "--port", port] => port.parse().ok(),
    _ => None,
  };
  let Some(port) = port else {
    println!("{HELP}");
    return ExitCode::FAILURE;
  };
  // Parsing pages is CPU-bound, so more blocking threads than cores would only
  // add memory: each thread keeps its own allocator heap.
  let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
  let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().max_blocking_threads(cores.max(4)).build();
  let outcome = match runtime {
    Ok(runtime) => runtime.block_on(run(port)),
    Err(e) => Err(format!("could not start the async runtime: {e}")),
  };
  match outcome {
    Ok(()) => ExitCode::SUCCESS,
    Err(message) => {
      eprintln!("{message}");
      // A start that finds the port taken is the watchdog doing its round.
      if !message.starts_with("could not listen") {
        log(&message);
      }
      ExitCode::FAILURE
    }
  }
}
