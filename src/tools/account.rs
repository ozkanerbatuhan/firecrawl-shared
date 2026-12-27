//! Credits and feedback.

use super::alexandria::{is_api_ref, is_local_ref, TokenStore};
use super::{batch, structured_text, Args, Call};
use crate::api::{remove_empty, Send};
use crate::error::{ApiFailure, Result, ToolError};
use crate::schema::Issue;
use reqwest::Method;
use serde_json::{json, Map, Value};

const PROVIDER_ISSUES: &[&str] = &["insufficient_coverage", "provider_unavailable"];
const ALEXANDRIA_FIELDS: &[&str] = &[
  "endpoint",
  "rating",
  "requestedWebsite",
  "rationale",
  "objective",
  "providerFeedback",
  "capabilityFeedback",
  "callRatings",
];
const ALEXANDRIA_EXAMPLE: &str = "A valid call: {\"endpoint\": \"alexandria\", \"rating\": \"partial\", \"requestedWebsite\": {\"url\": \"<website the data was needed from>\", \"requestedFunctionality\": \"<what was needed from it>\"}, \"objective\": \"<underlying goal>\", \"rationale\": \"<why, from what the calls returned>\"}";

pub async fn credit_usage(call: &Call<'_>, args: Args) -> Result<Value> {
  let on = |key: &str| args.get(key) == Some(&Value::Bool(true));
  let (by_key, by_endpoint) = (on("byApiKey"), on("byEndpoint"));
  let bin = args.get("bin").and_then(Value::as_str);
  let view = args.get("view").and_then(Value::as_str);
  let invalid = |message: String| Err(ToolError::user(message, json!({ "code": "invalid_input" })));
  let option = match (by_key, by_endpoint, bin) {
    (true, _, _) => Some("byApiKey"),
    (_, true, _) => Some("byEndpoint"),
    (_, _, Some(_)) => Some("bin"),
    _ => None,
  };
  if let Some(option) = option.filter(|_| view == Some("current")) {
    return invalid(format!("{option} can only be used with view \"historical\" or with view omitted."));
  }
  if by_key && by_endpoint {
    return invalid("byApiKey and byEndpoint cannot be combined.".into());
  }
  let checked = |reply: Value, action: &str| {
    if reply["success"] == true {
      return Ok(reply);
    }
    let message = reply["error"].as_str().map(str::to_string).unwrap_or_else(|| format!("Failed to {action}"));
    Err(ToolError::Other(message))
  };
  if view != Some("historical") && option.is_none() {
    let reply = call.with_origin(Method::GET, "/v2/team/credit-usage", None, None).await?;
    let reply = checked(reply, "get credit usage")?;
    let data = if reply["data"].is_null() { &reply } else { &reply["data"] };
    let either = |a: &str, b: &str| if data[a].is_null() { data[b].clone() } else { data[a].clone() };
    let mut out = Map::new();
    let remaining = either("remainingCredits", "remaining_credits");
    out.insert("remainingCredits".into(), if remaining.is_null() { json!(0) } else { remaining });
    let plan = either("planCredits", "plan_credits");
    if !plan.is_null() {
      out.insert("planCredits".into(), plan);
    }
    out.insert("billingPeriodStart".into(), either("billingPeriodStart", "billing_period_start"));
    out.insert("billingPeriodEnd".into(), either("billingPeriodEnd", "billing_period_end"));
    return Ok(structured_text(Value::Object(out)));
  }
  let wanted = if bin == Some("day") { Some("day") } else { by_endpoint.then_some("month") };
  let mut query: Vec<(&str, String)> = Vec::new();
  if by_key {
    query.push(("byApiKey", "true".into()));
  }
  if by_endpoint {
    query.push(("byEndpoint", "true".into()));
  }
  query.extend(wanted.map(|w| ("bin", w.to_string())));
  let query = if query.is_empty() { String::new() } else { format!("?{}", super::query_string(&query)) };
  let path = format!("/v2/team/credit-usage/historical{query}");
  let reply = checked(call.with_origin(Method::GET, &path, None, None).await?, "get historical credit usage")?;
  if wanted.is_none_or(|w| reply["bin"] == w) {
    return Ok(structured_text(reply));
  }
  let missing: Vec<&str> = [(by_endpoint, "the endpoint split"), (wanted == Some("day"), "daily periods")]
    .into_iter()
    .filter_map(|(asked, name)| asked.then_some(name))
    .collect();
  let split = if by_key { " per API key" } else { "" };
  let mut out = Map::new();
  for key in ["success", "periods"] {
    if let Some(value) = reply.get(key) {
      out.insert(key.into(), value.clone());
    }
  }
  let missing = missing.join(" and ");
  out.insert(
    "notice".into(),
    json!(format!("Firecrawl does not offer {missing} yet, so these periods are calendar-month totals{split}.")),
  );
  Ok(structured_text(Value::Object(out)))
}

