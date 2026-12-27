//! HTTP client for the `/v2` API. In normal use the API is the Firecrawl Local
//! engine running in this same process; tests point it at a stand-in.

use crate::error::{ApiFailure, HttpFailure, Result, ToolError};
use reqwest::Method;
use serde_json::{json, Map, Value};
use std::time::Duration;

const DEFAULT_TIMEOUT_MS: u64 = 300_000;
const MAX_ATTEMPTS: u32 = 3;
const ADD_KEY_STEP: &str = "To use a key with firecrawl-shared, set FIRECRAWL_API_KEY and start the server again. On Windows, set it and run `python manage.py install firecrawl-shared.exe` again. Then start a new session.";

pub struct Api {
  http: reqwest::Client,
  base: String,
  key: Option<String>,
}

#[derive(Default, Clone)]
pub struct Send<'a> {
  pub timeout_ms: Option<u64>,
  pub request_id: Option<&'a str>,
  pub origin_header: Option<&'a str>,
  /// Never send twice, for calls that start or change something.
  pub once: bool,
}

impl Api {
  pub fn new(base: &str, key: Option<String>) -> std::result::Result<Self, String> {
    let http = reqwest::Client::builder()
      .no_proxy()
      .pool_idle_timeout(Duration::from_secs(30))
      .build()
      .map_err(|e| format!("could not build the HTTP client: {e}"))?;
    Ok(Api { http, base: base.trim_end_matches('/').to_string(), key })
  }

  /// Send a request and return the parsed body of a 2xx answer. A 502 is
  /// retried twice, as the Firecrawl SDK does.
  pub async fn send(&self, method: Method, path: &str, body: Option<&Value>, opts: Send<'_>) -> Result<Value> {
    let mut attempt = 0;
    loop {
      attempt += 1;
      let mut request = self.start(method.clone(), path, &opts);
      if let Some(body) = body {
        request = request.json(body);
      }
      match read(request, &opts).await {
        Err(ToolError::Http(e)) if e.status == 502 && !opts.once && attempt < MAX_ATTEMPTS => {
          tokio::time::sleep(Duration::from_millis(500 * (1 << (attempt - 1)))).await;
        }
        other => return other,
      }
    }
  }

  pub async fn upload(&self, path: &str, form: reqwest::multipart::Form, opts: Send<'_>) -> Result<Value> {
    read(self.start(Method::POST, path, &opts).multipart(form), &opts).await
  }

  fn start(&self, method: Method, path: &str, opts: &Send<'_>) -> reqwest::RequestBuilder {
    let mut request = self.http.request(method, format!("{}{path}", self.base));
    request = request.timeout(Duration::from_millis(opts.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS)));
    if let Some(key) = &self.key {
      request = request.bearer_auth(key);
    }
    if let Some(id) = opts.request_id {
      request = request.header("x-request-id", id);
    }
    if let Some(origin) = opts.origin_header {
      request = request.header("x-origin", origin);
    }
    request
  }
}

async fn read(request: reqwest::RequestBuilder, opts: &Send<'_>) -> Result<Value> {
  let network = |e: reqwest::Error| {
    if e.is_timeout() {
      let ms = opts.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
      ToolError::Network { code: "ETIMEDOUT", message: format!("timeout of {ms}ms exceeded") }
    } else if e.is_connect() {
      ToolError::Network { code: "ECONNREFUSED", message: "could not connect to the Firecrawl API".into() }
    } else {
      ToolError::Network { code: "ECONNRESET", message: "the connection to the Firecrawl API was lost".into() }
    }
  };
  let response = request.send().await.map_err(network)?;
  let status = response.status();
  let retry_after = response.headers().get("retry-after").and_then(|v| v.to_str().ok()).map(str::to_string);
  let bytes = response.bytes().await.map_err(network)?;
  let mut body = match serde_json::from_slice::<Value>(&bytes) {
    Ok(body) => js_numbers(body),
    Err(_) if bytes.is_empty() => Value::Null,
    Err(_) => Value::String(String::from_utf8_lossy(&bytes).into_owned()),
  };
  if status.is_success() {
    Ok(body)
  } else {
    if let Some(text) = body["error"].as_str().and_then(own_key_step) {
      body["error"] = json!(text);
    }
    Err(ToolError::Http(HttpFailure { status: status.as_u16(), body, retry_after }))
  }
}

/// The engine ends a refusal for want of an account with a command of its own
/// program, which people who run this server do not have.
fn own_key_step(error: &str) -> Option<String> {
  let at = error.find("Or run `firecrawl-local login`").or_else(|| error.find("Run `firecrawl-local login`"))?;
  Some(format!("{}\n\n{ADD_KEY_STEP}", error[..at].trim_end()))
}

