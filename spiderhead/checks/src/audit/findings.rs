//! The findings of one audit.
//!
//! A large site gives millions of them, about a kilobyte each in memory. Only the latest
//! stay there; the rest wait in a temporary file, with their sort keys at hand.

use std::borrow::Cow;
use std::collections::hash_map::Entry::{Occupied, Vacant};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use super::fields::shared;
use super::model::Issue;
use super::pool::Pool;

/// Findings kept in memory before they move to the file.
const IN_MEMORY: usize = 20_000;

/// Findings in the order the rules added them; after aggregation, in report order.
#[derive(Debug)]
pub struct Findings {
    recent: Vec<Issue>,
    filed: Option<Filed>,
    room: usize,
}

/// Where a filed finding lies, and what it is sorted and counted by.
#[derive(Debug, Clone)]
struct Entry {
    check: &'static str,
    severity: &'static str,
    target: Option<Arc<str>>,
    offset: u64,
    length: u32,
}

#[derive(Debug)]
struct Filed {
    file: Mutex<File>,
    end: u64,
    entries: Vec<Entry>,
    targets: Pool,
    numbered: bool,
}

/// One finding as the counting passes see it.
pub struct Head<'a> {
    /// Check identifier.
    pub check: &'a str,
    /// Severity name.
    pub severity: &'a str,
}

impl Default for Findings {
    fn default() -> Self {
        Self::with_room(IN_MEMORY)
    }
}

impl Findings {
    /// Findings of which at most `room` stay in memory.
    pub fn with_room(room: usize) -> Self {
        Self {
            recent: Vec::new(),
            filed: None,
            room: room.max(1),
        }
    }

    /// Add a finding.
    pub fn push(&mut self, issue: Issue) {
        if self.recent.len() >= self.room && self.file_recent().is_err() {
            // No room on the disk: the audit goes on in memory.
            self.room = usize::MAX;
        }
        self.recent.push(issue);
    }

    /// The finding added last.
    pub fn last_mut(&mut self) -> Option<&mut Issue> {
        self.recent.last_mut()
    }

    /// Number of findings.
    pub fn len(&self) -> usize {
        self.filed.as_ref().map_or(0, |filed| filed.entries.len()) + self.recent.len()
    }

    /// No findings at all.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The findings still in memory: all of them on a small site.
    pub fn recent(&self) -> &[Issue] {
        &self.recent
    }

    /// Check and severity of every finding, without reading the file.
    pub fn heads(&self) -> impl Iterator<Item = Head<'_>> {
        self.filed
            .iter()
            .flat_map(|filed| &filed.entries)
            .map(|entry| Head {
                check: entry.check,
                severity: entry.severity,
            })
            .chain(self.recent.iter().map(|issue| Head {
                check: &issue.check,
                severity: &issue.severity,
            }))
    }

    /// Whether `check` found anything.
    pub fn has(&self, check: &str) -> bool {
        self.heads().any(|head| head.check == check)
    }

    /// Drop the findings of `check`.
    pub fn remove(&mut self, check: &str) {
        self.recent.retain(|issue| issue.check != check);
        if let Some(filed) = &mut self.filed {
            filed.entries.retain(|entry| entry.check != check);
        }
    }

    /// Every finding in order.
    pub fn iter(&self) -> impl Iterator<Item = Cow<'_, Issue>> {
        self.filed
            .iter()
            .flat_map(|filed| (0..filed.entries.len()).map(|at| Cow::Owned(filed.issue(at))))
            .chain(self.recent.iter().map(Cow::Borrowed))
    }

    fn file_recent(&mut self) -> std::io::Result<()> {
        if self.filed.is_none() {
            self.filed = Some(Filed {
                file: Mutex::new(tempfile::tempfile()?),
                end: 0,
                entries: Vec::new(),
                targets: Pool::default(),
                numbered: false,
            });
        }
        if let Some(filed) = &mut self.filed {
            filed.append(&self.recent)?;
            self.recent.clear();
        }
        Ok(())
    }

    /// Merge repeats into their first occurrence, sort by (severity, check, target) and
    /// number the findings; `linked` hears the number, check and target of each.
    pub(super) fn aggregate(&mut self, mut linked: impl FnMut(usize, &str, Option<&str>)) {
        if self.filed.is_none() || self.file_recent().is_err() {
            self.load();
            super::aggregate::arrange(&mut self.recent);
            for (at, issue) in self.recent.iter().enumerate() {
                linked(at + 1, &issue.check, issue.target_url.as_deref());
            }
            return;
        }
        if let Some(filed) = &mut self.filed {
            filed.arrange();
            for (at, entry) in filed.entries.iter().enumerate() {
                linked(at + 1, entry.check, entry.target.as_deref());
            }
        }
    }

    /// Take everything back into memory.
    fn load(&mut self) {
        if let Some(filed) = self.filed.take() {
            let mut all: Vec<Issue> = (0..filed.entries.len()).map(|at| filed.issue(at)).collect();
            all.append(&mut self.recent);
            self.recent = all;
        }
    }

    /// Every finding, in memory.
    pub fn into_vec(mut self) -> Vec<Issue> {
        self.load();
        self.recent
    }
}

