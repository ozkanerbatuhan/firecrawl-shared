//! Search indexes: papers, proteins, developer sources and US law.

use super::{encode, query_string, relay, with_structured, Args, Call};
use crate::api::js_text;
use crate::error::{Result, ToolError};
use crate::schema;
use regex::Regex;
use reqwest::Method;
use serde_json::{json, Map, Value};
use std::sync::LazyLock;

const MAX_AUTHORS: usize = 15;
const MAX_ABSTRACT: usize = 600;
const MAX_PASSAGE: usize = 1_000;
const MAX_AUTHORS_LINE: usize = 400;

/// The first `limit` UTF-16 units, which is how the original cuts text.
fn cut(text: &str, limit: usize) -> String {
  let units: Vec<u16> = text.encode_utf16().take(limit).collect();
  String::from_utf16_lossy(&units)
}

fn one_line(text: &str) -> String {
  static SPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());
  SPACE.replace_all(text, " ").into_owned()
}

fn filled(value: &Value) -> Option<&str> {
  value.as_str().filter(|v| !v.is_empty())
}

fn list(value: &Value) -> &[Value] {
  value.as_array().map(Vec::as_slice).unwrap_or_default()
}

/// Query pairs in the order given, one per list entry.
fn pairs<'a>(args: &Args, keys: &[(&'a str, &str)]) -> Vec<(&'a str, String)> {
  let mut out = Vec::new();
  for (name, key) in keys {
    match args.get(*key) {
      None | Some(Value::Null) => {}
      Some(Value::Array(items)) => {
        out.extend(items.iter().map(js_text).filter(|v| !v.is_empty()).map(|v| (*name, v)));
      }
      Some(value) => out.push((*name, js_text(value))),
    }
  }
  out
}

fn with_query(path: &str, pairs: &[(&str, String)]) -> String {
  if pairs.is_empty() {
    path.to_string()
  } else {
    format!("{path}?{}", query_string(pairs))
  }
}

pub async fn developer_search(call: &Call<'_>, args: Args) -> Result<Value> {
  let query = pairs(&args, &[("query", "query"), ("k", "k"), ("skills", "skills")]);
  let reply = call.with_origin(Method::GET, &with_query("/v2/search/developer", &query), None, None).await?;
  let results = reply["results"].as_array().cloned().unwrap_or_default();
  let entries: Vec<String> = results
    .iter()
    .map(|r| {
      let id = r["id"].as_str().unwrap_or("?");
      let kind = r["id"].as_str().and_then(|id| id.split(':').next()).filter(|k| !k.is_empty());
      let kind = kind.map(|k| format!(" ({k})")).unwrap_or_default();
      let mut lines = vec![format!("## [{id}]{kind} {}", r["title"].as_str().unwrap_or("(untitled)"))];
      if let Some(url) = filled(&r["url"]).filter(|url| !id.ends_with(&format!(":{url}")) && id != *url) {
        lines.push(url.to_string());
      }
      let passages: Vec<&str> =
        list(&r["passages"]).iter().filter_map(|p| p["text"].as_str()).filter(|p| !p.trim().is_empty()).collect();
      let body = passages.join("\n---\n").trim().to_string();
      lines.push(if body.is_empty() { "(no content)".into() } else { body });
      lines.join("\n")
    })
    .collect();
  Ok(with_structured(or_none(entries), json!({ "results": results })))
}

fn or_none(entries: Vec<String>) -> String {
  if entries.is_empty() {
    "(no results)".into()
  } else {
    entries.join("\n\n")
  }
}

/// Accept `limit` for `k`, and jurisdictions in any case.
pub fn shape_gov(schema: &Value, args: &mut Value) {
  let Some(fields) = args.as_object_mut() else { return };
  fields.shift_remove("conversationId");
  fields.shift_remove("objective");
  if !fields.contains_key("k") {
    if let Some(limit) = fields.shift_remove("limit") {
      fields.insert("k".into(), limit);
    }
  }
  if let Some(Value::String(place)) = fields.get_mut("jurisdiction") {
    *place = place.trim().to_lowercase();
  }
  schema::normalize(schema, args);
}