/// JSON has one number type: `2.0` and `2` are the same value, printed `2`.
pub fn js_numbers(value: Value) -> Value {
  match value {
    Value::Number(n) => match n.as_f64() {
      Some(f) if n.is_f64() && f.fract() == 0.0 && f.abs() < 9_007_199_254_740_992.0 => json!(f as i64),
      _ => Value::Number(n),
    },
    Value::Array(items) => Value::Array(items.into_iter().map(js_numbers).collect()),
    Value::Object(fields) => Value::Object(fields.into_iter().map(|(k, v)| (k, js_numbers(v))).collect()),
    other => other,
  }
}

fn with_issues(message: String, details: &Value) -> String {
  let Some(issues) = details.as_array() else { return message };
  let parts: Vec<String> = issues
    .iter()
    .take(3)
    .filter_map(|issue| {
      let keys = issue["keys"].as_array().filter(|k| !k.is_empty());
      let what = match keys {
        Some(keys) => format!("unrecognized key(s) {}", keys.iter().map(js_text).collect::<Vec<_>>().join(", ")),
        None => issue["message"].as_str()?.to_string(),
      };
      Some(match issue["path"].as_array().filter(|p| !p.is_empty()) {
        Some(path) => format!("{}: {what}", path.iter().map(js_text).collect::<Vec<_>>().join(".")),
        None => what,
      })
    })
    .collect();
  let issues = parts.join("; ");
  if parts.is_empty() || message.contains(&issues) {
    message
  } else {
    format!("{message} ({issues})")
  }
}

/// A value as JavaScript's `String()` shows scalars.
pub fn js_text(value: &Value) -> String {
  match value {
    Value::String(s) => s.clone(),
    other => other.to_string(),
  }
}

fn truthy_text(value: &Value) -> Option<String> {
  match value {
    Value::Null | Value::Bool(false) => None,
    Value::String(s) if s.is_empty() => None,
    other => Some(js_text(other)),
  }
}

/// The error an SDK method raises for a failed call.
pub fn sdk_error(error: ToolError) -> ToolError {
  let ToolError::Http(e) = error else { return error };
  let details = if e.body["details"].is_null() { e.body.clone() } else { e.body["details"].clone() };
  let message =
    truthy_text(&e.body["error"]).unwrap_or_else(|| format!("Request failed with status code {}", e.status));
  ToolError::Api(Box::new(ApiFailure {
    status: e.status,
    message: with_issues(message, &e.body["details"]),
    code: e.body["code"].as_str().map(str::to_string),
    details,
  }))
}

/// The error an SDK method raises for a 200 answer that is not a success.
pub fn bad_response(body: &Value, action: &str) -> ToolError {
  let message = truthy_text(&body["error"])
    .or_else(|| truthy_text(&body["message"]))
    .unwrap_or_else(|| format!("Request failed (200) while trying to {action}"));
  ToolError::Api(Box::new(ApiFailure {
    status: 200,
    message: with_issues(message, &body["details"]),
    code: body["code"].as_str().map(str::to_string),
    details: body["details"].clone(),
  }))
}

/// Drop nulls, blank strings, empty lists and empty objects at the top level.
pub fn remove_empty(fields: &Map<String, Value>) -> Map<String, Value> {
  fields
    .iter()
    .filter(|(_, value)| match value {
      Value::Null => false,
      Value::String(s) => !s.trim().is_empty(),
      Value::Array(items) => !items.is_empty(),
      Value::Object(fields) => !fields.is_empty(),
      _ => true,
    })
    .map(|(k, v)| (k.clone(), v.clone()))
    .collect()
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn integral_floats_print_as_integers() {
    let value: Value = serde_json::from_str(r#"{"a":2.0,"b":[0.5,3]}"#).unwrap();
    assert_eq!(js_numbers(value).to_string(), r#"{"a":2,"b":[0.5,3]}"#);
  }

  #[test]
  fn validation_issues_join_the_message() {
    let failure = HttpFailure {
      status: 400,
      body: json!({ "error": "Bad Request", "details": [{ "path": ["limit"], "message": "too big" }] }),
      retry_after: None,
    };
    assert_eq!(sdk_error(ToolError::Http(failure)).message(), "Bad Request (limit: too big)");
  }

  #[test]
  fn a_missing_key_names_a_step_that_exists_here() {
    let ends =
      ["\n\nOr run `firecrawl-local login`, which signs you in.", " Run `firecrawl-local login` to create one."];
    for end in ends {
      let text = own_key_step(&format!("Sign up at https://a.com.{end}")).unwrap();
      assert!(text.starts_with("Sign up at https://a.com.\n\nTo use a key") && !text.contains("firecrawl-local"));
    }
    assert_eq!(own_key_step("Rate limit exceeded"), None);
  }

  #[test]
  fn empty_values_are_dropped_only_at_the_top() {
    let fields = json!({ "a": "", "b": [], "c": {}, "d": null, "e": false, "f": { "g": "" } });
    assert_eq!(Value::Object(remove_empty(fields.as_object().unwrap())), json!({ "e": false, "f": { "g": "" } }));
  }
}
