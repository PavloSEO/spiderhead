//! Joins a project's retained Search Console, GA4 and Metrika history to the audit of its scan.
//! Offline: it reads what `sources-sync` and the URL Inspection history already stored.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use spiderhead_sources::provider_findings::{
    self, ProviderOps, MAX_CRAWL_PAGES, MAX_PROVIDER_ROWS,
};
use spiderhead_sources::{cloudflare_history, datetime, gsc_inspection_history, sources_db};

/// Directories above a scan that may hold `project.json` (`<project>/scans/<run>/scan.sqlite`).
const PROJECT_SEARCH_DEPTH: usize = 4;

/// The project a scan is stored in.
fn project_of(scan: &Path) -> Option<PathBuf> {
    let scan =
        spiderhead_core::filesystem::RealPath::real_path(AsRef::<std::path::Path>::as_ref(scan))
            .ok()?;
    scan.ancestors()
        .skip(1)
        .take(PROJECT_SEARCH_DEPTH)
        .find(|directory| directory.join("project.json").is_file())
        .map(Path::to_path_buf)
}

fn unavailable(reason: &str) -> Value {
    json!({
        "schema_version": "provider_findings.v1",
        "state": "unavailable",
        "reason": reason,
        "sources": {},
    })
}

/// `scheme://host` of the project target.
fn origin(project: &Path) -> Option<String> {
    let text = std::fs::read_to_string(project.join("project.json")).ok()?;
    let document: Value = serde_json::from_str(&text).ok()?;
    let target = document["site"]["target"].as_str()?;
    let parts = spiderhead_parse::url_parse::urlsplit(target).ok()?;
    (!parts.scheme.is_empty() && !parts.netloc.is_empty())
        .then(|| format!("{}://{}", parts.scheme, parts.netloc))
}

fn read(project: &Path, pages: &[Value], crawl_partial: bool) -> Value {
    let bindings = match spiderhead_projects::bindings::list_bindings(project, None) {
        Ok(document) => document["bindings"].as_array().cloned().unwrap_or_default(),
        Err(error) => return unavailable(&format!("project sources are unreadable: {error}")),
    };
    let database = project.join(sources_db::DB_NAME);
    let history = |source: &str, resource: &str| {
        sources_db::page_window(&database, source, resource, MAX_PROVIDER_ROWS, None)
            .map_err(|_| ())
    };
    let inspection_latest = |site: &str| {
        let mut rows: Vec<Value> = Vec::new();
        loop {
            let page = gsc_inspection_history::latest(
                project,
                site,
                Some(&json!(gsc_inspection_history::MAX_PAGE_ROWS)),
                Some(&json!(rows.len())),
                None,
            )
            .map_err(|_| ())?;
            let batch = page["rows"].as_array().cloned().unwrap_or_default();
            let done = batch.is_empty() || page["has_more"] != json!(true);
            rows.extend(batch);
            if done {
                return Ok(rows);
            }
        }
    };
    let cloudflare_snapshots = |binding: &Value| {
        cloudflare_history::list_snapshots(&json!({
            "project": project.to_string_lossy(),
            "zone_id": binding["resource"],
            "include_facts": true,
        }))
        .map_err(|_| ())
    };
    let included = &pages[..pages.len().min(MAX_CRAWL_PAGES)];
    let origin = origin(project);
    let ops = ProviderOps {
        bindings: Some(&bindings),
        origin: origin.as_deref(),
        history: &history,
        inspection_latest: &inspection_latest,
        cloudflare_snapshots: &cloudflare_snapshots,
        crawl_partial: crawl_partial || included.len() < pages.len(),
        crawl_pages_omitted: (pages.len() - included.len()) as i64,
        inspect_gsc: false,
        inspect_ops: None,
        today: datetime::now_micros().div_euclid(86_400_000_000),
    };
    provider_findings::project_provider_findings(included, &ops)
        .unwrap_or_else(|_| unavailable("retained provider history could not be read"))
}

/// The audit document of a stored scan, with its project's retained provider history.
pub(super) fn audit_document(scan: &Path) -> Result<spiderhead_checks::audit::AuditParts, String> {
    match project_of(scan) {
        Some(project) => spiderhead_checks::audit::audit_v2_document_with(
            scan,
            Some(&|pages, partial| read(&project, pages, partial)),
        ),
        None => spiderhead_checks::audit::audit_v2_document(scan),
    }
}

