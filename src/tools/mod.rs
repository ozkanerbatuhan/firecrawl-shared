//! The MCP tools. Names, descriptions and schemas are the ones the
//! `firecrawl-mcp` package serves; each tool maps to `/v2` calls.

pub mod account;
pub mod alexandria;
pub mod batch;
pub mod catalog;
pub mod monitor;
pub mod options;
pub mod relay;
pub mod research;
pub mod web;

use crate::api::{Api, Send};
use crate::error::{Result, ToolError};
use crate::schema;
use alexandria::TokenStore;
use reqwest::Method;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

pub type Args = Map<String, Value>;

/// The `firecrawl-mcp` release whose tools and behaviour are served here.
pub const MCP_VERSION: &str = "3.47.0";

/// The tools exactly as `firecrawl-mcp` lists them.
pub fn advertised() -> Vec<Value> {
  serde_json::from_str(include_str!("../../assets/tools.json")).expect("assets/tools.json is valid")
}

/// What changes for a server without a Firecrawl key: the tools `firecrawl-mcp`
/// does not list, and the texts it words differently.
fn without_key() -> Value {
  serde_json::from_str(include_str!("../../assets/without_key.json")).expect("assets/without_key.json is valid")
}

fn tools_without_key() -> Vec<Value> {
  let changes = without_key();
  let left_out = |tool: &Value| changes["leftOut"].as_array().is_some_and(|names| names.contains(&tool["name"]));
  let mut tools: Vec<Value> = advertised().into_iter().filter(|tool| !left_out(tool)).collect();
  for tool in &mut tools {
    if let Some(text) = tool["name"].as_str().and_then(|name| changes["descriptions"].get(name)) {
      tool["description"] = text.clone();
    }
  }
  tools
}

pub struct Toolbox {
  pub api: Api,
  pub list: Value,
  /// The answer to `initialize`.
  pub greeting: Value,
  pub has_key: bool,
  inputs: HashMap<String, Value>,
  outputs: HashMap<String, Value>,
  /// Set once the API has refused search fields only Firecrawl cloud knows.
  pub cloud_fields_refused: AtomicBool,
  /// Set once the API has refused `maxAge` on a scrape.
  pub max_age_refused: AtomicBool,
}

/// One tool call: who made it and what it may use.
pub struct Call<'a> {
  pub toolbox: &'a Toolbox,
  pub tool: &'a str,
  /// Attribution sent with each request, such as `mcp-claude-code@3.47.0`.
  pub origin: &'a str,
  pub tokens: Arc<Mutex<TokenStore>>,
}

impl Toolbox {
  pub fn new(api: Api, has_key: bool) -> Self {
    // Every tool can be called; without a key some are only not listed.
    let tools = advertised();
    let mut greeting: Value =
      serde_json::from_str(include_str!("../../assets/initialize.json")).expect("assets/initialize.json is valid");
    if !has_key {
      greeting["instructions"] = without_key()["instructions"].take();
    }
    let outputs = tools
      .iter()
      .filter(|t| t["outputSchema"]["properties"].is_object())
      .filter_map(|t| Some((t["name"].as_str()?.to_string(), t["outputSchema"].clone())))
      .collect();
    Toolbox {
      api,
      greeting,
      has_key,
      inputs: schema::runtime_inputs(&tools),
      outputs,
      list: json!({ "tools": if has_key { tools } else { tools_without_key() } }),
      cloud_fields_refused: AtomicBool::new(false),
      max_age_refused: AtomicBool::new(false),
    }
  }

  /// A value with only the fields the tool's output schema declares, at every
  /// level.
  pub fn declared_only(&self, tool: &str, value: Value) -> Value {
    match self.outputs.get(tool) {
      Some(schema) => project(schema, value),
      None => value,
    }
  }

  pub fn knows(&self, tool: &str) -> bool {
    self.inputs.contains_key(tool)
  }

  /// Run a tool. `Err` is a complaint about the arguments, which the protocol
  /// reports as an error; everything else is a tool result.
  pub async fn call(
    &self,
    tool: &str,
    args: Value,
    origin: &str,
    tokens: Arc<Mutex<TokenStore>>,
  ) -> std::result::Result<Value, String> {
    let schema = &self.inputs[tool];
    let declared = self.outputs.get(tool).and_then(|s| s["properties"].as_object());
    let mut args = if args.is_null() { json!({}) } else { args };
    schema::normalize(schema, &mut args);
    if let Err(error) = before_validation(tool, schema, &mut args) {
      return Ok(error.into_result(tool, declared));
    }
    let args = schema::validate(schema, &args).map_err(|issues| schema::describe(tool, &issues))?;
    if tool == "firecrawl_feedback" {
      account::refine(&args).map_err(|issues| schema::describe(tool, &issues))?;
    }
    refine(tool, &args).map_err(|issue| schema::describe(tool, std::slice::from_ref(&issue)))?;
    let call = Call { toolbox: self, tool, origin, tokens };
    Ok(match dispatch(&call, args).await {
      Ok(mut result) => {
        if let (Some(declared), Some(Value::Object(fields))) = (declared, result.get_mut("structuredContent")) {
          fields.retain(|key, _| declared.contains_key(key));
        }
        result
      }
      // Without a key there is none to call invalid.
      Err(error) if self.has_key => error.or_rejected_key().into_result(tool, declared),
      Err(error) => error.or_missing_key().into_result(tool, declared),
    })
  }
}

