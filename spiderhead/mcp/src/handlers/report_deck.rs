//! `report_deck`: a finished report as slides, from a template or from slides an
//! agent wrote. The deck holds only what its input holds; nothing is measured here.

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};
use spiderhead_reports::chromium_pdf;
use spiderhead_reports::deck::{self, templates};
use spiderhead_reports::traffic_dashboard::load_brand;
use spiderhead_store::audit_brief::{audit_brief, document_brief};

use super::{dispatch, kwargs, need_str, opt, opt_bool, opt_str};
use crate::error::ToolError;

const ACCEPTED: [&str; 13] = [
    "list", "template", "scan", "project", "url", "data", "deck", "lang", "brand", "title", "site",
    "period", "out",
];
/// Problems the site audit names one by one.
const AUDIT_PROBLEMS: i64 = 20;

fn fail(error: impl std::fmt::Display) -> ToolError {
    ToolError::Failed(error.to_string())
}

/// An argument given as an object, as JSON text or as a path to a JSON file.
fn document(args: &Map<String, Value>, name: &str) -> Result<Option<Value>, ToolError> {
    match opt(args, name) {
        None => Ok(None),
        Some(Value::String(text)) if text.trim_start().starts_with('{') => {
            serde_json::from_str(text)
                .map(Some)
                .map_err(|error| fail(format!("{name} is not valid JSON: {error}")))
        }
        Some(Value::String(path)) => std::fs::read_to_string(path)
            .map_err(|error| fail(format!("{name} {path}: {error}")))
            .and_then(|text| {
                serde_json::from_str(&text)
                    .map(Some)
                    .map_err(|error| fail(format!("{name} {path} is not valid JSON: {error}")))
            }),
        Some(value) => Ok(Some(value.clone())),
    }
}

/// An `audit.json` passed as data becomes the brief the site-audit template reads.
fn brief_of(data: Value) -> Result<Value, ToolError> {
    if !data["issues"].is_array() || !data["run"].is_object() {
        return Ok(data);
    }
    document_brief(&data, "audit.json", AUDIT_PROBLEMS, None)
        .map(Value::Object)
        .map_err(fail)
}

/// Run the command a template reads when its answer was not passed as `data`.
fn gather(template: &templates::Template, args: &Map<String, Value>) -> Result<Value, ToolError> {
    let request = match template.input {
        "audit-brief" => match (opt_str(args, "scan"), opt_str(args, "project")) {
            (Some(scan), _) => json!({"input_path": scan, "limit": AUDIT_PROBLEMS}),
            (None, Some(project)) => json!({"project": project, "limit": AUDIT_PROBLEMS}),
            (None, None) => Value::Null,
        },
        "agent-readiness-check" => opt_str(args, "url").map_or(Value::Null, |u| json!({"url": u})),
        _ => Value::Null,
    };
    if request.is_null() {
        return Err(fail(format!(
            "{} needs data: the JSON answer of `spiderhead {}`{}",
            template.id,
            template.input,
            match template.input {
                "audit-brief" => ", or a scan or project to read",
                "agent-readiness-check" => ", or a url to check",
                _ => "",
            }
        )));
    }
    dispatch(&template.input.replace('-', "_"), &request)
}

/// The site-audit deck of a crawl audit: a scan or `audit.json` path, or the document.
pub(super) fn site_audit_pdf(
    audit: &Value,
    out: Option<&str>,
    lang: &str,
) -> Result<Value, ToolError> {
    let brief = match audit.as_str() {
        Some(path) => audit_brief(path, AUDIT_PROBLEMS, None),
        None => document_brief(audit, "audit", AUDIT_PROBLEMS, None),
    }
    .map(Value::Object)
    .map_err(fail)?;
    let site = brief["scan"]["site"].as_str().unwrap_or_default();
    let host = site.split('/').nth(2).unwrap_or("site").replace(':', "-");
    let findings = brief["findings"]["total"].clone();
    let checked = brief["scan"]["pages"].clone();
    let out = out.map_or_else(|| format!("audit-{host}.pdf"), str::to_owned);
    let mut result = report_deck(&json!({
        "template": "site-audit", "data": brief, "lang": lang, "out": out,
    }))?;
    if result["ok"] == json!(true) {
        result["slides"] = result["pages"].take();
        result["pages"] = checked;
        result["findings"] = findings;
        result["bytes"] = json!(std::fs::metadata(&out).map_or(0, |file| file.len()));
    }
    Ok(result)
}

