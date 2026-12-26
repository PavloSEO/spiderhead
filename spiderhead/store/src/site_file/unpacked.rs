//! `scans.sqlite#12` as the file of scan 12.
//!
//! Commands read a scan as a file of its own. A scan named by its number is unpacked once
//! into the temporary folder of the system and used from there; the copies are read-only,
//! so nothing is written where it would be lost.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use super::{audit_v2_path, SiteFile, SiteScan};
use crate::error::StoreError;

/// Unpacked scans kept at the same time.
const KEPT: usize = 8;

/// The scan file behind `text`: `None` when it names no site file. Without a number it is
/// the newest finished scan, `#name` finds a scan by the name given to it.
pub fn resolve(text: &str) -> Result<Option<PathBuf>, StoreError> {
    let (path, wanted) = match text.rsplit_once('#') {
        Some((path, wanted)) if path.ends_with(".sqlite") => (path, Some(wanted)),
        _ => (text, None),
    };
    let path = Path::new(path);
    if wanted.is_none() && path.extension().is_some_and(|end| end == "sqlite") && !path.exists() {
        return moved(path);
    }
    if !text.contains(".sqlite") || !path.is_file() || !SiteFile::is_site_file(path) {
        return Ok(None);
    }
    let site = SiteFile::open(path)?;
    let scan = choose(site.scans()?, wanted)?;
    unpack(&site, &scan, &std::env::temp_dir().join("spiderhead-scans")).map(Some)
}

/// `path` itself while it exists, else the unpacked file of the scan it names. Lists of
/// scans give such paths for scans that live in the site file only.
pub fn file_of(path: &Path) -> Cow<'_, Path> {
    if path.exists() {
        return Cow::Borrowed(path);
    }
    match path.to_str().map(resolve) {
        Some(Ok(Some(file))) => Cow::Owned(file),
        // The caller reports the missing file under the name it asked for.
        _ => Cow::Borrowed(path),
    }
}

/// The scan of `<project>/scans/<name>.sqlite` when that file has gone into
/// `<project>/site/scans.sqlite`: records that name the old path stay good.
fn moved(path: &Path) -> Result<Option<PathBuf>, StoreError> {
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
        return Ok(None);
    };
    let project = folder.parent().unwrap_or(folder);
    let site = project.join("site").join("scans.sqlite");
    if !folder.ends_with("scans") || !site.is_file() || !SiteFile::is_site_file(&site) {
        return Ok(None);
    }
    let site = SiteFile::open(&site)?;
    let scan = site
        .scans()?
        .into_iter()
        .filter(|scan| name.to_str() == Some(scan.file_name.as_str()))
        .max_by_key(|scan| scan.number);
    scan.map(|scan| unpack(&site, &scan, &std::env::temp_dir().join("spiderhead-scans")))
        .transpose()
}

fn choose(scans: Vec<SiteScan>, wanted: Option<&str>) -> Result<SiteScan, StoreError> {
    let missing = |what: String| StoreError::Invalid(what);
    let Some(wanted) = wanted else {
        return scans
            .into_iter()
            .find(|scan| scan.state == "finished")
            .ok_or_else(|| {
                missing("the site file has no finished scan; name one by number".into())
            });
    };
    let number = wanted.parse::<i64>().ok();
    let mut found = scans
        .into_iter()
        .filter(|scan| number.map_or(scan.name == wanted, |number| scan.number == number));
    match (found.next(), found.next()) {
        (Some(scan), None) => Ok(scan),
        (Some(_), Some(_)) => Err(missing(format!(
            "several scans are named {wanted:?}; use the number"
        ))),
        _ => Err(missing(format!("the site file has no scan #{wanted}"))),
    }
}

fn unpack(site: &SiteFile, scan: &SiteScan, cache: &Path) -> Result<PathBuf, StoreError> {
    let folder = cache.join(format!(
        "{}-{}-{}",
        scan.scan_uuid,
        scan.added_at.replace(':', ""),
        scan.file_bytes
    ));
    let file = folder.join("scan.sqlite");
    if file.is_file() {
        return Ok(file);
    }
    std::fs::create_dir_all(cache)?;
    make_room(cache);
    // The number is left out: the same scan may have another one in another site file.
    // Unpacked aside and renamed, so that a half-written scan is never used.
    let aside = tempfile::Builder::new()
        .prefix("unpacking-")
        .tempdir_in(cache)?;
    let new = aside.path().join("scan.sqlite");
    site.take(scan.number, &new)?;
    for part in [new.clone(), audit_v2_path(&new)] {
        if let Ok(meta) = std::fs::metadata(&part) {
            let mut rights = meta.permissions();
            rights.set_readonly(true);
            std::fs::set_permissions(&part, rights)?;
        }
    }
    if let Err(error) = std::fs::rename(aside.path(), &folder) {
        // Another process may have been faster with the same scan.
        if !file.is_file() {
            return Err(error.into());
        }
    }
    Ok(file)
}

/// Keep the latest few unpacked scans.
fn make_room(cache: &Path) {
    let mut folders: Vec<_> = std::fs::read_dir(cache)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            !entry
                .file_name()
                .to_string_lossy()
                .starts_with("unpacking-")
        })
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    folders.sort();
    let extra = folders.len().saturating_sub(KEPT - 1);
    for (_, folder) in folders.into_iter().take(extra) {
        // Windows deletes no read-only file.
        for file in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            if let Ok(meta) = file.metadata() {
                let mut rights = meta.permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                rights.set_readonly(false);
                let _ = std::fs::set_permissions(file.path(), rights);
            }
        }
        let _ = std::fs::remove_dir_all(folder);
    }
}