fn project(schema: &Value, value: Value) -> Value {
  let nested = schema["anyOf"].as_array().into_iter().flatten().find(|s| s["properties"].is_object());
  let schema = nested.unwrap_or(schema);
  match value {
    Value::Array(items) if schema["items"].is_object() => {
      Value::Array(items.into_iter().map(|item| project(&schema["items"], item)).collect())
    }
    Value::Object(mut fields) if schema["properties"].is_object() => {
      let properties = schema["properties"].as_object().into_iter().flatten();
      let kept = properties.filter_map(|(key, inner)| Some((key.clone(), project(inner, fields.shift_remove(key)?))));
      Value::Object(kept.collect())
    }
    other => other,
  }
}

/// Checks and repairs made on the raw arguments.
fn before_validation(tool: &str, schema: &Value, args: &mut Value) -> Result<()> {
  if tool != "firecrawl_feedback" && schema::has_redacted_host(args) {
    return Err(ToolError::refused("invalid_input", schema::REDACTED_URL_MESSAGE));
  }
  match tool {
    "firecrawl_search" => {
      if args["enrichment"].is_null() && args["ultraSearch"].is_boolean() {
        args["enrichment"] = args["ultraSearch"].clone();
      }
      options::refuse_nested_zdr(args, "For zero data retention on firecrawl_search, set enterprise: [\"zdr\"] instead; it requires an account where Zero Data Retention is enabled.")
    }
    "firecrawl_crawl" => {
      options::refuse_nested_zdr(args, "Set zeroDataRetention at the top level of firecrawl_crawl instead.")
    }
    "alexandria_library_search" => alexandria::refuse_query(args),
    "alexandria_library_read" => {
      alexandria::shape_calls(args);
      Ok(())
    }
    "firecrawl_gov_search" => {
      research::shape_gov(schema, args);
      Ok(())
    }
    tool if schema::CATALOG_TOOLS.contains(&tool) => catalog::check(tool, schema, args),
    _ => Ok(()),
  }
}

/// Rules that span several arguments.
fn refine(tool: &str, args: &Args) -> std::result::Result<(), schema::Issue> {
  let refuse = |message: &str| Err(schema::Issue { path: String::new(), message: message.to_string() });
  let set = |key: &str| args.get(key).is_some_and(|v| !matches!(v, Value::Null | Value::Bool(false)) && v != "");
  match tool {
    "firecrawl_scrape" => {
      if set("url") == set("alexandria") {
        return refuse("Provide a url");
      }
      let allowed = ["alexandria", "requestId", "timeout", "toolDetail", "domainTools"];
      if set("alexandria") && args.keys().any(|k| !allowed.contains(&k.as_str())) {
        return refuse("alexandria cannot be combined with url or other scrape options");
      }
      if set("requestId") && !set("alexandria") {
        return refuse("requestId applies to Alexandria execution only");
      }
    }
    "firecrawl_search" => {
      let filled = |key: &str| args.get(key).and_then(Value::as_array).is_some_and(|a| !a.is_empty());
      if filled("includeDomains") && filled("excludeDomains") {
        return refuse("includeDomains and excludeDomains cannot both be specified");
      }
      let categories = args.get("categories").and_then(Value::as_array).cloned().unwrap_or_default();
      if categories.len() > 1 && categories.iter().any(|c| c == "developer" || c == "gov") {
        return refuse("The developer and gov categories cannot be combined with other categories");
      }
      if args["query"].as_str().is_none_or(|q| q.trim().is_empty()) {
        return refuse("A query is required. Use alexandria_library_search to browse the library.");
      }
    }
    "firecrawl_interact" => {
      if set("scrapeId") == set("url") {
        return refuse("Provide either 'url' (interact directly) or 'scrapeId' (reuse a previous scrape), not both.");
      }
      if set("scrapeOptions") && !set("url") {
        return refuse("scrapeOptions can only be used with 'url' mode.");
      }
      if !set("code") && !set("prompt") {
        return refuse("Either 'code' or 'prompt' must be provided.");
      }
    }
    "firecrawl_save_skill" => {
      if let Some(message) = alexandria::skill_problem(args) {
        return refuse(&message);
      }
    }
    _ => return batch::refine(tool, args),
  }
  Ok(())
}

