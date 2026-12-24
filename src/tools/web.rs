//! Pages: scrape, map, search, crawl, interact and parse.

use super::{alexandria, encode, options, relay, structured_compact, structured_text, with_structured, Args, Call};
use crate::api::{bad_response, remove_empty, sdk_error, Send};
use crate::error::{ApiFailure, HttpFailure, Result, ToolError};
use base64::Engine as _;
use reqwest::Method;
use serde_json::{json, Map, Value};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Duration;

const MIN_SCRAPE_TIMEOUT_MS: i64 = 45_000;
const PRICE_KEYS: &[&str] =
  &["creditsCost", "perRecord", "billing", "recordsPerUnit", "zeroDataRetentionCreditsCost"];
const DOCUMENT_TYPES: &[(&str, &str)] = &[
  ("doc", "application/msword"),
  ("docx", "application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
  ("xls", "application/vnd.ms-excel"),
  ("xlsx", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
  ("ppt", "application/vnd.ms-powerpoint"),
  ("pptx", "application/vnd.openxmlformats-officedocument.presentationml.presentation"),
  ("odt", "application/vnd.oasis.opendocument.text"),
  ("ods", "application/vnd.oasis.opendocument.spreadsheet"),
  ("odp", "application/vnd.oasis.opendocument.presentation"),
  ("rtf", "application/rtf"),
  ("epub", "application/epub+zip"),
  ("csv", "text/csv"),
];

fn object(pairs: Value, rest: Args) -> Value {
  let mut out = pairs.as_object().cloned().unwrap_or_default();
  out.extend(rest);
  Value::Object(out)
}

/// The scrape options as the request sends them.
fn request_options(args: &Args) -> Args {
  let transformed = options::transform(args);
  let mut cleaned = remove_empty(&transformed);
  if transformed.get("parsers").and_then(Value::as_array).is_some_and(Vec::is_empty) {
    cleaned.insert("parsers".into(), json!([]));
  }
  cleaned
}

/// `POST /v2/scrape` as the SDK makes it: page data only, waiting out a
/// scrape the API says is still running.
async fn scrape_page(call: &Call<'_>, url: &str, options: &Args) -> Result<Value> {
  options::check_scrape(options)?;
  let mut options = options.clone();
  if options.get("domainTools") == Some(&Value::Bool(false)) {
    options.shift_remove("domainTools");
  }
  let timeout = options.get("timeout").and_then(Value::as_u64).unwrap_or(300_000).max(300_000) + 30_000;
  options.insert("origin".into(), json!(call.origin));
  let body = object(json!({ "url": url.trim() }), options);
  let mut waited = Duration::ZERO;
  for resumes in 0.. {
    let opts = Send { timeout_ms: Some(timeout), ..Send::default() };
    match call.toolbox.api.send(Method::POST, "/v2/scrape", Some(&body), opts).await {
      Ok(reply) => {
        if reply["success"] != true {
          return Err(bad_response(&reply, "scrape"));
        }
        let mut data = reply["data"].clone();
        if reply["agent_hints"].as_array().is_some_and(|h| h.iter().all(Value::is_string)) && data.is_object() {
          data["agent_hints"] = reply["agent_hints"].clone();
        }
        return Ok(data);
      }
      Err(ToolError::Http(e)) => {
        let delay = resume_delay(&e).filter(|d| resumes < 5 && waited + *d <= Duration::from_secs(1200));
        let Some(delay) = delay else { return Err(sdk_error(ToolError::Http(e))) };
        waited += delay;
        tokio::time::sleep(delay).await;
      }
      Err(error) => return Err(error),
    }
  }
  unreachable!()
}

fn resume_delay(e: &HttpFailure) -> Option<Duration> {
  let running = e.status == 408
    && e.body["code"] == "SCRAPE_TIMEOUT"
    && e.body["details"]["state"] == "processing_continues";
  let seconds = e.body["details"]["retryAfterSeconds"]
    .as_f64()
    .or_else(|| e.retry_after.as_deref().and_then(|v| v.trim().parse().ok()))
    .unwrap_or(60.0);
  running.then(|| Duration::from_secs_f64(seconds.clamp(5.0, 600.0)))
}

pub fn without_price(mut tool: Value) -> Value {
  if let Some(fields) = tool.as_object_mut() {
    PRICE_KEYS.iter().for_each(|key| {
      fields.shift_remove(*key);
    });
  }
  tool
}

fn without_discovered_prices(mut body: Value) -> Value {
  let nested = !body["data"]["tools"].is_null();
  let tools = if nested { body.pointer_mut("/data/tools") } else { body.get_mut("tools") };
  if let Some(Value::Array(tools)) = tools {
    tools.iter_mut().for_each(|tool| *tool = without_price(tool.take()));
  }
  body
}

pub async fn scrape(call: &Call<'_>, mut args: Args) -> Result<Value> {
  let calls = args.shift_remove("alexandria");
  let request_id = args.shift_remove("requestId");
  if let Some(calls) = calls {
    let list = calls.as_array().cloned().unwrap_or_else(|| vec![calls.clone()]);
    if list.iter().any(alexandria::is_terms_write) {
      return Err(alexandria::terms_write_error());
    }
    let run = alexandria::Execute {
      request_id: request_id.as_ref().and_then(Value::as_str),
      timeout: args.get("timeout").and_then(Value::as_i64),
      keep_tokens: true,
      ..alexandria::Execute::default()
    };
    let output = alexandria::execute(call, &calls, run).await?;
    return Ok(with_structured(output.to_string(), output));
  }
  let url = args.shift_remove("url").and_then(|u| u.as_str().map(str::to_string)).unwrap_or_default();
  let formats = args.get("formats").and_then(Value::as_array).cloned().unwrap_or_default();
  let as_file = formats.iter().any(|f| f == "file" || f == "pdf");
  if as_file {
    file_request(&mut args, formats.len())?;
  }
  if let Some(timeout) = args.get("timeout").and_then(Value::as_i64) {
    args.insert("timeout".into(), json!(timeout.max(MIN_SCRAPE_TIMEOUT_MS)));
  }
  let mut request = request_options(&args);
  options::check_formats(request.get("formats"))?;
  let refused = &call.toolbox.max_age_refused;
  if as_file && refused.load(Ordering::Relaxed) {
    request.shift_remove("maxAge");
  }
  let mut result = scrape_page(call, &url, &request).await;
  if as_file && request.contains_key("maxAge") && result.as_ref().is_err_and(refuses_max_age) {
    refused.store(true, Ordering::Relaxed);
    request.shift_remove("maxAge");
    result = scrape_page(call, &url, &request).await;
  }
  let context = relay::Context { tool: "firecrawl_scrape", ..relay::Context::default() };
  let data = result.map_err(|error| relay::terms_required(&error, &context).unwrap_or(error))?;
  let data = without_discovered_prices(data);
  if !as_file {
    return Ok(structured_text(data));
  }
  file_result(&url, data, if formats.iter().any(|f| f == "pdf") { "not_a_pdf" } else { "not_a_file" })
}

fn refuses_max_age(error: &ToolError) -> bool {
  let message = error.message().to_lowercase();
  error.status() == Some(400) && message.contains("unrecognized key(s)") && message.contains("maxage")
}

fn file_request(args: &mut Args, formats: usize) -> Result<()> {
  if formats > 1 {
    return Err(ToolError::refused("invalid_request", "formats \"file\" returns the original file and cannot be combined with other formats. Call firecrawl_scrape again for parsed content."));
  }
  let filled = |key: &str| match args.get(key) {
    Some(Value::Array(items)) => !items.is_empty(),
    Some(Value::Object(fields)) => !remove_empty(fields).is_empty(),
    _ => false,
  };
  if filled("parsers") || filled("pdfOptions") {
    return Err(ToolError::refused("invalid_request", "formats \"file\" returns the file unparsed and cannot be combined with parsers or pdfOptions."));
  }
  args.insert("formats".into(), json!(["rawHtml"]));
  args.insert("parsers".into(), json!([]));
  args.insert("maxAge".into(), json!(0));
  Ok(())
}

fn file_result(url: &str, mut data: Value, error_code: &str) -> Result<Value> {
  let fields = data.as_object_mut().map(|f| (f.shift_remove("rawBase64"), f.shift_remove("rawHtml")));
  let (base64, html) = fields.unwrap_or_default();
  let blob = [base64, html].into_iter().flatten().find_map(|v| v.as_str().map(str::to_string));
  let content_type = data["metadata"]["contentType"].as_str().map(str::to_string);
  let media = content_type.as_deref().map(|c| c.split(';').next().unwrap_or_default().trim().to_lowercase());
  let decode = |text: &str| base64::engine::general_purpose::STANDARD.decode(text).ok();
  let is_pdf = blob
    .as_deref()
    .and_then(|b| b.get(..12))
    .and_then(decode)
    .is_some_and(|head| head.starts_with(b"%PDF-"));
  let generic = media.as_deref().is_none_or(|m| {
    m.is_empty() || m == "application/octet-stream" || m == "binary/octet-stream"
  });
  let final_url = data["metadata"]["url"].as_str().unwrap_or(url);
  let extension = url::Url::parse(final_url)
    .ok()
    .and_then(|u| Path::new(&u.path().to_lowercase()).extension().map(|e| e.to_string_lossy().into_owned()));
  let known = |m: &str| m == "text/rtf" || DOCUMENT_TYPES.iter().any(|(_, t)| *t == m);
  let document = match media.as_deref().filter(|m| known(m)) {
    Some(media) => Some(media.to_string()),
    None if generic => {
      DOCUMENT_TYPES.iter().find(|(e, _)| Some(*e) == extension.as_deref()).map(|(_, t)| t.to_string())
    }
    None => None,
  };
  let encoded = |text: &str| {
    let body = text.trim_end_matches('=');
    text.len() - body.len() <= 2 && body.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
  };
  let original = blob.filter(|b| is_pdf || (document.is_some() && encoded(b)));
  let Some(blob) = original else {
    let parsed = document.or(media.filter(|m| m == "application/pdf"));
    return Err(ToolError::refused(error_code, match parsed {
      Some(kind) => format!("The Firecrawl API returned this {kind} file parsed rather than as the original, so formats \"file\" cannot return it. To get the file, download it directly from {url}. To read its content, use formats [\"markdown\"]."),
      None => format!("formats \"file\" needs a URL that serves a PDF or a document file, and this one returned {}. Use formats [\"markdown\"] for its content.", content_type.filter(|c| !c.is_empty()).unwrap_or_else(|| "another kind of content".into())),
    }));
  };
  let mime = if is_pdf { "application/pdf".to_string() } else { document.unwrap_or_default() };
  let mut result = structured_text(data);
  if let Some(content) = result["content"].as_array_mut() {
    content.push(json!({ "type": "resource", "resource": { "uri": url, "mimeType": mime, "blob": blob } }));
  }
  Ok(result)
}

pub async fn map(call: &Call<'_>, args: Args) -> Result<Value> {
  let mut body = json!({ "url": args["url"].as_str().unwrap_or_default().trim() });
  let cleaned = remove_empty(&args);
  for key in ["sitemap", "search", "includeSubdomains", "ignoreQueryParameters", "limit"] {
    if let Some(value) = cleaned.get(key) {
      body[key] = value.clone();
    }
  }
  body["origin"] = json!(call.origin);
  let reply = call.post("/v2/map", &body).await.map_err(sdk_error)?;
  if reply["success"] != true {
    return Err(bad_response(&reply, "map"));
  }
  let links: Vec<Value> = reply["links"]
    .as_array()
    .into_iter()
    .flatten()
    .filter_map(|link| match link {
      Value::String(url) => Some(json!({ "url": url })),
      Value::Object(fields) => {
        let kept = ["url", "title", "description"].into_iter().filter_map(|k| Some((k.to_string(), fields.get(k)?.clone())));
        Some(Value::Object(kept.collect()))
      }
      _ => None,
    })
    .collect();
  let mut out = Map::new();
  if !reply["id"].is_null() {
    out.insert("id".into(), reply["id"].clone());
  }
  out.insert("links".into(), Value::Array(links));
  if reply["agent_hints"].is_array() {
    out.insert("agent_hints".into(), reply["agent_hints"].clone());
  }
  Ok(structured_text(Value::Object(out)))
}

fn source_name(source: &Value) -> &str {
  source.as_str().or_else(|| source["type"].as_str()).unwrap_or_default()
}

fn has_alexandria(sources: &[Value]) -> bool {
  sources.iter().any(|s| matches!(source_name(s), "alexandria" | "exchange"))
}

pub async fn search(call: &Call<'_>, mut args: Args) -> Result<Value> {
  let query = args.shift_remove("query").unwrap_or_default();
  let mut requested = args.get("sources").and_then(Value::as_array).cloned().unwrap_or_default();
  if requested.is_empty() {
    requested.push(json!("web"));
  }
  for source in requested.iter_mut().filter(|s| source_name(s) == "exchange") {
    *source = if source.is_string() { json!("alexandria") } else { json!({ "type": "alexandria" }) };
  }
  let private = args
    .get("enterprise")
    .and_then(Value::as_array)
    .is_some_and(|modes| modes.iter().any(|m| m == "zdr" || m == "anon"));
  let adds_alexandria = !private && !has_alexandria(&requested);
  let mut sources = requested.clone();
  if adds_alexandria {
    sources.push(if requested[0].is_string() { json!("alexandria") } else { json!({ "type": "alexandria" }) });
  }
  let asked_domain_tools = args.get("domainTools") == Some(&Value::Bool(true));
  if !args.contains_key("domainTools") {
    let with_pages = sources.iter().any(|s| matches!(source_name(s), "web" | "news" | "images"));
    args.insert("domainTools".into(), json!(has_alexandria(&sources) && with_pages));
  }
  args.insert("sources".into(), Value::Array(sources));
  if !args.contains_key("toolDetail") {
    args.insert("toolDetail".into(), json!("compact"));
  }
  if let Some(nested) = args.get("scrapeOptions").and_then(Value::as_object).map(options::transform) {
    options::check_formats(nested.get("formats"))?;
    args.insert("scrapeOptions".into(), Value::Object(nested));
  }
  let mut body = object(json!({ "query": query }), remove_empty(&args));
  body["origin"] = json!(call.origin);
  let implicit = adds_alexandria && !asked_domain_tools;
  let context = relay::Context { tool: "firecrawl_search", ..relay::Context::default() };
  let run = |_| post_search(call, &body, implicit, &requested);
  let reply = relay::exchange(run, &context).await?;
  Ok(structured_compact(with_positions(without_discovered_prices(reply))))
}

/// Search, stepping back to what the API accepts when it refuses provider
/// discovery or the fields only Firecrawl cloud knows.
async fn post_search(call: &Call<'_>, body: &Value, implicit: bool, requested: &[Value]) -> Result<Value> {
  let refused = &call.toolbox.cloud_fields_refused;
  let plain = || {
    let mut plain = body.clone();
    plain["sources"] = Value::Array(requested.to_vec());
    for key in ["toolDetail", "domainTools", "enrichment"] {
      plain.as_object_mut().map(|fields| fields.shift_remove(key));
    }
    plain
  };
  if refused.load(Ordering::Relaxed) {
    return call.post("/v2/search", &plain()).await;
  }
  let error = match call.post("/v2/search", body).await {
    Ok(reply) => return Ok(reply),
    Err(error) => error,
  };
  let ToolError::Http(e) = &error else { return Err(error) };
  let unavailable = [
    "Provider discovery requires access and does not support zero data retention.",
    "This endpoint is not enabled for this team.",
    "Exchange is not enabled for this team.",
  ];
  if implicit && e.status == 403 && e.body["error"].as_str().is_some_and(|m| unavailable.contains(&m)) {
    let mut fallback = body.clone();
    fallback["sources"] = Value::Array(requested.to_vec());
    fallback["domainTools"] = json!(false);
    return call.post("/v2/search", &fallback).await;
  }
  if refuses_cloud_fields(e, body, requested) {
    refused.store(true, Ordering::Relaxed);
    return call.post("/v2/search", &plain()).await;
  }
  Err(error)
}

fn refuses_cloud_fields(e: &HttpFailure, body: &Value, requested: &[Value]) -> bool {
  let Some(details) = e.body["details"].as_array().filter(|_| e.status == 400) else { return false };
  let sources = body["sources"].as_array().cloned().unwrap_or_default();
  let added = has_alexandria(&sources) && !has_alexandria(requested);
  details.iter().any(|detail| {
    if detail["code"] == "unrecognized_keys" {
      let keys = detail["keys"].as_array().cloned().unwrap_or_default();
      return keys.iter().any(|k| k == "toolDetail" || k == "domainTools" || k == "enrichment");
    }
    if !added || detail["path"][0] != "sources" {
      return false;
    }
    let nested = detail["errors"].as_array().into_iter().flatten().flat_map(|e| match e {
      Value::Array(items) => items.clone(),
      other => vec![other.clone()],
    });
    let indexes: Vec<usize> = std::iter::once(detail["path"][1].clone())
      .chain(nested.map(|n| n["path"][0].clone()))
      .filter_map(|i| i.as_u64().map(|i| i as usize))
      .collect();
    indexes.is_empty()
      || indexes.iter().any(|i| sources.get(*i).is_some_and(|s| has_alexandria(std::slice::from_ref(s))))
  })
}

fn with_positions(mut envelope: Value) -> Value {
  for source in ["web", "images", "news"] {
    let Some(Value::Array(results)) = envelope.pointer_mut(&format!("/data/{source}")) else { continue };
    for (index, result) in results.iter_mut().enumerate().filter(|(_, r)| r.is_object()) {
      result["source"] = json!(source);
      result["position"] = json!(index + 1);
    }
  }
  envelope
}

pub async fn crawl(call: &Call<'_>, mut args: Args) -> Result<Value> {
  let url = args.shift_remove("url").unwrap_or_default();
  if let Some(nested) = args.get("scrapeOptions").and_then(Value::as_object).map(options::transform) {
    args.insert("scrapeOptions".into(), Value::Object(nested));
  }
  let headers = args.shift_remove("webhookHeaders");
  let webhook = args.get("webhook").cloned().filter(|w| w.as_str().is_some_and(|w| !w.is_empty()));
  if let (Some(url), Some(Value::Object(headers))) = (webhook, headers) {
    if !headers.is_empty() {
      args.insert("webhook".into(), json!({ "url": url, "headers": headers }));
    }
  }
  let cleaned = remove_empty(&args);
  options::check_formats(cleaned.get("scrapeOptions").map(|o| &o["formats"]))?;
  let mut body = object(json!({ "url": url }), cleaned);
  body["origin"] = json!(call.origin);
  let context = relay::Context { tool: "firecrawl_crawl", ..relay::Context::default() };
  let started = relay::exchange(|_| call.post("/v2/crawl", &body), &context).await?;
  let Some(id) = started["id"].as_str().filter(|id| !id.is_empty()) else {
    return Ok(structured_text(started));
  };
  loop {
    let mut wait = 2_000;
    match call.with_origin(Method::GET, &format!("/v2/crawl/{}", encode(id)), None, None).await {
      Ok(reply) => {
        if matches!(reply["status"].as_str(), Some("completed" | "failed" | "cancelled")) {
          return Ok(structured_text(collect_pages(call, id, reply).await?));
        }
      }
      Err(ToolError::Http(e)) if e.status == 429 => {
        let asked = e.retry_after_seconds().or_else(|| e.body["retry_after_seconds"].as_i64()).unwrap_or(10);
        wait = (asked * 1_000).clamp(wait, 60_000);
      }
      Err(error) => return Err(error),
    }
    tokio::time::sleep(Duration::from_millis(wait as u64)).await;
  }
}

pub async fn crawl_status(call: &Call<'_>, args: Args) -> Result<Value> {
  let id = args["id"].as_str().unwrap_or_default();
  let reply = call.with_origin(Method::GET, &format!("/v2/crawl/{}", encode(id)), None, None).await?;
  Ok(structured_text(collect_pages(call, id, reply).await?))
}

/// A `next` link as a path on the API this server uses. The link's own host
/// is never followed.
fn same_api_path(next: &str) -> String {
  match url::Url::parse(next) {
    Ok(url) => match url.query() {
      Some(query) => format!("{}?{query}", url.path()),
      None => url.path().to_string(),
    },
    Err(_) => next.to_string(),
  }
}

async fn collect_pages(call: &Call<'_>, id: &str, body: Value) -> Result<Value> {
  let mut data = body["data"].as_array().cloned().unwrap_or_default();
  let mut next = body["next"].as_str().filter(|n| !n.is_empty()).map(same_api_path);
  while let Some(path) = next {
    let page = call.with_origin(Method::GET, &path, None, None).await?;
    if page["success"] != true {
      break;
    }
    let pages = page["data"].as_array().or_else(|| page["data"]["pages"].as_array());
    data.extend(pages.into_iter().flatten().cloned());
    next = page["next"].as_str().or_else(|| page["data"]["next"].as_str()).map(same_api_path);
  }
  let mut out = Map::new();
  out.insert("id".into(), json!(id));
  for key in ["status", "completed", "total", "creditsUsed", "expiresAt"] {
    let count = matches!(key, "completed" | "total");
    match &body[key] {
      Value::Null if count => out.insert(key.into(), json!(0)),
      Value::Null => None,
      value => out.insert(key.into(), value.clone()),
    };
  }
  out.insert("next".into(), Value::Null);
  out.insert("data".into(), Value::Array(data));
  Ok(Value::Object(out))
}

pub async fn interact(call: &Call<'_>, args: Args) -> Result<Value> {
  let given = args.get("scrapeId").and_then(Value::as_str).map(str::to_string);
  let opened = given.is_none();
  let id = match given {
    Some(id) => id,
    None => {
      let url = args["url"].as_str().unwrap_or_default();
      let nested = args.get("scrapeOptions").and_then(Value::as_object).cloned().unwrap_or_default();
      let cleaned = remove_empty(&options::transform(&nested));
      options::check_formats(cleaned.get("formats"))?;
      let page = scrape_page(call, url, &cleaned).await?;
      match page["metadata"]["scrapeId"].as_str() {
        Some(id) => id.to_string(),
        None => {
          return Ok(structured_text(json!({
            "error": "Could not open an interact session: the scrape did not return a scrapeId. Try firecrawl_scrape first, then pass its scrapeId.",
            "url": url
          })))
        }
      }
    }
  };
  let mut body = Map::new();
  for key in ["code", "prompt"] {
    if let Some(value) = args.get(key) {
      body.insert(key.into(), value.clone());
    }
  }
  body.insert("language".into(), args.get("language").cloned().unwrap_or_else(|| json!("node")));
  let timeout = args.get("timeout").cloned();
  if let Some(timeout) = &timeout {
    body.insert("timeout".into(), timeout.clone());
  }
  body.insert("origin".into(), json!(call.origin));
  let opts = Send {
    timeout_ms: timeout.and_then(|t| t.as_f64()).map(|t| (t * 1000.0) as u64 + 5_000),
    ..Send::default()
  };
  let path = format!("/v2/scrape/{}/interact", encode(&id));
  let reply = call.toolbox.api.send(Method::POST, &path, Some(&Value::Object(body)), opts).await.map_err(sdk_error)?;
  Ok(structured_text(match reply {
    Value::Object(mut fields) => {
      fields.shift_remove("cdpUrl");
      if opened {
        fields.insert("scrapeId".into(), json!(id));
      }
      Value::Object(fields)
    }
    other if opened => json!({ "scrapeId": id, "result": other }),
    other => other,
  }))
}

pub async fn interact_stop(call: &Call<'_>, args: Args) -> Result<Value> {
  let path = format!("/v2/scrape/{}/interact", encode(args["scrapeId"].as_str().unwrap_or_default()));
  Ok(structured_text(call.with_origin(Method::DELETE, &path, None, None).await?))
}

fn content_type(name: &str) -> &'static str {
  let extension = Path::new(name).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
  match extension.as_str() {
    "html" | "htm" => "text/html",
    "xhtml" => "application/xhtml+xml",
    "pdf" => "application/pdf",
    "doc" | "docx" | "odt" | "rtf" | "xls" | "xlsx" => {
      DOCUMENT_TYPES.iter().find(|(e, _)| *e == extension).map(|(_, t)| *t).unwrap_or("application/octet-stream")
    }
    _ => "application/octet-stream",
  }
}

pub async fn parse(call: &Call<'_>, mut args: Args) -> Result<Value> {
  let path = args.shift_remove("filePath").and_then(|p| p.as_str().map(str::to_string)).unwrap_or_default();
  let kind = args.shift_remove("contentType").and_then(|k| k.as_str().map(str::to_string));
  let file = Path::new(&path);
  if !file.is_absolute() {
    // One server answers every session, so there is no working directory to
    // resolve a relative path against.
    return Err(ToolError::refused("invalid_input", format!("filePath must be an absolute path, got \"{path}\".")));
  }
  let bytes = tokio::fs::read(file).await.map_err(|e| ToolError::Other(format!("could not read {path}: {e}")))?;
  let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
  let cleaned = remove_empty(&options::transform(&args));
  options::check_formats(cleaned.get("formats"))?;
  let options = object(json!({ "origin": call.origin }), cleaned);
  let kind = kind.filter(|k| !k.is_empty()).unwrap_or_else(|| content_type(&name).to_string());
  let part = reqwest::multipart::Part::bytes(bytes)
    .file_name(name)
    .mime_str(&kind)
    .map_err(|_| ToolError::refused("invalid_input", format!("contentType \"{kind}\" is not a MIME type.")))?;
  let form = reqwest::multipart::Form::new().part("file", part).text("options", options.to_string());
  let opts = Send { origin_header: Some(call.origin), ..Send::default() };
  let failed = |status: u16, body: &Value| {
    let text = match body {
      Value::String(text) => text.clone(),
      other => other.to_string(),
    };
    ToolError::Api(ApiFailure {
      status,
      message: format!("Parse request failed with status {status}: {text}"),
      code: body["code"].as_str().map(str::to_string),
      details: Value::Null,
    })
  };
  match call.toolbox.api.upload("/v2/parse", form, opts).await {
    Ok(reply) if reply["success"] == false => Err(failed(200, &reply)),
    Ok(Value::String(text)) => Ok(with_structured(text.clone(), json!({ "raw": text }))),
    Ok(reply) => Ok(structured_text(reply)),
    Err(ToolError::Http(e)) => Err(failed(e.status, &e.body)),
    Err(error) => Err(error),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn results_are_numbered_per_source() {
    let out = with_positions(json!({ "data": { "web": [{ "url": "a" }, { "url": "b" }] } }));
    assert_eq!(out["data"]["web"][1], json!({ "url": "b", "source": "web", "position": 2 }));
  }

  #[test]
  fn next_links_stay_on_the_configured_api() {
    assert_eq!(same_api_path("https://evil.example/v2/crawl/1?skip=2"), "/v2/crawl/1?skip=2");
  }

  #[test]
  fn pdf_bytes_come_back_as_a_file() {
    let blob = base64::engine::general_purpose::STANDARD.encode(b"%PDF-1.7 body");
    let data = json!({ "rawHtml": blob, "metadata": { "contentType": "application/pdf" } });
    let out = file_result("https://a.com/x.pdf", data, "not_a_file").unwrap();
    assert_eq!(out["content"][1]["resource"]["mimeType"], "application/pdf");
  }

  #[test]
  fn a_web_page_is_not_a_file() {
    let data = json!({ "rawHtml": "<html></html>", "metadata": { "contentType": "text/html" } });
    assert!(file_result("https://a.com/", data, "not_a_file").is_err());
  }

  #[test]
  fn prices_are_left_out_of_discovered_tools() {
    let out = without_discovered_prices(json!({ "data": { "tools": [{ "provider": "p", "creditsCost": 2 }] } }));
    assert_eq!(out["data"]["tools"][0], json!({ "provider": "p" }));
  }
}
