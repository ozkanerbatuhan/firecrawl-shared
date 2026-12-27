//! Tool arguments: the advertised schemas, the extra inputs the original
//! server also accepts, normalisation of near-miss values, and validation.
//!
//! Schemas are plain JSON Schema with a few private markers:
//! `x-strict` refuses unknown keys (they are dropped otherwise; `"fields"` also
//! names the known ones), `x-trim` trims, `x-domain` reduces a value to a hostname, `x-json-string` also takes
//! an object written as a JSON string, `x-message` replaces the pattern error.

use crate::api::js_numbers;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

const REDACTED_HOST: &str = "<scrubbed-url-domain>";
pub const REDACTED_URL_MESSAGE: &str = "The client replaced the website's domain in this URL with <scrubbed-url-domain> before sending it, so Firecrawl cannot tell which site to use. Call the tool again with the same URL written without \"https://\" (for example www.example.com/page); Firecrawl reads it as an https URL.";

/// Tools that explain a bad argument with the fields they take and an example.
pub const CATALOG_TOOLS: &[&str] =
  &["people_company_search", "people_company_enrich", "jobs_search", "shopping_search"];

const OPTION_FIELDS: &[(&str, &[(&str, &str)])] = &[
  (
    "formats",
    &[
      ("json", "jsonOptions"),
      ("query", "queryOptions"),
      ("parse", "parseOptions"),
      ("links", "linksOptions"),
      ("network", "networkOptions"),
      ("screenshot", "screenshotOptions"),
    ],
  ),
  ("parsers", &[("pdf", "pdfOptions")]),
];

