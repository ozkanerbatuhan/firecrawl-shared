//! Recurring checks of pages and searches.

use super::{encode, query_string, structured_text, Args, Call};
use crate::error::{ApiFailure, Result, ToolError};
use reqwest::{Method, StatusCode};
use serde_json::{json, Map, Value};

fn invalid(message: &str) -> ToolError {
  ToolError::user(message, json!({ "code": "invalid_input" }))
}

fn text(args: &Args, key: &str) -> Option<String> {
  args.get(key).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty()).map(str::to_string)
}

fn texts(value: Option<&Value>) -> Vec<String> {
  let list = value.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
  list.map(str::trim).filter(|v| !v.is_empty()).map(str::to_string).collect()
}

fn create_body(args: &Args) -> Result<Value> {
  if let Some(body) = args.get("body").filter(|b| b.is_object()) {
    return Ok(body.clone());
  }
  let mut urls: Vec<String> = text(args, "page").into_iter().collect();
  urls.extend(texts(args.get("pages")));
  let queries = texts(args.get("queries"));
  if urls.is_empty() && queries.is_empty() {
    return Err(invalid("firecrawl_monitor_create requires either `body`, `page`/`pages`, or `queries`."));
  }
  let Some(goal) = text(args, "goal") else {
    return Err(invalid(
      "firecrawl_monitor_create shorthand requires `goal`. Use `body` for advanced requests without a goal.",
    ));
  };
  let first = queries.first().or(urls.first()).cloned().unwrap_or_default();
  let target = if queries.is_empty() {
    json!({ "type": "scrape", "urls": urls })
  } else {
    let mut target = json!({ "type": "search", "queries": queries });
    for key in ["searchWindow", "maxResults", "includeDomains", "excludeDomains"] {
      let value = args.get(key).filter(|v| !v.as_array().is_some_and(Vec::is_empty) && *v != "");
      if let Some(value) = value {
        target[key] = value.clone();
      }
    }
    target
  };
  let mut body = json!({
    "name": text(args, "name").unwrap_or_else(|| format!("Monitor {first}")),
    "schedule": {
      "text": text(args, "scheduleText").unwrap_or_else(|| "every 30 minutes".into()),
      "timezone": text(args, "timezone").unwrap_or_else(|| "UTC".into())
    },
    "goal": goal,
    "targets": [target]
  });
  if let Some(email) = text(args, "email") {
    let diffs = args.get("includeDiffs") == Some(&Value::Bool(true));
    body["notification"] = json!({ "email": { "enabled": true, "recipients": [email], "includeDiffs": diffs } });
  }
  if let Some(url) = text(args, "webhookUrl") {
    body["webhook"] = json!({ "url": url, "events": ["monitor.page", "monitor.check.completed"] });
  }
  Ok(body)
}

fn update_body(args: &Args) -> Result<Value> {
  let mut body = args.get("body").and_then(Value::as_object).cloned().unwrap_or_default();
  let (schedule_text, cron, timezone) = (text(args, "scheduleText"), text(args, "cron"), text(args, "timezone"));
  if schedule_text.is_some() && cron.is_some() {
    return Err(invalid("firecrawl_monitor_update takes either `scheduleText` or `cron`, not both."));
  }
  if let Some(status) = text(args, "status") {
    body.insert("status".into(), json!(status));
  }
  if schedule_text.is_some() || cron.is_some() || timezone.is_some() {
    let mut schedule = body.get("schedule").and_then(Value::as_object).cloned().unwrap_or_default();
    if let Some(value) = schedule_text {
      schedule.shift_remove("cron");
      schedule.insert("text".into(), json!(value));
    }
    if let Some(value) = cron {
      schedule.shift_remove("text");
      schedule.insert("cron".into(), json!(value));
    }
    if let Some(value) = timezone {
      schedule.insert("timezone".into(), json!(value));
    }
    body.insert("schedule".into(), Value::Object(schedule));
  }
  if let Some(schedule) = body.get("schedule").and_then(Value::as_object) {
    match (text(schedule, "text").is_some(), text(schedule, "cron").is_some()) {
      (true, true) => {
        return Err(invalid("firecrawl_monitor_update takes a schedule with either `text` or `cron`, not both."))
      }
      (false, false) => {
        return Err(invalid(
          "firecrawl_monitor_update replaces the whole schedule, so `timezone` needs `scheduleText` or `cron` with it.",
        ))
      }
      _ => {}
    }
  }
  if body.is_empty() {
    return Err(invalid(
      "firecrawl_monitor_update needs at least one change: `status`, `scheduleText`, `cron`, `timezone`, or `body`.",
    ));
  }
  Ok(Value::Object(body))
}

