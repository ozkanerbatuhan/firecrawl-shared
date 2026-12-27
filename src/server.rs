//! The MCP endpoint: Streamable HTTP on a loopback address, for any number of
//! clients at once.

use crate::tools::alexandria::TokenStore;
use crate::tools::{Toolbox, MCP_VERSION};
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use futures::stream::{self, StreamExt};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PROTOCOLS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const BODY_LIMIT: usize = 32 * 1024 * 1024;
const PING_EVERY: Duration = Duration::from_secs(10);
const MAX_SESSIONS: usize = 500;
const SESSION_HEADER: &str = "mcp-session-id";
const DEFAULT_ORIGIN: &str = "mcp-fastmcp";
/// How the engine words a page that failed because its browser is gone.
const NO_TAB: &str = "could not open a tab";
/// User agents that name a runtime, not the program using it.
const RUNTIMES: &[&str] =
  &["axios", "bun", "curl", "deno", "go-http-client", "mozilla", "node", "node-fetch", "python", "undici"];

struct Session {
  client: String,
  tokens: Arc<Mutex<TokenStore>>,
  used: Instant,
}

pub struct Server {
  toolbox: Toolbox,
  token: [u8; 32],
  hosts: Vec<String>,
  greeting: Value,
  sessions: Mutex<HashMap<String, Session>>,
  running: AtomicUsize,
  calls: AtomicU64,
  lost_browser: AtomicBool,
  started: Instant,
  last_call: Mutex<Instant>,
  log: fn(&str),
}

fn digest(value: &str) -> [u8; 32] {
  Sha256::digest(value.as_bytes()).into()
}

fn slug(name: &str) -> String {
  let mut out = String::new();
  for c in name.to_lowercase().chars() {
    if c.is_ascii_alphanumeric() {
      out.push(c);
    } else if !out.is_empty() && !out.ends_with('-') {
      out.push('-');
    }
  }
  out.truncate(48);
  out.trim_end_matches('-').to_string()
}

/// The attribution the npm package would send for this client.
fn origin_for(client: &str, user_agent: &str) -> String {
  let name = slug(client);
  let product = slug(user_agent.split_whitespace().next().unwrap_or_default().split('/').next().unwrap_or_default());
  let base = if !matches!(name.as_str(), "" | "fastmcp" | "firecrawl-fastmcp") {
    format!("mcp-{name}")
  } else if !product.is_empty() && !RUNTIMES.contains(&product.as_str()) {
    format!("mcp-ua-{product}")
  } else {
    DEFAULT_ORIGIN.to_string()
  };
  format!("{base}@{MCP_VERSION}")
}

fn text<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
  headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or_default()
}

