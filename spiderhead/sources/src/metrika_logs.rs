//! Metrika Logs API export: evaluate, create (or reuse), poll, download every part
//! into one local file, then clean the request so it stops using the quota.
//!
//! The transport hands back one response body at a time, so at most one part is in
//! memory; parts are written to the output file as they arrive and never accumulated.

use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::http::Transport;
use crate::metrika::{MetrikaClient, MetrikaEnv, MetrikaError, MetrikaFail};

/// Default visit fields.
pub const DEFAULT_VISIT_FIELDS: [&str; 5] = [
    "ym:s:clientID",
    "ym:s:visitID",
    "ym:s:dateTime",
    "ym:s:startURL",
    "ym:s:lastTrafficSource",
];
/// Default hit fields.
pub const DEFAULT_HIT_FIELDS: [&str; 5] = [
    "ym:pv:clientID",
    "ym:pv:watchID",
    "ym:pv:dateTime",
    "ym:pv:URL",
    "ym:pv:referer",
];

/// Pause before the first status poll, doubled each time up to [`POLL_CEILING`].
pub const POLL_START: f64 = 2.0;
/// Longest pause between two polls.
pub const POLL_CEILING: f64 = 30.0;
/// Polls before giving up and leaving the request in place for a later rerun.
pub const POLL_LIMIT: usize = 90;

/// Why an export stopped.
#[derive(Debug)]
pub enum LogsFail {
    /// The request cannot or should not proceed; the text says why.
    Refused(String),
    /// A client or API failure.
    Metrika(MetrikaFail),
}

impl From<MetrikaFail> for LogsFail {
    fn from(error: MetrikaFail) -> Self {
        LogsFail::Metrika(error)
    }
}

fn refuse(message: impl Into<String>) -> LogsFail {
    LogsFail::Refused(message.into())
}

fn io_fail(path: &Path, error: std::io::Error) -> LogsFail {
    refuse(format!("{}: {error}", path.display()))
}

/// One export request.
#[derive(Debug, Clone)]
pub struct LogsRequest<'a> {
    /// Counter id.
    pub counter: &'a Value,
    /// `visits` or `hits`.
    pub source: &'a str,
    /// First day, `YYYY-MM-DD`.
    pub date1: &'a str,
    /// Last day, `YYYY-MM-DD`.
    pub date2: &'a str,
    /// Field names; empty selects the source default.
    pub fields: Vec<String>,
    /// New TSV (any extension) or CSV (`.csv`) file; never overwritten.
    pub out: &'a Path,
}

/// What an export produced.
#[derive(Debug)]
pub struct LogsOutcome {
    /// Metrika request id.
    pub request_id: Value,
    /// Data rows written, header excluded.
    pub rows: u64,
    /// Parts downloaded.
    pub parts: usize,
    /// Bytes written to the file.
    pub bytes: u64,
    /// `tsv` or `csv`.
    pub format: &'static str,
    /// An existing identical request was reused instead of creating one.
    pub reused: bool,
    /// The request was cleaned after the download.
    pub cleaned: bool,
    /// Why cleaning failed, when it did; the file is complete regardless.
    pub clean_error: Option<String>,
    /// Final fields used.
    pub fields: Vec<String>,
}

fn valid_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(i, b)| match i {
            4 | 7 => *b == b'-',
            _ => b.is_ascii_digit(),
        })
}

/// Fields for a source, defaults applied, with the prefix checked so a typo fails here
/// rather than as an opaque API error.
pub fn resolve_fields(source: &str, fields: &[String]) -> Result<Vec<String>, String> {
    let (prefix, defaults): (&str, &[&str]) = match source {
        "visits" => ("ym:s:", &DEFAULT_VISIT_FIELDS),
        "hits" => ("ym:pv:", &DEFAULT_HIT_FIELDS),
        other => return Err(format!("source must be visits or hits, got {other:?}")),
    };
    let fields: Vec<String> = fields
        .iter()
        .map(|f| f.trim().to_owned())
        .filter(|f| !f.is_empty())
        .collect();
    if fields.is_empty() {
        return Ok(defaults.iter().map(|f| (*f).to_owned()).collect());
    }
    if let Some(bad) = fields.iter().find(|f| !f.starts_with(prefix)) {
        return Err(format!(
            "field {bad:?} does not belong to source {source}; {source} fields start with {prefix}"
        ));
    }
    Ok(fields)
}