impl Filed {
    fn append(&mut self, issues: &[Issue]) -> std::io::Result<()> {
        let mut text = Vec::new();
        let mut entries = Vec::with_capacity(issues.len());
        for issue in issues {
            let start = text.len();
            serde_json::to_writer(&mut text, &pack(issue))?;
            entries.push(Entry {
                check: shared(&issue.check),
                severity: shared(&issue.severity),
                target: issue
                    .target_url
                    .as_deref()
                    .map(|url| self.targets.share(url)),
                offset: self.end + start as u64,
                length: u32::try_from(text.len() - start).map_err(std::io::Error::other)?,
            });
        }
        let file = self.file.get_mut().unwrap_or_else(|p| p.into_inner());
        file.seek(SeekFrom::Start(self.end))?;
        file.write_all(&text)?;
        self.end += text.len() as u64;
        self.entries.append(&mut entries);
        Ok(())
    }

    /// Read one finding back.
    ///
    /// # Panics
    /// When the temporary file cannot be read: a report that silently misses findings
    /// would be worse.
    fn issue(&self, at: usize) -> Issue {
        let entry = &self.entries[at];
        let mut text = vec![0; entry.length as usize];
        let mut file = self.file.lock().unwrap_or_else(|p| p.into_inner());
        let read = file
            .seek(SeekFrom::Start(entry.offset))
            .and_then(|_| file.read_exact(&mut text));
        drop(file);
        read.expect("temporary file of the audit findings is readable");
        let body = serde_json::from_slice(&text).expect("a filed finding is valid JSON");
        let mut issue = unpack(entry, body);
        if self.numbered {
            super::aggregate::number(&mut issue, at + 1);
        }
        issue
    }

    /// The same result as [`super::aggregate::arrange`] with few findings in memory.
    fn arrange(&mut self) {
        // Repeats share check and target, so sorting puts them side by side.
        let mut order: Vec<usize> = (0..self.entries.len()).collect();
        order.sort_by(|&a, &b| {
            let (a, b) = (&self.entries[a], &self.entries[b]);
            (a.check, &a.target).cmp(&(b.check, &b.target))
        });
        self.numbered = false;
        let mut dropped = vec![false; self.entries.len()];
        let mut from = 0;
        while from < order.len() {
            let first = &self.entries[order[from]];
            let run = order[from..]
                .iter()
                .take_while(|&&at| {
                    let entry = &self.entries[at];
                    entry.check == first.check && entry.target == first.target
                })
                .count();
            if run > 1 && first.target.is_some() {
                self.merge_run(&order[from..from + run], &mut dropped);
            }
            from += run;
        }
        let mut at = 0;
        self.entries.retain(|_| {
            at += 1;
            !dropped[at - 1]
        });
        self.entries.sort_by(|a, b| {
            let key = |entry: &Entry| super::aggregate::severity_rank(entry.severity);
            (key(a), a.check, a.target.as_deref().unwrap_or("None")).cmp(&(
                key(b),
                b.check,
                b.target.as_deref().unwrap_or("None"),
            ))
        });
        self.numbered = true;
    }

