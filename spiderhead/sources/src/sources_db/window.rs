//! The retained reporting window the audit joins to a crawl: per-page totals of the last
//! 28 synced days of one source and resource.

use std::path::Path;

use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use super::periods::{available_end, date_iso, day_iso};
use super::{connect, invalid, SourcesError};

/// Days of one window.
const WINDOW_DAYS: i64 = 28;
/// A window that ended longer ago than this describes another state of the site.
const MAX_AGE_DAYS: i64 = 28;

/// Per-page rows of the window that ends on the last synced day, with its coverage.
///
/// Search Console rows are synced by query, and Google leaves rare queries out of such rows,
/// so a page without a row may still have had impressions: `thresholded` records that.
pub fn page_window(
    path: &Path,
    source: &str,
    resource: &str,
    max_rows: i64,
    now: Option<i64>,
) -> Result<Value, SourcesError> {
    let select = match source {
        "gsc" => {
            "SELECT page, SUM(clicks), SUM(impressions), \
             SUM(clicks) / NULLIF(SUM(impressions), 0), \
             SUM(position * impressions) / NULLIF(SUM(impressions), 0), COUNT(*) FROM gsc"
        }
        "ga4" => {
            "SELECT landing_page, CASE WHEN COUNT(*) = COUNT(sessions) THEN SUM(sessions) END, \
             NULL, NULL, NULL, COUNT(*) FROM ga4"
        }
        "metrika" => {
            "SELECT landing_page, CASE WHEN COUNT(*) = COUNT(visits) THEN SUM(visits) END, \
             CASE WHEN SUM(visits > 0 AND bounce_rate IS NULL) = 0 \
             THEN SUM(bounce_rate * visits) / NULLIF(SUM(visits), 0) END, \
             NULL, NULL, COUNT(*) FROM metrika"
        }
        _ => return invalid(format!("no per-page window for source {source}")),
    };
    let connection = connect(path, false)?;
    let last: Option<String> = connection
        .query_row(
            "SELECT MAX(date) FROM sync_log WHERE source = ?1 AND resource = ?2 \
             AND state IN ('complete', 'empty', 'partial')",
            params![source, resource],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    let Some(end) = last.as_deref().and_then(date_iso) else {
        return invalid("no synced day for this resource");
    };
    let (from, to) = (day_iso(end - WINDOW_DAYS + 1), day_iso(end));
    let settled: i64 = connection.query_row(
        "SELECT COUNT(*) FROM sync_log WHERE source = ?1 AND resource = ?2 \
         AND date BETWEEN ?3 AND ?4 AND state IN ('complete', 'empty')",
        params![source, resource, from, to],
        |row| row.get(0),
    )?;
    let first = if source == "gsc" {
        "page"
    } else {
        "landing_page"
    };
    let mut statement = connection.prepare(&format!(
        "{select} WHERE resource = ?1 AND date BETWEEN ?2 AND ?3 \
         AND {first} NOT IN ('', '(not set)') \
         GROUP BY {first} ORDER BY {first} LIMIT ?4"
    ))?;
    let mut row_count = 0i64;
    let mut rows = Vec::new();
    let mut cursor = statement.query(params![resource, from, to, max_rows + 1])?;
    while let Some(row) = cursor.next()? {
        let page: String = row.get(0)?;
        let value = |index: usize| row.get::<_, Option<f64>>(index);
        row_count += row.get::<_, i64>(5)?;
        rows.push(match source {
            "gsc" => json!({
                "page": page,
                "clicks": value(1)?,
                "impressions": value(2)?,
                "ctr": value(3)?,
                "position": value(4)?,
            }),
            "ga4" => json!({"landing_page": page, "sessions": value(1)?}),
            _ => json!({
                "landing_page": page,
                "visits": value(1)?,
                "bounce_rate": value(2)?,
            }),
        });
    }
    let truncated = rows.len() as i64 > max_rows;
    rows.truncate(max_rows as usize);
    let age_days = available_end(source, None, now)? - end;
    let stale = age_days > MAX_AGE_DAYS;
    Ok(json!({
        "period": {"from": from, "to": to},
        "synced_days": settled,
        "expected_days": WINDOW_DAYS,
        "age_days": age_days,
        "stale": stale,
        "coverage_complete": settled == WINDOW_DAYS && !truncated && !stale,
        "thresholded": source == "gsc",
        "truncated": truncated,
        "row_count": row_count,
        "rows": rows,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOON: i64 = 12 * 3_600 * 1_000_000;

    /// A store with `days` complete days up to 2026-01-28 and two rows per day.
    fn store(days: i64) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sources.sqlite");
        let con = connect(&path, true).unwrap();
        let end = date_iso("2026-01-28").unwrap();
        for day in (end - days + 1)..=end {
            let date = day_iso(day);
            for source in ["gsc", "metrika"] {
                con.execute(
                    "INSERT INTO sync_log (source, resource, date, rows, complete, state) \
                     VALUES (?1, 'r', ?2, 2, 1, 'complete')",
                    params![source, date],
                )
                .unwrap();
            }
            for (query, clicks, impressions, position) in [("a", 1, 10, 2), ("b", 1, 30, 6)] {
                con.execute(
                    "INSERT INTO gsc VALUES ('r', ?1, ?2, 'https://a.test/', ?3, ?4, 0.1, ?5)",
                    params![date, query, clicks, impressions, position],
                )
                .unwrap();
            }
            // A visit without an entry page belongs to no page.
            con.execute(
                "INSERT INTO metrika VALUES ('r', ?1, 'direct', '', 5, 5, 0.9)",
                params![date],
            )
            .unwrap();
            for (channel, visits, bounce) in [("ad", 1, 1.0), ("organic", 3, 0.2)] {
                con.execute(
                    "INSERT INTO metrika VALUES ('r', ?1, ?2, '/p', ?3, 1, ?4)",
                    params![date, channel, visits, bounce],
                )
                .unwrap();
            }
        }
        (dir, path)
    }

    fn at(date: &str) -> Option<i64> {
        Some(date_iso(date).unwrap() * 86_400_000_000 + NOON)
    }

    #[test]
    fn queries_and_channels_fold_into_weighted_page_rows() {
        let (_dir, path) = store(28);
        let gsc = page_window(&path, "gsc", "r", 10, at("2026-02-01")).unwrap();
        assert_eq!(gsc["rows"].as_array().unwrap().len(), 1);
        assert_eq!(gsc["rows"][0]["impressions"], 28.0 * 40.0);
        assert_eq!(gsc["rows"][0]["position"], 5.0);
        assert_eq!(gsc["row_count"], 56);
        assert_eq!(gsc["coverage_complete"], true);
        let metrika = page_window(&path, "metrika", "r", 10, at("2026-02-01")).unwrap();
        assert_eq!(metrika["rows"].as_array().unwrap().len(), 1);
        assert_eq!(metrika["rows"][0]["visits"], 28.0 * 4.0);
        let bounce = metrika["rows"][0]["bounce_rate"].as_f64().unwrap();
        assert!((bounce - 0.4).abs() < 1e-9, "{bounce}");
    }

    #[test]
    fn a_short_or_old_window_is_not_complete() {
        let (_dir, path) = store(27);
        let short = page_window(&path, "gsc", "r", 10, at("2026-02-01")).unwrap();
        assert_eq!(short["coverage_complete"], false);
        let (_dir, path) = store(28);
        let old = page_window(&path, "gsc", "r", 10, at("2026-06-01")).unwrap();
        assert_eq!(
            (&old["stale"], &old["coverage_complete"]),
            (&json!(true), &json!(false))
        );
        assert!(page_window(&path, "gsc", "missing", 10, None).is_err());
    }
}