/// The API's reason when it says an export is not possible.
fn evaluation_refusal(evaluation: &Value) -> Option<String> {
    if evaluation.get("possible").and_then(Value::as_bool) != Some(false) {
        return None;
    }
    let mut message = String::from("Metrika Logs API cannot build this export");
    for key in ["reason", "message", "error"] {
        if let Some(text) = evaluation.get(key).and_then(Value::as_str) {
            message.push_str(": ");
            message.push_str(text);
            break;
        }
    }
    if let Some(days) = evaluation.get("max_possible_day_quantity") {
        message.push_str(&format!(
            "; the largest period it allows for these fields is {days} day(s), narrow the dates or drop fields"
        ));
    }
    if let Some(size) = evaluation.get("log_request_sum_max_size") {
        message.push_str(&format!(" (size limit {size})"));
    }
    Some(message)
}

fn status_of(request: &Value) -> &str {
    request.get("status").and_then(Value::as_str).unwrap_or("")
}

/// An existing request for exactly this export that is still usable.
fn matching(existing: &Value, req: &LogsRequest<'_>, fields: &[String]) -> Option<Value> {
    existing.as_array()?.iter().find_map(|item| {
        let same = item.get("source").and_then(Value::as_str) == Some(req.source)
            && item.get("date1").and_then(Value::as_str) == Some(req.date1)
            && item.get("date2").and_then(Value::as_str) == Some(req.date2)
            && item
                .get("fields")
                .and_then(Value::as_array)
                .is_some_and(|f| {
                    f.iter()
                        .filter_map(Value::as_str)
                        .eq(fields.iter().map(String::as_str))
                });
        (same && matches!(status_of(item), "created" | "processed")).then(|| item.clone())
    })
}

fn quota_refusal(error: &MetrikaError, existing: &Value) -> Option<LogsFail> {
    let text = error.message.to_lowercase();
    if error.status != 429 && !text.contains("quota") && !text.contains("limit") {
        return None;
    }
    let listed: Vec<String> = existing
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    format!(
                        "{} ({})",
                        item.get("request_id")
                            .map(crate::metrika::py_str)
                            .unwrap_or_default(),
                        status_of(item)
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    Some(refuse(format!(
        "Metrika refused a new Logs API request ({}); the counter already holds requests [{}]. \
         Clean finished ones in Metrika (or rerun with the dates and fields of one of them to reuse it); \
         other people's requests are left untouched",
        error.message,
        listed.join(", ")
    )))
}

/// Write one part's rows. TSV is copied through; CSV is re-quoted. The header line is
/// written only for part 0. Returns `(data rows, bytes)`.
fn write_part(
    sink: &mut BufWriter<File>,
    text: &str,
    first: bool,
    csv: bool,
) -> std::io::Result<(u64, u64)> {
    let mut rows = 0u64;
    let mut bytes = 0u64;
    let mut lines = text.split('\n').peekable();
    let mut header = true;
    while let Some(line) = lines.next() {
        // A trailing newline leaves one empty tail; a blank line carries no row.
        if line.is_empty() && lines.peek().is_none() {
            break;
        }
        let line = line.strip_suffix('\r').unwrap_or(line);
        if header {
            header = false;
            if !first {
                continue;
            }
        } else {
            rows += 1;
        }
        let out = if csv {
            line.split('\t').map(csv_cell).collect::<Vec<_>>().join(",")
        } else {
            line.to_owned()
        };
        sink.write_all(out.as_bytes())?;
        sink.write_all(b"\n")?;
        bytes += out.len() as u64 + 1;
    }
    Ok((rows, bytes))
}

fn csv_cell(cell: &str) -> String {
    if cell.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", cell.replace('"', "\"\""))
    } else {
        cell.to_owned()
    }
}

fn part_file(out: &Path) -> PathBuf {
    let mut name = out.file_name().unwrap_or_default().to_os_string();
    name.push(".partial");
    out.with_file_name(name)
}

