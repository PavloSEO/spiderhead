//! Links as shared blocks.
//!
//! A menu puts the same links on every page. A page's links are cut into blocks where
//! the content says so, not at fixed places; an equal block is stored once for the site,
//! whatever page or scan it comes from.

use std::collections::HashMap;

use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};

use super::cell;
use super::pack::{damaged, number};
use crate::error::StoreError;

/// A block ends after a link whose hash divides by this: blocks of about this many links.
const BLOCK: u64 = 24;

pub(super) const SCHEMA: &str = "
CREATE TABLE urls (url_id INTEGER PRIMARY KEY, url TEXT NOT NULL UNIQUE);
CREATE TABLE link_texts (text_id INTEGER PRIMARY KEY, text TEXT NOT NULL UNIQUE);
CREATE TABLE link_kinds (
  kind_id INTEGER PRIMARY KEY, evidence_representation TEXT NOT NULL, anchor_source TEXT NOT NULL,
  nofollow INTEGER NOT NULL, position TEXT NOT NULL, rel_json TEXT NOT NULL, target TEXT NOT NULL,
  UNIQUE (evidence_representation, anchor_source, nofollow, position, rel_json, target));
CREATE TABLE link_blocks (block_id INTEGER PRIMARY KEY, hash BLOB NOT NULL UNIQUE);
CREATE TABLE block_links (
  block_id INTEGER NOT NULL, seq INTEGER NOT NULL, destination_url_id INTEGER NOT NULL,
  anchor_id INTEGER NOT NULL, kind_id INTEGER NOT NULL, raw_href_id INTEGER NOT NULL,
  PRIMARY KEY (block_id, seq)) WITHOUT ROWID;
CREATE INDEX block_links_in ON block_links(destination_url_id);
CREATE TABLE page_blocks (
  scan_no INTEGER NOT NULL, source_url_id INTEGER NOT NULL, first_link_id INTEGER NOT NULL,
  first_ordinal INTEGER NOT NULL, source_document_id INTEGER, block_id INTEGER NOT NULL,
  PRIMARY KEY (scan_no, source_url_id, first_link_id)) WITHOUT ROWID;
CREATE INDEX page_blocks_in ON page_blocks(block_id);
";

/// Ids handed out by one text table of the site file, remembered while a scan is packed.
struct Ids {
    known: HashMap<String, i64>,
    find: &'static str,
    add: &'static str,
}

impl Ids {
    fn id(&mut self, site: &Connection, text: &str) -> Result<i64, StoreError> {
        if let Some(id) = self.known.get(text) {
            return Ok(*id);
        }
        let found = site
            .prepare_cached(self.find)?
            .query_row([text], |row| row.get(0))
            .optional()?;
        let id = match found {
            Some(id) => id,
            None => {
                site.prepare_cached(self.add)?.execute([text])?;
                site.last_insert_rowid()
            }
        };
        self.known.insert(text.to_owned(), id);
        Ok(id)
    }
}

/// The part of a page's links that is not closed yet.
struct Open {
    source: i64,
    document: Option<i64>,
    first_link: i64,
    first_ordinal: i64,
    links: Vec<[i64; 4]>,
}