fn id_source(endpoint: &str) -> String {
  match endpoint {
    "jobs" => {
      "the job.id (job_...) returned by firecrawl_batch_create, firecrawl_batch_run, or firecrawl_batch_status".into()
    }
    "scrape" | "parse" => format!("the metadata.scrapeId of that firecrawl_{endpoint} result"),
    _ => format!("the top-level id of that firecrawl_{endpoint} result"),
  }
}

/// Rules that depend on what is being rated.
pub fn refine(args: &Args) -> std::result::Result<(), Vec<Issue>> {
  let endpoint = args.get("endpoint").and_then(Value::as_str).unwrap_or_default();
  let issue = |path: &str, message: String| Issue { path: path.into(), message };
  let mut issues = Vec::new();
  let job = args.get("jobId").and_then(Value::as_str).map(str::trim).unwrap_or_default();
  if endpoint == "alexandria" {
    let required = [
      ("requestedWebsite", "requestedWebsite is required for Alexandria feedback: {url: the website the data was needed from, requestedFunctionality: what was needed from it}"),
      ("rationale", "rationale is required for Alexandria feedback: why you gave this rating, from what the calls returned"),
    ];
    for (key, message) in required {
      if !args.contains_key(key) {
        issues.push(issue(key, message.into()));
      }
    }
    let extra: Vec<&str> = args.keys().map(String::as_str).filter(|k| !ALEXANDRIA_FIELDS.contains(k)).collect();
    if !extra.is_empty() {
      let names: Vec<String> = extra.iter().map(|key| format!("\"{key}\"")).collect();
      let them = if extra.len() == 1 { "it" } else { "them" };
      let note = if extra.contains(&"note") { " (put what the note said in rationale)" } else { "" };
      issues.push(issue("", format!("endpoint \"alexandria\" does not take {}: drop {them}{note}. It takes rating, requestedWebsite, rationale, objective, providerFeedback, capabilityFeedback and callRatings", names.join(", "))));
    }
    if issues.is_empty() && provider_entries(args) > 20 {
      issues.push(issue("providerFeedback", "providerFeedback takes at most 20 entries, counting capabilityFeedback entries with a provider issue (insufficient_coverage, provider_unavailable)".into()));
    }
    if let Some(last) = issues.last_mut() {
      last.message = format!("{}. {ALEXANDRIA_EXAMPLE}", last.message);
    }
  } else if job.is_empty() {
    if endpoint != "search" {
      issues.push(issue("jobId", format!("jobId is required for {endpoint} feedback: send {}", id_source(endpoint))));
    }
  } else if endpoint == "jobs" {
    if !batch::is_job_id(job) {
      issues.push(issue("jobId", "jobId for jobs feedback must be the opaque job_... ID returned by firecrawl_batch_create, firecrawl_batch_run, or firecrawl_batch_status. A URL is not a job ID; send it in url".into()));
    }
  } else if job.len() != 36 || uuid::Uuid::parse_str(job).is_err() {
    issues.push(issue("jobId", "jobId is copied exactly from the result you rate: the metadata.scrapeId of a firecrawl_scrape or firecrawl_parse result, or the top-level id of a firecrawl_search or firecrawl_map result. A URL is not a job ID; send it in url".into()));
  }
  let requests = args.get("capabilityFeedback").and_then(Value::as_array).into_iter().flatten().enumerate();
  for (index, entry) in requests {
    if entry["issue"] == "new_capability_request" && entry["requestedFunctionality"].is_null() {
      let path = format!("capabilityFeedback.{index}.requestedFunctionality");
      issues.insert(0, issue(&path, "Required for new_capability_request".into()));
    }
  }
  if issues.is_empty() {
    Ok(())
  } else {
    Err(issues)
  }
}

fn is_provider_issue(entry: &Value) -> bool {
  entry["issue"].as_str().is_some_and(|issue| PROVIDER_ISSUES.contains(&issue))
}

fn provider_entries(args: &Args) -> usize {
  let list = |key: &str| args.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
  list("providerFeedback").len() + list("capabilityFeedback").iter().filter(|e| is_provider_issue(e)).count()
}

/// File capability entries that are about the provider under the provider.
fn move_provider_issues(args: &mut Args) {
  let Some(Value::Array(entries)) = args.get("capabilityFeedback").cloned() else { return };
  let (moved, kept): (Vec<Value>, Vec<Value>) = entries.into_iter().partition(is_provider_issue);
  if moved.is_empty() {
    return;
  }
  if kept.is_empty() {
    args.shift_remove("capabilityFeedback");
  } else {
    args.insert("capabilityFeedback".into(), Value::Array(kept));
  }
  let mut provider = args.get("providerFeedback").and_then(Value::as_array).cloned().unwrap_or_default();
  provider.extend(moved.iter().map(|e| {
    let why = format!("{}: {}", e["name"].as_str().unwrap_or_default(), e["why"].as_str().unwrap_or_default());
    json!({ "name": e["provider"], "issue": e["issue"], "why": why.chars().take(2_000).collect::<String>() })
  }));
  args.insert("providerFeedback".into(), Value::Array(provider));
}

