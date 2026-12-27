//! People, companies, jobs and products: tools that run one Firecrawl
//! capability each and explain a bad argument with an example.

use super::{relay, with_structured, Args, Call};
use crate::api::Send;
use crate::error::{Result, ToolError};
use crate::schema;
use reqwest::Method;
use serde_json::{json, Map, Value};

const PROVIDER_ERRORS: &[&str] = &[
  "provider_error",
  "provider_unavailable",
  "provider_rate_limited",
  "request_timeout",
  "precheck_unavailable",
  "billing_unavailable",
];
const SEARCH_FIELDS: &[&str] = &[
  "query",
  "filters",
  "country",
  "language",
  "location",
  "min_price",
  "max_price",
  "sort",
  "free_shipping",
  "on_sale",
  "condition",
];

fn example(tool: &str) -> Value {
  match tool {
    "people_company_search" => {
      json!({ "entity": "person", "filters": { "titles": ["Head of Data"], "company_domains": ["example.com"] }, "limit": 10 })
    }
    "people_company_enrich" => {
      json!({ "people": [{ "name": "Jane Doe", "domain": "example.com" }], "companies": [{ "domain": "example.com" }] })
    }
    "jobs_search" => json!({ "query": "data engineer", "location": "Berlin", "posted_within_days": 14 }),
    _ => json!({ "query": "standing desk", "max_price": 400, "sort": "price_low_to_high" }),
  }
}

fn jobs_pointer() -> String {
  format!(
    "Give query (a role or keywords), company (a name or domain), or a posting url or urls. Examples: {}; {}; {}",
    example("jobs_search"),
    json!({ "url": "https://boards.greenhouse.io/example/jobs/1234567" }),
    json!({ "company": "example.com" })
  )
}

fn shopping_pointer() -> String {
  format!(
    "Give query (what to shop for) or filters from an earlier search to search products, or a product_token from a search result for every store's offer on that product. Examples: {}; {}",
    example("shopping_search"),
    json!({ "product_token": "<product_token from a search result>" })
  )
}

fn invalid(tool: &str, message: impl Into<String>) -> ToolError {
  ToolError::user(message, json!({ "code": "invalid_input", "example": example(tool) }))
}

fn filled<'a>(fields: &'a Args, key: &str) -> Option<&'a str> {
  fields.get(key).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty())
}

/// Put a single value where the schema wants a list.
fn wrap_lists(schema: &Value, value: &mut Value) {
  if schema["type"] == "array" {
    if !value.is_array() && !value.is_null() {
      *value = json!([value.take()]);
    }
    value.as_array_mut().into_iter().flatten().for_each(|item| wrap_lists(&schema["items"], item));
  } else if let (Some(properties), Some(fields)) = (schema["properties"].as_object(), value.as_object_mut()) {
    for (key, field) in fields.iter_mut() {
      if let Some(inner) = properties.get(key) {
        wrap_lists(inner, field);
      }
    }
  }
}

