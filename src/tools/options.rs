//! Scrape options as tools take them, turned into the ones the API takes.

use super::Args;
use crate::api::remove_empty;
use crate::error::{Result, ToolError};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::LazyLock;

pub fn refuse_nested_zdr(args: &Value, instead: &str) -> Result<()> {
  if args["scrapeOptions"]["zeroDataRetention"] != true {
    return Ok(());
  }
  Err(ToolError::refused("invalid_request", format!("scrapeOptions.zeroDataRetention is not supported. {instead}")))
}

fn typed(kind: &str, options: Option<&Value>) -> Value {
  let mut out = json!({ "type": kind });
  if let Some(fields) = options.and_then(Value::as_object) {
    for (key, value) in fields {
      out[key] = value.clone();
    }
  }
  out
}

fn build_formats(args: &Args) -> Option<Value> {
  let formats = args.get("formats")?.as_array().filter(|f| !f.is_empty())?;
  let built = formats.iter().map(|format| match format.as_str() {
    Some("json") => typed("json", args.get("jsonOptions")),
    Some("query") => typed("query", args.get("queryOptions")),
    Some("parse") => typed("parse", args.get("parseOptions")),
    Some("network") => typed("network", args.get("networkOptions")),
    Some("links") => match args.get("linksOptions").and_then(Value::as_object).map(remove_empty) {
      Some(options) if !options.is_empty() => typed("links", Some(&Value::Object(options))),
      _ => format.clone(),
    },
    Some("screenshot") if args.get("screenshotOptions").is_some_and(Value::is_object) => {
      typed("screenshot", args.get("screenshotOptions"))
    }
    _ => format.clone(),
  });
  Some(Value::Array(built.collect()))
}

fn build_parsers(args: &Args) -> Option<Value> {
  let parsers = args.get("parsers").and_then(Value::as_array).cloned().unwrap_or_default();
  let pdf = args.get("pdfOptions").and_then(Value::as_object).map(remove_empty).unwrap_or_default();
  if pdf.is_empty() {
    return (!parsers.is_empty()).then_some(Value::Array(parsers));
  }
  let mut out = vec![typed("pdf", Some(&Value::Object(pdf)))];
  out.extend(parsers.into_iter().filter(|p| p != "pdf"));
  Some(Value::Array(out))
}

pub fn transform(args: &Args) -> Args {
  let mut out = args.clone();
  if let Some(formats) = build_formats(args) {
    out.insert("formats".into(), formats);
  }
  if let Some(parsers) = build_parsers(args) {
    out.insert("parsers".into(), parsers);
  }
  if out.get("profile").and_then(|p| p["name"].as_str()).is_some_and(|name| name.trim().is_empty()) {
    out.shift_remove("profile");
  }
  for key in
    ["jsonOptions", "queryOptions", "parseOptions", "linksOptions", "networkOptions", "screenshotOptions", "pdfOptions"]
  {
    out.shift_remove(key);
  }
  out
}

/// Refuse format options the API would reject, naming the tool argument.
pub fn check_formats(formats: Option<&Value>) -> Result<()> {
  let list = formats.and_then(Value::as_array).cloned().unwrap_or_default();
  let of = |kind: &'static str| list.iter().filter(move |f| f["type"] == kind);
  let refuse = |message: &str| Err(ToolError::refused("invalid_request", message));
  let blank = |value: &Value| match value {
    Value::Null => true,
    Value::String(s) => s.is_empty(),
    _ => false,
  };
  if of("json").any(|f| blank(&f["prompt"]) && blank(&f["schema"])) {
    return refuse("formats \"json\" needs jsonOptions with a prompt or a schema. To ask a question about the page, use formats [\"query\"] with queryOptions.prompt instead.");
  }
  if of("query").any(|f| f["prompt"].as_str().is_none_or(|p| p.trim().is_empty())) {
    return refuse("formats \"query\" needs queryOptions with a non-empty prompt.");
  }
  if of("parse").count() > 1 {
    return refuse("You may only specify one \"parse\" format.");
  }
  if of("parse").any(|f| !valid_rules(&f["rules"], 1, &mut 0)) {
    return refuse("formats \"parse\" needs parseOptions.rules with a non-empty object mapping valid field names to CSS selector strings (e.g. \"h1\", \"a@href\") or { selector, type: \"item\"|\"list\", output } objects.");
  }
  if of("network").count() > 1 {
    return refuse("You may only specify one \"network\" format.");
  }
  let valid_urls = |f: &Value| {
    f["urls"].as_array().is_some_and(|urls| {
      (1..=10).contains(&urls.len()) && urls.iter().all(|u| u.as_str().is_some_and(valid_network_glob))
    })
  };
  if of("network").any(|f| !valid_urls(f)) {
    return refuse("formats \"network\" needs networkOptions.urls with 1 to 10 full URL globs starting with http://, https://, or *:// (max 2048 characters, no whitespace or control characters).");
  }
  Ok(())
}

