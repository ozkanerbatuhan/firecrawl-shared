//! Turning API refusals into messages an agent can act on.

use crate::error::{ApiFailure, HttpFailure, Result, ToolError};
use serde_json::{json, Value};
use std::future::Future;
use std::time::{Duration, Instant};

pub const DATA_SOURCES_URL: &str = "https://www.firecrawl.dev/app/settings?tab=data-sources";
const TERMS_REQUIRED: &str = "THIRD_PARTY_DATA_TERMS_REQUIRED";
const MIN_RESEND_BUDGET_MS: i64 = 6_000;

#[derive(Default)]
pub struct Context<'a> {
  pub tool: &'a str,
  pub request_id: Option<&'a str>,
  pub providers: Vec<String>,
  /// Whether a refusal the API marks retryable is sent once more.
  pub resend: bool,
  pub budget_ms: Option<i64>,
}

fn show_terms(provider: &str) -> Value {
  json!({
    "name": "alexandria_library_read",
    "arguments": { "calls": [{ "provider": "firecrawl", "capability": "terms/show", "options": { "provider": provider } }] }
  })
}

/// Explain a refusal that asks for provider terms to be accepted first.
pub fn terms_required(error: &ToolError, context: &Context<'_>) -> Option<ToolError> {
  let body = match error {
    ToolError::Http(e) => &e.body,
    ToolError::Api(e) => &e.details,
    _ => return None,
  };
  let action = &body["requiresAction"];
  if body["code"] != TERMS_REQUIRED || action["type"] != "accept_terms" {
    return None;
  }
  let (terms, version, url) = (action["terms"].as_str()?, action["version"].as_str()?, action["url"].as_str()?);
  let message = format!("Alexandria provider terms required. An organization admin must accept the {terms} provider's terms (version {version}) before this request can run.");
  let retry_identity = context.request_id.map(|id| format!(" and requestId {id}")).unwrap_or_default();
  let text = format!("{message}\n\n1. Read the agreement with alexandria_library_read using calls: [{{provider: \"firecrawl\", capability: \"terms/show\", options: {{provider: \"{terms}\"}}}}] and present it to the user. Send terms/show separately from provider execution. Terms are accepted in the Firecrawl dashboard, not through this connection: ask an organization admin to accept them at {url}, or {DATA_SOURCES_URL} if that page is unavailable. Never infer acceptance from a data request.\n2. After the admin confirms, call {tool} again with the identical payload{retry_identity}. If the same terms error persists, stop and ask an organization admin to check access at {DATA_SOURCES_URL}.\n\nDo not retry until acceptance is confirmed.", tool = context.tool);
  let mut retry = json!({ "kind": "retry_same_request", "tool": context.tool, "after": "human_action_required" });
  let mut extras = json!({
    "code": TERMS_REQUIRED,
    "status": 403,
    "message": message,
    "requiresAction": { "type": "accept_terms", "terms": terms, "version": version, "url": url },
    "nextTool": show_terms(terms),
  });
  if let Some(id) = context.request_id {
    extras["requestId"] = json!(id);
    retry["requestId"] = json!(id);
  }
  extras["next_actions"] = json!([
    {
      "kind": "human_action_required",
      "action": "accept_terms",
      "who": "organization_admin",
      "url": url,
      "provider": terms,
      "version": version,
    },
    retry
  ]);
  Some(ToolError::user(text, extras))
}

fn relayed(error: ToolError, context: &Context<'_>) -> ToolError {
  if let Some(terms) = terms_required(&error, context) {
    return terms;
  }
  let ToolError::Http(HttpFailure { status, body, .. }) = &error else { return error };
  if *status == 401 {
    return error;
  }
  let message = body["error"]
    .as_str()
    .map(str::to_string)
    .unwrap_or_else(|| format!("Firecrawl request failed (HTTP {status})"));
  let code = body["code"].as_str();
  let disabled = context
    .providers
    .iter()
    .find(|p| *status == 403 && message == format!("Access to {p} is disabled for this organization."));
  if let Some(provider) = disabled {
    return ToolError::user(
      format!("{message} Read the provider terms and status using nextTool and present them to the user. Never infer acceptance from a data request. Terms are accepted in the Firecrawl dashboard, not through this connection; acceptance may not restore disabled access, and an organization admin can review access at {DATA_SOURCES_URL}. Retry the original request only after access is restored."),
      json!({ "code": code.unwrap_or("exchange_error"), "status": 403, "message": message, "nextTool": show_terms(provider) }),
    );
  }
  let mut extras = json!({ "code": code.unwrap_or("exchange_error"), "status": status, "message": message });
  if let Some(code) = code {
    extras["error"] = json!({ "code": code, "status": status });
    if body["retryAfterSeconds"].as_f64().is_some_and(|n| n > 0.0) {
      extras["error"]["retryAfterSeconds"] = body["retryAfterSeconds"].clone();
    }
  }
  if body["chargeId"].is_string() {
    extras["chargeId"] = body["chargeId"].clone();
  }
  if body["retryable"] == true {
    extras["retryable"] = json!(true);
  }
  ToolError::user(message, extras)
}