/// Run one export end to end.
pub async fn export_logs<T: Transport>(
    env: &MetrikaEnv<'_, T>,
    client: &MetrikaClient<'_, T>,
    req: &LogsRequest<'_>,
) -> Result<LogsOutcome, LogsFail> {
    let fields = resolve_fields(req.source, &req.fields).map_err(refuse)?;
    for (label, date) in [("date1", req.date1), ("date2", req.date2)] {
        if !valid_date(date) {
            return Err(refuse(format!("{label} must be YYYY-MM-DD, got {date:?}")));
        }
    }
    if req.date1 > req.date2 {
        return Err(refuse("date1 is after date2"));
    }
    if req.out.exists() {
        return Err(refuse(format!(
            "{} already exists; Logs exports never overwrite a file",
            req.out.display()
        )));
    }
    let partial = part_file(req.out);
    if partial.exists() {
        return Err(refuse(format!(
            "{} is left over from an earlier run; remove it first",
            partial.display()
        )));
    }
    let csv = req
        .out
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("csv"));

    let field_list = json!(fields);
    let counter = req.counter;

    // 1. Evaluate: refuse with the API's reason before spending a request slot.
    let evaluation = client
        .evaluate_log_request(counter, req.source, req.date1, req.date2, &field_list)
        .await?;
    if let Some(reason) = evaluation_refusal(&evaluation) {
        return Err(refuse(reason));
    }

    // 2. Reuse an identical request, else create one.
    let existing = client.log_requests(counter).await?;
    let (mut request, reused) = match matching(&existing, req, &fields) {
        Some(found) => (found, true),
        None => match client
            .create_log_request(counter, req.source, req.date1, req.date2, &field_list)
            .await
        {
            Ok(created) => (created, false),
            Err(MetrikaFail::Metrika(error)) => {
                return Err(quota_refusal(&error, &existing)
                    .unwrap_or(LogsFail::Metrika(MetrikaFail::Metrika(error))));
            }
            Err(other) => return Err(other.into()),
        },
    };
    let request_id = request.get("request_id").cloned().unwrap_or(Value::Null);
    if request_id.is_null() {
        return Err(refuse(
            "Metrika created a request but returned no request_id",
        ));
    }

    // From here the request occupies a quota slot: drop it again if we made it and fail.
    let result = download(env, client, req, &mut request, &request_id, &partial, csv).await;
    let (rows, parts, bytes) = match result {
        Ok(done) => done,
        Err(error) => {
            let _ = fs::remove_file(&partial);
            // A request we created and cannot finish would leak a slot; a reused or merely
            // slow one is kept so a rerun can pick it up.
            let keep = reused || matches!(&error, LogsFail::Refused(m) if m.contains("still"));
            if !keep {
                let _ = client.clean_log_request(counter, &request_id).await;
            }
            return Err(error);
        }
    };
    fs::rename(&partial, req.out).map_err(|e| io_fail(req.out, e))?;

    // 3. Clean: the file is complete, so a failed clean is reported, not fatal.
    let (cleaned, clean_error) = match client.clean_log_request(counter, &request_id).await {
        Ok(_) => (true, None),
        Err(error) => (false, Some(error.to_string())),
    };
    Ok(LogsOutcome {
        request_id,
        rows,
        parts,
        bytes,
        format: if csv { "csv" } else { "tsv" },
        reused,
        cleaned,
        clean_error,
        fields,
    })
}

/// Poll until processed, then stream every part into `partial`.
async fn download<T: Transport>(
    env: &MetrikaEnv<'_, T>,
    client: &MetrikaClient<'_, T>,
    req: &LogsRequest<'_>,
    request: &mut Value,
    request_id: &Value,
    partial: &Path,
    csv: bool,
) -> Result<(u64, usize, u64), LogsFail> {
    let mut pause = POLL_START;
    let mut polls = 0usize;
    loop {
        match status_of(request) {
            "processed" => break,
            "created" | "processing" | "" => {}
            other => {
                return Err(refuse(format!(
                    "Metrika request {} ended with status {other}",
                    crate::metrika::py_str(request_id)
                )));
            }
        }
        if polls >= POLL_LIMIT {
            return Err(refuse(format!(
                "Metrika request {} is still processing after {polls} checks; it was kept, rerun the same command to resume",
                crate::metrika::py_str(request_id)
            )));
        }
        polls += 1;
        env.sleeper.pause(pause).await;
        pause = (pause * 2.0).min(POLL_CEILING);
        *request = client.log_request(req.counter, request_id).await?;
    }

    let parts = request
        .get("parts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if parts.is_empty() {
        return Err(refuse(
            "Metrika reports the request processed but lists no parts",
        ));
    }
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(partial)
        .map_err(|e| io_fail(partial, e))?;
    let mut sink = BufWriter::new(file);
    let (mut rows, mut bytes) = (0u64, 0u64);
    for (index, part) in parts.iter().enumerate() {
        let number = part.get("part_number").cloned().unwrap_or(json!(index));
        let text = client
            .download_log_part(req.counter, request_id, &number)
            .await?;
        let (r, b) =
            write_part(&mut sink, &text, index == 0, csv).map_err(|e| io_fail(partial, e))?;
        rows += r;
        bytes += b;
    }
    sink.flush().map_err(|e| io_fail(partial, e))?;
    Ok((rows, parts.len(), bytes))
}