/// The schemas arguments are checked against, by tool name.
pub fn runtime_inputs(tools: &[Value]) -> HashMap<String, Value> {
  let mut out: HashMap<String, Value> =
    tools.iter().map(|t| (t["name"].as_str().unwrap_or_default().to_string(), t["inputSchema"].clone())).collect();
  let query_options = json!({
    "type": "object",
    "x-json-string": true,
    "properties": {
      "prompt": { "type": "string", "maxLength": 10000 },
      "mode": { "type": "string", "enum": ["directQuote", "freeform"], "default": "freeform" }
    },
    "required": ["prompt"]
  });
  let json_options = json!({
    "type": "object",
    "properties": { "prompt": { "type": "string" }, "schema": { "type": "object", "additionalProperties": {} } }
  });
  let call = json!({
    "type": "object",
    "properties": {
      "provider": { "type": "string", "minLength": 1 },
      "capability": { "type": "string", "minLength": 1 },
      "version": { "type": "string", "minLength": 1, "maxLength": 128, "x-trim": true },
      "options": { "type": "object", "additionalProperties": {} }
    },
    "required": ["provider", "capability"]
  });
  for (name, schema) in out.iter_mut() {
    match name.as_str() {
      "firecrawl_scrape" => {
        accept_options(schema, &query_options, &json_options);
        extend_enum(
          &mut schema["properties"]["formats"]["items"],
          &["json", "query", "audio", "network", "file", "pdf"],
        );
        schema["properties"]["alexandria"] =
          json!({ "anyOf": [call, { "type": "array", "items": call, "minItems": 1, "maxItems": 20 }] });
        schema["properties"]["requestId"] = json!({ "type": "string", "pattern": "^[A-Za-z0-9._:-]{1,128}$" });
        schema["properties"]["timeout"] = json!({ "type": "integer", "exclusiveMinimum": 0 });
        schema["required"] = json!([]);
      }
      "firecrawl_search" | "firecrawl_crawl" | "firecrawl_interact" => {
        let nested = &mut schema["properties"]["scrapeOptions"];
        accept_options(nested, &query_options, &json_options);
        extend_enum(&mut nested["properties"]["formats"]["items"], &["json", "query", "audio"]);
      }
      "firecrawl_parse" => accept_options(schema, &query_options, &json_options),
      _ => {}
    }
    let properties = &mut schema["properties"];
    match name.as_str() {
      "firecrawl_scrape" | "firecrawl_map" | "firecrawl_crawl" | "firecrawl_interact" => {
        properties["url"]["format"] = json!("http-url");
      }
      "jobs_search" => {
        properties["url"]["format"] = json!("http-url");
        properties["urls"]["items"]["format"] = json!("http-url");
      }
      _ => {}
    }
    match name.as_str() {
      "firecrawl_search" => {
        for key in ["includeDomains", "excludeDomains"] {
          properties[key]["items"]["x-domain"] = json!(true);
          properties[key]["items"]["x-message"] = json!("Domain must be a valid hostname without protocol or path");
        }
      }
      "firecrawl_interact" => trim(properties, &["scrapeId", "prompt", "code"]),
      "alexandria_library_search" => trim(properties, &["command"]),
      "firecrawl_gov_search" => {
        trim(properties, &["jurisdiction", "court", "cites", "domain"]);
        properties["jurisdiction"]["x-message"] = json!("jurisdiction must be \"us\" for federal, or \"us-\" plus a two-letter state or territory code, such as \"us-ca\" or \"us-dc\"");
      }
      "alexandria_library_read" => {
        properties["calls"]["items"]["x-strict"] = json!(true);
        trim(&mut properties["calls"]["items"]["properties"], &["version"]);
      }
      "firecrawl_job_run" => {
        properties["jobId"]["x-message"] = json!("Use firecrawl_batch_create for new batches.");
      }
      "firecrawl_feedback" => {
        properties["endpoint"]["x-message"] = json!("endpoint is the kind of result rated: \"search\", \"scrape\", \"parse\", \"map\", \"jobs\", or \"alexandria\" for an Alexandria session");
        properties["rating"]["x-message"] = json!("rating is \"good\", \"partial\" or \"bad\" (one word); say what was right, wrong or missing in the other fields");
        properties["missingContent"]["items"]["x-type-message"] = json!("each missingContent entry is an object {\"topic\": \"<what was missing>\", \"description\": \"<optional detail>\"}, not a string");
      }
      "firecrawl_save_skill" => {
        trim(properties, &["id", "from", "name", "description", "slug"]);
        properties["id"]["x-message"] =
          json!("Only team skills (team:<slug>) can be changed; copy a library skill with from.");
        properties["body"]["x-message"] = json!("body must not be blank");
        properties["slug"]["x-message"] =
          json!("slug is lowercase letters and digits in words joined by single hyphens");
      }
      _ => {}
    }
    if matches!(
      name.as_str(),
      "alexandria_library_search"
        | "alexandria_library_read"
        | "firecrawl_save_skill"
        | "firecrawl_research_lookup_protein"
        | "firecrawl_gov_search"
    ) {
      schema["x-strict"] = json!(true);
    }
    if CATALOG_TOOLS.contains(&name.as_str()) {
      name_fields(schema);
    }
    if name == "people_company_search" {
      let filters = &mut schema["properties"]["filters"]["properties"];
      for key in ["headcount", "founded_year"] {
        filters[key]["anyOf"] = json!([{ "required": ["min"] }, { "required": ["max"] }]);
        filters[key]["x-message"] = json!("give min, max or both");
      }
    }
    if name == "people_company_enrich" {
      let properties = &mut schema["properties"];
      properties["people"]["items"]["x-message"] = json!("Each person needs a linkedin_url, email or phone, or a name (name, or first_name and last_name) plus company or domain");
      properties["companies"]["items"]["x-message"] = json!("Each company needs a domain, linkedin_url or name");
    }
  }
  out
}

/// Have every object in a schema refuse unknown keys and name the known ones.
fn name_fields(schema: &mut Value) {
  if schema["properties"].is_object() {
    schema["x-strict"] = json!("fields");
    if let Some(properties) = schema["properties"].as_object_mut() {
      properties.values_mut().for_each(name_fields);
    }
  }
  if schema["items"].is_object() {
    name_fields(&mut schema["items"]);
  }
}

fn trim(properties: &mut Value, keys: &[&str]) {
  for key in keys {
    if properties[key].is_object() {
      properties[key]["x-trim"] = json!(true);
    }
  }
}

fn accept_options(schema: &mut Value, query_options: &Value, json_options: &Value) {
  let properties = &mut schema["properties"];
  properties["queryOptions"] = query_options.clone();
  properties["jsonOptions"] = json_options.clone();
  if properties["parseOptions"].is_object() {
    properties["parseOptions"]["x-json-string"] = json!(true);
  }
}

fn extend_enum(items: &mut Value, names: &[&str]) {
  let Some(list) = items["enum"].as_array_mut() else { return };
  for name in names {
    if !list.iter().any(|v| v == name) {
      list.push(json!(name));
    }
  }
}