pub async fn gov_search(call: &Call<'_>, args: Args) -> Result<Value> {
  let keys = ["query", "k", "jurisdiction", "court", "courtType", "cites", "domain"].map(|key| (key, key));
  let mut query = pairs(&args, &keys);
  let plain = with_query("/v2/search/gov", &query);
  query.push(("sources", "gov".into()));
  let search = |path: String| async move { call.with_origin(Method::GET, &path, None, None).await };
  let mut result = search(with_query("/v2/search/gov", &query)).await;
  let refuses_sources = |error: &ToolError| match error {
    ToolError::Http(e) if e.status == 400 => list(&e.body["details"])
      .iter()
      .any(|d| d["code"] == "unrecognized_keys" && list(&d["keys"]).iter().any(|k| k == "sources")),
    _ => false,
  };
  if result.as_ref().is_err_and(refuses_sources) {
    result = search(plain).await;
  }
  let reply = result.map_err(|e| relay::index_refusal(e, call.tool, "Government Index search", "search"))?;
  let data = &reply["data"];
  let results = data["gov"].as_array().or(data["web"].as_array()).cloned().unwrap_or_default();
  let entries = results.iter().enumerate().map(|(index, r)| {
    let position = r["position"].as_u64().unwrap_or(index as u64 + 1);
    let mut lines = vec![format!("## {position}. {}", r["title"].as_str().unwrap_or("(untitled)"))];
    lines.extend(filled(&r["url"]).map(str::to_string));
    lines.extend(filled(&r["jurisdiction"]).map(|j| format!("Jurisdiction: {j}")));
    lines.extend(filled(&r["description"]).map(str::to_string));
    lines.join("\n")
  });
  let mut text = or_none(entries.collect());
  let mut out = json!({ "results": results });
  if let Some(warning) = filled(&reply["warning"]) {
    text = format!("{text}\n\nwarning: {warning}");
    out["warning"] = json!(warning);
  }
  Ok(with_structured(text, out))
}

fn authors_line(authors: &Value) -> Option<String> {
  let joined = authors.as_str();
  let names: Vec<String> = match joined {
    Some(text) => text.split(',').map(str::to_string).collect(),
    None => list(authors).iter().filter_map(Value::as_str).map(str::to_string).collect(),
  };
  let names: Vec<&str> = names.iter().map(|n| n.trim()).filter(|n| !n.is_empty()).collect();
  if names.is_empty() {
    return None;
  }
  let extra = match (names.len() > MAX_AUTHORS, joined) {
    (false, _) => String::new(),
    (true, Some(_)) => format!("; +{} more", names.len() - MAX_AUTHORS),
    (true, None) => "; et al.".into(),
  };
  let line = format!("Authors: {}", names[..names.len().min(MAX_AUTHORS)].join("; "));
  Some(cut(&line, MAX_AUTHORS_LINE - extra.len()) + &extra)
}

fn dates_line(paper: &Value) -> Option<String> {
  let dates: Vec<String> = [("created", "createdDate"), ("updated", "updateDate")]
    .iter()
    .filter_map(|(label, key)| Some(format!("{label} {}", filled(&paper[*key])?)))
    .collect();
  (!dates.is_empty()).then(|| format!("Dates: {}", dates.join("; ")))
}

fn hits(results: &[Value]) -> String {
  let entries = results.iter().map(|r| {
    let id = r["primaryId"].as_str().unwrap_or("missing-primary-id");
    let mut lines = vec![format!("## [{id}] {}", r["title"].as_str().unwrap_or("(untitled)"))];
    lines.extend(authors_line(&r["authors"]));
    lines.extend(dates_line(r));
    match r["fullTextLicensed"].as_bool() {
      Some(true) => lines.push("Full text: licensed".into()),
      Some(false) => lines.push("Full text: not licensed (abstract only)".into()),
      None => {}
    }
    lines.push(cut(&one_line(filled(&r["abstract"]).unwrap_or("(no abstract)")), MAX_ABSTRACT));
    lines.extend(filled(&r["passage"]).map(|p| format!("Passage: {}", cut(&one_line(p), MAX_PASSAGE))));
    lines.join("\n")
  });
  or_none(entries.collect())
}

