//! One copy of each repeated text while a rule holds every link of a scan.

use std::collections::HashSet;
use std::sync::Arc;

/// Hands out shared texts. A menu puts the same addresses and anchors on every page, so
/// links kept as separate strings took 1.2 GB on a site of 30,000 pages.
#[derive(Debug, Default)]
pub(super) struct Pool(HashSet<Arc<str>>);

impl Pool {
    /// The shared copy of `text`.
    pub(super) fn share(&mut self, text: &str) -> Arc<str> {
        if let Some(known) = self.0.get(text) {
            return known.clone();
        }
        let shared: Arc<str> = text.into();
        self.0.insert(shared.clone());
        shared
    }

    /// The text of one column; empty when it is missing or not text.
    pub(super) fn column(&mut self, row: &rusqlite::Row<'_>, index: usize) -> Arc<str> {
        let text = row.get_ref(index).ok().and_then(|cell| cell.as_str().ok());
        self.share(text.unwrap_or_default())
    }
}