fn valid_network_glob(value: &str) -> bool {
  static GLOB: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:https?|\*)://\S+$").unwrap());
  static PORT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r":\d*$").unwrap());
  if value.is_empty() || value.len() > 2048 || !GLOB.is_match(value) || value.chars().any(char::is_control) {
    return false;
  }
  let rest = value.split_once("://").map(|(_, rest)| rest).unwrap_or_default();
  let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
  let host = authority.rsplit('@').next().unwrap_or_default();
  !PORT.replace(host, "").is_empty()
}

fn valid_selector(value: &Value) -> bool {
  value.as_str().map(str::trim).is_some_and(|s| !s.is_empty() && s.chars().count() <= 1000 && !s.starts_with('<'))
}

fn valid_attribute(name: &str) -> bool {
  static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-zA-Z_][a-zA-Z0-9_.:-]*$").unwrap());
  ATTRIBUTE.is_match(name)
}

fn valid_rules(rules: &Value, depth: u32, fields: &mut u32) -> bool {
  let Some(entries) = rules.as_object().filter(|e| !e.is_empty()) else { return false };
  entries.iter().all(|(key, rule)| {
    *fields += 1;
    if key.trim().is_empty() || ["__proto__", "constructor", "prototype"].contains(&key.as_str()) || *fields > 100 {
      return false;
    }
    match rule {
      Value::String(text) => match text.rsplit_once('@') {
        None => valid_selector(rule),
        Some((selector, attribute)) => valid_selector(&json!(selector)) && valid_attribute(attribute.trim()),
      },
      Value::Object(parts) => {
        let known = parts.keys().all(|k| matches!(k.as_str(), "selector" | "type" | "output"));
        let kind = parts.get("type").is_none_or(|t| t == "item" || t == "list");
        let output = match parts.get("output") {
          None => true,
          Some(Value::String(s)) => {
            s == "text" || s == "html" || s.strip_prefix('@').is_some_and(valid_attribute)
          }
          Some(nested @ Value::Object(_)) => depth < 5 && valid_rules(nested, depth + 1, fields),
          Some(_) => false,
        };
        known && kind && output && valid_selector(&rule["selector"])
      }
      _ => false,
    }
  })
}

/// Limits the SDK applies before a page scrape is sent.
pub fn check_scrape(options: &Args) -> Result<()> {
  let fail = |message: &str| Err(ToolError::Other(message.to_string()));
  if let Some(wait) = options.get("waitFor").and_then(Value::as_f64) {
    if wait.fract() != 0.0 {
      return fail("waitFor must be an integer");
    }
    if wait < 0.0 {
      return fail("waitFor must be non-negative");
    }
    if wait > 60_000.0 {
      return fail("waitFor must be at most 60000 milliseconds");
    }
  }
  let formats = options.get("formats").and_then(Value::as_array).cloned().unwrap_or_default();
  if formats.iter().filter_map(|f| f["quality"].as_f64()).any(|q| !(1.0..=100.0).contains(&q)) {
    return fail("screenshot.quality must be a non-negative number between 1 and 100");
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  fn args(value: Value) -> Args {
    value.as_object().unwrap().clone()
  }

  #[test]
  fn formats_carry_their_options() {
    let out = transform(&args(json!({
      "formats": ["markdown", "query", "links", "screenshot"],
      "queryOptions": { "prompt": "p", "mode": "freeform" },
      "linksOptions": {},
      "screenshotOptions": { "fullPage": true },
      "pdfOptions": { "maxPages": 3 },
      "profile": { "name": " " }
    })));
    assert_eq!(
      Value::Object(out),
      json!({
        "formats": ["markdown", { "type": "query", "prompt": "p", "mode": "freeform" }, "links", { "type": "screenshot", "fullPage": true }],
        "parsers": [{ "type": "pdf", "maxPages": 3 }]
      })
    );
  }

  #[test]
  fn incomplete_formats_are_refused() {
    assert!(check_formats(Some(&json!([{ "type": "json" }]))).is_err());
    assert!(check_formats(Some(&json!([{ "type": "query", "prompt": " " }]))).is_err());
    assert!(check_formats(Some(&json!([{ "type": "parse", "rules": { "t": "h1", "l": "a@href" } }]))).is_ok());
    assert!(check_formats(Some(&json!([{ "type": "parse", "rules": { "t": { "selector": "li", "type": "many" } } }]))).is_err());
    assert!(check_formats(Some(&json!([{ "type": "network", "urls": ["https://a.com/*"] }]))).is_ok());
    assert!(check_formats(Some(&json!([{ "type": "network", "urls": ["ftp://a.com"] }]))).is_err());
  }

  #[test]
  fn wait_is_bounded() {
    assert!(check_scrape(&args(json!({ "waitFor": 60001 }))).is_err());
    assert!(check_scrape(&args(json!({ "waitFor": 500 }))).is_ok());
  }
}
