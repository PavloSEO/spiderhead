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
        if matches!(delete(&mut site, &path, &old.scan_uuid), Ok(true)) {
            files_deleted.push(path);
        }
    }
    Ok(Some(Kept {
        file,
        number,
        files_deleted,
    }))
}

struct Identity {
    uuid: String,
    state: String,
    pinned: bool,
}

fn identity(path: &Path) -> Result<Option<Identity>, StoreError> {
    Ok(read_only(path)?
        .query_row(
            "SELECT scan_uuid, lifecycle, pinned FROM scan WHERE singleton=1",
            [],
            |row| {
                Ok(Identity {
                    uuid: row.get(0)?,
                    state: row.get(1)?,
                    pinned: row.get(2)?,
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

/// Delete the file of a stored scan. It is stored again first, so that what was added to it
/// or to its audit since then is kept.
fn delete(site: &mut SiteFile, path: &Path, uuid: &str) -> Result<bool, StoreError> {
    let Some(scan) = identity(path)? else {
        return Ok(false);
    };
    let audit = audit_v2_path(path);
    let in_use = [path, &audit]
        .iter()
        .any(|file| std::fs::metadata(beside(file, "-wal")).is_ok_and(|wal| wal.len() > 0));
    if scan.uuid != uuid || scan.state != "finished" || scan.pinned || in_use {
        return Ok(false);
    }
    let before = (changed(path), changed(&audit));
    site.put(path)?;
    if before != (changed(path), changed(&audit)) {
        return Ok(false);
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
    Ok(true)
}
