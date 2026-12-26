//! Page sources, stored once for all scans of the site.
//!
//! Pages of one site share their template, so a dictionary made from them compresses a
//! page several times better than it compresses alone. A scan file keeps a source as zlib;
//! the packed form is used only when packing that zlib text again gives the same bytes.

use std::collections::BTreeMap;
use std::io::Read;

use rusqlite::{params, Connection, OptionalExtension};

use super::cell;
use super::pack::damaged;
use crate::bodies::encode_body;
use crate::error::StoreError;

pub(super) const SCHEMA: &str = "
CREATE TABLE dictionaries (dictionary_id INTEGER PRIMARY KEY, data BLOB NOT NULL);
CREATE TABLE bodies (
  body_id INTEGER PRIMARY KEY, sha256 TEXT NOT NULL, codec TEXT NOT NULL,
  decoded_bytes INTEGER NOT NULL, stored_bytes INTEGER NOT NULL,
  dictionary_id INTEGER, data BLOB NOT NULL, UNIQUE (sha256, codec));
CREATE TABLE scan_bodies (
  scan_no INTEGER NOT NULL, seq INTEGER NOT NULL, body_id INTEGER NOT NULL,
  PRIMARY KEY (scan_no, seq)) WITHOUT ROWID;
CREATE INDEX scan_bodies_in ON scan_bodies(body_id);
";

const LEVEL: i32 = 9;
/// Fewer new sources than this do not repay a dictionary of their own.
const ENOUGH: i64 = 200;
const DICTIONARY_BYTES: usize = 256 << 10;
/// Text a dictionary is made from.
const SAMPLE_BYTES: usize = 24 << 20;

/// Store the sources of a scan that the site does not have yet.
pub(super) fn put(site: &Connection, scan: &Connection, no: i64) -> Result<(), StoreError> {
    let dictionary = dictionary(site, scan)?;
    let mut packer = match &dictionary {
        Some((_, data)) => Some(zstd::bulk::Compressor::with_dictionary(LEVEL, data)?),
        None => None,
    };
    let mut read = scan.prepare(
        "SELECT sha256, codec, decoded_bytes, stored_bytes, data FROM bodies ORDER BY rowid",
    )?;
    let mut find = site.prepare("SELECT body_id FROM bodies WHERE sha256=?1 AND codec=?2")?;
    let mut add = site.prepare(
        "INSERT INTO bodies(sha256, codec, decoded_bytes, stored_bytes, dictionary_id, data) \
         VALUES(?1,?2,?3,?4,?5,?6)",
    )?;
    let mut link = site.prepare("INSERT INTO scan_bodies VALUES(?1,?2,?3)")?;
    let mut rows = read.query([])?;
    let mut seq = 0;
    while let Some(row) = rows.next()? {
        let known: Option<i64> = find
            .query_row(params![cell(row, 0)?, cell(row, 1)?], |found| found.get(0))
            .optional()?;
        let id = match known {
            Some(id) => id,
            None => {
                let data = row
                    .get_ref(4)?
                    .as_blob()
                    .map_err(|_| damaged("a page source"))?;
                let codec: String = row.get(1)?;
                let packed = match (&mut packer, &dictionary) {
                    (Some(packer), Some((id, _))) => plain(&codec, data)
                        .map(|text| packer.compress(&text))
                        .transpose()?
                        .filter(|packed| packed.len() < data.len())
                        .map(|packed| (*id, packed)),
                    _ => None,
                };
                let (dictionary, data) = match &packed {
                    Some((id, packed)) => (Some(*id), packed.as_slice()),
                    None => (None, data),
                };
                let row = params![
                    cell(row, 0)?,
                    codec,
                    cell(row, 2)?,
                    cell(row, 3)?,
                    dictionary,
                    data
                ];
                add.execute(row)?;
                site.last_insert_rowid()
            }
        };
        link.execute(params![no, seq, id])?;
        seq += 1;
    }
    Ok(())
}

/// The text of a zlib source, when packing it again gives the same bytes.
fn plain(codec: &str, data: &[u8]) -> Option<Vec<u8>> {
    if codec != "zlib" {
        return None;
    }
    let text = unzip(data).ok()?;
    (encode_body(&text).ok()?.data == data).then_some(text)
}