pub fn check(tool: &str, schema: &Value, args: &mut Value) -> Result<()> {
  let Some(fields) = args.as_object_mut() else { return Ok(()) };
  fields.shift_remove("conversationId");
  fields.shift_remove("objective");
  let blank = |fields: &mut Args, keys: &[&str]| {
    for key in keys {
      if fields.get(*key).and_then(Value::as_str).is_some_and(|v| v.trim().is_empty()) {
        fields.shift_remove(*key);
      }
    }
  };
  match tool {
    "people_company_search" => {
      if let Some(entity) = fields.get_mut("entity").filter(|e| e.is_string()) {
        match entity.as_str().unwrap_or_default().trim().to_lowercase().as_str() {
          "person" | "people" | "persons" => *entity = json!("person"),
          "company" | "companies" | "organization" | "organizations" => *entity = json!("company"),
          _ => {}
        }
      }
    }
    "jobs_search" => {
      blank(fields, &["query", "location", "company", "url", "cursor", "provider"]);
      if fields.get("urls").and_then(Value::as_array).is_some_and(Vec::is_empty) {
        fields.shift_remove("urls");
      }
    }
    "shopping_search" => {
      blank(fields, &["query", "filters", "language", "location", "product_token", "next_page"]);
      for key in ["free_shipping", "on_sale", "more_stores"] {
        if fields.get(key) == Some(&Value::Bool(false)) {
          fields.shift_remove(key);
        }
      }
    }
    _ => {}
  }
  if args.as_object().is_some_and(Map::is_empty) {
    match tool {
      "people_company_search" => {
        return Err(invalid(tool, format!("people_company_search finds people or companies by filters. For one named person or company, use people_company_enrich. Otherwise set entity and filters. Example: {}", example(tool))))
      }
      "jobs_search" => return Err(invalid(tool, format!("jobs_search finds job postings. {}", jobs_pointer()))),
      "shopping_search" => {
        return Err(invalid(tool, format!("shopping_search finds products and store offers. {}", shopping_pointer())))
      }
      _ => {}
    }
  }
  wrap_lists(schema, args);
  if let Err(issues) = schema::validate(schema, args) {
    let lines: Vec<String> = issues
      .iter()
      .map(|i| if i.path.is_empty() { i.message.clone() } else { format!("{}: {}", i.path, i.message) })
      .collect();
    let listed: Vec<Value> = issues.iter().map(|i| json!({ "path": i.path, "message": i.message })).collect();
    return Err(ToolError::user(
      format!("Invalid {tool} arguments. {}. Example: {}", lines.join("; "), example(tool)),
      json!({ "code": "invalid_input", "issues": listed, "example": example(tool) }),
    ));
  }
  let Some(fields) = args.as_object() else { return Ok(()) };
  match tool {
    "jobs_search" => {
      let target = ["query", "company", "url"].iter().any(|key| filled(fields, key).is_some());
      if !target && !fields.contains_key("urls") {
        return Err(invalid(tool, format!("jobs_search needs something to look for. {}", jobs_pointer())));
      }
    }
    "shopping_search" => check_shopping(fields)?,
    _ => {}
  }
  Ok(())
}

fn check_shopping(fields: &Args) -> Result<()> {
  let tool = "shopping_search";
  let token = filled(fields, "product_token").is_some();
  if !token && filled(fields, "query").is_none() && filled(fields, "filters").is_none() {
    return Err(invalid(tool, format!("shopping_search needs something to look for. {}", shopping_pointer())));
  }
  let ignored = ["country", "language", "location"];
  let search: Vec<&str> =
    SEARCH_FIELDS.iter().copied().filter(|key| fields.contains_key(*key) && !ignored.contains(key)).collect();
  if token && !search.is_empty() {
    return Err(invalid(tool, format!("product_token reads one product's store offers and takes only more_stores and next_page; {} belong to a search. Send them in a separate call without product_token.", search.join(", "))));
  }
  let offers: Vec<&str> = ["more_stores", "next_page"].into_iter().filter(|key| fields.contains_key(*key)).collect();
  if !token && !offers.is_empty() {
    return Err(invalid(
      tool,
      format!("{} needs product_token: they page through one product's store offers.", offers.join(", ")),
    ));
  }
  Ok(())
}

struct Capability {
  provider: &'static str,
  name: &'static str,
  timeout: i64,
  failed: &'static str,
  /// What to say when the API does not serve the capability at all.
  unavailable: Option<(&'static str, &'static str)>,
}

fn unavailable(capability: &Capability, code: &str) -> Option<ToolError> {
  let (error, message) = capability.unavailable?;
  let unknown =
    code == "unknown_capability" || (code == "unknown_provider" && capability.provider == "firecrawl-shopping");
  unknown.then(|| ToolError::user(message, json!({ "code": error })))
}