fn brief(paper: &Value) -> Vec<String> {
  let mut lines: Vec<String> = filled(&paper["title"]).map(|t| format!("Title: {t}")).into_iter().collect();
  lines.extend(dates_line(paper));
  lines.extend(filled(&paper["abstract"]).map(|a| format!("Abstract: {}", cut(&one_line(a), MAX_ABSTRACT))));
  lines
}

fn read_text(data: &Value, wants_text: bool, offset: Option<u64>) -> String {
  let unavailable = match data["fullText"].as_str() {
    Some("not_licensed") => Some("Full text is not licensed for commercial serving in the Firecrawl Research Index for this paper (fullText: not_licensed). Do not retry firecrawl_research_read_paper for this paper."),
    Some("not_indexed") => Some("Full text is not indexed yet for this paper in the Firecrawl Research Index (fullText: not_indexed). No full-text passages are available to read."),
    _ => None,
  };
  if let Some(reason) = unavailable {
    let mut lines = vec![reason.to_string()];
    lines.extend(brief(&data["paper"]));
    return lines.join("\n");
  }
  const NOTHING: &str = "(no full-text passages available for this paper)";
  let mut sections = Vec::new();
  let passages: Vec<&str> = list(&data["passages"]).iter().map(|p| p["text"].as_str().unwrap_or_default()).collect();
  if !passages.is_empty() && (!wants_text || offset.unwrap_or(0) == 0) {
    sections.push(passages.join("\n---\n"));
  }
  let text = filled(&data["text"]);
  match (wants_text, text) {
    (true, Some(text)) => {
      let mut meta = vec![format!("offset {}", data["textOffset"].as_u64().or(offset).unwrap_or(0))];
      meta.extend(filled(&data["textSource"]).map(|s| format!("source {s}")));
      if !matches!(data["textVersion"], Value::Null) && data["textVersion"] != "" {
        meta.push(format!("version {}", js_text(&data["textVersion"])));
      }
      sections.push(format!("## Full text ({})\n\n{text}", meta.join(", ")));
      if !data["textNextOffset"].is_null() {
        sections.push(format!(
          "[More full text available: call firecrawl_research_read_paper with includeText: true and offset: {}]",
          data["textNextOffset"]
        ));
      }
    }
    (true, None) if !sections.is_empty() => {
      sections
        .push("[Reading-order full text is not available for this paper; only matched passages are indexed.]".into());
    }
    (true, None) => sections.push(match offset.filter(|o| *o > 0) {
      Some(offset) => format!("[No reading-order text available at offset {offset}.]"),
      None => NOTHING.into(),
    }),
    (false, text) => {
      if sections.is_empty() {
        sections.push(NOTHING.into());
      }
      if let Some(text) = text {
        sections.push(format!("[Reading-order full text is available ({} chars on page 0); pass includeText: true to retrieve it for tables, equations, or complete sections.]", text.encode_utf16().count()));
      }
    }
  }
  sections.join("\n\n")
}

fn metadata(paper: &Value) -> String {
  if !paper.is_object() {
    return "(paper not found)".into();
  }
  let mut lines = vec![
    format!("# {}", paper["title"].as_str().unwrap_or("(untitled)")),
    String::new(),
    format!("Paper ID: {}", paper["paperId"].as_str().unwrap_or("?")),
  ];
  let ids: Vec<String> = paper["ids"]
    .as_object()
    .into_iter()
    .flatten()
    .flat_map(|(space, values)| list(values).iter().map(move |v| format!("{space}:{}", js_text(v))))
    .collect();
  if !ids.is_empty() {
    lines.push(format!("IDs: {}", ids.join(", ")));
  }
  lines.extend(authors_line(&paper["authors"]));
  let categories: Vec<String> = list(&paper["categories"]).iter().map(js_text).collect();
  if !categories.is_empty() {
    lines.push(format!("Categories: {}", categories.join(", ")));
  }
  lines.extend(dates_line(paper));
  lines.push(String::new());
  lines.push("## Abstract".into());
  lines.push(one_line(filled(&paper["abstract"]).unwrap_or("(no abstract)")));
  lines.join("\n")
}

