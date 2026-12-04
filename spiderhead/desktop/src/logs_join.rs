//! Логи × скан: the opened access log imported into a window-owned log store,
//! then joined to a finished native scan (`spiderhead_log_analyzer::join`).
//!
//! The window has no project here, so the import lands in a cache directory
//! keyed by the log and scan paths; the store is reused while both stay the same.

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use spiderhead_log_analyzer::import::{
    import_logs, ImportContext, ImportOptions, ProjectManifest, ProjectManifestLoader,
};
use spiderhead_log_analyzer::join::{join_log_scan, JoinQuery, ScanOpener};
use spiderhead_log_analyzer::nativescan::NativeScans;
use spiderhead_log_analyzer::system::free_space;

/// The join views, in the order the screen shows them.
pub const VIEWS: [&str; 5] = [
    "scan_without_bot_visits",
    "bot_urls_absent_scan",
    "status_waste",
    "nonindexable",
    "sections",
];

/// Rows fetched per view.
pub const ROWS: i64 = 200;

/// A one-off project rooted in the window's cache, auditing the scan's origin.
struct CacheProject {
    root: PathBuf,
    target: String,
}

impl ProjectManifestLoader for CacheProject {
    fn load(&self, _project: &str) -> Result<ProjectManifest, String> {
        Ok(ProjectManifest {
            root: self.root.clone(),
            project_uuid: "spiderhead-desktop-logs-join".into(),
            target: self.target.clone(),
        })
    }
}

/// Cache directory of one (log, scan) pair.
fn cache_root(log: &str, scan: &str) -> PathBuf {
    let digest = Sha256::digest(format!("{log}\n{scan}").as_bytes());
    let key: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    std::env::temp_dir()
        .join("spiderhead-desktop-logs-join")
        .join(key)
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or_default()
}

/// Import `log` for joining with `scan`; answers the store path.
pub fn import_for(log: &str, scan: &str) -> Result<String, String> {
    let header = NativeScans.open(scan)?.header()?;
    let root = cache_root(log, scan);
    if root.exists() {
        std::fs::remove_dir_all(&root).map_err(|e| e.to_string())?;
    }
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let loader = CacheProject {
        root: root.clone(),
        target: header.start_url,
    };
    let context = ImportContext {
        loader: &loader,
        free_space: &free_space,
        now: &now,
    };
    let options = ImportOptions {
        max_lines: 100_000_000,
        ..ImportOptions::default()
    };
    let answer = import_logs(&context, log, &root.to_string_lossy(), options);
    if answer["ok"] != json!(true) {
        return Err(answer["error"]
            .as_str()
            .unwrap_or("the log could not be imported")
            .to_string());
    }
    answer["source"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| "the import named no log store".to_string())
}

/// Every view of the join for `store` × `scan` within the day window.
///
/// Answers `{ok, period, views: {view: answer}}`; a view the core refuses carries its
/// own `{ok:false, reason}` so the others still show.
pub fn join_all(store: &str, scan: &str, from: &str, to: &str) -> Value {
    let mut views = Map::new();
    let mut period = Value::Null;
    for view in VIEWS {
        let query = JoinQuery {
            view: view.into(),
            date_from: from.into(),
            date_to: to.into(),
            limit: ROWS,
            ..JoinQuery::default()
        };
        let answer = join_log_scan(store, scan, &NativeScans, &query);
        if period.is_null() && answer["ok"] == json!(true) {
            period = answer["period"].clone();
        }
        views.insert(view.into(), answer);
    }
    json!({"ok": true, "scan": scan, "store": store, "period": period, "views": views})
}

/// Import (unless `store` is already given) and join; the store path rides along.
pub fn run(log: &str, scan: &str, store: Option<String>, from: &str, to: &str) -> Value {
    let store = match store.filter(|s| Path::new(s).exists()) {
        Some(store) => store,
        None => match import_for(log, scan) {
            Ok(store) => store,
            Err(error) => return json!({"ok": false, "error": error}),
        },
    };
    join_all(&store, scan, from, to)
}