fn failure(id: Value, code: i64, message: String) -> Value {
  json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn json_response(status: StatusCode, body: &Value) -> Response {
  (status, [(header::CONTENT_TYPE, "application/json")], body.to_string()).into_response()
}

fn refuse(status: StatusCode, message: &str) -> Response {
  json_response(status, &failure(Value::Null, -32000, message.to_string()))
}

impl Server {
  /// `port` is the one clients connect to; requests addressed to any other
  /// host are refused.
  pub fn new(toolbox: Toolbox, token: &str, port: u16, log: fn(&str)) -> Arc<Self> {
    let greeting =
      serde_json::from_str(include_str!("../assets/initialize.json")).expect("assets/initialize.json is valid");
    Arc::new(Server {
      toolbox,
      token: digest(token),
      hosts: vec![format!("127.0.0.1:{port}"), format!("localhost:{port}")],
      greeting,
      sessions: Mutex::default(),
      running: AtomicUsize::new(0),
      calls: AtomicU64::new(0),
      lost_browser: AtomicBool::new(false),
      started: Instant::now(),
      last_call: Mutex::new(Instant::now()),
      log,
    })
  }

  pub fn router(self: &Arc<Self>) -> Router {
    let mcp = post(receive).get(no_stream).delete(end_session);
    Router::new()
      .route("/mcp", mcp)
      .layer(middleware::from_fn_with_state(self.clone(), authorize))
      .route("/health", get(health))
      .layer(middleware::from_fn_with_state(self.clone(), same_machine))
      .layer(DefaultBodyLimit::max(BODY_LIMIT))
      .with_state(self.clone())
  }

  /// Tool calls so far.
  pub fn calls(&self) -> u64 {
    self.calls.load(Ordering::Relaxed)
  }

  /// Whether a page failed for want of a browser since this was last asked.
  pub fn take_lost_browser(&self) -> bool {
    self.lost_browser.swap(false, Ordering::Relaxed)
  }

  /// Time since the last call ended, or nothing while one runs.
  pub fn idle_for(&self) -> Option<Duration> {
    let last = *self.last_call.lock().unwrap_or_else(|e| e.into_inner());
    (self.running.load(Ordering::Relaxed) == 0).then(|| last.elapsed())
  }

  /// The client behind a session. A session this process has not seen is
  /// taken as is, so clients carry on after a restart.
  fn session(&self, headers: &HeaderMap) -> (String, Arc<Mutex<TokenStore>>) {
    let user_agent = text(headers, "user-agent");
    let id = text(headers, SESSION_HEADER);
    if id.is_empty() {
      return (origin_for("", user_agent), Arc::default());
    }
    let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
    if !sessions.contains_key(id) {
      make_room(&mut sessions);
    }
    let session = sessions.entry(id.to_string()).or_insert_with(|| Session {
      client: String::new(),
      tokens: Arc::default(),
      used: Instant::now(),
    });
    session.used = Instant::now();
    (origin_for(&session.client, user_agent), session.tokens.clone())
  }

  fn initialize(&self, id: Value, params: &Value) -> Response {
    let asked = params["protocolVersion"].as_str().unwrap_or_default();
    let mut result = self.greeting.clone();
    if PROTOCOLS.contains(&asked) {
      result["protocolVersion"] = json!(asked);
    }
    let session = uuid::Uuid::new_v4().to_string();
    let client = params["clientInfo"]["name"].as_str().unwrap_or_default().chars().take(100).collect();
    let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
    make_room(&mut sessions);
    sessions.insert(session.clone(), Session { client, tokens: Arc::default(), used: Instant::now() });
    drop(sessions);
    let mut response = json_response(StatusCode::OK, &json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    if let Ok(value) = HeaderValue::from_str(&session) {
      response.headers_mut().insert(SESSION_HEADER, value);
    }
    response
  }

  /// Run a tool and give the JSON-RPC answer.
  async fn call(
    self: Arc<Self>,
    id: Value,
    tool: String,
    args: Value,
    origin: String,
    tokens: Arc<Mutex<TokenStore>>,
  ) -> Value {
    let running = Running::start(&self);
    let begun = Instant::now();
    let outcome = self.toolbox.call(&tool, args, &origin, tokens).await;
    drop(running);
    if outcome
      .as_ref()
      .is_ok_and(|r| r["isError"] == true && r["content"][0]["text"].as_str().is_some_and(|t| t.contains(NO_TAB)))
    {
      self.lost_browser.store(true, Ordering::Relaxed);
    }
    let state = match &outcome {
      Ok(result) if result["isError"] == true => "tool error",
      Ok(_) => "ok",
      Err(_) => "bad arguments",
    };
    (self.log)(&format!("{tool} {state} {} ms", begun.elapsed().as_millis()));
    match outcome {
      Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
      Err(message) => failure(id, -32602, format!("MCP error -32602: {message}")),
    }
  }
}

fn make_room(sessions: &mut HashMap<String, Session>) {
  while sessions.len() >= MAX_SESSIONS {
    let Some(oldest) = sessions.iter().min_by_key(|(_, s)| s.used).map(|(id, _)| id.clone()) else { return };
    sessions.remove(&oldest);
  }
}

/// Counts a call for as long as it runs, also when the client goes away.
struct Running<'a>(&'a Server);

impl<'a> Running<'a> {
  fn start(server: &'a Server) -> Self {
    server.running.fetch_add(1, Ordering::Relaxed);
    server.calls.fetch_add(1, Ordering::Relaxed);
    Running(server)
  }
}

impl Drop for Running<'_> {
  fn drop(&mut self) {
    *self.0.last_call.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    self.0.running.fetch_sub(1, Ordering::Relaxed);
  }
}

/// Only programs on this machine: the request must be addressed to a loopback
/// name, and a web page may not send one at all.
async fn same_machine(State(server): State<Arc<Server>>, request: Request, next: Next) -> Response {
  let headers = request.headers();
  let host = text(headers, "host").to_ascii_lowercase();
  if !server.hosts.contains(&host) {
    return refuse(StatusCode::FORBIDDEN, "This server only answers requests addressed to this machine.");
  }
  if headers.contains_key(header::ORIGIN) || headers.contains_key("sec-fetch-site") {
    return refuse(StatusCode::FORBIDDEN, "This server does not answer web pages.");
  }
  next.run(request).await
}

