//! What changed in the links that repeat across a site: its menus, footers and other blocks.
//!
//! A menu is not marked as such in a page, but its links stand on many pages. Two scans are
//! compared on the pages both of them read, so a longer crawl alone changes nothing.

use std::collections::{HashMap, HashSet};

use rusqlite::{params, OptionalExtension};
use serde::Serialize;

use super::SiteFile;
use crate::error::StoreError;

/// A link repeats when it stands on this share of the pages, and on at least [`FEW_PAGES`].
const SHARE: f64 = 0.1;
const FEW_PAGES: i64 = 3;
/// A link that stays is reported when this share of the pages gained or lost it.
const SPREAD: f64 = 0.2;

/// Repeated links that differ between two scans.
#[derive(Debug, Serialize)]
pub struct Changes {
    /// Number of the earlier scan.
    pub before: i64,
    /// Number of the later scan.
    pub after: i64,
    /// Pages with links that both scans read; every count below is out of these.
    pub pages: i64,
    /// Pages a link must stand on to count as repeated.
    pub repeated_from: i64,
    /// Repeated links in the earlier and in the later scan.
    pub repeated: [usize; 2],
    /// The differences, those on most pages first.
    pub changes: Vec<LinkChange>,
}

/// One repeated link that appeared, went away, or changed.
#[derive(Debug, Serialize)]
pub struct LinkChange {
    /// `added`, `removed`, `renamed` (new text), `retargeted` (new address) or `spread`.
    pub change: &'static str,
    /// Where on the page the link stands, as the scan recorded it.
    pub position: String,
    /// Address the link leads to; for `retargeted` the new one.
    pub url: String,
    /// Text of the link; for `renamed` the new one.
    pub anchor: String,
    /// The text or the address before the change.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub was: Option<String>,
    /// Pages with the link in the earlier scan.
    pub pages_before: i64,
    /// Pages with the link in the later scan.
    pub pages_after: i64,
    /// A page where the link stands now, or stood before it was removed.
    pub example: String,
}

/// Address, text and position of a link.
type Key = (i64, i64, String);