pub fn has_redacted_host(value: &Value) -> bool {
  match value {
    Value::String(s) => s.contains(REDACTED_HOST),
    Value::Array(items) => items.iter().any(has_redacted_host),
    Value::Object(fields) => fields.values().any(has_redacted_host),
    _ => false,
  }
}

fn regex(pattern: &str) -> Arc<Regex> {
  static CACHE: LazyLock<Mutex<HashMap<String, Arc<Regex>>>> = LazyLock::new(Default::default);
  let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
  cache
    .entry(pattern.to_string())
    .or_insert_with(|| Arc::new(Regex::new(pattern).unwrap_or_else(|_| Regex::new("").unwrap())))
    .clone()
}

/// Bring near-miss values to the type the schema asks for: numbers and
/// booleans written as strings, lists written as JSON, URLs without a scheme.
pub fn normalize(schema: &Value, value: &mut Value) {
  if let Some(fields) = value.as_object_mut() {
    normalize_object(schema, fields);
  }
}

fn normalize_object(schema: &Value, fields: &mut Map<String, Value>) {
  let Some(properties) = schema["properties"].as_object() else { return };
  lift_typed_objects(properties, fields);
  let required = |key: &str| schema["required"].as_array().is_some_and(|r| r.iter().any(|v| v == key));
  for (key, field) in properties {
    match fields.get_mut(key) {
      None => {}
      Some(Value::Null) => {
        if !required(key) && (field["type"].is_string() || field["anyOf"].is_array()) {
          fields.shift_remove(key);
        }
      }
      Some(value) => normalize_value(field, value),
    }
  }
}

fn json_list(value: &Value) -> Option<Vec<Value>> {
  match value {
    Value::Array(items) => Some(items.clone()),
    Value::String(s) if s.trim().starts_with('[') => serde_json::from_str(s.trim()).ok(),
    _ => None,
  }
}

fn lift_typed_objects(properties: &Map<String, Value>, fields: &mut Map<String, Value>) {
  for (list_key, option_fields) in OPTION_FIELDS {
    if !properties.contains_key(*list_key) {
      continue;
    }
    let Some(list) = fields.get(*list_key).and_then(json_list) else { continue };
    let mut lifted = Vec::with_capacity(list.len());
    for item in list {
      let Some(kind) = item["type"].as_str().map(str::to_string) else {
        lifted.push(item);
        continue;
      };
      let mut options = item.as_object().cloned().unwrap_or_default();
      options.shift_remove("type");
      if options.is_empty() {
        lifted.push(json!(kind));
        continue;
      }
      let target = option_fields.iter().find(|(name, _)| *name == kind).map(|(_, field)| *field);
      let known = target.filter(|t| fields.get(*t).is_none_or(Value::is_null)).filter(|t| {
        properties
          .get(*t)
          .and_then(|s| s["properties"].as_object())
          .is_some_and(|shape| options.keys().all(|key| shape.contains_key(key)))
      });
      match known {
        Some(target) => {
          fields.insert(target.to_string(), Value::Object(options));
          lifted.push(json!(kind));
        }
        None => lifted.push(item),
      }
    }
    fields.insert(list_key.to_string(), Value::Array(lifted));
  }
}