fn unzip(data: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut text = Vec::new();
    flate2::read::ZlibDecoder::new(data).read_to_end(&mut text)?;
    Ok(text)
}

/// The dictionary for the new sources of a scan: one of their own when there are many,
/// else the latest of the site.
fn dictionary(site: &Connection, scan: &Connection) -> Result<Option<(i64, Vec<u8>)>, StoreError> {
    let mut known = site.prepare("SELECT 1 FROM bodies WHERE sha256=?1")?;
    let mut read =
        scan.prepare("SELECT rowid, sha256 FROM bodies WHERE codec='zlib' ORDER BY rowid")?;
    let mut new: Vec<i64> = Vec::new();
    let mut rows = read.query([])?;
    while let Some(row) = rows.next()? {
        if !known.exists([cell(row, 1)?])? {
            new.push(row.get(0)?);
        }
    }
    if (new.len() as i64) < ENOUGH {
        return Ok(site
            .query_row(
                "SELECT dictionary_id, data FROM dictionaries ORDER BY dictionary_id DESC LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?);
    }
    let mut source = scan.prepare("SELECT data FROM bodies WHERE rowid=?1")?;
    let (mut text, mut sizes) = (Vec::new(), Vec::new());
    for rowid in new.iter().step_by((new.len() / 400).max(1)) {
        let data: Vec<u8> = source.query_row([rowid], |row| row.get(0))?;
        if let Ok(page) = unzip(&data) {
            if page.is_empty() || text.len() + page.len() > SAMPLE_BYTES {
                continue;
            }
            sizes.push(page.len());
            text.extend(page);
        }
    }
    // Too little text to learn from is no error: the sources then stay as they are.
    let Ok(data) = zstd::dict::from_continuous(&text, &sizes, DICTIONARY_BYTES) else {
        return Ok(None);
    };
    site.execute("INSERT INTO dictionaries(data) VALUES(?1)", [&data])?;
    Ok(Some((site.last_insert_rowid(), data)))
}

/// Write the sources of scan `no` into the empty `bodies` table of `scan`.
pub(super) fn take(site: &Connection, scan: &Connection, no: i64) -> Result<(), StoreError> {
    let mut unpackers = BTreeMap::new();
    let mut read = site.prepare("SELECT dictionary_id, data FROM dictionaries")?;
    let mut rows = read.query([])?;
    while let Some(row) = rows.next()? {
        let data = row
            .get_ref(1)?
            .as_blob()
            .map_err(|_| damaged("a dictionary"))?;
        let unpacker = zstd::bulk::Decompressor::with_dictionary(data)?;
        unpackers.insert(row.get::<_, i64>(0)?, unpacker);
    }
    let mut read = site.prepare(
        "SELECT b.sha256, b.codec, b.decoded_bytes, b.stored_bytes, b.data, b.dictionary_id \
         FROM scan_bodies s JOIN bodies b USING(body_id) WHERE s.scan_no=?1 ORDER BY s.seq",
    )?;
    let mut add = scan.prepare(
        "INSERT INTO bodies(sha256, codec, decoded_bytes, stored_bytes, data) \
         VALUES(?1,?2,?3,?4,?5)",
    )?;
    let mut rows = read.query([no])?;
    while let Some(row) = rows.next()? {
        let data = row
            .get_ref(4)?
            .as_blob()
            .map_err(|_| damaged("a page source"))?;
        let again = match row.get::<_, Option<i64>>(5)? {
            Some(id) => {
                let size: i64 = row.get(2)?;
                let text = unpackers
                    .get_mut(&id)
                    .ok_or_else(|| damaged("a dictionary is missing"))?
                    .decompress(data, size as usize)?;
                Some(encode_body(&text)?.data)
            }
            None => None,
        };
        let data = again.as_deref().unwrap_or(data);
        add.execute(params![
            cell(row, 0)?,
            cell(row, 1)?,
            cell(row, 2)?,
            cell(row, 3)?,
            data
        ])?;
    }
    Ok(())
}