async fn dispatch(call: &Call<'_>, args: Args) -> Result<Value> {
  match call.tool {
    "firecrawl_scrape" => web::scrape(call, args).await,
    "firecrawl_map" => web::map(call, args).await,
    "firecrawl_search" => web::search(call, args).await,
    "firecrawl_crawl" => web::crawl(call, args).await,
    "firecrawl_check_crawl_status" => web::crawl_status(call, args).await,
    "firecrawl_interact" => web::interact(call, args).await,
    "firecrawl_interact_stop" => web::interact_stop(call, args).await,
    "firecrawl_parse" => web::parse(call, args).await,
    "alexandria_library_search" => alexandria::library_search(call, args).await,
    "alexandria_library_read" => alexandria::library_read(call, args).await,
    "firecrawl_save_skill" => alexandria::save_skill(call, args).await,
    "people_company_search" | "people_company_enrich" | "jobs_search" | "shopping_search" => {
      catalog::run(call, args).await
    }
    "firecrawl_feedback" => account::feedback(call, args).await,
    "firecrawl_credit_usage" => account::credit_usage(call, args).await,
    "firecrawl_developer_search" => research::developer_search(call, args).await,
    "firecrawl_gov_search" => research::gov_search(call, args).await,
    name if name.starts_with("firecrawl_research_") => research::run(call, args).await,
    name if name.starts_with("firecrawl_monitor_") => monitor::run(call, args).await,
    name if name.starts_with("firecrawl_batch_") || name.starts_with("firecrawl_job_") => batch::run(call, args).await,
    name => Err(ToolError::Other(format!("{name} is not served here"))),
  }
}

impl Call<'_> {
  pub async fn post(&self, path: &str, body: &Value) -> Result<Value> {
    self.toolbox.api.send(Method::POST, path, Some(body), Send::default()).await
  }

  /// A request that names its origin in a header, as the ones without a body do.
  pub async fn with_origin(
    &self,
    method: Method,
    path: &str,
    body: Option<&Value>,
    timeout_ms: Option<u64>,
  ) -> Result<Value> {
    let opts = Send { origin_header: Some(self.origin), timeout_ms, ..Send::default() };
    self.toolbox.api.send(method, path, body, opts).await
  }

  /// A request that is sent once and never repeated.
  pub async fn once(&self, method: Method, path: &str, body: Option<&Value>, timeout_ms: Option<u64>) -> Result<Value> {
    let opts = Send { origin_header: Some(self.origin), timeout_ms, once: true, ..Send::default() };
    self.toolbox.api.send(method, path, body, opts).await
  }
}

/// A result with the same data as text and, when it is an object, structured.
pub fn with_structured(text: String, data: Value) -> Value {
  let mut out = json!({ "content": [{ "type": "text", "text": text }] });
  if data.is_object() {
    out["structuredContent"] = data;
  }
  out
}

pub fn structured_text(data: Value) -> Value {
  with_structured(serde_json::to_string_pretty(&data).unwrap_or_default(), data)
}

pub fn structured_compact(data: Value) -> Value {
  with_structured(data.to_string(), data)
}

/// Percent-encode a path segment or query value as `encodeURIComponent` does.
pub fn encode(value: &str) -> String {
  let mut out = String::with_capacity(value.len());
  for byte in value.bytes() {
    if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
      out.push(byte as char);
    } else {
      out.push_str(&format!("%{byte:02X}"));
    }
  }
  out
}

/// A query string from `(name, value)` pairs, form-encoded.
pub fn query_string(pairs: &[(&str, String)]) -> String {
  url::form_urlencoded::Serializer::new(String::new()).extend_pairs(pairs).finish()
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn assets_hold_the_whole_tool_list() {
    assert_eq!(advertised().len(), 41);
  }

  #[test]
  fn fewer_tools_are_listed_without_a_key() {
    let names: Vec<String> = tools_without_key().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(names.len(), 28);
    assert!(names.contains(&"firecrawl_scrape".into()) && !names.contains(&"firecrawl_batch_create".into()));
  }

  #[test]
  fn scrape_needs_a_url() {
    let args = json!({ "formats": ["markdown"] });
    assert!(refine("firecrawl_scrape", args.as_object().unwrap()).is_err());
  }

  #[test]
  fn interact_takes_one_target() {
    let both = json!({ "url": "https://a.com", "scrapeId": "x", "prompt": "p" });
    let one = json!({ "scrapeId": "x", "prompt": "p" });
    assert!(refine("firecrawl_interact", both.as_object().unwrap()).is_err());
    assert!(refine("firecrawl_interact", one.as_object().unwrap()).is_ok());
  }

  #[test]
  fn encoding_matches_encode_uri_component() {
    assert_eq!(encode("a b/ç(1)"), "a%20b%2F%C3%A7(1)");
  }
}