/// Run one capability and return its entry and the credits the reply names.
async fn run_capability(call: &Call<'_>, capability: &Capability, options: &Args) -> Result<(Value, Value)> {
  let request_id = uuid::Uuid::new_v4().to_string();
  let context = relay::Context {
    tool: call.tool,
    request_id: Some(&request_id),
    providers: vec![capability.provider.to_string()],
    // The API answers a repeated request id from its record, so a resend
    // cannot run twice.
    resend: true,
    budget_ms: Some(capability.timeout + 5_000),
  };
  let send = |left: Option<i64>| {
    let timeout = left.map_or(capability.timeout, |left| capability.timeout.min(left - 5_000));
    let body = json!({
      "alexandria": [{ "provider": capability.provider, "capability": capability.name, "options": options }],
      "origin": call.origin,
      "timeout": timeout
    });
    let request_id = request_id.as_str();
    async move {
      let opts =
        Send { request_id: Some(request_id), timeout_ms: Some((timeout + 5_000).max(0) as u64), ..Send::default() };
      call.toolbox.api.send(Method::POST, "/v2/scrape", Some(&body), opts).await
    }
  };
  let mut reply = relay::exchange(send, &context).await.map_err(|error| {
    let code = match &error {
      ToolError::User { extras, .. } => extras["code"].as_str().unwrap_or_default(),
      _ => "",
    };
    unavailable(capability, code).unwrap_or(error)
  })?;
  let credits = reply["data"]["creditsCost"].clone();
  let entry = reply.pointer_mut("/data/alexandria/0").map(Value::take).filter(Value::is_object);
  let Some(entry) = entry else { return Err(ToolError::Other("Unexpected response shape.".into())) };
  if entry["error"].is_object() {
    let text = |key: &str| entry["error"][key].as_str().map(str::trim).filter(|v| !v.is_empty());
    let code = text("code");
    if let Some(error) = unavailable(capability, code.unwrap_or_default()) {
      return Err(error);
    }
    let mut extras = json!({});
    if let Some(code) = code {
      extras["code"] = json!(code);
      if PROVIDER_ERRORS.contains(&code) {
        extras["retryable"] = json!(true);
      }
    }
    return Err(ToolError::user(text("message").unwrap_or(capability.failed), extras));
  }
  Ok((entry, credits))
}

/// Leave out empty lists, as the original does.
fn compact(fields: Args) -> Args {
  fields.into_iter().filter(|(_, v)| !v.as_array().is_some_and(Vec::is_empty)).collect()
}

fn check_enrich(args: &mut Args) -> Result<()> {
  let tool = "people_company_enrich";
  let count = |key: &str| args.get(key).and_then(Value::as_array).map_or(0, Vec::len);
  let records = count("people") + count("companies");
  let refuse = |message: String| Err(ToolError::user(message, json!({ "code": "invalid_input" })));
  if records == 0 {
    return Err(invalid(tool, format!("Give people, companies or both. Example: {}", example(tool))));
  }
  if records > 10 {
    return refuse(format!("At most 10 people and companies per call, got {records}. Split them across calls."));
  }
  if args.contains_key("contact_fields") && !args.contains_key("people") {
    return refuse(
      "contact_fields applies to people only, and these are companies. Drop contact_fields to get their firmographics."
        .into(),
    );
  }
  if args.contains_key("contact_fields") {
    args.entry("profile").or_insert(json!(true));
  } else {
    args.shift_remove("profile");
  }
  Ok(())
}

fn check_search(args: &Args) -> Result<()> {
  let tool = "people_company_search";
  if !args.contains_key("options") {
    return Ok(());
  }
  if filled(args, "provider").is_none() {
    return Err(invalid(
      tool,
      format!(
        "options needs provider: name the provider whose own options these are, or send filters instead. Example: {}",
        example(tool)
      ),
    ));
  }
  if args.contains_key("filters") || filled(args, "query").is_some() {
    return Err(invalid(
      tool,
      "options replaces filters and query: send the provider's own options or the normalized filters, not both.",
    ));
  }
  Ok(())
}

