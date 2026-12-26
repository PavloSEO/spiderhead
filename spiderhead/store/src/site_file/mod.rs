//! One file for all scans of one site.
//!
//! A crawl still writes a scan file of its own. [`SiteFile::put`] packs that file, and the
//! audit next to it, under the next number, reads everything back and compares it;
//! [`SiteFile::take`] gives the same scan file again. What scans share is stored once:
//! addresses, link blocks and page sources.

mod changes;
mod keep;
mod links;
mod pack;
mod sources;
mod unpacked;

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::types::{ToSqlOutput, Value};
use rusqlite::{params, params_from_iter, Connection, OpenFlags, OptionalExtension};
use serde_json::{Map, Value as Json};
use sha2::{Digest, Sha256};

use crate::audit_v2::companion_path as audit_v2_path;
use crate::error::StoreError;
pub use changes::{Changes, LinkChange};
pub use keep::{keep, move_in, Kept, Moved};
use spiderhead_core::filesystem::PrivateMode;
pub use unpacked::{file_of, resolve};

use pack::{damaged, unpack, Chunk, Packer};

/// `SHsf` in the file header.
const APPLICATION_ID: i64 = 0x5348_7366;
const VERSION: i64 = 1;

const SCHEMA: &str = "
CREATE TABLE scans (
  scan_no INTEGER PRIMARY KEY AUTOINCREMENT, scan_uuid TEXT NOT NULL UNIQUE,
  start_url TEXT NOT NULL, started_at TEXT NOT NULL, finished_at TEXT, state TEXT NOT NULL,
  pages INTEGER NOT NULL, issues INTEGER, name TEXT NOT NULL DEFAULT '',
  note TEXT NOT NULL DEFAULT '', pinned INTEGER NOT NULL DEFAULT 0 CHECK (pinned IN (0,1)),
  file_name TEXT NOT NULL, history_json TEXT, file_bytes INTEGER NOT NULL, added_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')));
CREATE TABLE parts (
  scan_no INTEGER NOT NULL, part TEXT NOT NULL CHECK (part IN ('scan','audit')),
  application_id INTEGER NOT NULL, user_version INTEGER NOT NULL, page_size INTEGER NOT NULL,
  schema_json TEXT NOT NULL, PRIMARY KEY (scan_no, part)) WITHOUT ROWID;
CREATE TABLE tables (
  scan_no INTEGER NOT NULL, part TEXT NOT NULL, name TEXT NOT NULL, columns INTEGER NOT NULL,
  rows INTEGER NOT NULL, digest TEXT NOT NULL, PRIMARY KEY (scan_no, part, name)) WITHOUT ROWID;
CREATE TABLE chunks (
  scan_no INTEGER NOT NULL, part TEXT NOT NULL, name TEXT NOT NULL, seq INTEGER NOT NULL,
  rows INTEGER NOT NULL, data BLOB NOT NULL, PRIMARY KEY (scan_no, part, name, seq));
";

/// One scan as the list shows it.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SiteScan {
    /// Number within the site file; never given twice.
    pub number: i64,
    /// Identity of the scan.
    pub scan_uuid: String,
    /// Address the crawl started from.
    pub start_url: String,
    /// When the crawl began, also after pauses.
    pub started_at: String,
    /// When it ended.
    pub finished_at: Option<String>,
    /// Lifecycle of the scan: `finished`, `interrupted`, …
    pub state: String,
    /// Name its own file had.
    pub file_name: String,
    /// When the scan was put here, or last replaced.
    pub added_at: String,
    /// Pages in the scan.
    pub pages: i64,
    /// Findings of its audit, when there is one.
    pub issues: Option<i64>,
    /// Name given by hand.
    pub name: String,
    /// Note given by hand.
    pub note: String,
    /// Never offered for deletion.
    pub pinned: bool,
    /// Size of the scan and audit as files of their own.
    pub file_bytes: i64,
}