/// [`audit_document`] written next to the scan, its findings never all in memory.
pub(super) fn audit_to_companion(
    scan: &Path,
    edit: impl FnOnce(&mut serde_json::Map<String, Value>),
) -> Result<serde_json::Map<String, Value>, String> {
    match project_of(scan) {
        Some(project) => spiderhead_checks::audit::audit_to_companion(
            scan,
            Some(&|pages, partial| read(&project, pages, partial)),
            edit,
        ),
        None => spiderhead_checks::audit::audit_to_companion(scan, None, edit),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spiderhead_projects::bindings::link;

    const PROPERTY: &str = "sc-domain:shop.test";
    const PROVIDER_CHECKS: [&str; 3] = ["GSC_ORPHAN", "NO_GA_DATA", "METRIKA_ORPHAN_URL"];

    fn golden_scan(target: &Path) {
        let golden = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../testdata/golden/raw-scans/basic/scan.sqlite");
        std::fs::copy(golden, target).unwrap();
    }

    /// Rows of one audit list whose check is `check`.
    fn rows<'a>(rows: &'a [Value], check: &str) -> Vec<&'a Value> {
        rows.iter()
            .filter(|row| row["check"] == check || row["id"] == check)
            .collect()
    }

    /// A project with `basic` crawled into it and 28 synced Search Console days.
    fn project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = spiderhead_core::filesystem::RealPath::real_path(
            AsRef::<std::path::Path>::as_ref(dir.path()),
        )
        .unwrap()
        .join("shop");
        crate::handlers::dispatch(
            "project_new",
            &json!({"directory": root, "target": "https://shop.test/"}),
        )
        .unwrap();
        link(&root, "gsc", PROPERTY, None).unwrap();
        std::fs::create_dir_all(root.join("scans/run")).unwrap();
        golden_scan(&root.join("scans/run/scan.sqlite"));
        let con = sources_db::connect(&root.join(sources_db::DB_NAME), true).unwrap();
        let end = sources_db::available_end("gsc", None, None).unwrap();
        for day in (end - 27)..=end {
            let date: String = con
                .query_row("SELECT date(?1 * 86400, 'unixepoch')", [day], |r| r.get(0))
                .unwrap();
            con.execute(
                "INSERT INTO sync_log (source, resource, date, rows, complete, state) \
                 VALUES ('gsc', ?1, ?2, 1, 1, 'complete')",
                [PROPERTY, &date],
            )
            .unwrap();
            con.execute(
                "INSERT INTO gsc VALUES (?1, ?2, 'old page', \
                 'http://127.0.0.1:18701/forgotten', 1, 10, 0.1, 4)",
                [PROPERTY, &date],
            )
            .unwrap();
        }
        dir
    }

    #[test]
    fn a_project_scan_reports_pages_only_search_console_knows() {
        let dir = project();
        let scan = dir.path().join("shop/scans/run/scan.sqlite");
        let (header, collections) = audit_document(&scan).unwrap();
        let issues = rows(&collections["/issues"], "GSC_ORPHAN");
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert!(issues[0].to_string().contains("/forgotten"), "{issues:?}");
        let gsc = &header["summary"]["provider_findings"]["sources"]["gsc"];
        assert_eq!(gsc["state"], "complete", "{gsc}");
        // Query-level rows leave rare queries out, so an absent page proves nothing.
        assert!(rows(&collections["/issues"], "NO_SEARCH_DATA").is_empty());
        let reason = rows(
            header["run"]["checks_skipped"].as_array().unwrap(),
            "NO_SEARCH_DATA",
        )[0]
        .to_string();
        assert!(reason.contains("thresholded"), "{reason}");
        // Sources nobody linked are stated skips.
        assert_eq!(
            rows(
                header["run"]["checks_skipped"].as_array().unwrap(),
                "NO_GA_DATA"
            )
            .len(),
            1
        );
    }

    #[test]
    fn a_scan_outside_a_project_states_why_the_checks_did_not_run() {
        let dir = tempfile::tempdir().unwrap();
        let scan = dir.path().join("scan.sqlite");
        golden_scan(&scan);
        let (header, _) = audit_document(&scan).unwrap();
        for check in PROVIDER_CHECKS {
            let skipped = rows(header["run"]["checks_skipped"].as_array().unwrap(), check);
            assert_eq!(skipped.len(), 1, "{check}");
            assert!(skipped[0].to_string().contains("no project"), "{skipped:?}");
        }
        assert!(header["summary"].get("provider_findings").is_none());
    }
}