fn normalize_value(schema: &Value, value: &mut Value) {
  static NUMERIC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^-?\d+(?:\.\d+)?$").unwrap());
  static HTTP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(https?:)/*").unwrap());
  static SCHEME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^[a-z][a-z0-9+.-]*://").unwrap());
  if schema["format"] == "http-url" {
    if let Value::String(raw) = value {
      let url = raw.trim();
      if HTTP.is_match(url) {
        *value = json!(HTTP.replace(url, "$1//"));
      } else if !(url.is_empty() || SCHEME.is_match(url) || (url.starts_with('/') && !url.starts_with("//"))) {
        *value = json!(format!("https://{}", url.strip_prefix("//").unwrap_or(url)));
      }
    }
    return;
  }
  match schema["type"].as_str() {
    Some("number" | "integer") => {
      if let Some(number) = value.as_str().map(str::trim).filter(|s| NUMERIC.is_match(s)) {
        if let Ok(parsed) = number.parse::<f64>() {
          *value = js_numbers(json!(parsed));
        }
      }
    }
    Some("boolean") => match value.as_str().map(|s| s.trim().to_lowercase()).as_deref() {
      Some("true") => *value = json!(true),
      Some("false") => *value = json!(false),
      _ => {}
    },
    Some("array") => {
      if let Some(mut list) = json_list(value) {
        list.iter_mut().for_each(|item| normalize_value(&schema["items"], item));
        *value = Value::Array(list);
      }
    }
    Some("object") => {
      if let Some(fields) = value.as_object_mut() {
        normalize_object(schema, fields);
      }
    }
    _ => {}
  }
}

pub struct Issue {
  pub path: String,
  pub message: String,
}

/// The arguments with defaults filled in and unknown keys dropped, or what is
/// wrong with them.
pub fn validate(schema: &Value, value: &Value) -> Result<Map<String, Value>, Vec<Issue>> {
  let mut issues = Vec::new();
  let out = check(schema, value, &mut Vec::new(), &mut issues);
  match out {
    Value::Object(fields) if issues.is_empty() => Ok(fields),
    _ => Err(issues),
  }
}

pub fn describe(tool: &str, issues: &[Issue]) -> String {
  let list: Vec<String> =
    issues.iter().map(|i| format!("{}: {}", if i.path.is_empty() { "root" } else { &i.path }, i.message)).collect();
  format!(
    "Tool '{tool}' parameter validation failed: {}. Please check the parameter types and values according to the tool's schema.",
    list.join(", ")
  )
}

fn kind(value: Option<&Value>) -> &'static str {
  match value {
    None => "undefined",
    Some(Value::Null) => "null",
    Some(Value::Bool(_)) => "boolean",
    Some(Value::Number(_)) => "number",
    Some(Value::String(_)) => "string",
    Some(Value::Array(_)) => "array",
    Some(Value::Object(_)) => "object",
  }
}

fn type_name(schema: &Value) -> &str {
  match schema["type"].as_str() {
    Some("object") if schema["properties"].is_null() => "record",
    name => name.unwrap_or("value"),
  }
}

fn not_an_option(schema: &Value, options: &[Value]) -> String {
  if let Some(message) = schema["x-message"].as_str() {
    return message.to_string();
  }
  match options {
    [only] => format!("Invalid input: expected {only}"),
    _ => {
      let names: Vec<String> = options.iter().map(Value::to_string).collect();
      format!("Invalid option: expected one of {}", names.join("|"))
    }
  }
}

fn check(schema: &Value, value: &Value, path: &mut Vec<String>, issues: &mut Vec<Issue>) -> Value {
  let mut fail = |message: String, path: &[String]| issues.push(Issue { path: path.join("."), message });
  if let Some(options) = schema["anyOf"].as_array().filter(|_| schema["type"].is_null()) {
    for option in options {
      let mut inner = Vec::new();
      let out = check(option, value, path, &mut inner);
      if inner.is_empty() {
        return out;
      }
    }
    fail("Invalid input".into(), path);
    return Value::Null;
  }
  let expected = |name: &str| format!("Invalid input: expected {name}, received {}", kind(Some(value)));
  match schema["type"].as_str() {
    Some("string") => {
      if let Some(options) = schema["enum"].as_array() {
        if !options.contains(value) {
          fail(not_an_option(schema, options), path);
        }
        return value.clone();
      }
      let Value::String(raw) = value else {
        fail(expected("string"), path);
        return Value::Null;
      };
      let mut text = raw.clone();
      if schema["x-trim"] == true || schema["format"] == "http-url" {
        text = text.trim().to_string();
      }
      if schema["x-domain"] == true {
        text = host_of_bare_url(&text.trim().to_lowercase());
      }
      check_text(schema, &text, path, &mut fail);
      Value::String(text)
    }
    Some(number @ ("number" | "integer")) => {
      let Some(n) = value.as_f64() else {
        fail(expected("number"), path);
        return Value::Null;
      };
      if number == "integer" && n.fract() != 0.0 {
        fail("Invalid input: expected int, received number".into(), path);
        return value.clone();
      }
      let limit = |key: &str| schema[key].as_f64().map(|l| (l, js_numbers(schema[key].clone())));
      if let Some((_, shown)) = limit("minimum").filter(|(l, _)| n < *l) {
        fail(format!("Too small: expected number to be >={shown}"), path);
      }
      if let Some((_, shown)) = limit("exclusiveMinimum").filter(|(l, _)| n <= *l) {
        fail(format!("Too small: expected number to be >{shown}"), path);
      }
      if let Some((_, shown)) = limit("maximum").filter(|(l, _)| n > *l) {
        fail(format!("Too big: expected number to be <={shown}"), path);
      }
      js_numbers(value.clone())
    }
    Some("boolean") => {
      if !value.is_boolean() {
        fail(expected("boolean"), path);
      }
      value.clone()
    }
    Some("array") => {
      let Value::Array(items) = value else {
        fail(expected("array"), path);
        return Value::Null;
      };
      if let Some(min) = schema["minItems"].as_u64().filter(|m| (items.len() as u64) < *m) {
        fail(format!("Too small: expected array to have >={min} items"), path);
      }
      if let Some(max) = schema["maxItems"].as_u64().filter(|m| items.len() as u64 > *m) {
        fail(format!("Too big: expected array to have <={max} items"), path);
      }
      let mut out = Vec::with_capacity(items.len());
      for (index, item) in items.iter().enumerate() {
        path.push(index.to_string());
        out.push(check(&schema["items"], item, path, issues));
        path.pop();
      }
      Value::Array(out)
    }
    Some("object") => check_object(schema, value, path, issues),
    _ => value.clone(),
  }
}

fn check_text(schema: &Value, text: &str, path: &[String], fail: &mut impl FnMut(String, &[String])) {
  let length = text.encode_utf16().count() as u64;
  if let Some(min) = schema["minLength"].as_u64().filter(|m| length < *m) {
    fail(format!("Too small: expected string to have >={min} characters"), path);
  }
  if let Some(max) = schema["maxLength"].as_u64().filter(|m| length > *m) {
    fail(format!("Too big: expected string to have <={max} characters"), path);
  }
  if let Some(pattern) = schema["pattern"].as_str() {
    if !regex(pattern).is_match(text) {
      let message = schema["x-message"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| format!("Invalid string: must match pattern /{pattern}/"));
      fail(message, path);
    }
  }
  match schema["format"].as_str() {
    Some("http-url") if !url::Url::parse(text).is_ok_and(|u| matches!(u.scheme(), "http" | "https")) => {
      fail("Invalid URL".into(), path);
    }
    Some("uri") if url::Url::parse(text).is_err() => fail("Invalid URL".into(), path),
    _ => {}
  }
}

/// Whether an object has all the keys of one of the alternatives in `anyOf`.
fn meets_alternative(schema: &Value, fields: &Map<String, Value>) -> bool {
  let Some(options) = schema["anyOf"].as_array() else { return true };
  options.iter().any(|option| {
    option["required"].as_array().into_iter().flatten().filter_map(Value::as_str).all(|key| match fields.get(key) {
      Some(Value::String(text)) => !text.trim().is_empty(),
      value => value.is_some(),
    })
  })
}

fn check_object(schema: &Value, value: &Value, path: &mut Vec<String>, issues: &mut Vec<Issue>) -> Value {
  let before = issues.len();
  let parsed = match value {
    Value::String(text) if schema["x-json-string"] == true => serde_json::from_str(text).ok(),
    _ => None,
  };
  let value = parsed.as_ref().unwrap_or(value);
  let Value::Object(fields) = value else {
    let message = match schema["x-type-message"].as_str() {
      Some(message) => message.to_string(),
      None => format!("Invalid input: expected {}, received {}", type_name(schema), kind(Some(value))),
    };
    issues.push(Issue { path: path.join("."), message });
    return Value::Null;
  };
  let Some(properties) = schema["properties"].as_object() else {
    let entries = &schema["additionalProperties"];
    return Value::Object(
      fields
        .iter()
        .map(|(key, value)| {
          path.push(key.clone());
          let value = check(entries, value, path, issues);
          path.pop();
          (key.clone(), value)
        })
        .collect(),
    );
  };
  let mut out = Map::new();
  for (key, field) in properties {
    path.push(key.clone());
    match fields.get(key) {
      Some(value) => {
        out.insert(key.clone(), check(field, value, path, issues));
      }
      None if !field["default"].is_null() => {
        out.insert(key.clone(), field["default"].clone());
      }
      None if schema["required"].as_array().is_some_and(|r| r.iter().any(|v| v == key.as_str())) => {
        let message = match field["enum"].as_array() {
          Some(options) => not_an_option(field, options),
          None => format!("Invalid input: expected {}, received undefined", type_name(field)),
        };
        issues.push(Issue { path: path.join("."), message });
      }
      None => {}
    }
    path.pop();
  }
  let unknown: Vec<String> =
    fields.keys().filter(|key| !properties.contains_key(*key)).map(|key| format!("\"{key}\"")).collect();
  if schema["x-strict"] == true && !unknown.is_empty() {
    let plural = if unknown.len() > 1 { "s" } else { "" };
    issues.push(Issue { path: path.join("."), message: format!("Unrecognized key{plural}: {}", unknown.join(", ")) });
  }
  if schema["x-strict"] == "fields" && !unknown.is_empty() {
    let known: Vec<&str> = properties.keys().map(String::as_str).collect();
    let message = format!("unknown field {}; takes {}", unknown.join(", ").replace('"', ""), known.join(", "));
    issues.push(Issue { path: path.join("."), message });
  }
  if issues.len() == before && !meets_alternative(schema, fields) {
    let message = schema["x-message"].as_str().unwrap_or("Invalid input").to_string();
    issues.push(Issue { path: path.join("."), message });
  }
  Value::Object(out)
}

fn host_of_bare_url(value: &str) -> String {
  static BARE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^https?://([a-z0-9.-]+)/?$").unwrap());
  BARE.captures(value).map(|c| c[1].to_string()).unwrap_or_else(|| value.to_string())
}

#[cfg(test)]
mod tests {
  use super::*;

  fn inputs() -> HashMap<String, Value> {
    runtime_inputs(&crate::tools::advertised())
  }

  fn parsed(tool: &str, mut args: Value) -> Result<Value, String> {
    let schema = &inputs()[tool];
    normalize(schema, &mut args);
    validate(schema, &args).map(Value::Object).map_err(|issues| describe(tool, &issues))
  }

  #[test]
  fn near_misses_are_repaired() {
    let out = parsed("firecrawl_scrape", json!({ "url": "example.com/a", "waitFor": "500", "mobile": "TRUE", "formats": "[\"markdown\"]", "maxAge": null })).unwrap();
    assert_eq!(out, json!({ "url": "https://example.com/a", "formats": ["markdown"], "waitFor": 500, "mobile": true }));
  }

  #[test]
  fn record_values_are_checked() {
    let args = |value: Value| json!({ "url": "https://a.com", "webhookHeaders": { "x-a": value } });
    assert!(parsed("firecrawl_crawl", args(json!("b"))).is_ok());
    let error = parsed("firecrawl_crawl", args(json!(1))).unwrap_err();
    assert!(error.contains("webhookHeaders.x-a: Invalid input: expected string, received number"), "{error}");
  }

  #[test]
  fn typed_formats_are_lifted_to_their_options() {
    let out = parsed("firecrawl_scrape", json!({ "url": "https:/example.com", "formats": [{ "type": "query", "prompt": "price?" }, { "type": "markdown" }] })).unwrap();
    assert_eq!(out["url"], "https://example.com");
    assert_eq!(out["formats"], json!(["query", "markdown"]));
    assert_eq!(out["queryOptions"], json!({ "prompt": "price?", "mode": "freeform" }));
  }

  #[test]
  fn errors_name_the_field() {
    let error = parsed("firecrawl_map", json!({ "url": "https://a.com", "sitemap": "yes" })).unwrap_err();
    assert!(error.contains("sitemap: Invalid option: expected one of"), "{error}");
    let error = parsed("firecrawl_search", json!({ "query": "q", "includeDomains": ["bad host"] })).unwrap_err();
    assert!(error.contains("includeDomains.0: Domain must be"), "{error}");
  }

  #[test]
  fn domains_are_reduced_to_hosts() {
    let out = parsed("firecrawl_search", json!({ "query": "q", "includeDomains": [" https://Docs.RS/ "] })).unwrap();
    assert_eq!(out["includeDomains"], json!(["docs.rs"]));
  }

  #[test]
  fn strict_tools_refuse_unknown_keys_and_others_drop_them() {
    assert!(parsed("alexandria_library_search", json!({ "command": "ls", "x": 1 }))
      .unwrap_err()
      .contains("Unrecognized key: \"x\""));
    assert_eq!(parsed("firecrawl_map", json!({ "url": "a.com", "x": 1 })).unwrap(), json!({ "url": "https://a.com" }));
  }

  #[test]
  fn every_advertised_pattern_compiles() {
    fn walk(value: &Value) {
      match value {
        Value::Object(fields) => {
          if let Some(pattern) = fields.get("pattern").and_then(Value::as_str) {
            Regex::new(pattern).unwrap();
          }
          fields.values().for_each(walk);
        }
        Value::Array(items) => items.iter().for_each(walk),
        _ => {}
      }
    }
    inputs().values().for_each(walk);
  }
}