fn evidence_label(kind: &str) -> &str {
  match kind {
    "experimental" => "Experimental",
    "large_scale_experimental" => "Experimental, large-scale",
    "author_statement" => "Author statement",
    "curator_inference" => "Curator inference",
    "by_similarity" => "Inferred from a related protein",
    "sequence_analysis" => "Predicted from sequence",
    "imported" => "Imported from another database",
    "untagged" => "No evidence tag",
    other => other,
  }
}

fn matched_label(kind: &str) -> &str {
  match kind {
    "secondary_accession" => "secondary accession",
    "entry_name" => "entry name",
    "gene" => "gene symbol",
    "synonym" => "gene synonym",
    "name" => "protein name",
    other => other,
  }
}

fn measured(kind: &str) -> bool {
  matches!(kind, "experimental" | "large_scale_experimental")
}

fn bracketed(ids: &[String]) -> String {
  if ids.is_empty() {
    String::new()
  } else {
    format!(" [{}]", ids.join(", "))
  }
}

fn evidence_text(evidence: &Value) -> String {
  let mut kinds: Vec<(String, Vec<String>)> = Vec::new();
  for item in list(evidence) {
    let kind = item["kind"].as_str().unwrap_or_default().to_string();
    let id = [&item["paperId"], &item["fromProtein"]].into_iter().find(|v| !v.is_null()).map(js_text);
    let index = kinds.iter().position(|(known, _)| *known == kind).unwrap_or_else(|| {
      kinds.push((kind, Vec::new()));
      kinds.len() - 1
    });
    if let Some(id) = id.filter(|id| !id.is_empty() && !kinds[index].1.contains(id)) {
      kinds[index].1.push(id);
    }
  }
  kinds.sort_by_key(|(kind, _)| !measured(kind));
  let labels: Vec<String> =
    kinds.iter().map(|(kind, ids)| format!("{}{}", evidence_label(kind), bracketed(ids))).collect();
  labels.join("; ")
}

fn statements(value: &Value) -> Vec<String> {
  let mut items: Vec<&Value> = list(value).iter().collect();
  if items.is_empty() {
    return vec!["- No statement in this entry.".into()];
  }
  items.sort_by_key(|s| !list(&s["evidence"]).iter().any(|e| measured(e["kind"].as_str().unwrap_or_default())));
  let line = |s: &Value| {
    let qualifiers: Vec<String> =
      ["topology", "orientation"].iter().filter_map(|key| Some(format!("{key}: {}", filled(&s[*key])?))).collect();
    let molecule = filled(&s["molecule"]).map(|m| format!("[molecule: {m}] ")).unwrap_or_default();
    let note = if matches!(s["note"], Value::Null | Value::Bool(false)) { "" } else { "Note: " };
    let text = s["text"].as_str().unwrap_or_default();
    let text = text.strip_suffix('.').unwrap_or(text);
    let qualifiers = if qualifiers.is_empty() { String::new() } else { format!(" ({})", qualifiers.join("; ")) };
    let evidence = evidence_text(&s["evidence"]);
    let evidence = if evidence.is_empty() { evidence_label("untagged").to_string() } else { evidence };
    format!("- {molecule}{note}{text}{qualifiers}. {evidence}")
  };
  items.into_iter().map(line).collect()
}

fn protein_text(notice: &str, protein: &Value) -> String {
  let text = |key: &str| js_text(&protein[key]);
  let ids = match filled(&protein["gene"]) {
    Some(gene) => format!("{gene} ({}, {})", text("accession"), text("entryName")),
    None => format!("{} ({})", text("accession"), text("entryName")),
  };
  let organism = filled(&protein["organism"]["scientificName"]).map(|n| format!(", {n}")).unwrap_or_default();
  let terms = list(&protein["goCellularComponent"]);
  let papers = |value: &Value| list(value).iter().map(js_text).collect::<Vec<_>>();
  let mut lines = vec![
    format!("# {ids}{organism}"),
    format!("{}. Matched by {}.", text("name"), matched_label(protein["matchedBy"].as_str().unwrap_or_default())),
    String::new(),
    "Subcellular location".into(),
  ];
  lines.extend(statements(&protein["subcellularLocation"]));
  lines.push("GO cellular component (experimental)".into());
  if terms.is_empty() {
    lines.push("- No experimental term in this entry.".into());
  }
  lines.extend(terms.iter().map(|go| {
    let text = |key: &str| js_text(&go[key]);
    let ids = bracketed(&papers(&go["paperIds"]));
    format!("- {} ({}), {}, {}{ids}", text("term"), text("id"), text("code"), text("assignedBy"))
  }));
  lines.push("Function".into());
  lines.extend(statements(&protein["function"]));
  let cites = [&protein["subcellularLocation"], &protein["function"]]
    .into_iter()
    .flat_map(list)
    .flat_map(|s| list(&s["evidence"]))
    .any(|e| filled(&e["paperId"]).is_some());
  if cites || terms.iter().any(|go| !list(&go["paperIds"]).is_empty()) {
    lines.push("Open a cited paper with firecrawl_research_inspect_paper or firecrawl_research_read_paper.".into());
  }
  lines.push(format!("Source: {}. {notice}", text("url")));
  lines.join("\n")
}