/// Store the links of the scan behind `scan` and return how many there are.
pub(super) fn put(site: &Connection, scan: &Connection, no: i64) -> Result<u64, StoreError> {
    let mut urls = Ids {
        known: HashMap::new(),
        find: "SELECT url_id FROM urls WHERE url=?1",
        add: "INSERT INTO urls(url) VALUES(?1)",
    };
    let mut texts = Ids {
        known: HashMap::new(),
        find: "SELECT text_id FROM link_texts WHERE text=?1",
        add: "INSERT INTO link_texts(text) VALUES(?1)",
    };
    // Every address of the scan gets its id in the site file.
    let mut site_ids: HashMap<i64, i64> = HashMap::new();
    let mut read = scan.prepare("SELECT url_id, url FROM urls")?;
    let mut rows = read.query([])?;
    while let Some(row) = rows.next()? {
        let url = row
            .get_ref(1)?
            .as_str()
            .map_err(|_| damaged("an address"))?;
        site_ids.insert(row.get(0)?, urls.id(site, url)?);
    }
    let mut kinds: HashMap<Vec<u8>, i64> = HashMap::new();
    let mut blocks: HashMap<[u8; 32], i64> = HashMap::new();
    let mut open: Option<Open> = None;
    let mut count = 0;
    let mut read = scan.prepare(
        "SELECT link_id, source_url_id, destination_url_id, source_document_id, ordinal, anchor, \
         raw_href, evidence_representation, anchor_source, nofollow, position, rel_json, target \
         FROM links ORDER BY link_id",
    )?;
    let mut rows = read.query([])?;
    while let Some(row) = rows.next()? {
        count += 1;
        let site_id = |id: i64| {
            site_ids
                .get(&id)
                .copied()
                .ok_or_else(|| damaged("a link to an unknown address"))
        };
        let (link, ordinal): (i64, i64) = (row.get(0)?, row.get(4)?);
        let source = site_id(row.get(1)?)?;
        let document: Option<i64> = row.get(3)?;
        let mut text = |index: usize| -> Result<i64, StoreError> {
            let text = row
                .get_ref(index)?
                .as_str()
                .map_err(|_| damaged("a link text"))?;
            texts.id(site, text)
        };
        let (anchor, href) = (text(5)?, text(6)?);
        let links = [
            site_id(row.get(2)?)?,
            anchor,
            kind_id(site, &mut kinds, row)?,
            href,
        ];
        let continues = open.as_ref().is_some_and(|open| {
            let length = open.links.len() as i64;
            open.source == source
                && open.document == document
                && open.first_link + length == link
                && open.first_ordinal + length == ordinal
        });
        if !continues {
            if let Some(done) = open.take() {
                close(site, no, &mut blocks, done)?;
            }
        }
        let block = open.get_or_insert_with(|| Open {
            source,
            document,
            first_link: link,
            first_ordinal: ordinal,
            links: Vec::new(),
        });
        block.links.push(links);
        if mix(&links).is_multiple_of(BLOCK) {
            if let Some(done) = open.take() {
                close(site, no, &mut blocks, done)?;
            }
        }
    }
    if let Some(done) = open {
        close(site, no, &mut blocks, done)?;
    }
    Ok(count)
}