pub fn report_deck(args: &Value) -> Result<Value, ToolError> {
    let args = kwargs(args);
    if opt_bool(&args, "list").unwrap_or(false) {
        let templates: Vec<Value> = templates::TEMPLATES
            .iter()
            .map(|t| json!({"template": t.id, "question": t.question, "reader": t.reader, "data_from": t.input}))
            .collect();
        return Ok(json!({"ok": true, "templates": templates, "deck_schema": deck::SCHEMA}));
    }
    let lang =
        templates::ReportLang::parse(opt_str(&args, "lang").unwrap_or("en")).map_err(fail)?;
    let brand = load_brand(opt(&args, "brand")).map_err(fail)?;
    let out = PathBuf::from(need_str(&args, "out", "report-deck", &ACCEPTED)?);
    let format = out
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .filter(|e| ["pdf", "html", "json"].contains(&e.as_str()))
        .ok_or_else(|| fail("out must end with .pdf, .html or .json"))?;

    let mut slides = match document(&args, "deck")? {
        Some(slides) => slides,
        None => {
            let id = need_str(&args, "template", "report-deck", &ACCEPTED)?;
            let data = match (
                document(&args, "data")?.map(brief_of).transpose()?,
                templates::TEMPLATES.iter().find(|t| t.id == id),
            ) {
                (Some(data), _) => data,
                (None, Some(template)) => gather(template, &args)?,
                // The builder names the known templates.
                (None, None) => Value::Null,
            };
            templates::build(id, &data, lang).map_err(fail)?
        }
    };
    for key in ["title", "site"] {
        if let Some(text) = opt_str(&args, key) {
            slides[key] = json!(text);
        }
    }
    if let Some(period) = opt_str(&args, "period") {
        slides["period"]["label"] = json!(period);
    }
    let html = deck::render_html(&slides, &brand).map_err(fail)?;
    let pages = html.matches("<section class=\"page\"").count();

    let parent = spiderhead_core::filesystem::parent_dir(&out);
    std::fs::create_dir_all(parent).map_err(|e| fail(format!("{}: {e}", parent.display())))?;
    let write = |path: &Path, text: &str| {
        std::fs::write(path, text).map_err(|e| fail(format!("{}: {e}", path.display())))
    };
    let shown = |path: &Path| {
        std::path::absolute(path)
            .unwrap_or_else(|_| path.to_path_buf())
            .display()
            .to_string()
    };
    match format.as_str() {
        "json" => write(&out, &serde_json::to_string_pretty(&slides).map_err(fail)?)?,
        "html" => write(&out, &html)?,
        _ => {
            let page = out.with_extension("html");
            write(&page, &html)?;
            let printed =
                chromium_pdf::print_to_pdf(&page, &out, None, chromium_pdf::DEFAULT_TIMEOUT);
            if printed["status"] != json!("ok") {
                return Ok(json!({
                    "ok": false,
                    "error": format!("the PDF was not printed: {}",
                        printed["reason"].as_str().unwrap_or("the browser gave no reason")),
                    "html": shown(&page),
                    "next": "open the HTML file in any browser and print it to PDF",
                }));
            }
            let _ = std::fs::remove_file(&page);
        }
    }
    Ok(json!({"ok": true, "path": shown(&out), "format": format, "pages": pages}))
}
