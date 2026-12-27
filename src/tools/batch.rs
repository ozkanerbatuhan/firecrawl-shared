//! Batches, and the older `job` names for the same thing.

use super::{encode, query_string, structured_compact, Args, Call};
use crate::error::{ApiFailure, Result, ToolError};
use crate::schema::Issue;
use regex::Regex;
use reqwest::Method;
use serde_json::{json, Map, Value};
use std::sync::LazyLock;

const TIMEOUT_MS: u64 = 120_000;
const ASYNC_ABOVE: usize = 20;
const MAX_INLINE_BYTES: usize = 100_000;

pub fn is_job_id(value: &str) -> bool {
  static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^job_[a-zA-Z0-9_-]+$").unwrap());
  ID.is_match(value)
}

pub fn refine(tool: &str, args: &Args) -> std::result::Result<(), Issue> {
  let id = args.get("jobId").and_then(Value::as_str).unwrap_or_default();
  if tool == "firecrawl_batch_run" && id != "new" && !is_job_id(id) {
    return Err(Issue {
      path: "jobId".into(),
      message: "jobId must be an opaque job_... handle returned by firecrawl_batch_create, or \"new\" to create a new job and run ops in one call (never an invented name or slug).".into(),
    });
  }
  Ok(())
}

async fn request(call: &Call<'_>, method: Method, path: &str, body: Option<&Value>, timeout_ms: u64) -> Result<Value> {
  match call.once(method, &format!("/v2/batches{path}"), body, Some(timeout_ms)).await {
    Ok(Value::Null | Value::String(_)) => Ok(json!({ "success": true })),
    Ok(reply) => Ok(reply),
    Err(ToolError::Http(e)) => {
      let message = e.body["error"].as_str().filter(|m| !m.is_empty()).map(str::to_string).unwrap_or_else(|| {
        let text = match &e.body {
          Value::Null => String::new(),
          Value::String(text) => text.clone(),
          other => other.to_string(),
        };
        format!("Jobs API request failed with status {}: {text}", e.status)
      });
      let code = e.body["code"].as_str().map(str::to_string);
      Err(ToolError::Api(Box::new(ApiFailure { status: e.status, message, code, details: Value::Null })))
    }
    Err(ToolError::Network { code: "ETIMEDOUT", .. }) => Err(ToolError::user(
      format!("Jobs API request timed out after {timeout_ms}ms. Check firecrawl_batch_status before retrying billable work. For large batches (>10 ops), pass async: true and poll with firecrawl_batch_status(wait: true)."),
      json!({ "code": "timeout" }),
    )),
    Err(error) => Err(error),
  }
}

fn picked(args: &Args, keys: &[&str]) -> Value {
  Value::Object(keys.iter().filter_map(|key| Some((key.to_string(), args.get(*key)?.clone()))).collect())
}

/// Start operations, exporting the results when that was asked for.
async fn start(call: &Call<'_>, args: Args, create: bool) -> Result<Value> {
  let ops = args.get("ops").and_then(Value::as_array).map(Vec::len);
  let export = args.get("export").and_then(Value::as_object);
  if export.is_some() && args.get("async") == Some(&Value::Bool(true)) {
    return Err(ToolError::plain("export cannot be combined with async: true; wait for completion with firecrawl_batch_status(wait: true) and call firecrawl_batch_export."));
  }
  if export.is_some() && ops.unwrap_or(0) == 0 {
    return Err(ToolError::plain("export requires initial ops on firecrawl_batch_create."));
  }
  let mut body = picked(&args, &["label", "metadata", "ops", "async", "concurrency"]);
  if !args.contains_key("async") && export.is_none() && ops.is_some_and(|n| n > ASYNC_ABOVE) {
    body["async"] = json!(true);
  }
  let given = args.get("jobId").and_then(Value::as_str).unwrap_or_default();
  let path = if create { String::new() } else { format!("/{}/ops", encode(given)) };
  let mut reply = request(call, Method::POST, &path, Some(&body), TIMEOUT_MS).await?;
  let Some(export) = export else { return Ok(reply) };
  let id = reply["job"]["id"].as_str().map(str::to_string).or((!create).then(|| given.to_string()));
  let Some(id) = id else { return Ok(reply) };
  let options = picked(export, &["format", "tag", "status", "columns", "inline"]);
  let exported = request(call, Method::POST, &format!("/{}/export", encode(&id)), Some(&options), TIMEOUT_MS)
    .await
    .map_err(|error| ToolError::plain(format!("Job {id} operations completed, but inline export failed: {}. Retry with firecrawl_batch_export using jobId \"{id}\".", error.message())))?;
  if !exported["export"].is_null() && reply.is_object() {
    reply["export"] = exported["export"].clone();
  }
  Ok(reply)
}

