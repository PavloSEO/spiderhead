//! `scan_pages`: one row per retained page with its on-page SEO fields —
//! title, description, H1–H6, heading outline, canonical, robots — plus
//! optional custom extraction-rule columns, read offline from a saved scan.

use std::path::{Path, PathBuf};

use rusqlite::params_from_iter;
use serde_json::{json, Map, Value};
use spiderhead_parse::models::ParsedPage;
use spiderhead_store::scan_export::{publish_files, write_xlsx, Selection, Writer};

use super::{failed, need_str, opt, opt_str};
use crate::error::ToolError;

const COMMAND: &str = "scan-pages";
const ACCEPTED: [&str; 9] = [
    "input_path",
    "fields",
    "rules",
    "url",
    "representation",
    "limit",
    "offset",
    "out",
    "format",
];

/// Every field a row can carry, in output order.
pub const FIELDS: &[&str] = &[
    "url",
    "status_code",
    "title",
    "title_length",
    "description",
    "description_length",
    "description_count",
    "h1",
    "h1_count",
    "h2",
    "h2_count",
    "h3",
    "h4",
    "h5",
    "h6",
    "headings_outline",
    "canonical",
    "robots",
    "lang",
    "word_count",
    "og_title",
    "og_description",
];

/// Fields returned when `fields` is not given.
pub const DEFAULT_FIELDS: &[&str] = &[
    "url",
    "status_code",
    "title",
    "title_length",
    "description",
    "description_length",
    "h1",
    "h1_count",
    "h2",
    "h3",
    "headings_outline",
    "canonical",
    "robots",
    "word_count",
];

const SEP: &str = " | ";

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::Failed(message.into())
}

fn parse_fields(args: &Map<String, Value>) -> Result<Vec<String>, ToolError> {
    let names: Vec<String> = match opt(args, "fields") {
        None | Some(Value::Null) => {
            return Ok(DEFAULT_FIELDS.iter().map(|s| s.to_string()).collect())
        }
        Some(Value::String(text)) => text
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| invalid("fields must be strings"))
            })
            .collect::<Result<_, _>>()?,
        Some(_) => return Err(invalid("fields must be a list or a comma-separated string")),
    };
    if names.is_empty() {
        return Err(invalid("fields must name at least one field"));
    }
    if let Some(bad) = names.iter().find(|n| !FIELDS.contains(&n.as_str())) {
        return Err(invalid(format!(
            "unknown field {bad}; available: {}",
            FIELDS.join(", ")
        )));
    }
    Ok(names)
}

fn heading<'a>(page: &'a ParsedPage, level: &str) -> &'a [String] {
    page.headings.get(level).map_or(&[], Vec::as_slice)
}

/// Empty text is "no value", so CSV shows an empty cell rather than an empty-string marker.
fn joined(text: String) -> Value {
    if text.is_empty() {
        Value::Null
    } else {
        json!(text)
    }
}

fn chars(text: &Option<String>) -> Value {
    text.as_ref()
        .map_or(Value::Null, |t| json!(t.chars().count()))
}