fn mix(link: &[i64; 4]) -> u64 {
    link.iter().fold(0xcbf2_9ce4_8422_2325, |hash: u64, part| {
        let hash = (hash ^ *part as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        hash ^ (hash >> 29)
    })
}

fn kind_id(
    site: &Connection,
    kinds: &mut HashMap<Vec<u8>, i64>,
    row: &rusqlite::Row<'_>,
) -> Result<i64, StoreError> {
    let mut key = Vec::new();
    for index in [7, 8, 10, 11, 12] {
        let text = row
            .get_ref(index)?
            .as_bytes()
            .map_err(|_| damaged("a link kind"))?;
        number(&mut key, text.len() as u64);
        key.extend(text);
    }
    let nofollow: i64 = row.get(9)?;
    key.push(nofollow as u8);
    if let Some(id) = kinds.get(&key) {
        return Ok(*id);
    }
    let (rep, from, position, rel, target): (String, String, String, String, String) = (
        row.get(7)?,
        row.get(8)?,
        row.get(10)?,
        row.get(11)?,
        row.get(12)?,
    );
    let values = params![rep, from, nofollow, position, rel, target];
    site.execute(
        "INSERT OR IGNORE INTO link_kinds(evidence_representation, anchor_source, nofollow, \
         position, rel_json, target) VALUES(?1,?2,?3,?4,?5,?6)",
        values,
    )?;
    let id = site.query_row(
        "SELECT kind_id FROM link_kinds WHERE evidence_representation=?1 AND anchor_source=?2 \
         AND nofollow=?3 AND position=?4 AND rel_json=?5 AND target=?6",
        values,
        |row| row.get(0),
    )?;
    kinds.insert(key, id);
    Ok(id)
}

fn close(
    site: &Connection,
    no: i64,
    blocks: &mut HashMap<[u8; 32], i64>,
    done: Open,
) -> Result<(), StoreError> {
    let mut hash = Sha256::new();
    for part in done.links.iter().flatten() {
        hash.update(part.to_le_bytes());
    }
    let hash: [u8; 32] = hash.finalize().into();
    let id = match blocks.get(&hash) {
        Some(id) => *id,
        None => {
            let new = site
                .prepare_cached("INSERT OR IGNORE INTO link_blocks(hash) VALUES(?1)")?
                .execute([hash])?
                == 1;
            let id = site
                .prepare_cached("SELECT block_id FROM link_blocks WHERE hash=?1")?
                .query_row([hash], |row| row.get(0))?;
            if new {
                let mut add =
                    site.prepare_cached("INSERT INTO block_links VALUES(?1,?2,?3,?4,?5,?6)")?;
                for (seq, [to, anchor, kind, href]) in done.links.iter().enumerate() {
                    add.execute(params![id, seq as i64, to, anchor, kind, href])?;
                }
            }
            blocks.insert(hash, id);
            id
        }
    };
    site.prepare_cached("INSERT INTO page_blocks VALUES(?1,?2,?3,?4,?5,?6)")?
        .execute(params![
            no,
            done.source,
            done.first_link,
            done.first_ordinal,
            done.document,
            id
        ])?;
    Ok(())
}

/// Write the links of scan `no` into the empty `links` table of `scan`.
pub(super) fn take(site: &Connection, scan: &Connection, no: i64) -> Result<u64, StoreError> {
    let mut scan_ids: HashMap<i64, i64> = HashMap::new();
    let mut read = scan.prepare("SELECT url_id, url FROM urls")?;
    let mut rows = read.query([])?;
    let mut find = site.prepare("SELECT url_id FROM urls WHERE url=?1")?;
    while let Some(row) = rows.next()? {
        let id = find.query_row([cell(row, 1)?], |found| found.get(0))?;
        scan_ids.insert(id, row.get(0)?);
    }
    let local = |id: i64| {
        scan_ids
            .get(&id)
            .copied()
            .ok_or_else(|| damaged("a link to an address the scan does not have"))
    };
    let mut add = scan.prepare(
        "INSERT INTO links(link_id, source_url_id, destination_url_id, source_document_id, ordinal, \
         anchor, raw_href, evidence_representation, anchor_source, nofollow, position, rel_json, \
         target) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
    )?;
    let mut links = site.prepare(
        "SELECT l.destination_url_id, l.seq, a.text, h.text, k.evidence_representation, \
         k.anchor_source, k.nofollow, k.position, k.rel_json, k.target \
         FROM block_links l LEFT JOIN link_kinds k ON k.kind_id=l.kind_id \
         LEFT JOIN link_texts a ON a.text_id=l.anchor_id \
         LEFT JOIN link_texts h ON h.text_id=l.raw_href_id WHERE l.block_id=?1 ORDER BY l.seq",
    )?;
    let mut pages = site.prepare(
        "SELECT source_url_id, first_link_id, first_ordinal, source_document_id, block_id \
         FROM page_blocks WHERE scan_no=?1 ORDER BY first_link_id",
    )?;
    let mut blocks = pages.query([no])?;
    let mut count = 0;
    while let Some(page) = blocks.next()? {
        let source = local(page.get(0)?)?;
        let (link, ordinal): (i64, i64) = (page.get(1)?, page.get(2)?);
        let document: Option<i64> = page.get(3)?;
        let mut rows = links.query([page.get::<_, i64>(4)?])?;
        while let Some(row) = rows.next()? {
            let seq: i64 = row.get(1)?;
            add.execute(params![
                link + seq,
                source,
                local(row.get(0)?)?,
                document,
                ordinal + seq,
                cell(row, 2)?,
                cell(row, 3)?,
                cell(row, 4)?,
                cell(row, 5)?,
                cell(row, 6)?,
                cell(row, 7)?,
                cell(row, 8)?,
                cell(row, 9)?,
            ])?;
            count += 1;
        }
    }
    Ok(count)
}
