//! `mark-google` / `marks-google`: a working status for Google phrases, the
//! same vocabulary as the Yandex `phrases.status` (`new`, `kept`, `review`,
//! `dropped`, `dead`), plus the label, target page, priority and volume state
//! a reviewer assigns. Marks live in `g_marks`; provider rows stay untouched.
//! `dropped` and `dead` phrases leave clustering, the workbook and `v_g_work`.

use std::path::Path;

use rusqlite::params;
use serde_json::{json, Map, Value};

use super::gnorm;
use crate::fmt::dumps;
use crate::store::{zulu_seconds, Store};
use crate::Error;

pub const STATUSES: [&str; 5] = ["new", "kept", "review", "dropped", "dead"];
pub const VOLUME_STATES: [&str; 4] = ["", "ok", "hidden", "no_data"];

/// Fields a mark row may carry besides the phrase and its scope.
const TEXT_FIELDS: [&str; 6] = ["label", "reason", "stage", "intent", "page", "volume_state"];

fn text(row: &Map<String, Value>, key: &str) -> String {
    match row.get(key) {
        Some(Value::String(s)) => s.trim().to_owned(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// Read a CSV or TSV (by extension) into JSON rows keyed by header.
fn read_rows(file: &Path) -> Result<Vec<Value>, Error> {
    let raw =
        std::fs::read_to_string(file).map_err(|e| Error::Io(format!("{e}: {}", file.display())))?;
    let tsv = file
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("tsv"));
    let mut rdr = csv::ReaderBuilder::new()
        .flexible(true)
        .delimiter(if tsv { b'\t' } else { b',' })
        .from_reader(raw.trim_start_matches('\u{feff}').as_bytes());
    let headers: Vec<String> = rdr
        .headers()
        .map_err(|e| Error::Config(format!("marks: {e}")))?
        .iter()
        .map(|h| h.trim().to_owned())
        .collect();
    let mut out = Vec::new();
    for rec in rdr.records() {
        let rec = rec.map_err(|e| Error::Config(format!("marks: {e}")))?;
        let mut row = Map::new();
        for (i, h) in headers.iter().enumerate() {
            row.insert(h.clone(), json!(rec.get(i).unwrap_or("").trim()));
        }
        out.push(Value::Object(row));
    }
    Ok(out)
}

/// Apply marks from a file or from JSON rows. Each row names a phrase
/// (`phrase`, `keyword` or `norm`), its `language` and optional `location`
/// (missing or 0: every location of that language) and a required `status`.
/// Empty optional fields keep the stored value. Phrases absent from
/// `g_phrases` are reported, not created. One audit record per run.
pub fn mark_google(
    store: &Store,
    file: Option<&Path>,
    rows: Option<&[Value]>,
    dry_run: bool,
) -> Result<Value, Error> {
    super::ensure_schema(&store.conn)?;
    let rows: Vec<Value> = match (file, rows) {
        (Some(f), _) => read_rows(f)?,
        (None, Some(r)) => r.to_vec(),
        (None, None) => return Err(Error::Config("mark-google requires --file or rows".into())),
    };
    let now = zulu_seconds();
    let tx = store.conn.unchecked_transaction().map_err(Error::Db)?;
    let (mut applied, mut matched) = (0i64, 0i64);
    let mut unknown: Vec<String> = Vec::new();
    let mut unknown_n = 0i64;
    let mut by_status: Map<String, Value> = Map::new();
    for (i, row) in rows.iter().enumerate() {
        let Some(row) = row.as_object() else {
            return Err(Error::Config(format!("mark row {i}: not an object")));
        };
        let phrase = ["phrase", "keyword", "norm"]
            .iter()
            .map(|k| text(row, k))
            .find(|s| !s.is_empty())
            .unwrap_or_default();
        if phrase.is_empty() {
            continue;
        }
        let norm = gnorm(&phrase);
        let language = text(row, "language");
        let status = text(row, "status");
        if !STATUSES.contains(&status.as_str()) {
            return Err(Error::Config(format!(
                "mark row {i} ({phrase}): status must be one of {}",
                STATUSES.join(", ")
            )));
        }
        let fields: Vec<String> = TEXT_FIELDS.iter().map(|k| text(row, k)).collect();
        if !VOLUME_STATES.contains(&fields[5].as_str()) {
            return Err(Error::Config(format!(
                "mark row {i} ({phrase}): volume_state must be ok, hidden or no_data"
            )));
        }
        let priority = text(row, "priority");
        let priority: Option<i64> = if priority.is_empty() {
            None
        } else {
            match priority.parse::<i64>() {
                Ok(p) if (0..=3).contains(&p) => Some(p),
                _ => {
                    return Err(Error::Config(format!(
                        "mark row {i} ({phrase}): priority must be 0..3"
                    )))
                }
            }
        };
        let location: i64 = text(row, "location").parse().unwrap_or(0);
        let mut stmt = tx
            .prepare_cached(
                "SELECT DISTINCT location_code FROM g_phrases WHERE norm=?1 AND language=?2 \
                 AND (?3=0 OR location_code=?3)",
            )
            .map_err(Error::Db)?;
        let locs: Vec<i64> = stmt
            .query_map(params![norm, language, location], |r| r.get(0))
            .map_err(Error::Db)?
            .collect::<Result<_, _>>()
            .map_err(Error::Db)?;
        if locs.is_empty() {
            unknown_n += 1;
            if unknown.len() < 20 {
                unknown.push(format!("{language}:{phrase}"));
            }
            continue;
        }
        matched += 1;
        *by_status.entry(status.clone()).or_insert(json!(0)) =
            json!(by_status.get(&status).and_then(Value::as_i64).unwrap_or(0) + 1);
        for loc in locs {
            tx.execute(
                "INSERT INTO g_marks(norm,language,location_code,status,label,reason,stage,intent,page,\
                 volume_state,priority,updated_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,COALESCE(?11,0),?12) \
                 ON CONFLICT(norm,language,location_code) DO UPDATE SET status=excluded.status, \
                 label=CASE WHEN ?5<>'' THEN ?5 ELSE label END, \
                 reason=CASE WHEN ?6<>'' THEN ?6 ELSE reason END, \
                 stage=CASE WHEN ?7<>'' THEN ?7 ELSE stage END, \
                 intent=CASE WHEN ?8<>'' THEN ?8 ELSE intent END, \
                 page=CASE WHEN ?9<>'' THEN ?9 ELSE page END, \
                 volume_state=CASE WHEN ?10<>'' THEN ?10 ELSE volume_state END, \
                 priority=COALESCE(?11,priority), updated_at=?12",
                params![
                    norm, language, loc, status, fields[0], fields[1], fields[2], fields[3],
                    fields[4], fields[5], priority, now
                ],
            )
            .map_err(Error::Db)?;
            applied += 1;
        }
    }
    let summary = json!({
        "rows": rows.len(),
        "matched": matched,
        "applied": applied,
        "unknown": unknown_n,
        "by_status": by_status,
    });
    if dry_run {
        tx.rollback().map_err(Error::Db)?;
    } else {
        tx.execute(
            "INSERT INTO semantic_audit(at,action,entity,after_json,evidence_json) VALUES(?,?,?,?,?)",
            params![
                now,
                "mark_google",
                "g_marks",
                dumps(&summary),
                dumps(&json!({"file": file.map(|f| f.display().to_string())})),
            ],
        )
        .map_err(Error::Db)?;
        tx.commit().map_err(Error::Db)?;
    }
    Ok(json!({
        "contract": "spiderhead.semantics.operation.v1",
        "stage": "mark-google",
        "dry_run": dry_run,
        "rows": rows.len(),
        "matched": matched,
        "applied": applied,
        "unknown": unknown_n,
        "unknown_sample": unknown,
        "by_status": by_status,
    }))
}

/// Filters for `marks-google`.
#[derive(Default)]
pub struct MarkFilter<'a> {
    pub language: Option<&'a str>,
    pub location: Option<i64>,
    pub status: Option<&'a str>,
    pub page: Option<&'a str>,
    pub offset: i64,
    pub limit: i64,
}

fn grouped(conn: &rusqlite::Connection, col: &str, filter: &MarkFilter) -> Result<Value, Error> {
    let sql = format!(
        "SELECT {col}, COUNT(*), COALESCE(SUM(volume),0) FROM v_g_marked \
         WHERE (?1 IS NULL OR language=?1) AND (?2 IS NULL OR location_code=?2) \
         GROUP BY 1 ORDER BY 2 DESC"
    );
    let mut stmt = conn.prepare(&sql).map_err(Error::Db)?;
    let rows = stmt
        .query_map(params![filter.language, filter.location], |r| {
            Ok(
                json!({"value": r.get::<_, String>(0)?, "phrases": r.get::<_, i64>(1)?,
                      "volume": r.get::<_, i64>(2)?}),
            )
        })
        .map_err(Error::Db)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(Error::Db)?;
    Ok(Value::Array(rows))
}

/// Counts by status, label and volume state, the pages with the most kept
/// demand, and one page of marked phrases (largest volume first).
pub fn marks_google(store: &Store, filter: &MarkFilter) -> Result<Value, Error> {
    let conn = &store.conn;
    let has: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name='v_g_marked'",
            [],
            |r| r.get(0),
        )
        .map_err(Error::Db)?;
    if has == 0 {
        return Ok(
            json!({"contract": "spiderhead.semantics.read.v1", "stage": "marks-google",
            "by_status": [], "by_label": [], "by_volume_state": [], "pages": [],
            "total": 0, "offset": 0, "items": [], "next_offset": null}),
        );
    }
    let (offset, limit) = (
        filter.offset.max(0),
        if filter.limit > 0 {
            filter.limit.min(1000)
        } else {
            50
        },
    );
    let mut pages_stmt = conn
        .prepare(
            "SELECT page, COUNT(*), COALESCE(SUM(volume),0), MAX(priority) FROM v_g_marked \
             WHERE status='kept' AND page<>'' AND (?1 IS NULL OR language=?1) \
             AND (?2 IS NULL OR location_code=?2) GROUP BY 1 ORDER BY 3 DESC LIMIT 100",
        )
        .map_err(Error::Db)?;
    let pages = pages_stmt
        .query_map(params![filter.language, filter.location], |r| {
            Ok(
                json!({"page": r.get::<_, String>(0)?, "phrases": r.get::<_, i64>(1)?,
                      "volume": r.get::<_, i64>(2)?, "priority": r.get::<_, i64>(3)?}),
            )
        })
        .map_err(Error::Db)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(Error::Db)?;
    let where_ = "(?1 IS NULL OR language=?1) AND (?2 IS NULL OR location_code=?2) \
                  AND (?3 IS NULL OR status=?3) AND (?4 IS NULL OR page=?4)";
    let total: i64 = conn
        .query_row(
            &format!("SELECT COUNT(*) FROM v_g_marked WHERE {where_}"),
            params![filter.language, filter.location, filter.status, filter.page],
            |r| r.get(0),
        )
        .map_err(Error::Db)?;
    let mut stmt = conn
        .prepare(&format!(
            "SELECT keyword, language, location_code, volume, volume_state, status, label, page, \
             priority, intent, reason, stage FROM v_g_marked WHERE {where_} \
             ORDER BY volume DESC NULLS LAST, keyword LIMIT ?5 OFFSET ?6"
        ))
        .map_err(Error::Db)?;
    let items = stmt
        .query_map(
            params![
                filter.language,
                filter.location,
                filter.status,
                filter.page,
                limit,
                offset
            ],
            |r| {
                Ok(json!({
                    "phrase": r.get::<_, Option<String>>(0)?,
                    "language": r.get::<_, String>(1)?,
                    "location_code": r.get::<_, i64>(2)?,
                    "volume": r.get::<_, Option<i64>>(3)?,
                    "volume_state": r.get::<_, String>(4)?,
                    "status": r.get::<_, String>(5)?,
                    "label": r.get::<_, String>(6)?,
                    "page": r.get::<_, String>(7)?,
                    "priority": r.get::<_, i64>(8)?,
                    "intent": r.get::<_, String>(9)?,
                    "reason": r.get::<_, String>(10)?,
                    "stage": r.get::<_, String>(11)?,
                }))
            },
        )
        .map_err(Error::Db)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(Error::Db)?;
    let next = offset + items.len() as i64;
    Ok(json!({
        "contract": "spiderhead.semantics.read.v1",
        "stage": "marks-google",
        "by_status": grouped(conn, "status", filter)?,
        "by_label": grouped(conn, "label", filter)?,
        "by_volume_state": grouped(conn, "volume_state", filter)?,
        "pages": pages,
        "total": total,
        "offset": offset,
        "items": items,
        "next_offset": if next < total { json!(next) } else { Value::Null },
    }))
}