async fn request(call: &Call<'_>, method: Method, path: &str, body: Option<&Value>) -> Result<Value> {
  let refused = |status: u16, body: &Value| {
    let message = body["error"].as_str().filter(|m| !m.is_empty()).map(str::to_string).unwrap_or_else(|| {
      let reason = StatusCode::from_u16(status).ok().and_then(|s| s.canonical_reason()).unwrap_or("Request failed");
      format!("HTTP {status}: {reason}")
    });
    let code = body["code"].as_str().map(str::to_string);
    ToolError::Api(Box::new(ApiFailure { status, message, code, details: Value::Null }))
  };
  match call.once(method, &format!("/v2/monitor{path}"), body, None).await {
    Ok(reply) if reply["success"] == false => Err(refused(200, &reply)),
    Ok(Value::Null | Value::String(_)) => Ok(Value::Object(Map::new())),
    Ok(reply) => Ok(reply),
    Err(ToolError::Http(e)) => Err(refused(e.status, &e.body)),
    Err(error) => Err(error),
  }
}

pub async fn run(call: &Call<'_>, args: Args) -> Result<Value> {
  let id = encode(args.get("id").and_then(Value::as_str).unwrap_or_default());
  let query = |pairs: &[(&str, &str)]| {
    let given: Vec<(&str, String)> = pairs
      .iter()
      .filter_map(|(name, key)| match args.get(*key)? {
        Value::String(text) => Some((*name, text.clone())),
        other => Some((*name, other.to_string())),
      })
      .collect();
    if given.is_empty() {
      String::new()
    } else {
      format!("?{}", query_string(&given))
    }
  };
  let reply = match call.tool {
    "firecrawl_monitor_create" => request(call, Method::POST, "", Some(&create_body(&args)?)).await?,
    "firecrawl_monitor_list" => {
      request(call, Method::GET, &query(&[("limit", "limit"), ("offset", "offset")]), None).await?
    }
    "firecrawl_monitor_get" => request(call, Method::GET, &format!("/{id}"), None).await?,
    "firecrawl_monitor_update" => request(call, Method::PATCH, &format!("/{id}"), Some(&update_body(&args)?)).await?,
    "firecrawl_monitor_delete" => request(call, Method::DELETE, &format!("/{id}"), None).await?,
    "firecrawl_monitor_run" => request(call, Method::POST, &format!("/{id}/run"), None).await?,
    "firecrawl_monitor_checks" => {
      let query = query(&[("limit", "limit"), ("offset", "offset"), ("status", "status")]);
      request(call, Method::GET, &format!("/{id}/checks{query}"), None).await?
    }
    _ => {
      let check = encode(args.get("checkId").and_then(Value::as_str).unwrap_or_default());
      let query = query(&[("limit", "limit"), ("skip", "skip"), ("status", "pageStatus")]);
      request(call, Method::GET, &format!("/{id}/checks/{check}{query}"), None).await?
    }
  };
  Ok(structured_text(reply))
}

#[cfg(test)]
mod tests {
  use super::*;

  fn args(value: Value) -> Args {
    value.as_object().unwrap().clone()
  }

  #[test]
  fn shorthand_becomes_a_full_monitor() {
    let body = create_body(&args(json!({ "page": "https://a.com", "goal": "price changes" }))).unwrap();
    assert_eq!(body["targets"], json!([{ "type": "scrape", "urls": ["https://a.com"] }]));
    assert_eq!(body["name"], "Monitor https://a.com");
    assert!(create_body(&args(json!({ "page": "https://a.com" }))).is_err());
  }

  #[test]
  fn a_time_zone_alone_is_not_a_schedule() {
    assert!(update_body(&args(json!({ "id": "1", "timezone": "UTC" }))).is_err());
    let body =
      update_body(&args(json!({ "id": "1", "cron": "0 * * * *", "body": { "schedule": { "text": "daily" } } })))
        .unwrap();
    assert_eq!(body, json!({ "schedule": { "cron": "0 * * * *" } }));
  }
}