/// Run a request, resending it once if the API says the refusal is retryable.
/// `run` gets the milliseconds left when it is called a second time.
pub async fn exchange<F, Fut>(run: F, context: &Context<'_>) -> Result<Value>
where
  F: Fn(Option<i64>) -> Fut,
  Fut: Future<Output = Result<Value>>,
{
  let started = Instant::now();
  let error = match run(None).await {
    Ok(value) => return Ok(value),
    Err(error) => error,
  };
  let retryable = matches!(&error, ToolError::Http(e) if e.status == 503 && e.body["retryable"] == true);
  let remaining = || context.budget_ms.map(|b| b - started.elapsed().as_millis() as i64);
  let delay = 300 + (uuid::Uuid::new_v4().as_bytes()[0] as i64 * 200 / 256);
  if !context.resend || !retryable || remaining().is_some_and(|left| left - delay < MIN_RESEND_BUDGET_MS) {
    return Err(relayed(error, context));
  }
  tokio::time::sleep(Duration::from_millis(delay as u64)).await;
  let left = remaining();
  if left.is_some_and(|left| left < MIN_RESEND_BUDGET_MS) {
    return Err(relayed(error, context));
  }
  run(left).await.map_err(|error| relayed(error, context))
}

/// Explain a refusal from one of the search indexes.
pub fn index_refusal(error: ToolError, tool: &str, subject: &str, noun: &str) -> ToolError {
  let ToolError::Http(e) = &error else { return error };
  if e.status == 400 {
    return match e.body["error"].as_str() {
      Some(message) => ToolError::user(message, json!({ "status": 400, "error": message })),
      None => error,
    };
  }
  if e.status < 400 || e.status == 401 {
    return error;
  }
  let code = e.body["code"].as_str().map(str::to_string);
  let lead = match e.body["error"].as_str().map(str::trim).filter(|m| !m.is_empty()) {
    Some(message) => message.to_string(),
    None if e.status == 504 => format!("The {subject} timed out upstream."),
    None => format!("The Firecrawl API could not complete this {subject}."),
  };
  let status = match &code {
    Some(code) => format!("(HTTP {}, {code})", e.status),
    None => format!("(HTTP {})", e.status),
  };
  let mut parts = vec![lead, status];
  let retry_after = e.retry_after_seconds();
  if let Some(seconds) = retry_after {
    parts.push(format!("Retry after {seconds} seconds."));
  }
  if e.status == 429 {
    parts.push(match retry_after {
      Some(_) => format!("Do not call {tool} again before then: calls in the meantime are refused the same way."),
      None => format!("Do not keep calling {tool}: calls are refused the same way until the limit resets."),
    });
    parts.push("Continue with other sources, or tell the user the limit was reached.".into());
  } else if e.status == 504 {
    parts.push(format!(
      "One later retry of the same {noun} is reasonable; if it times out again, continue with other sources."
    ));
  }
  ToolError::Api(ApiFailure { status: e.status, message: parts.join(" "), code, details: Value::Null })
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::sync::atomic::{AtomicU32, Ordering};

  fn failure(status: u16, body: Value) -> ToolError {
    ToolError::Http(HttpFailure { status, body, retry_after: None })
  }

  #[tokio::test]
  async fn retryable_refusals_are_sent_once_more() {
    let sent = AtomicU32::new(0);
    let run = |_| async {
      if sent.fetch_add(1, Ordering::SeqCst) == 0 {
        Err(failure(503, json!({ "error": "busy", "retryable": true })))
      } else {
        Ok(json!({ "success": true }))
      }
    };
    let context = Context { tool: "t", resend: true, ..Context::default() };
    assert!(exchange(run, &context).await.is_ok());
    assert_eq!(sent.load(Ordering::SeqCst), 2);
  }

  #[test]
  fn terms_refusals_say_who_must_act() {
    let body = json!({ "code": TERMS_REQUIRED, "requiresAction": { "type": "accept_terms", "terms": "p", "version": "1", "url": "https://x" } });
    let error = relayed(failure(403, body), &Context { tool: "firecrawl_scrape", ..Context::default() });
    let ToolError::User { extras, .. } = error else { panic!("expected a user error") };
    assert_eq!(extras["next_actions"][0]["who"], "organization_admin");
  }

  #[test]
  fn rate_limits_tell_the_agent_to_stop() {
    let error = index_refusal(failure(429, json!({ "error": "Too many" })), "t", "paper search", "query");
    assert!(error.message().contains("Do not keep calling t"));
  }
}
