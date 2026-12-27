//! Failures a tool can end with, and how each one is shown to the caller.

use regex::Regex;
use serde_json::{json, Map, Value};
use std::sync::LazyLock;

pub const INVALID_API_KEY_MESSAGE: &str = "The Firecrawl API key is invalid or revoked.\nFix: Replace the key on the existing Firecrawl MCP server, then start a new session. Get an API key at https://www.firecrawl.dev/app/api-keys";
pub const CONNECTION_GUIDE_URL: &str = "https://docs.firecrawl.dev/mcp-server";
const UNSUPPORTED_SITE_MESSAGE: &str = "Firecrawl can't scrape this site because it is currently not supported. Check Alexandria for a relevant provider if available, or use another source.";

/// A response outside 2xx, before anything has been made of its body.
#[derive(Debug, Clone)]
pub struct HttpFailure {
  pub status: u16,
  pub body: Value,
  pub retry_after: Option<String>,
}

/// An API failure with the message and code already read from the body.
#[derive(Debug, Clone)]
pub struct ApiFailure {
  pub status: u16,
  pub message: String,
  pub code: Option<String>,
  pub details: Value,
}

#[derive(Debug, Clone)]
pub enum ToolError {
  /// Written for the caller. `extras` becomes structuredContent.
  User {
    message: String,
    extras: Value,
  },
  Http(HttpFailure),
  Api(Box<ApiFailure>),
  /// The connection failed before an answer arrived.
  Network {
    code: &'static str,
    message: String,
  },
  Other(String),
}

pub type Result<T> = std::result::Result<T, ToolError>;

impl ToolError {
  pub fn user(message: impl Into<String>, extras: Value) -> Self {
    ToolError::User { message: message.into(), extras }
  }

  pub fn plain(message: impl Into<String>) -> Self {
    ToolError::User { message: message.into(), extras: Value::Null }
  }

  /// A refusal made here, before any request was sent.
  pub fn refused(code: &str, message: impl Into<String>) -> Self {
    let message = message.into();
    let extras = json!({ "success": false, "error": { "code": code, "message": message } });
    ToolError::User { message, extras }
  }

  pub fn status(&self) -> Option<u16> {
    match self {
      ToolError::Http(e) => Some(e.status),
      ToolError::Api(e) => Some(e.status),
      _ => None,
    }
  }

  pub fn message(&self) -> String {
    match self {
      ToolError::User { message, .. } => message.clone(),
      ToolError::Http(e) => format!("Request failed with status code {}", e.status),
      ToolError::Api(e) => e.message.clone(),
      ToolError::Network { message, .. } => message.clone(),
      ToolError::Other(message) => message.clone(),
    }
  }

  /// The structured form of a network failure, when this is one.
  pub fn network_details(&self) -> Option<Value> {
    let ToolError::Network { code, .. } = self else { return None };
    let kind = if matches!(*code, "ETIMEDOUT" | "ECONNABORTED") { "timeout" } else { "network_error" };
    Some(json!({
      "code": kind,
      "message": format!("The connection failed before an answer arrived ({code}), so it is not known whether the request ran. A read such as a scrape or search can be sent again as it is; for a call that creates or changes something, check whether it took effect before sending it again."),
    }))
  }