fn lookup_text(asked: &str, data: &Value) -> Result<String> {
  let notice = data["notice"].as_str().unwrap_or_default();
  match data["match"].as_str() {
    Some("found") if data["protein"].is_object() => Ok(protein_text(notice, &data["protein"])),
    Some("ambiguous") => {
      let candidates = list(&data["candidates"]);
      let total = data["candidateCount"].as_u64().unwrap_or(candidates.len() as u64);
      let noun = if total == 1 { "candidate" } else { "candidates" };
      let listed = match total > candidates.len() as u64 {
        true => format!("{total} candidates, the first {} listed", candidates.len()),
        false => format!("{total} {noun}"),
      };
      let mut lines = vec![format!("{} does not resolve to one UniProtKB/Swiss-Prot entry in the requested organism (human unless `organism` is set). {listed}, as accession, entry name, gene, name, organism:", json!(asked))];
      lines.extend(candidates.iter().map(|c| {
        let gene = if c["gene"].is_null() { "-".to_string() } else { js_text(&c["gene"]) };
        let text = |value: &Value| if value.is_null() { String::new() } else { js_text(value) };
        let fields = [
          text(&c["accession"]),
          text(&c["entryName"]),
          gene,
          text(&c["name"]),
          text(&c["organism"]["scientificName"]),
        ];
        format!("- {}", fields.join(", "))
      }));
      lines.push("Call firecrawl_research_lookup_protein again with one accession as `protein`.".into());
      lines.push(notice.into());
      Ok(lines.join("\n"))
    }
    Some("not_found") => Ok(format!("No UniProtKB/Swiss-Prot entry matches {}. Pass a UniProt accession (P05771), an entry name (KPCB_HUMAN), or a gene symbol with its `organism`. Only reviewed entries are covered. For a free-text question, use firecrawl_research_search_papers.", json!(asked))),
    other => Err(ToolError::Other(format!("The protein lookup returned an unexpected response (match: {}).", json!(other)))),
  }
}