pub async fn run(call: &Call<'_>, mut args: Args) -> Result<Value> {
  let capability = match call.tool {
    "people_company_search" => {
      check_search(&args)?;
      Capability {
        provider: "firecrawl",
        name: "search/auto",
        timeout: 120_000,
        failed: "Search failed.",
        unavailable: None,
      }
    }
    "people_company_enrich" => {
      check_enrich(&mut args)?;
      Capability {
        provider: "firecrawl",
        name: "enrich/auto",
        timeout: 120_000,
        failed: "Enrichment failed.",
        unavailable: None,
      }
    }
    "jobs_search" => Capability {
      provider: "firecrawl",
      name: "jobs/auto",
      timeout: 120_000,
      failed: "Job search failed.",
      unavailable: Some(("jobs_search_unavailable", "jobs_search is not available yet on this deployment: its Firecrawl API does not serve job search (firecrawl/jobs/auto). Nothing was charged.")),
    },
    _ => {
      let price = |key: &str| args.get(key).and_then(Value::as_f64);
      if price("min_price").zip(price("max_price")).is_some_and(|(min, max)| min > max) {
        return Err(invalid(call.tool, "min_price must not exceed max_price."));
      }
      let offers = filled(&args, "product_token").is_some();
      let paging = |key: &str| matches!(key, "product_token" | "more_stores" | "next_page");
      args.retain(|key, _| paging(key) == offers);
      Capability {
        provider: "firecrawl-shopping",
        name: if offers { "products/offers" } else { "products/search" },
        timeout: 60_000,
        failed: "Shopping search failed.",
        unavailable: Some(("shopping_search_unavailable", "shopping_search is not available yet on this deployment: its Firecrawl API does not serve Firecrawl Shopping (firecrawl-shopping). Nothing was charged.")),
      }
    }
  };
  let (mut entry, credits) = run_capability(call, &capability, &compact(args)).await?;
  if call.tool == "people_company_enrich" {
    if let Some(token) = entry["feedbackToken"].as_str() {
      call.tokens.lock().unwrap_or_else(|e| e.into_inner()).add(token);
    }
  }
  let mut data = entry["data"].take();
  if call.tool == "shopping_search" {
    let Value::Object(fields) = data else {
      return Err(ToolError::Other("Unexpected response shape.".into()));
    };
    let mut result = json!({ "mode": if capability.name == "products/offers" { "offers" } else { "search" } });
    fields.into_iter().for_each(|(key, value)| result[key] = value);
    if credits.is_number() {
      result["credits"] = credits;
    }
    data = call.toolbox.declared_only(call.tool, result);
  }
  Ok(with_structured(data.to_string(), data))
}

#[cfg(test)]
mod tests {
  use super::*;

  fn checked(tool: &str, mut args: Value) -> std::result::Result<Value, String> {
    let inputs = schema::runtime_inputs(&crate::tools::advertised());
    check(tool, &inputs[tool], &mut args).map(|()| args).map_err(|e| e.message())
  }

  #[test]
  fn single_values_become_lists() {
    let out = checked("people_company_search", json!({ "entity": "People", "filters": { "titles": "CTO" } })).unwrap();
    assert_eq!(out, json!({ "entity": "person", "filters": { "titles": ["CTO"] } }));
  }

  #[test]
  fn unknown_fields_are_named_with_the_known_ones() {
    let error = checked("people_company_enrich", json!({ "companies": [{ "website": "a.com" }] })).unwrap_err();
    assert!(error.contains("companies.0: unknown field website; takes name, domain, linkedin_url"), "{error}");
  }

  #[test]
  fn a_person_needs_something_to_be_found_by() {
    let error = checked("people_company_enrich", json!({ "people": [{ "name": "Jane Doe" }] })).unwrap_err();
    assert!(error.contains("Each person needs"), "{error}");
    assert!(
      checked("people_company_enrich", json!({ "people": [{ "name": "Jane Doe", "domain": "example.com" }] })).is_ok()
    );
  }

  #[test]
  fn a_span_needs_a_bound() {
    let error =
      checked("people_company_search", json!({ "entity": "company", "filters": { "headcount": {} } })).unwrap_err();
    assert!(error.contains("give min, max or both"), "{error}");
  }

  #[test]
  fn product_tokens_go_alone() {
    let error = checked("shopping_search", json!({ "product_token": "t", "sort": "relevance" })).unwrap_err();
    assert!(error.contains("sort belong to a search"), "{error}");
    assert!(checked("shopping_search", json!({ "product_token": "t", "country": "us" })).is_ok());
  }

  #[test]
  fn job_searches_need_a_target() {
    assert!(checked("jobs_search", json!({ "location": "Berlin" }))
      .unwrap_err()
      .contains("needs something to look for"));
  }
}