impl SiteFile {
    /// Compare the repeated links of scans `before` and `after`.
    pub fn link_changes(&self, before: i64, after: i64) -> Result<Changes, StoreError> {
        self.known(before)?;
        self.known(after)?;
        self.con.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS both_read (page INTEGER PRIMARY KEY); \
             DELETE FROM temp.both_read;",
        )?;
        self.con.execute(
            "INSERT INTO temp.both_read SELECT source_url_id FROM page_blocks WHERE scan_no=?1 \
             INTERSECT SELECT source_url_id FROM page_blocks WHERE scan_no=?2",
            params![before, after],
        )?;
        let pages: i64 = self
            .con
            .query_row("SELECT count(*) FROM temp.both_read", [], |row| row.get(0))?;
        let repeated_from = ((pages as f64 * SHARE).ceil() as i64).max(FEW_PAGES);
        let old = self.repeated(before, repeated_from)?;
        let new = self.repeated(after, repeated_from)?;
        let keys: HashSet<&Key> = old.keys().chain(new.keys()).collect();
        let mut found = Vec::new();
        for key in keys {
            let count = |known: &HashMap<Key, i64>, scan| match known.get(key) {
                Some(count) => Ok(*count),
                None => self.pages_with(scan, key),
            };
            let (was, is) = (count(&old, before)?, count(&new, after)?);
            let change = match (old.contains_key(key), new.contains_key(key)) {
                (false, true) if was * 2 < is => "added",
                (true, false) if is * 2 < was => "removed",
                _ if (is - was).abs() as f64 >= (pages as f64 * SPREAD).max(1.0) => "spread",
                _ => continue,
            };
            found.push((change, key.clone(), was, is));
        }
        found.sort();
        let mut changes = Vec::new();
        for (change, key, was, is) in pair_up(found) {
            let ((url, anchor, position), old) = key;
            let scan = if change == "removed" { before } else { after };
            changes.push(LinkChange {
                change,
                example: self.page_with(scan, &(url, anchor, position.clone()))?,
                url: self.text("SELECT url FROM urls WHERE url_id=?1", url)?,
                anchor: self.text("SELECT text FROM link_texts WHERE text_id=?1", anchor)?,
                was: match (change, old) {
                    ("renamed", Some(id)) => {
                        Some(self.text("SELECT text FROM link_texts WHERE text_id=?1", id)?)
                    }
                    (_, Some(id)) => Some(self.text("SELECT url FROM urls WHERE url_id=?1", id)?),
                    _ => None,
                },
                position,
                pages_before: was,
                pages_after: is,
            });
        }
        changes.sort_by(|a, b| {
            let reach = |change: &LinkChange| change.pages_before.max(change.pages_after);
            reach(b).cmp(&reach(a)).then_with(|| {
                (&a.position, &a.url, &a.anchor).cmp(&(&b.position, &b.url, &b.anchor))
            })
        });
        Ok(Changes {
            before,
            after,
            pages,
            repeated_from,
            repeated: [old.len(), new.len()],
            changes,
        })
    }

    /// Links of a scan that stand on `from` or more of the compared pages.
    fn repeated(&self, scan: i64, from: i64) -> Result<HashMap<Key, i64>, StoreError> {
        let mut read = self.con.prepare(
            "SELECT l.destination_url_id, l.anchor_id, k.position, \
             count(DISTINCT p.source_url_id) AS pages FROM temp.both_read b \
             CROSS JOIN page_blocks p ON p.scan_no=?1 AND p.source_url_id=b.page \
             JOIN block_links l ON l.block_id=p.block_id \
             LEFT JOIN link_kinds k ON k.kind_id=l.kind_id \
             GROUP BY 1, 2, 3 HAVING pages>=?2",
        )?;
        let rows = read.query_map([scan, from], |row| {
            Ok(((row.get(0)?, row.get(1)?, row.get(2)?), row.get(3)?))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    fn pages_with(&self, scan: i64, key: &Key) -> Result<i64, StoreError> {
        Ok(self
            .con
            .prepare_cached(&format!(
                "SELECT count(DISTINCT p.source_url_id) {WITH_LINK}"
            ))?
            .query_row(params![scan, key.0, key.1, key.2], |row| row.get(0))?)
    }

    fn page_with(&self, scan: i64, key: &Key) -> Result<String, StoreError> {
        let page = self
            .con
            .prepare_cached(&format!("SELECT min(p.source_url_id) {WITH_LINK}"))?
            .query_row(params![scan, key.0, key.1, key.2], |row| row.get(0))?;
        self.text("SELECT url FROM urls WHERE url_id=?1", page)
    }

    fn text(&self, sql: &str, id: i64) -> Result<String, StoreError> {
        let text = self
            .con
            .prepare_cached(sql)?
            .query_row([id], |row| row.get(0))
            .optional()?;
        Ok(text.unwrap_or_default())
    }
}

const WITH_LINK: &str = "FROM block_links l JOIN link_kinds k ON k.kind_id=l.kind_id \
     JOIN page_blocks p ON p.block_id=l.block_id AND p.scan_no=?1 \
     JOIN temp.both_read b ON b.page=p.source_url_id \
     WHERE l.destination_url_id=?2 AND l.anchor_id=?3 AND k.position=?4";

type Found = (&'static str, Key, i64, i64);
/// The same with the id of the text or address before the change.
type Paired = (&'static str, (Key, Option<i64>), i64, i64);

/// A removed and an added link that share the address or the text are one changed link.
fn pair_up(found: Vec<Found>) -> Vec<Paired> {
    let mut removed: Vec<Found> = Vec::new();
    let mut rest = Vec::new();
    for item in found {
        if item.0 == "removed" {
            removed.push(item);
        } else {
            rest.push(item);
        }
    }
    let mut out = Vec::new();
    for (change, key, was, is) in rest {
        let mut paired = None;
        if change == "added" {
            // With several candidates it is unknown which one became this link.
            let only = |same: &dyn Fn(&Key) -> bool| {
                let mut fit = (0..removed.len())
                    .filter(|at| removed[*at].1 .2 == key.2 && same(&removed[*at].1));
                fit.next().filter(|_| fit.next().is_none())
            };
            paired = match only(&|gone| gone.0 == key.0) {
                Some(at) => Some(("renamed", at)),
                None => only(&|gone| gone.1 == key.1).map(|at| ("retargeted", at)),
            };
        }
        match paired {
            Some((change, at)) => {
                let gone = removed.remove(at);
                let old = if change == "renamed" {
                    gone.1 .1
                } else {
                    gone.1 .0
                };
                out.push((change, (key, Some(old)), gone.2, is));
            }
            None => out.push((change, (key, None), was, is)),
        }
    }
    out.extend(
        removed
            .into_iter()
            .map(|(change, key, was, is)| (change, (key, None), was, is)),
    );
    out
}