fn field(page: &ParsedPage, url: &str, status: Option<i64>, name: &str) -> Value {
    match name {
        "url" => json!(url),
        "status_code" => status.map_or(Value::Null, |s| json!(s)),
        "title" => json!(page.title),
        "title_length" => chars(&page.title),
        "description" => json!(page.meta_description),
        "description_length" => chars(&page.meta_description),
        "description_count" => json!(page.meta_description_count),
        "h1" => json!(heading(page, "h1").first()),
        "h1_count" => json!(heading(page, "h1").len()),
        "h2_count" => json!(heading(page, "h2").len()),
        "h2" | "h3" | "h4" | "h5" | "h6" => joined(heading(page, name).join(SEP)),
        "headings_outline" => joined(
            page.heading_outline
                .iter()
                .map(|h| {
                    format!(
                        "{}H{} {}",
                        "  ".repeat(h.level.saturating_sub(1) as usize),
                        h.level,
                        h.text
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        "canonical" => json!(page.canonical),
        "robots" => match &page.robots {
            Some(r) => json!(r),
            None if !page.robots_meta.is_empty() => json!(page.robots_meta.join(", ")),
            None => Value::Null,
        },
        "lang" => json!(page.html_lang.get("declared")),
        "word_count" => json!(page.word_count),
        "og_title" => json!(page.og.get("og:title")),
        "og_description" => json!(page.og.get("og:description")),
        _ => Value::Null,
    }
}

/// Custom rule results as `rule:<id>` cells; values are joined with ` | `.
fn rule_cells(result: &Value, row: &mut Map<String, Value>) {
    for rule in result["rules"].as_array().into_iter().flatten() {
        let id = rule["id"].as_str().unwrap_or_default();
        let cell = match &rule["value"] {
            Value::Array(items) => json!(items
                .iter()
                .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
                .collect::<Vec<_>>()
                .join(SEP)),
            Value::Null if rule["state"] != "complete" => json!(format!(
                "unavailable: {}",
                rule["reason"].as_str().unwrap_or("")
            )),
            other => other.clone(),
        };
        row.insert(format!("rule:{id}"), cell);
    }
}

/// A plain spreadsheet CSV: UTF-8 BOM, `;` separator, empty cell for no value.
/// Written to a sibling temp file, then hard-linked into place so an existing file is never replaced.
fn write_csv(out: &Path, columns: &[String], rows: &[Map<String, Value>]) -> Result<(), ToolError> {
    use std::io::Write;
    let io = |e: std::io::Error| invalid(format!("{}: {e}", out.display()));
    let temp = out.with_extension(format!("tmp-{}", std::process::id()));
    let result = (|| -> Result<(), ToolError> {
        let mut file = std::fs::File::create(&temp).map_err(io)?;
        file.write_all("\u{feff}".as_bytes()).map_err(io)?;
        let mut writer = csv::WriterBuilder::new().delimiter(b';').from_writer(file);
        let csv_error = |e: csv::Error| invalid(e.to_string());
        writer.write_record(columns).map_err(csv_error)?;
        for row in rows {
            writer
                .write_record(columns.iter().map(|c| match row.get(c) {
                    None | Some(Value::Null) => String::new(),
                    Some(Value::String(s)) => s.clone(),
                    Some(other) => other.to_string(),
                }))
                .map_err(csv_error)?;
        }
        let file = writer.into_inner().map_err(|e| invalid(e.to_string()))?;
        file.sync_all().map_err(io)?;
        std::fs::hard_link(&temp, out).map_err(io)
    })();
    let _ = std::fs::remove_file(&temp);
    result
}

/// One page row: the selected fields plus any `rule:<id>` cells.
fn build_row(
    url: &str,
    status: Option<i64>,
    html: Option<&str>,
    fields: &[String],
    rules: Option<&Value>,
    representation: &str,
) -> Result<Map<String, Value>, ToolError> {
    use spiderhead_parse::extraction_rules::evaluate;
    use spiderhead_parse::parser::parse_html;
    use spiderhead_parse::types::ParseOptions;

    let page = match html {
        Some(text) => Some(
            parse_html(text, url, &ParseOptions::default()).map_err(|e| invalid(e.to_string()))?,
        ),
        None => None,
    };
    let mut row = Map::new();
    for name in fields {
        let value = match (&page, name.as_str()) {
            (Some(page), _) => field(page, url, status, name),
            (None, "url") => json!(url),
            (None, "status_code") => status.map_or(Value::Null, |s| json!(s)),
            (None, _) => Value::Null,
        };
        row.insert(name.clone(), value);
    }
    if let Some(rules) = rules {
        let parsed = page
            .as_ref()
            .map(serde_json::to_value)
            .transpose()
            .map_err(|e| invalid(e.to_string()))?;
        let result = evaluate(html, parsed.as_ref(), rules, representation)
            .map_err(|e| invalid(e.to_string()))?;
        let result = serde_json::to_value(result).map_err(|e| invalid(e.to_string()))?;
        rule_cells(&result, &mut row);
    }
    Ok(row)
}

/// `scan_pages`: page table with on-page fields from one saved scan; no network.
pub fn scan_pages(args: &Value) -> Result<Value, ToolError> {
    use spiderhead_parse::extraction_rules::validate_rules;
    use spiderhead_store::bodies::read_document;
    use spiderhead_store::scan_artifact::open_scan;

    let args = super::kwargs(args);
    let input = need_str(&args, "input_path", COMMAND, &ACCEPTED)?;
    let fields = parse_fields(&args)?;
    let rules = opt(&args, "rules").filter(|v| !v.is_null());
    if let Some(rules) = rules {
        validate_rules(rules).map_err(|e| invalid(e.to_string()))?;
    }
    let representation = opt_str(&args, "representation").unwrap_or("static");
    if !["static", "rendered"].contains(&representation) {
        return Err(invalid("representation must be static or rendered"));
    }
    let out = match opt_str(&args, "out").map(PathBuf::from) {
        Some(path) if path.is_relative() => Some(
            std::env::current_dir()
                .map_err(|e| invalid(e.to_string()))?
                .join(path),
        ),
        other => other,
    };
    let (limit, offset) = if out.is_some() {
        (i64::MAX, 0)
    } else {
        let limit = opt(&args, "limit").map_or(Some(200), Value::as_i64);
        let offset = opt(&args, "offset").map_or(Some(0), Value::as_i64);
        match (limit, offset) {
            (Some(l), Some(o)) if (1..=1000).contains(&l) && o >= 0 => (l, o),
            _ => return Err(invalid("limit must be 1..1000 and offset non-negative")),
        }
    };

    let con = open_scan(Path::new(input), false, None).map_err(failed)?;
    let mut sql = "SELECT d.document_id, u.url, r.status_code FROM documents d \
                   JOIN urls u USING(url_id) \
                   LEFT JOIN responses r ON r.response_id = d.source_response_id \
                   WHERE d.representation = ?"
        .to_owned();
    let mut bound: Vec<rusqlite::types::Value> = vec![representation.to_owned().into()];
    if let Some(url) = opt_str(&args, "url") {
        sql.push_str(" AND u.url = ?");
        bound.push(url.to_owned().into());
    }
    let sql_error = |e: rusqlite::Error| invalid(e.to_string());
    let total: i64 = con
        .query_row(
            &sql.replacen("d.document_id, u.url, r.status_code", "COUNT(*)", 1),
            params_from_iter(bound.clone()),
            |r| r.get(0),
        )
        .map_err(sql_error)?;
    sql.push_str(" ORDER BY d.document_id LIMIT ? OFFSET ?");
    bound.push(limit.saturating_add(1).into());
    bound.push(offset.into());
    let docs: Vec<(i64, String, Option<i64>)> = con
        .prepare(&sql)
        .map_err(sql_error)?
        .query_map(params_from_iter(bound), |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .map_err(sql_error)?
        .collect::<Result<_, _>>()
        .map_err(sql_error)?;

    let mut columns = fields.clone();
    let mut rows: Vec<Map<String, Value>> = Vec::new();
    let mut unavailable = 0usize;
    let docs = &docs[..docs.len().min(limit.min(usize::MAX as i64) as usize)];
    let workers = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(16);
    // Bodies are read on this thread (the connection is not Sync); parsing,
    // the expensive part, runs across `workers` threads one batch at a time.
    for batch in docs.chunks(workers * 32) {
        let mut inputs = Vec::with_capacity(batch.len());
        for (document_id, url, status) in batch {
            let html = match read_document(&con, *document_id, 8 * 1024 * 1024) {
                Ok(text) => Some(text),
                Err(spiderhead_store::error::StoreError::ScanError(_)) => None,
                Err(other) => return Err(failed(other)),
            };
            inputs.push((url.as_str(), *status, html));
        }
        let size = inputs.len().div_ceil(workers).max(1);
        let built: Vec<Result<Map<String, Value>, ToolError>> = std::thread::scope(|scope| {
            let handles: Vec<_> = inputs
                .chunks(size)
                .map(|part| {
                    let fields = &fields;
                    scope.spawn(move || {
                        part.iter()
                            .map(|(url, status, html)| {
                                build_row(
                                    url,
                                    *status,
                                    html.as_deref(),
                                    fields,
                                    rules,
                                    representation,
                                )
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            handles
                .into_iter()
                .flat_map(|h| {
                    h.join()
                        .unwrap_or_else(|_| vec![Err(invalid("page worker panicked"))])
                })
                .collect()
        });
        for (row, (_, _, html)) in built.into_iter().zip(&inputs) {
            let row = row?;
            if html.is_none() {
                unavailable += 1;
            }
            for key in row.keys() {
                if !columns.contains(key) {
                    columns.push(key.clone());
                }
            }
            rows.push(row);
        }
    }
    let base = json!({
        "ok": true,
        "format": "spiderhead.scan-pages.v1",
        "representation": representation,
        "columns": columns,
        "total": total,
        "body_unavailable": unavailable,
        "scope": "retained page bodies only; no network or scan mutation",
    });

    let Some(out) = out else {
        let has_more = docs.len() as i64 > limit;
        let mut answer = base;
        answer["rows"] = json!(rows);
        answer["offset"] = json!(offset);
        answer["returned"] = json!(rows.len());
        answer["next_offset"] = if has_more {
            json!(offset + rows.len() as i64)
        } else {
            Value::Null
        };
        return Ok(answer);
    };

    let fmt = match opt_str(&args, "format") {
        Some(f) => f.to_owned(),
        None => out
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_else(|| "csv".into()),
    };
    if !["csv", "xlsx"].contains(&fmt.as_str()) {
        return Err(invalid("format must be csv or xlsx"));
    }
    if out.exists() {
        return Err(invalid(format!(
            "refusing to overwrite existing {}",
            out.display()
        )));
    }
    let written = rows.len();
    if fmt == "csv" {
        write_csv(&out, &columns, &rows)?;
    } else {
        let make = || -> spiderhead_store::scan_export::RecordStream<'_> {
            Box::new(rows.iter().cloned().map(Ok))
        };
        let writer: Writer<'_> = Box::new(|target, owned| {
            write_xlsx(
                target,
                &base,
                vec![Selection {
                    name: "pages".into(),
                    fields: columns.clone(),
                    stream: make(),
                }],
                owned,
            )
        });
        let mut files = indexmap::IndexMap::new();
        files.insert(fmt.clone(), out.clone());
        publish_files(&files, vec![(fmt.clone(), writer)]).map_err(failed)?;
    }
    let mut answer = base.clone();
    answer["file"] = json!(out.to_string_lossy());
    answer["fmt"] = json!(fmt);
    answer["rows"] = json!(written);
    Ok(answer)
}