    /// Merge the findings at `run`, which share check and target, by their full identity.
    fn merge_run(&mut self, run: &[usize], dropped: &mut [bool]) {
        // Kept findings with their entry; `true` once something was merged into them.
        let mut kept: Vec<(usize, Issue, bool)> = Vec::new();
        let mut place = HashMap::new();
        for &at in run {
            let issue = self.issue(at);
            match place.entry(issue.dedupe_key()) {
                Occupied(first) => {
                    let (_, first, changed): &mut (usize, Issue, bool) = &mut kept[*first.get()];
                    first.merge(&issue);
                    *changed = true;
                    dropped[at] = true;
                }
                Vacant(slot) => {
                    slot.insert(kept.len());
                    kept.push((at, issue, false));
                }
            }
        }
        for (at, issue, _) in kept.iter().filter(|(_, _, changed)| *changed) {
            let last = self.entries.len();
            self.append(std::slice::from_ref(issue))
                .expect("temporary file of the audit findings is writable");
            self.entries.swap(*at, last);
            self.entries.pop();
        }
    }
}

/// The parts of a finding that are not in its [`Entry`] or assigned by numbering.
fn pack(issue: &Issue) -> Value {
    json!([
        issue.source,
        issue.message,
        issue.fix_hint,
        issue.status_code,
        issue.occurrences_count,
        issue.details,
        issue.locations,
        issue.group_id,
        issue.evidence,
    ])
}

fn unpack(entry: &Entry, mut body: Value) -> Issue {
    let mut take = |at: usize| body.get_mut(at).map(Value::take).unwrap_or_default();
    let text = |value: Value| match value {
        Value::String(text) => Some(text),
        _ => None,
    };
    let map = |value: Value| match value {
        Value::Object(map) => map,
        _ => Default::default(),
    };
    Issue {
        check: entry.check.to_owned(),
        severity: entry.severity.to_owned(),
        source: text(take(0)).unwrap_or_default(),
        message: text(take(1)).unwrap_or_default(),
        fix_hint: text(take(2)),
        target_url: entry.target.as_deref().map(str::to_owned),
        status_code: take(3).as_i64(),
        occurrences_count: take(4).as_i64().unwrap_or_default(),
        details: map(take(5)),
        locations: match take(6) {
            Value::Array(locations) => locations,
            _ => Vec::new(),
        },
        group_id: text(take(7)),
        id: None,
        fingerprint: None,
        evidence: map(take(8)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue(n: usize) -> Issue {
        // Repeats, image scopes, findings without a page, and floats in the details.
        let check = ["TITLE_MISSING", "IMG_LARGE", "H1_DUPLICATE", "HTTP_URL"][n % 4];
        let mut details = serde_json::Map::new();
        details.insert("ratio".into(), json!(0.1 + n as f64 / 7.0));
        if check == "IMG_LARGE" {
            details.insert("source_page".into(), json!(format!("/s{}", n % 3)));
            details.insert("target_scope".into(), json!(["", "a"][n % 2]));
        }
        Issue {
            check: check.into(),
            severity: ["critical", "warning", "notice", "opportunity"][n % 4].into(),
            source: "crawl".into(),
            message: format!("«{check}» № {n}"),
            fix_hint: (!n.is_multiple_of(5)).then(|| "fix".into()),
            target_url: (!n.is_multiple_of(11)).then(|| format!("/p{}", n * 7 % 90)),
            status_code: n.is_multiple_of(3).then_some(404),
            occurrences_count: 1,
            details,
            locations: vec![json!({"source_url": format!("/l{}", n % 13)})],
            group_id: None,
            id: None,
            fingerprint: None,
            evidence: Default::default(),
        }
    }

    fn rows(room: usize) -> (Vec<Issue>, Vec<String>) {
        let mut findings = Findings::with_room(room);
        for n in 0..500 {
            findings.push(issue(n));
            if let Some(last) = findings.last_mut() {
                last.evidence.insert("n".into(), json!(n));
            }
        }
        let mut links = Vec::new();
        findings.aggregate(|n, check, target| links.push(format!("{n} {check} {target:?}")));
        // A second pass, as after withheld checks.
        findings.remove("HTTP_URL");
        findings.aggregate(|n, check, target| links.push(format!("{n} {check} {target:?}")));
        assert!(!findings.has("HTTP_URL") && findings.has("IMG_LARGE"));
        assert_eq!(findings.heads().count(), findings.len());
        let seen: Vec<Issue> = findings.iter().map(Cow::into_owned).collect();
        assert_eq!(seen, findings.into_vec());
        (seen, links)
    }

    #[test]
    fn the_file_gives_the_same_findings_as_memory() {
        let memory = rows(usize::MAX);
        assert!(memory.0.len() > 100, "{}", memory.0.len());
        for room in [1, 7, 499] {
            assert_eq!(rows(room), memory, "room {room}");
        }
    }
}