/// A site file open for reading and writing.
pub struct SiteFile {
    con: Connection,
    path: PathBuf,
}

impl SiteFile {
    /// Open the site file at `path`; a missing file is created.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        if let Some(folder) = path
            .parent()
            .filter(|folder| !folder.as_os_str().is_empty())
        {
            std::fs::create_dir_all(folder)?;
        }
        // Scans may hold pages behind a sign-in: the file is for its owner alone.
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .private_mode(0o600)
            .open(path)?;
        let con = Connection::open(path)?;
        // Scans that end together wait for each other here.
        con.busy_timeout(Duration::from_secs(1800))?;
        con.execute_batch(
            "PRAGMA page_size=8192; PRAGMA auto_vacuum=INCREMENTAL; BEGIN IMMEDIATE",
        )?;
        let tables: i64 =
            con.query_row("SELECT count(*) FROM sqlite_master", [], |row| row.get(0))?;
        if tables == 0 {
            con.execute_batch(&format!(
                "{SCHEMA}{}{}PRAGMA application_id={APPLICATION_ID}; PRAGMA user_version={VERSION};",
                links::SCHEMA,
                sources::SCHEMA
            ))?;
        }
        con.execute_batch("COMMIT")?;
        let site = Self {
            con,
            path: path.to_owned(),
        };
        site.check()?;
        Ok(site)
    }

    /// Whether the file at `path` is a site file.
    pub fn is_site_file(path: &Path) -> bool {
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .and_then(|con| pragma(&con, "application_id"))
            .is_ok_and(|id| id == APPLICATION_ID)
    }

    fn check(&self) -> Result<(), StoreError> {
        if pragma(&self.con, "application_id")? != APPLICATION_ID {
            return Err(StoreError::Invalid(format!(
                "{} is not a site file",
                self.path.display()
            )));
        }
        let version = pragma(&self.con, "user_version")?;
        if version != VERSION {
            return Err(StoreError::Invalid(format!(
                "site file version {version} needs another version of the program"
            )));
        }
        Ok(())
    }

    /// Pack the scan file at `scan`, and the audit next to it, and return its number.
    /// Everything is read back and compared before the scan counts as stored; the files
    /// themselves are left alone. A scan that is already there is replaced under its number.
    pub fn put(&mut self, scan: &Path) -> Result<i64, StoreError> {
        let source = read_only(scan)?;
        let audit = audit_v2_path(scan);
        let audit = audit.is_file().then(|| read_only(&audit)).transpose()?;
        let transaction = self
            .con
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let no = register(&transaction, &source, audit.as_ref(), scan)?;
        put_part(&transaction, &source, no, "scan")?;
        if let Some(audit) = &audit {
            put_part(&transaction, audit, no, "audit")?;
        }
        verify(&transaction, no)?;
        transaction.commit()?;
        Ok(no)
    }

    /// Write scan `no` to a new file at `out`, with its audit next to it.
    pub fn take(&self, no: i64, out: &Path) -> Result<(), StoreError> {
        self.known(no)?;
        let audit = audit_v2_path(out);
        if out.exists() || audit.exists() {
            return Err(StoreError::Invalid(format!(
                "{} already exists",
                out.display()
            )));
        }
        let result = take_part(&self.con, no, "scan", out).and_then(|()| {
            let has_audit: bool = self.con.query_row(
                "SELECT count(*)>0 FROM parts WHERE scan_no=?1 AND part='audit'",
                [no],
                |row| row.get(0),
            )?;
            if has_audit {
                take_part(&self.con, no, "audit", &audit)?;
            }
            Ok(())
        });
        if result.is_err() {
            let _ = std::fs::remove_file(out);
            let _ = std::fs::remove_file(&audit);
        }
        result
    }

    /// Every scan, newest first.
    pub fn scans(&self) -> Result<Vec<SiteScan>, StoreError> {
        let mut read = self.con.prepare(
            "SELECT scan_no, scan_uuid, start_url, started_at, finished_at, state, pages, issues, \
             name, note, pinned, file_bytes, added_at, file_name FROM scans ORDER BY started_at DESC, scan_no DESC",
        )?;
        let rows = read.query_map([], |row| {
            Ok(SiteScan {
                number: row.get(0)?,
                scan_uuid: row.get(1)?,
                start_url: row.get(2)?,
                started_at: row.get(3)?,
                finished_at: row.get(4)?,
                state: row.get(5)?,
                pages: row.get(6)?,
                issues: row.get(7)?,
                name: row.get(8)?,
                note: row.get(9)?,
                pinned: row.get(10)?,
                file_bytes: row.get(11)?,
                added_at: row.get(12)?,
                file_name: row.get(13)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The history record of every scan, as [`crate::history::metadata`] gave it for the file
    /// in `folder`, with the scan's number here. The newest scan of a name owns its old path.
    pub fn history(&self, folder: &Path) -> Result<Vec<Map<String, Json>>, StoreError> {
        let mut read = self.con.prepare(
            "SELECT scan_no, file_name, pinned, history_json FROM scans \
             WHERE history_json IS NOT NULL ORDER BY scan_no DESC",
        )?;
        let mut rows = read.query([])?;
        let mut names = std::collections::HashSet::new();
        let mut all = Vec::new();
        while let Some(row) = rows.next()? {
            let (number, name): (i64, String) = (row.get(0)?, row.get(1)?);
            let mut record: Map<String, Json> = serde_json::from_str(&row.get::<_, String>(3)?)?;
            let path = if names.insert(name.clone()) {
                folder.join(name).display().to_string()
            } else {
                format!("{}#{number}", self.path.display())
            };
            record.insert("path".into(), path.into());
            record.insert("site_scan".into(), number.into());
            if row.get(2)? {
                record.insert("pinned".into(), true.into());
            }
            all.push(record);
        }
        Ok(all)
    }

    /// Scans that a clean-up would delete, oldest first: not pinned, finished or stopped,
    /// beyond the `keep_newest` latest and, when given, older than `older_than_days`.
    pub fn deletable(
        &self,
        keep_newest: usize,
        older_than_days: Option<i64>,
    ) -> Result<Vec<SiteScan>, StoreError> {
        let limit: Option<String> = match older_than_days {
            Some(days) => self.con.query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%SZ', 'now', ?1)",
                [format!("-{days} days")],
                |row| row.get(0),
            )?,
            None => None,
        };
        let mut scans = self
            .scans()?
            .split_off(keep_newest.min(self.scans()?.len()));
        scans.retain(|scan| {
            !scan.pinned && limit.as_ref().is_none_or(|limit| scan.started_at < *limit)
        });
        scans.reverse();
        Ok(scans)
    }

    /// Change the name, the note or the pin of a scan; `None` leaves a field as it is.
    pub fn describe(
        &self,
        no: i64,
        name: Option<&str>,
        note: Option<&str>,
        pinned: Option<bool>,
    ) -> Result<(), StoreError> {
        self.known(no)?;
        self.con.execute(
            "UPDATE scans SET name=coalesce(?2,name), note=coalesce(?3,note), \
             pinned=coalesce(?4,pinned) WHERE scan_no=?1",
            params![no, name, note, pinned],
        )?;
        Ok(())
    }

    /// Delete scans by number and give the room back to the disk. A pinned scan refuses.
    pub fn remove(&mut self, numbers: &[i64]) -> Result<(), StoreError> {
        for &no in numbers {
            self.known(no)?;
            let pinned: bool =
                self.con
                    .query_row("SELECT pinned FROM scans WHERE scan_no=?1", [no], |row| {
                        row.get(0)
                    })?;
            if pinned {
                return Err(StoreError::Invalid(format!(
                    "scan #{no} is pinned; unpin it first"
                )));
            }
        }
        let transaction = self
            .con
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for &no in numbers {
            clear(&transaction, no)?;
            transaction.execute("DELETE FROM scans WHERE scan_no=?1", [no])?;
        }
        transaction.execute_batch(
            "DELETE FROM bodies WHERE body_id NOT IN (SELECT body_id FROM scan_bodies);
             DELETE FROM dictionaries WHERE dictionary_id NOT IN
               (SELECT dictionary_id FROM bodies WHERE dictionary_id IS NOT NULL);
             DELETE FROM link_blocks WHERE block_id NOT IN (SELECT block_id FROM page_blocks);
             DELETE FROM block_links WHERE block_id NOT IN (SELECT block_id FROM link_blocks);",
        )?;
        transaction.commit()?;
        let mut vacuum = self.con.prepare("PRAGMA incremental_vacuum")?;
        let mut steps = vacuum.query([])?;
        while steps.next()?.is_some() {}
        Ok(())
    }

    fn known(&self, no: i64) -> Result<(), StoreError> {
        self.con
            .query_row("SELECT 1 FROM scans WHERE scan_no=?1", [no], |_| Ok(()))
            .optional()?
            .ok_or_else(|| StoreError::Invalid(format!("the site file has no scan #{no}")))
    }
}

fn read_only(path: &Path) -> Result<Connection, StoreError> {
    let con = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    // One moment of the file, whatever happens to it meanwhile.
    con.execute_batch("BEGIN")?;
    Ok(con)
}

fn pragma(con: &Connection, name: &str) -> rusqlite::Result<i64> {
    con.query_row(&format!("PRAGMA {name}"), [], |row| row.get(0))
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn register(
    site: &Connection,
    scan: &Connection,
    audit: Option<&Connection>,
    path: &Path,
) -> Result<i64, StoreError> {
    let (uuid, start_url, started, finished, state): (
        String,
        String,
        String,
        Option<String>,
        String,
    ) = scan.query_row(
        "SELECT scan_uuid, coalesce(start_url,''), created_at, finished_at, lifecycle FROM scan WHERE singleton=1",
        [],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        },
    )?;
    let pages: i64 = scan.query_row("SELECT count(*) FROM pages", [], |row| row.get(0))?;
    let issues: Option<i64> = match audit {
        Some(audit) => audit
            .query_row(
                "SELECT item_count FROM collections WHERE pointer='/issues'",
                [],
                |row| row.get(0),
            )
            .optional()?,
        None => None,
    };
    let size = |path: &Path| std::fs::metadata(path).map_or(0, |file| file.len() as i64);
    let bytes = size(path) + size(&audit_v2_path(path));
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    // What the scan history says about the file; the history shows it once the file is gone.
    let history = crate::history::metadata(path)
        .ok()
        .map(|record| serde_json::to_string(&record))
        .transpose()?;
    let known: Option<i64> = site
        .query_row(
            "SELECT scan_no FROM scans WHERE scan_uuid=?1",
            [&uuid],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(no) = known {
        clear(site, no)?;
        site.execute(
            "UPDATE scans SET start_url=?2, started_at=?3, finished_at=?4, state=?5, pages=?6, \
             issues=?7, file_bytes=?8, file_name=?9, history_json=?10, \
             added_at=strftime('%Y-%m-%dT%H:%M:%SZ','now') WHERE scan_no=?1",
            params![no, start_url, started, finished, state, pages, issues, bytes, name, history],
        )?;
        return Ok(no);
    }
    site.execute(
        "INSERT INTO scans(scan_uuid, start_url, started_at, finished_at, state, pages, issues, \
         file_bytes, file_name, history_json) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![uuid, start_url, started, finished, state, pages, issues, bytes, name, history],
    )?;
    Ok(site.last_insert_rowid())
}

fn clear(site: &Connection, no: i64) -> Result<(), StoreError> {
    for table in ["parts", "tables", "chunks", "scan_bodies", "page_blocks"] {
        site.execute(&format!("DELETE FROM {table} WHERE scan_no=?1"), [no])?;
    }
    Ok(())
}

/// Tables that are stored in a form of their own.
fn special(part: &str, name: &str) -> bool {
    part == "scan" && matches!(name, "links" | "bodies")
}

fn put_part(site: &Connection, from: &Connection, no: i64, part: &str) -> Result<(), StoreError> {
    let mut read = from.prepare(
        "SELECT type, name, sql FROM sqlite_master WHERE sql IS NOT NULL \
         AND name NOT LIKE 'sqlite_%' ORDER BY rowid",
    )?;
    let schema: Vec<(String, String, String)> = read
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<Result<_, _>>()?;
    site.execute(
        "INSERT INTO parts VALUES(?1,?2,?3,?4,?5,?6)",
        params![
            no,
            part,
            pragma(from, "application_id")?,
            pragma(from, "user_version")?,
            pragma(from, "page_size")?,
            serde_json::to_string(&schema)?
        ],
    )?;
    let mut add = site.prepare("INSERT INTO chunks VALUES(?1,?2,?3,?4,?5,?6)")?;
    for (_, name, _) in schema.iter().filter(|(kind, ..)| kind == "table") {
        let mut stored = 0;
        let mut store = |chunk: Chunk| -> Result<(), StoreError> {
            if !special(part, name) {
                add.execute(params![
                    no,
                    part,
                    name,
                    stored,
                    chunk.rows as i64,
                    chunk.data
                ])?;
                stored += 1;
            }
            Ok(())
        };
        let (columns, rows, digest) = each_row(from, name, &mut store)?;
        site.execute(
            "INSERT INTO tables VALUES(?1,?2,?3,?4,?5,?6)",
            params![no, part, name, columns as i64, rows as i64, digest],
        )?;
    }
    if part == "scan" {
        links::put(site, from, no)?;
        sources::put(site, from, no)?;
    }
    Ok(())
}

/// Pack every row of a table in its stored order: columns, rows and digest come back.
fn each_row(
    from: &Connection,
    name: &str,
    store: &mut dyn FnMut(Chunk) -> Result<(), StoreError>,
) -> Result<(usize, usize, String), StoreError> {
    let table = quoted(name);
    let mut read = from
        .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
        .or_else(|_| from.prepare(&format!("SELECT * FROM {table}")))?;
    let columns = read.column_count();
    let mut packer = Packer::new(columns);
    let mut rows = read.query([])?;
    let mut count = 0;
    while let Some(row) = rows.next()? {
        count += 1;
        if let Some(chunk) = packer.row(row)? {
            store(chunk)?;
        }
    }
    let (rest, digest) = packer.finish()?;
    if let Some(chunk) = rest {
        store(chunk)?;
    }
    Ok((columns, count, digest))
}

/// One value as it is stored, to be written elsewhere without a copy.
fn cell<'a>(row: &'a rusqlite::Row<'_>, index: usize) -> rusqlite::Result<ToSqlOutput<'a>> {
    row.get_ref(index).map(ToSqlOutput::Borrowed)
}

/// Write one part into an open empty database.
fn restore(site: &Connection, no: i64, part: &str, out: &Connection) -> Result<(), StoreError> {
    let schema: String = site.query_row(
        "SELECT schema_json FROM parts WHERE scan_no=?1 AND part=?2",
        params![no, part],
        |row| row.get(0),
    )?;
    let schema: Vec<(String, String, String)> = serde_json::from_str(&schema)?;
    let tables = schema.iter().filter(|(kind, ..)| kind == "table");
    for (_, _, sql) in tables.clone() {
        out.execute_batch(sql)?;
    }
    for (_, name, _) in tables.clone().filter(|(_, name, _)| !special(part, name)) {
        restore_table(site, no, part, name, out)?;
    }
    if part == "scan" {
        links::take(site, out, no)?;
        sources::take(site, out, no)?;
        // The rows above are judged by the same digest as every other table.
        for name in ["links", "bodies"] {
            let (_, _, digest) = each_row(out, name, &mut |_| Ok(()))?;
            expect_digest(site, no, part, name, &digest)?;
        }
    }
    // Indexes come last: filling a table is faster without them.
    for (_, _, sql) in schema.iter().filter(|(kind, ..)| kind != "table") {
        out.execute_batch(sql)?;
    }
    Ok(())
}

fn restore_table(
    site: &Connection,
    no: i64,
    part: &str,
    name: &str,
    out: &Connection,
) -> Result<(), StoreError> {
    let columns: i64 = site.query_row(
        "SELECT columns FROM tables WHERE scan_no=?1 AND part=?2 AND name=?3",
        params![no, part, name],
        |row| row.get(0),
    )?;
    let columns = columns as usize;
    let places = vec!["?"; columns].join(",");
    let mut add = out.prepare(&format!("INSERT INTO {} VALUES({places})", quoted(name)))?;
    let mut digest = Sha256::new();
    let mut read = site.prepare(
        "SELECT rows, data FROM chunks WHERE scan_no=?1 AND part=?2 AND name=?3 ORDER BY seq",
    )?;
    let mut chunks = read.query(params![no, part, name])?;
    while let Some(chunk) = chunks.next()? {
        let rows: i64 = chunk.get(0)?;
        let data = chunk
            .get_ref(1)?
            .as_blob()
            .map_err(|_| damaged("a chunk"))?;
        unpack(
            data,
            rows as usize,
            columns,
            &mut digest,
            |row: &[Value]| {
                add.execute(params_from_iter(row))?;
                Ok(())
            },
        )?;
    }
    expect_digest(site, no, part, name, &format!("{:x}", digest.finalize()))
}

fn expect_digest(
    site: &Connection,
    no: i64,
    part: &str,
    name: &str,
    digest: &str,
) -> Result<(), StoreError> {
    let stored: String = site.query_row(
        "SELECT digest FROM tables WHERE scan_no=?1 AND part=?2 AND name=?3",
        params![no, part, name],
        |row| row.get(0),
    )?;
    if stored != digest {
        return Err(damaged(&format!(
            "table {name} of scan #{no} does not match its digest"
        )));
    }
    Ok(())
}

/// Read a stored scan back in full; every table must match the digest of its source.
fn verify(site: &Connection, no: i64) -> Result<(), StoreError> {
    let mut parts = site.prepare("SELECT part FROM parts WHERE scan_no=?1")?;
    let parts: Vec<String> = parts
        .query_map([no], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    for part in parts {
        // An unnamed database lives in a temporary file and leaves nothing behind.
        let out = Connection::open("")?;
        out.execute_batch("PRAGMA synchronous=OFF; PRAGMA foreign_keys=OFF; BEGIN")?;
        restore(site, no, &part, &out)?;
    }
    Ok(())
}

fn take_part(site: &Connection, no: i64, part: &str, path: &Path) -> Result<(), StoreError> {
    let (application, version, page): (i64, i64, i64) = site.query_row(
        "SELECT application_id, user_version, page_size FROM parts WHERE scan_no=?1 AND part=?2",
        params![no, part],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let out = Connection::open(path)?;
    out.execute_batch(&format!(
        "PRAGMA page_size={page}; PRAGMA journal_mode=DELETE; PRAGMA synchronous=OFF; \
         PRAGMA foreign_keys=OFF; BEGIN; PRAGMA application_id={application}; \
         PRAGMA user_version={version};"
    ))?;
    restore(site, no, part, &out)?;
    out.execute_batch("COMMIT")?;
    out.close().map_err(|(_, error)| error)?;
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)?
        .sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests;