async fn authorize(State(server): State<Arc<Server>>, request: Request, next: Next) -> Response {
  let given = text(request.headers(), "authorization");
  let given = given.split_once(' ').filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer")).map(|(_, token)| token);
  let given = digest(given.unwrap_or_default().trim());
  let difference = given.iter().zip(&server.token).fold(0, |sum, (a, b)| sum | (a ^ b));
  if difference != 0 {
    return refuse(StatusCode::UNAUTHORIZED, "Missing or wrong token. Send 'Authorization: Bearer <token>'.");
  }
  next.run(request).await
}

async fn health(State(server): State<Arc<Server>>) -> Response {
  json_response(
    StatusCode::OK,
    &json!({
      "status": "ok",
      "version": env!("CARGO_PKG_VERSION"),
      "uptimeSeconds": server.started.elapsed().as_secs(),
      "calls": server.calls(),
      "running": server.running.load(Ordering::Relaxed)
    }),
  )
}

/// There is nothing to say to a client between its requests.
async fn no_stream() -> Response {
  let mut response = refuse(StatusCode::METHOD_NOT_ALLOWED, "This server does not open a stream of its own.");
  response.headers_mut().insert(header::ALLOW, HeaderValue::from_static("POST, DELETE"));
  response
}

async fn end_session(State(server): State<Arc<Server>>, headers: HeaderMap) -> Response {
  server.sessions.lock().unwrap_or_else(|e| e.into_inner()).remove(text(&headers, SESSION_HEADER));
  StatusCode::OK.into_response()
}

async fn receive(State(server): State<Arc<Server>>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
  if !text(&headers, "content-type").to_ascii_lowercase().starts_with("application/json") {
    return refuse(StatusCode::UNSUPPORTED_MEDIA_TYPE, "Send the request body as application/json.");
  }
  let Ok(mut message) = serde_json::from_slice::<Value>(&body) else {
    return json_response(StatusCode::BAD_REQUEST, &failure(Value::Null, -32700, "Parse error".into()));
  };
  if !message.is_object() {
    return json_response(
      StatusCode::BAD_REQUEST,
      &failure(Value::Null, -32600, "Send one JSON-RPC message per request.".into()),
    );
  }
  let version = text(&headers, "mcp-protocol-version");
  if !version.is_empty() && !PROTOCOLS.contains(&version) {
    return refuse(
      StatusCode::BAD_REQUEST,
      &format!("Unsupported protocol version: {version}. Supported: {}.", PROTOCOLS.join(", ")),
    );
  }
  let id = message["id"].clone();
  let Some(method) = message["method"].as_str().map(str::to_string).filter(|_| !id.is_null()) else {
    // A notification, or an answer to a question this server never asks.
    return StatusCode::ACCEPTED.into_response();
  };
  let mut params = message["params"].take();
  let result = match method.as_str() {
    "initialize" => return server.initialize(id, &params),
    "tools/list" => server.toolbox.list.clone(),
    "ping" | "logging/setLevel" => json!({}),
    "tools/call" => {
      let tool = params["name"].as_str().unwrap_or_default().to_string();
      if !server.toolbox.knows(&tool) {
        return json_response(StatusCode::OK, &failure(id, -32601, format!("MCP error -32601: Unknown tool: {tool}")));
      }
      let (origin, tokens) = server.session(&headers);
      let answer = server.call(id, tool, params["arguments"].take(), origin, tokens);
      return if text(&headers, "accept").contains("text/event-stream") {
        streamed(answer).into_response()
      } else {
        json_response(StatusCode::OK, &answer.await)
      };
    }
    _ => return json_response(StatusCode::OK, &failure(id, -32601, "MCP error -32601: Method not found".into())),
  };
  json_response(StatusCode::OK, &json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

/// One answer as an event stream: it opens at once and is kept alive, since
/// clients give up on a response that has not started within a minute.
fn streamed(answer: impl Future<Output = Value> + Send + 'static) -> impl IntoResponse {
  let open = stream::once(async { Ok::<_, Infallible>(Event::default().comment("open")) });
  let answer = stream::once(async move { Ok(Event::default().event("message").data(answer.await.to_string())) });
  Sse::new(open.chain(answer)).keep_alive(KeepAlive::new().interval(PING_EVERY).text("ping"))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn clients_are_named_as_the_package_names_them() {
    assert_eq!(origin_for("claude-code", "node"), "mcp-claude-code@3.47.0");
    assert_eq!(origin_for("Some App!", ""), "mcp-some-app@3.47.0");
    assert_eq!(origin_for("", "claude-code/2.1 (cli)"), "mcp-ua-claude-code@3.47.0");
    assert_eq!(origin_for("", "node"), "mcp-fastmcp@3.47.0");
  }
}