struct Attribution {
  sent: Vec<String>,
  unknown: Vec<String>,
}

/// Turn references back into the tokens the API knows, and add every token
/// this session still holds.
fn attribute(args: &mut Args, store: &mut TokenStore) -> Attribution {
  let ratings = args.shift_remove("callRatings").and_then(|r| r.as_array().cloned()).unwrap_or_default();
  let mut by_token: Vec<(String, Value)> = Vec::new();
  let mut by_ref: Vec<(String, Value)> = Vec::new();
  let mut unknown = Vec::new();
  let set = |list: &mut Vec<(String, Value)>, key: String, rating: &Value| match list.iter_mut().find(|e| e.0 == key) {
    Some(entry) => entry.1 = rating.clone(),
    None => list.push((key, rating.clone())),
  };
  for entry in &ratings {
    let reference = entry["ref"].as_str().unwrap_or_default().to_string();
    if is_api_ref(&reference) {
      set(&mut by_ref, reference, &entry["rating"]);
      continue;
    }
    let token = if is_local_ref(&reference) { store.token_for(&reference) } else { Some(reference.clone()) };
    match token {
      Some(token) => set(&mut by_token, token, &entry["rating"]),
      None => unknown.push(reference),
    }
  }
  let tokens = store.tokens();
  let mut sent = tokens.clone();
  sent.extend(by_token.iter().map(|(token, _)| token.clone()));
  if !tokens.is_empty() {
    args.insert("tokens".into(), json!(tokens));
  }
  let rated: Vec<Value> = by_token
    .iter()
    .map(|(token, rating)| json!({ "token": token, "rating": rating }))
    .chain(by_ref.iter().map(|(reference, rating)| json!({ "ref": reference, "rating": rating })))
    .collect();
  if !rated.is_empty() {
    args.insert("callRatings".into(), Value::Array(rated));
  }
  Attribution { sent, unknown }
}

fn rejection(reply: &Value, status: u16) -> String {
  let error = reply["error"].as_str().map(str::to_string).unwrap_or_else(|| format!("HTTP {status}"));
  if reply["feedbackErrorCode"] != "INVALID_BODY" {
    return error;
  }
  let mut messages: Vec<String> = Vec::new();
  for issue in reply["details"].as_array().into_iter().flatten() {
    let Some(message) = issue["message"].as_str().filter(|m| !m.is_empty()) else { continue };
    let path: Vec<String> = issue["path"].as_array().into_iter().flatten().map(crate::api::js_text).collect();
    let line = if path.is_empty() { message.to_string() } else { format!("{}: {message}", path.join(".")) };
    if !messages.contains(&line) {
      messages.push(line);
    }
  }
  messages.truncate(5);
  if messages.is_empty() {
    error
  } else {
    format!("{error}: {}", messages.join("; "))
  }
}

pub async fn feedback(call: &Call<'_>, mut args: Args) -> Result<Value> {
  let endpoint = args.get("endpoint").and_then(Value::as_str).unwrap_or_default().to_string();
  if endpoint == "search" && args.get("jobId").and_then(Value::as_str).is_none_or(|id| id.trim().is_empty()) {
    return Ok(structured_text(json!({
      "success": false,
      "error": "No search was rated, because jobId is empty. `jobId` is the top-level `id` of a `firecrawl_search` result.",
      "retryable": false
    })));
  }
  let mut attribution = None;
  let mut body = if endpoint == "alexandria" {
    move_provider_issues(&mut args);
    let mut store = call.tokens.lock().unwrap_or_else(|e| e.into_inner());
    attribution = Some(attribute(&mut args, &mut store));
    args.clone()
  } else {
    if !args.contains_key("note") {
      if let Some(rationale) = args.get("rationale").cloned() {
        args.insert("note".into(), rationale);
      }
    }
    let keys = [
      "endpoint",
      "jobId",
      "rating",
      "issues",
      "tags",
      "note",
      "valuableSources",
      "valuableResults",
      "missingContent",
      "querySuggestions",
      "url",
      "pageNumbers",
      "metadata",
    ];
    remove_empty(&keys.iter().filter_map(|k| Some((k.to_string(), args.get(*k)?.clone()))).collect())
  };
  body.insert("origin".into(), json!(call.origin));
  let opts = Send { origin_header: Some(call.origin), once: true, ..Send::default() };
  let body = Value::Object(body);
  match call.toolbox.api.send(Method::POST, "/v2/feedback", Some(&body), opts).await {
    Ok(reply) => {
      let mut reply = if reply.is_object() { reply } else { json!({ "raw": reply }) };
      if let Some(attribution) = attribution {
        if reply["success"] != false {
          call.tokens.lock().unwrap_or_else(|e| e.into_inner()).remove(&attribution.sent);
        }
        if !attribution.unknown.is_empty() {
          let ignored =
            format!("Ignored call ratings for unknown or expired refs: {}.", attribution.unknown.join(", "));
          let note = match reply["note"].as_str().filter(|n| !n.is_empty()) {
            Some(note) => format!("{note} {ignored}"),
            None => ignored,
          };
          reply["note"] = json!(note);
        }
      }
      Ok(structured_text(reply))
    }
    Err(ToolError::Http(e)) if e.status == 401 => {
      let message = e.body["error"].as_str().unwrap_or("Unauthorized: invalid Firecrawl API key").to_string();
      Err(ToolError::Api(Box::new(ApiFailure { status: 401, message, code: None, details: Value::Null })))
    }
    Err(ToolError::Http(e)) => Ok(structured_text(refused(&endpoint, &body, e.status, &e.body))),
    Err(error) => Err(error),
  }
}