  fn api_details(&self) -> Option<Value> {
    static API_CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z][A-Za-z0-9_]{2,63}$").unwrap());
    static TRANSPORT_CODE: LazyLock<Regex> = LazyLock::new(|| {
      Regex::new(r"^(?:ERR_[A-Z0-9_]+|ECONN[A-Z]+|ETIMEDOUT|ENOTFOUND|EPIPE|EAI_AGAIN|EHOSTUNREACH|ENETUNREACH)$")
        .unwrap()
    });
    let ToolError::Api(e) = self else { return None };
    let code = e.code.as_deref().filter(|c| API_CODE.is_match(c) && !TRANSPORT_CODE.is_match(c));
    let answered_failure = (200..300).contains(&e.status) && code.is_some();
    if !(400..600).contains(&e.status) && !answered_failure {
      return None;
    }
    if e.message.to_lowercase().contains("we do not support this site") {
      return Some(json!({ "code": "unsupported_site", "status": e.status, "message": UNSUPPORTED_SITE_MESSAGE }));
    }
    let code = code.map(str::to_string).unwrap_or_else(|| match e.status {
      400 | 422 => "invalid_request".into(),
      401 => "unauthorized".into(),
      402 => "insufficient_credits".into(),
      403 => "forbidden".into(),
      404 => "not_found".into(),
      408 => "timeout".into(),
      409 => "conflict".into(),
      413 => "payload_too_large".into(),
      429 => "rate_limited".into(),
      s if s >= 500 => "server_error".into(),
      s => format!("http_{s}"),
    });
    let mut out = json!({ "code": code, "status": e.status, "message": e.message });
    if let Some(seconds) = retry_after_seconds(&e.details, &e.message) {
      out["retryAfterSeconds"] = seconds;
    }
    Some(out)
  }

  /// The same failure, or what to do about the key when Firecrawl refused it.
  pub fn or_rejected_key(self) -> Self {
    if self.status() != Some(401) {
      return self;
    }
    let extras = json!({
      "code": "CREDENTIAL_INVALID",
      "request_id": uuid::Uuid::new_v4().to_string(),
      "auth_mode": "credential_error",
      "message": INVALID_API_KEY_MESSAGE,
      "docs_url": CONNECTION_GUIDE_URL,
    });
    ToolError::user(INVALID_API_KEY_MESSAGE, extras)
  }

  /// The same failure, or Firecrawl's own words when it asks for a key. The
  /// package shows only the status code for some tools.
  pub fn or_missing_key(self) -> Self {
    let ToolError::Http(e) = &self else { return self };
    let text = e.body["error"].as_str().filter(|text| text.to_lowercase().contains("api key"));
    match text {
      Some(text) if matches!(e.status, 401 | 402 | 403 | 429) => ToolError::plain(text),
      _ => self,
    }
  }

  /// The tool result this failure becomes. `declared` names the output fields
  /// the tool advertises; anything else is left out of structuredContent.
  pub fn into_result(self, tool: &str, declared: Option<&Map<String, Value>>) -> Value {
    let (text, structured) = match &self {
      ToolError::User { message, extras } => (message.clone(), extras.clone()),
      _ => match self.api_details().or_else(|| self.network_details()) {
        Some(error) => (
          format!("Tool '{tool}' execution failed: {}", error["message"].as_str().unwrap_or_default()),
          json!({ "success": false, "error": error }),
        ),
        None => (format!("Tool '{tool}' execution failed: {}", self.message()), Value::Null),
      },
    };
    let mut out = json!({ "content": [{ "type": "text", "text": text }], "isError": true });
    if let Value::Object(fields) = structured {
      let kept: Map<String, Value> = fields
        .into_iter()
        .filter(|(key, value)| !value.is_null() && declared.is_none_or(|d| d.contains_key(key)))
        .collect();
      if !kept.is_empty() {
        out["structuredContent"] = Value::Object(kept);
      }
    }
    out
  }
}

fn retry_after_seconds(details: &Value, message: &str) -> Option<Value> {
  static RETRY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)retry after (\d+)\s*s(?:ec(?:ond)?s?)?\b").unwrap());
  let value = [&details["retryAfterSeconds"], &details["retry_after_seconds"]].into_iter().find(|v| !v.is_null());
  if let Some(value) = value.filter(|v| v.as_f64().is_some_and(|n| n > 0.0)) {
    return Some(value.clone());
  }
  let seconds: u64 = RETRY.captures(message)?[1].parse().ok()?;
  (seconds > 0).then(|| json!(seconds))
}

impl HttpFailure {
  /// Seconds to wait, from a Retry-After header holding seconds or a date.
  pub fn retry_after_seconds(&self) -> Option<i64> {
    let raw = self.retry_after.as_deref()?.trim();
    if !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) {
      return raw.parse::<i64>().ok().filter(|n| *n > 0);
    }
    let at = chrono::DateTime::parse_from_rfc2822(raw).ok()?;
    let millis = at.timestamp_millis() - chrono::Utc::now().timestamp_millis();
    Some(((millis as f64) / 1000.0).ceil().max(1.0) as i64)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn api_failure_is_reported_with_code_and_retry() {
    let error = ToolError::Api(Box::new(ApiFailure {
      status: 429,
      message: "Rate limit exceeded, please retry after 12s".into(),
      code: None,
      details: Value::Null,
    }));
    let out = error.into_result("t", None);
    assert_eq!(out["isError"], true);
    assert_eq!(out["structuredContent"]["error"]["code"], "rate_limited");
    assert_eq!(out["structuredContent"]["error"]["retryAfterSeconds"], 12);
  }

  #[test]
  fn undeclared_fields_are_left_out() {
    let mut declared = Map::new();
    declared.insert("success".into(), json!({}));
    let out = ToolError::user("no", json!({ "success": false, "code": "x" })).into_result("t", Some(&declared));
    assert_eq!(out["structuredContent"], json!({ "success": false }));
  }

  #[test]
  fn a_refusal_for_want_of_a_key_is_shown_in_full() {
    let failure =
      |error: &str| ToolError::Http(HttpFailure { status: 403, body: json!({ "error": error }), retry_after: None });
    assert_eq!(failure("Get a free API key at x").or_missing_key().message(), "Get a free API key at x");
    assert_eq!(failure("Blocked").or_missing_key().message(), "Request failed with status code 403");
  }

  #[test]
  fn rejected_key_never_echoes_the_api_answer() {
    let failure = HttpFailure { status: 401, body: json!({ "error": "bad key fc-1" }), retry_after: None };
    let out = ToolError::Http(failure).or_rejected_key().into_result("t", None).to_string();
    assert!(out.contains("CREDENTIAL_INVALID") && !out.contains("fc-1"));
  }
}
