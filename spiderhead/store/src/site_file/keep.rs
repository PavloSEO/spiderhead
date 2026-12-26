//! What a project does with a finished scan: the scan goes into the site file, and the files
//! of the scans before it, already kept there, are deleted. The newest scan stays a file of
//! its own as well, because the commands that follow a crawl work on it.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use rusqlite::OptionalExtension;
use serde::Serialize;

use super::{audit_v2_path, read_only, SiteFile};
use crate::error::StoreError;

/// What [`keep`] did.
#[derive(Debug, Serialize)]
pub struct Kept {
    /// The site file.
    pub file: PathBuf,
    /// Number of the scan in it.
    pub number: i64,
    /// Scan files that were deleted, their scans being in the site file.
    pub files_deleted: Vec<PathBuf>,
}

/// Put the finished `scan` of `<project>/scans/` into `<project>/site/scans.sqlite` and
/// delete the files of earlier scans kept there. `None` when the scan has not ended or is
/// not in the `scans/` of a project.
///
/// A file is deleted only when the same scan, compared row by row, is in the site file.
/// Files the site file does not know, pinned scans and scans in use stay.
pub fn keep(scan: &Path) -> Result<Option<Kept>, StoreError> {
    let scan = std::path::absolute(scan)?;
    let Some(folder) = scan.parent().filter(|folder| folder.ends_with("scans")) else {
        return Ok(None);
    };
    let project = folder.parent().unwrap_or(folder);
    let ended = identity(&scan)?.is_some_and(|scan| scan.state == "finished");
    if !project.join("project.json").is_file() || !ended {
        return Ok(None);
    }
    let file = project.join("site").join("scans.sqlite");
    let mut site = SiteFile::open(&file)?;
    let number = site.put(&scan)?;
    let mut files_deleted = Vec::new();
    for old in site.scans()? {
        let path = folder.join(&old.file_name);
        if old.number == number || old.pinned || path == scan || !path.is_file() {
            continue;
        }
        // A file that cannot be read or deleted now is left for the next crawl.
        if matches!(delete(&mut site, &path, &old.scan_uuid), Ok(Some(_))) {
            files_deleted.push(path);
        }
    }
    Ok(Some(Kept {
        file,
        number,
        files_deleted,
    }))
}

/// One scan file of a project and what [`move_in`] does with it.
#[derive(Debug, Serialize)]
pub struct Moved {
    /// The scan file.
    pub path: PathBuf,
    /// Bytes of the file and its audit.
    pub bytes: u64,
    /// `move` (planned), `moved`, or `stays`.
    pub result: &'static str,
    /// Number of the scan in the site file, once it is there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number: Option<i64>,
    /// Why the file stays.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Move the scans of `<project>/scans/` into `<project>/site/scans.sqlite`, oldest first.
/// Without `apply` only the plan is told. A file is deleted after its scan was stored and
/// compared row by row; the newest finished scan is stored and stays a file as well.
pub fn move_in(project: &Path, apply: bool) -> Result<Vec<Moved>, StoreError> {
    let mut files = Vec::new();
    let mut out = Vec::new();
    for entry in std::fs::read_dir(project.join("scans"))? {
        let path = entry?.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if !name.ends_with(".sqlite") || name.ends_with(".audit-v2.sqlite") || name.starts_with('.')
        {
            continue;
        }
        let size = |path: &Path| std::fs::metadata(path).map_or(0, |file| file.len());
        let bytes = size(&path) + size(&audit_v2_path(&path));
        let stays = |reason: &str| Moved {
            path: path.clone(),
            bytes,
            result: "stays",
            number: None,
            reason: Some(reason.to_owned()),
        };
        match identity(&path) {
            Ok(Some(scan)) if scan.state != "finished" => out.push(stays("the scan has not ended")),
            Ok(Some(scan)) if scan.pinned => out.push(stays("the scan is pinned")),
            Ok(Some(scan)) => files.push((scan.created, scan.uuid, path, bytes)),
            _ => out.push(stays("not a scan this version can read")),
        }
    }
    files.sort();
    let newest = files.len().saturating_sub(1);
    let mut site = match apply && !files.is_empty() {
        true => Some(SiteFile::open(&project.join("site").join("scans.sqlite"))?),
        false => None,
    };
    for (at, (_, uuid, path, bytes)) in files.into_iter().enumerate() {
        let mut one = Moved {
            path,
            bytes,
            result: if at == newest { "stays" } else { "move" },
            number: None,
            reason: (at == newest).then(|| "the newest scan stays a file as well".to_owned()),
        };
        if let Some(site) = &mut site {
            // One scan that cannot be moved leaves the others to go on.
            let done = if at == newest {
                site.put(&one.path).map(Some)
            } else {
                delete(site, &one.path, &uuid)
            };
            match done {
                Ok(Some(number)) => {
                    one.number = Some(number);
                    if at != newest {
                        one.result = "moved";
                    }
                }
                Ok(None) => {
                    one.result = "stays";
                    one.reason = Some("the file is in use".to_owned());
                }
                Err(error) => {
                    one.result = "stays";
                    one.reason = Some(error.to_string());
                }
            }
        }
        out.push(one);
    }
    Ok(out)
}

struct Identity {
    created: String,
    uuid: String,
    state: String,
    pinned: bool,
}

fn identity(path: &Path) -> Result<Option<Identity>, StoreError> {
    Ok(read_only(path)?
        .query_row(
            "SELECT scan_uuid, lifecycle, pinned, created_at FROM scan WHERE singleton=1",
            [],
            |row| {
                Ok(Identity {
                    uuid: row.get(0)?,
                    state: row.get(1)?,
                    pinned: row.get(2)?,
                    created: row.get(3)?,
                })
            },
        )
        .optional()?)
}

fn beside(path: &Path, ending: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(ending);
    name.into()
}

fn changed(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

/// Store a scan and delete its file; the number of the scan, or `None` when the file stays.
/// A scan stored before is stored again, so that what was added to it or to its audit since
/// then is kept.
fn delete(site: &mut SiteFile, path: &Path, uuid: &str) -> Result<Option<i64>, StoreError> {
    let Some(scan) = identity(path)? else {
        return Ok(None);
    };
    let audit = audit_v2_path(path);
    let in_use = [path, &audit]
        .iter()
        .any(|file| std::fs::metadata(beside(file, "-wal")).is_ok_and(|wal| wal.len() > 0));
    if scan.uuid != uuid || scan.state != "finished" || scan.pinned || in_use {
        return Ok(None);
    }
    let before = (changed(path), changed(&audit));
    let number = site.put(path)?;
    if before != (changed(path), changed(&audit)) {
        return Ok(None);
    }
    std::fs::remove_file(path)?;
    for rest in [
        audit.clone(),
        beside(path, "-wal"),
        beside(path, "-shm"),
        beside(&audit, "-wal"),
        beside(&audit, "-shm"),
        beside(path, ".writer.lock"),
        beside(&audit, ".writer.lock"),
    ] {
        let _ = std::fs::remove_file(rest);
    }
    Ok(Some(number))
}