fn refused(endpoint: &str, body: &Value, status: u16, reply: &Value) -> Value {
  let code = reply["feedbackErrorCode"].as_str().unwrap_or_default();
  let mut error = rejection(reply, status);
  let job = endpoint != "alexandria";
  let signals = [
    "issues",
    "note",
    "valuableSources",
    "valuableResults",
    "missingContent",
    "querySuggestions",
    "url",
    "pageNumbers",
  ];
  let invalid = code == "INVALID_BODY";
  let no_results = body["valuableResults"].is_null() && body["valuableSources"].is_null();
  if job && (status == 404 || code.ends_with("NOT_FOUND")) {
    error = format!("{error} jobId must be {}.", id_source(endpoint));
  } else if endpoint == "search" && invalid && body["rating"] == "good" && no_results {
    error = format!("{error} This call rated the search good with no valuableResults: list the {{source, position}} of each result that helped, or rate it partial with missingContent.");
  } else if job && invalid && signals.iter().all(|key| body[*key].is_null()) {
    error = format!("{error} Add a note saying what the job got right or wrong, or issues, valuableSources, missingContent, querySuggestions, url or pageNumbers.");
  }
  let mut out = json!({ "success": false, "status": status });
  if !code.is_empty() {
    out["feedbackErrorCode"] = json!(code);
  }
  out["error"] = json!(error);
  out["retryable"] = json!(status >= 500);
  out
}

#[cfg(test)]
mod tests {
  use super::*;

  fn args(value: Value) -> Args {
    value.as_object().unwrap().clone()
  }

  #[test]
  fn alexandria_feedback_names_what_is_missing() {
    let issues = refine(&args(json!({ "endpoint": "alexandria", "rating": "good", "note": "x" }))).unwrap_err();
    assert_eq!(issues.len(), 3);
    assert!(issues[2].message.contains("put what the note said in rationale"));
    assert!(issues[2].message.contains("A valid call:"));
  }

  #[test]
  fn job_ids_are_checked_by_kind() {
    let bad =
      |endpoint: &str, id: &str| refine(&args(json!({ "endpoint": endpoint, "rating": "good", "jobId": id }))).is_err();
    assert!(bad("scrape", "https://a.com"));
    assert!(!bad("scrape", "0195c2a0-0000-7000-8000-000000000000"));
    assert!(bad("jobs", "abc"));
    assert!(!bad("jobs", "job_abc"));
  }

  #[test]
  fn ratings_are_sent_with_their_tokens() {
    let mut store = TokenStore::default();
    store.add("one");
    let mut given =
      args(json!({ "callRatings": [{ "ref": "cunknown", "rating": "bad" }, { "ref": "one", "rating": "good" }] }));
    let attribution = attribute(&mut given, &mut store);
    assert_eq!(attribution.unknown, ["cunknown"]);
    assert_eq!(
      Value::Object(given),
      json!({ "tokens": ["one"], "callRatings": [{ "token": "one", "rating": "good" }] })
    );
  }

  #[test]
  fn provider_problems_are_filed_under_the_provider() {
    let mut given = args(
      json!({ "capabilityFeedback": [{ "name": "c", "provider": "p", "issue": "provider_unavailable", "why": "down" }] }),
    );
    move_provider_issues(&mut given);
    assert_eq!(
      Value::Object(given),
      json!({ "providerFeedback": [{ "name": "p", "issue": "provider_unavailable", "why": "c: down" }] })
    );
  }
}