async fn status(call: &Call<'_>, args: &Args) -> Result<Value> {
  let given = |keys: &[&str]| {
    let pairs = keys.iter().filter_map(|key| {
      let text = match args.get(*key)? {
        Value::String(text) => text.clone(),
        other => other.to_string(),
      };
      Some((key.to_string(), text))
    });
    pairs.collect::<Vec<_>>()
  };
  let query = |pairs: Vec<(String, String)>| {
    let pairs: Vec<(&str, String)> = pairs.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    let text = query_string(&pairs);
    if text.is_empty() {
      text
    } else {
      format!("?{text}")
    }
  };
  let Some(id) = args.get("jobId").and_then(Value::as_str) else {
    if args.get("limit").and_then(Value::as_u64).is_some_and(|n| n > 100) {
      return Err(ToolError::plain("limit must be at most 100 when listing recent jobs without a jobId."));
    }
    return request(call, Method::GET, &query(given(&["limit"])), None, TIMEOUT_MS).await;
  };
  let wait_ms = args.get("timeoutMs").and_then(Value::as_u64).map(|ms| ms.clamp(100, 30_000));
  let mut pairs = given(&["wait", "timeoutMs", "tag", "includeData", "offset", "limit"]);
  if let (Some(ms), Some(pair)) = (wait_ms, pairs.iter_mut().find(|(key, _)| key == "timeoutMs")) {
    pair.1 = ms.to_string();
  }
  let waits = args.get("wait") == Some(&Value::Bool(true));
  let timeout = if waits { wait_ms.unwrap_or(15_000) + 15_000 } else { TIMEOUT_MS };
  request(call, Method::GET, &format!("/{}{}", encode(id), query(pairs)), None, timeout).await
}

/// The reply, cut down when it is too large to hand back whole.
fn trimmed(reply: Value) -> Value {
  let Value::Object(mut result) = reply else { return reply };
  let fits = |value: &Map<String, Value>| Value::Object(value.clone()).to_string().len() <= MAX_INLINE_BYTES;
  if let (Some(Value::Array(data)), Some(Value::Array(ops))) = (result.get("data"), result.get("ops")) {
    let repeated = data.len() == ops.len() && data.iter().zip(ops).all(|(d, op)| op.get("data") == Some(d));
    if repeated {
      result.shift_remove("data");
    }
  }
  if fits(&result) {
    return Value::Object(result);
  }
  result.insert("notice".into(), json!("Inline results exceeded 100 KB. Read smaller pages with firecrawl_batch_status (includeData: true, offset, limit), or use firecrawl_batch_export with inline: false."));
  result.shift_remove("data");
  if let Some(Value::Object(export)) = result.get_mut("export") {
    export.shift_remove("content");
  }
  if let Some(Value::Array(ops)) = result.get_mut("ops") {
    ops.iter_mut().filter_map(Value::as_object_mut).for_each(|op| {
      op.shift_remove("data");
    });
  }
  if fits(&result) {
    return Value::Object(result);
  }
  let part = |key: &str, keys: &[&str]| result.get(key).and_then(Value::as_object).map(|part| picked(part, keys));
  let mut summary = Map::new();
  let mut put = |key: &str, value: Option<Value>| {
    if let Some(value) = value {
      summary.insert(key.into(), value);
    }
  };
  put("success", result.get("success").cloned());
  put("job", part("job", &["id", "status", "counts", "pricing"]));
  put("export", part("export", &["id", "downloadPath", "downloadUrl"]));
  put("cancelledOps", result.get("cancelledOps").cloned());
  put("pagination", result.get("pagination").cloned());
  let listed = result.get("jobs").is_some_and(|jobs| !jobs.is_null());
  put(
    "notice",
    match listed {
      true => Some(json!("List too large. Request fewer batches with limit.")),
      false => result.get("notice").cloned(),
    },
  );
  if fits(&summary) {
    return Value::Object(summary);
  }
  let mut least = Map::new();
  for (key, value) in [
    ("success", result.get("success").cloned()),
    ("job", part("job", &["id"])),
    ("notice", result.get("notice").cloned()),
  ] {
    if let Some(value) = value {
      least.insert(key.into(), value);
    }
  }
  Value::Object(least)
}

pub async fn run(call: &Call<'_>, args: Args) -> Result<Value> {
  let action = call.tool.rsplit('_').next().unwrap_or_default().to_string();
  let id = args.get("jobId").and_then(Value::as_str).unwrap_or_default().to_string();
  let reply = match action.as_str() {
    "create" => start(call, args, true).await?,
    "run" => start(call, args, false).await?,
    "status" => status(call, &args).await?,
    "export" => {
      let body = picked(&args, &["format", "tag", "status", "columns", "inline"]);
      request(call, Method::POST, &format!("/{}/export", encode(&id)), Some(&body), TIMEOUT_MS).await?
    }
    _ => request(call, Method::POST, &format!("/{}/cancel", encode(&id)), None, TIMEOUT_MS).await?,
  };
  let mut result = structured_compact(trimmed(reply));
  if call.tool.starts_with("firecrawl_job_") {
    let notice = format!("Deprecated. Use firecrawl_batch_{action} when available. Existing job IDs still work.");
    if let Some(content) = result["content"].as_array_mut() {
      content.push(json!({ "type": "text", "text": notice }));
    }
  }
  Ok(result)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn repeated_data_is_dropped() {
    let out = trimmed(json!({ "data": [{ "a": 1 }], "ops": [{ "id": 1, "data": { "a": 1 } }] }));
    assert_eq!(out, json!({ "ops": [{ "id": 1, "data": { "a": 1 } }] }));
  }

  #[test]
  fn large_results_point_to_pages() {
    let big = "x".repeat(200_000);
    let out = trimmed(json!({ "success": true, "job": { "id": "job_1" }, "ops": [{ "id": 1, "data": big }] }));
    assert!(out["notice"].as_str().unwrap().contains("exceeded 100 KB"));
    assert_eq!(out["ops"], json!([{ "id": 1 }]));
  }

  #[test]
  fn invented_ids_are_refused() {
    let refused = |id: &str| refine("firecrawl_batch_run", json!({ "jobId": id }).as_object().unwrap()).is_err();
    assert!(refused("my-batch"));
    assert!(!refused("new"));
    assert!(!refused("job_abc"));
  }
}
