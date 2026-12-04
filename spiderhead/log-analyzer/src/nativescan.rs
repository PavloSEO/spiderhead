//! Finished native scans opened read-only for the crawl/log join.

use std::path::PathBuf;

use serde_json::{json, Value};

use crate::join::{ScanHeader, ScanOpener, ScanPage, ScanSource};

/// A store error as the plain message the join reports.
fn plain(error: &spiderhead_store::error::StoreError) -> String {
    use spiderhead_store::error::StoreError;
    match error {
        StoreError::Sqlite(inner) => inner.to_string(),
        StoreError::Io(inner) => spiderhead_core::common::python_os_error(inner, None),
        StoreError::Json(inner) => inner.to_string(),
        StoreError::Invalid(message) => message.clone(),
        StoreError::ScanError(e) => e.message.clone(),
        other => other.to_string(),
    }
}

/// Opens a finished native scan read-only for the crawl/log join.
pub struct NativeScans;

struct NativeScan {
    path: PathBuf,
}

impl ScanOpener for NativeScans {
    fn open(&self, path: &str) -> Result<Box<dyn ScanSource>, String> {
        let path = PathBuf::from(path);
        spiderhead_store::scan_artifact::open_scan(&path, false, None)
            .map(|_| Box::new(NativeScan { path }) as Box<dyn ScanSource>)
            .map_err(|error| plain(&error))
    }
}

impl ScanSource for NativeScan {
    fn header(&self) -> Result<ScanHeader, String> {
        let con = spiderhead_store::scan_artifact::open_scan(&self.path, false, None)
            .map_err(|error| plain(&error))?;
        con.query_row("SELECT * FROM scan WHERE singleton=1", [], |row| {
            let text = |name: &str| {
                row.get::<_, Option<String>>(name)
                    .map(Option::unwrap_or_default)
            };
            let capabilities: String = text("capabilities_json")?;
            Ok(ScanHeader {
                source_kind: text("source_kind")?,
                lifecycle: text("lifecycle")?,
                crawl_partial: row.get::<_, Option<i64>>("crawl_partial")?.unwrap_or(0) != 0,
                capabilities: serde_json::from_str(&capabilities).unwrap_or(Value::Null),
                start_url: text("start_url")?,
                scan_uuid: json!(row.get::<_, Option<String>>("scan_uuid")?),
                evidence_revision: row
                    .get::<_, Option<i64>>("evidence_revision")?
                    .map_or(Value::Null, |value| json!(value)),
            })
        })
        .map_err(|error| error.to_string())
    }

    fn pages(&self, each: &mut dyn FnMut(ScanPage)) -> Result<(), String> {
        let con = spiderhead_store::scan_artifact::open_scan(&self.path, false, None)
            .map_err(|error| plain(&error))?;
        let mut statement = con
            .prepare(
                "SELECT u.url,p.status_code,p.meta_robots,p.x_robots FROM pages p JOIN urls u USING(url_id)",
            )
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map([], |row| {
                Ok(ScanPage {
                    url: row.get(0)?,
                    status_code: row.get(1)?,
                    meta_robots: row.get(2)?,
                    x_robots: row.get(3)?,
                })
            })
            .map_err(|error| error.to_string())?;
        for row in rows {
            each(row.map_err(|error| error.to_string())?);
        }
        Ok(())
    }
}