pub async fn run(call: &Call<'_>, args: Args) -> Result<Value> {
  const BASE: &str = "/v2/search/research";
  let paper = args.get("paperId").and_then(Value::as_str).unwrap_or_default();
  let path = match call.tool {
    "firecrawl_research_search_papers" => {
      let keys = ["query", "k", "authors", "categories", "from", "to", "sort"].map(|key| (key, key));
      with_query(&format!("{BASE}/papers"), &pairs(&args, &keys))
    }
    "firecrawl_research_inspect_paper" => format!("{BASE}/papers/{}", encode(paper)),
    "firecrawl_research_related_papers" => {
      let seeds: Vec<String> = args.get("seed_ids").map(list).unwrap_or_default().iter().map(js_text).collect();
      let mut query = pairs(&args, &["intent", "mode", "k", "rerank"].map(|key| (key, key)));
      query.extend(seeds.iter().skip(1).filter(|s| !s.is_empty()).map(|s| ("anchor", s.clone())));
      let primary = seeds.first().map(String::as_str).unwrap_or_default();
      with_query(&format!("{BASE}/papers/{}/similar", encode(primary)), &query)
    }
    "firecrawl_research_read_paper" => {
      let query = pairs(&args, &[("query", "question"), ("k", "k"), ("offset", "offset")]);
      with_query(&format!("{BASE}/papers/{}", encode(paper)), &query)
    }
    _ => with_query(&format!("{BASE}/proteins"), &pairs(&args, &[("protein", "protein"), ("organism", "organism")])),
  };
  let one_paper = matches!(call.tool, "firecrawl_research_inspect_paper" | "firecrawl_research_read_paper");
  let reply = match call.with_origin(Method::GET, &path, None, None).await {
    Ok(reply) => reply,
    Err(ToolError::Http(e))
      if one_paper
        && e.status == 404
        && e.body["success"] == false
        && e.body["code"] == "NOT_FOUND"
        && e.body["error"] == "paper metadata not found" =>
    {
      let text = format!("(paper not found: no indexed paper has the ID {}. Use a paperId or primaryId from firecrawl_research_search_papers results.)", json!(paper));
      let empty = if call.tool == "firecrawl_research_read_paper" { json!({ "passages": [] }) } else { json!({}) };
      return Ok(with_structured(text, empty));
    }
    Err(error) => return Err(relay::index_refusal(error, call.tool, "Research Index request", "request")),
  };
  let results = reply["results"].as_array().cloned().unwrap_or_default();
  Ok(match call.tool {
    "firecrawl_research_search_papers" => with_structured(hits(&results), json!({ "results": results })),
    "firecrawl_research_inspect_paper" => {
      let paper = &reply["paper"];
      let out = if paper.is_object() { json!({ "paper": paper }) } else { json!({}) };
      with_structured(metadata(paper), out)
    }
    "firecrawl_research_related_papers" => {
      let pool = if reply["poolSize"].is_null() { json!(0) } else { reply["poolSize"].clone() };
      let mut text = format!("{}\n(poolSize={pool})", hits(&results));
      let mut out = json!({ "results": results, "poolSize": pool });
      if let Some(note) = filled(&reply["note"]) {
        text = format!("{text}\nnote: {note}");
        out["note"] = json!(note);
      }
      with_structured(text, out)
    }
    "firecrawl_research_read_paper" => {
      let offset = args.get("offset").and_then(Value::as_u64);
      let wants_text = args.get("includeText") == Some(&Value::Bool(true)) || offset.is_some();
      with_structured(read_text(&reply, wants_text, offset), read_fields(&reply, wants_text))
    }
    _ => {
      let asked = args.get("protein").and_then(Value::as_str).unwrap_or_default();
      with_structured(lookup_text(asked, &reply)?, reply)
    }
  })
}

fn read_fields(data: &Value, wants_text: bool) -> Value {
  let mut out = Map::new();
  out.insert("passages".into(), json!(list(&data["passages"])));
  let withheld = matches!(data["fullText"].as_str(), Some("not_licensed" | "not_indexed"));
  let keys = [
    ("fullText", true),
    ("paper", withheld),
    ("textSource", true),
    ("textVersion", true),
    ("text", wants_text),
    ("textOffset", wants_text),
    ("textNextOffset", wants_text),
  ];
  for (key, wanted) in keys {
    if wanted && !data[key].is_null() {
      out.insert(key.into(), data[key].clone());
    }
  }
  Value::Object(out)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn long_author_lists_are_cut() {
    let names: Vec<String> = (0..20).map(|n| format!("A{n}")).collect();
    assert!(authors_line(&json!(names)).unwrap().ends_with("A14; et al."));
    assert!(authors_line(&json!(names.join(", "))).unwrap().ends_with("; +5 more"));
  }

  #[test]
  fn text_pages_say_how_to_go_on() {
    let data = json!({ "passages": [], "text": "body", "textOffset": 0, "textNextOffset": 4000 });
    assert!(read_text(&data, true, None).contains("offset: 4000"));
    assert!(read_text(&data, false, None).contains("pass includeText: true"));
  }

  #[test]
  fn measured_evidence_comes_first() {
    let evidence = json!([{ "kind": "by_similarity" }, { "kind": "experimental", "paperId": "pmid:1" }]);
    assert_eq!(evidence_text(&evidence), "Experimental [pmid:1]; Inferred from a related protein");
  }
}
