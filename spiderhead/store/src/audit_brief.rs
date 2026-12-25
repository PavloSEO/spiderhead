//! One short document that takes an agent from a finished crawl to work: what is
//! wrong, how to confirm each problem, what no crawler can judge and what to run next.

use std::collections::BTreeMap;
use std::path::Path;

use indexmap::IndexMap;
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Map, Value};
use spiderhead_formats::check_hints::{self, shell_word, HintTarget};
use spiderhead_formats::check_registry;

use crate::audit_v2::{audit_v2_path, AuditV2Reader};
use crate::error::StoreError;
use crate::finding_page::{grouped_findings, section};

/// Problems a brief explains unless told otherwise.
pub const BRIEF_PROBLEMS: i64 = 10;
/// Problems a brief explains at most.
pub const MAX_BRIEF_PROBLEMS: i64 = 50;
/// Site sections a problem names.
const PROBLEM_SECTIONS: usize = 4;
/// Site sections the manual review opens a page of.
const REVIEW_SECTIONS: usize = 8;

/// The command that prints the brief of `path`, given as `--scan` or `--project`.
pub fn brief_command(flag: &str, path: &str) -> String {
    format!("spiderhead audit-brief {flag} {}", shell_word(path))
}

fn invalid(message: impl Into<String>) -> StoreError {
    StoreError::Invalid(message.into())
}

/// The scan facts the brief needs beside its audit.
struct ScanFacts {
    start_url: String,
    pages: i64,
    queued: i64,
    /// Site section → `(pages, first page URL)`, largest first.
    sections: Vec<(String, i64, String)>,
}

fn scan_facts(path: &Path) -> Result<ScanFacts, StoreError> {
    let con = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let count = |sql: &str| con.query_row(sql, [], |row| row.get::<_, i64>(0));
    let mut sections: IndexMap<String, (i64, String)> = IndexMap::new();
    let mut statement = con.prepare(
        "SELECT u.url FROM pages p JOIN urls u USING(url_id) WHERE p.status_code=200 \
         AND lower(p.content_type) LIKE '%html%' ORDER BY p.page_ordinal",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let url: String = row.get(0)?;
        let entry = sections
            .entry(section(&url))
            .or_insert_with(|| (0, url.clone()));
        entry.0 += 1;
    }
    let mut sections: Vec<(String, i64, String)> = sections
        .into_iter()
        .map(|(name, (pages, url))| (name, pages, url))
        .collect();
    sections.sort_by_key(|(_, pages, _)| -pages);
    Ok(ScanFacts {
        start_url: con.query_row("SELECT start_url FROM scan WHERE singleton=1", [], |row| {
            row.get(0)
        })?,
        pages: count("SELECT COUNT(*) FROM pages")?,
        queued: count("SELECT COUNT(*) FROM frontier WHERE state='queued'")?,
        sections,
    })
}

/// One problem with its guidance, from a `grouped_findings` row.
fn problem(row: &Value, sections: &[Value], share: Option<f64>, target: &HintTarget) -> Value {
    let places: Vec<&Value> = sections
        .iter()
        .filter(|place| place["check"] == row["check"])
        .collect();
    // The example comes from the section with the most findings.
    let shown = places.first().copied().unwrap_or(row);
    let id = row["check"].as_str().unwrap_or_default();
    let meta = check_registry::builtin().ok().and_then(|r| r.get(id));
    let example = shown["example_urls"][0].as_str().unwrap_or_default();
    let target = HintTarget {
        url: example.to_owned(),
        page: shown["example_details"]["source_page"]
            .as_str()
            .unwrap_or(example)
            .to_owned(),
        ..target.clone()
    };
    let hint = check_hints::for_check(id);
    let mut out = Map::new();
    for key in ["check", "severity", "message", "findings"] {
        out.insert(key.into(), row[key].clone());
    }
    let counts: Map<String, Value> = places
        .iter()
        .take(PROBLEM_SECTIONS)
        .map(|place| {
            let name = place["section"].as_str().unwrap_or_default().to_owned();
            (name, place["findings"].clone())
        })
        .collect();
    out.insert("sections".into(), Value::Object(counts));
    out.insert("example_urls".into(), shown["example_urls"].clone());
    out.insert("evidence".into(), shown["example_details"].clone());
    if let Some(share) = share {
        out.insert(
            "caution".into(),
            json!(format!(
                "fires on {:.0}% of pages: either one template causes it or it does not matter \
                 here; confirm it on one page before reporting it",
                share * 100.0
            )),
        );
    }
    out.insert("fix".into(), json!(meta.and_then(|m| m.fix.clone())));
    out.insert(
        "verify".into(),
        json!(hint.map(|h| h.commands(&target)).unwrap_or_default()),
    );
    out.insert("look".into(), json!(hint.map(|h| h.look.clone())));
    if let Some(command) = meta
        .and_then(|m| m.doc_url.as_deref())
        .and_then(check_hints::playbook_command)
    {
        out.insert("playbook".into(), json!(command));
    }
    Value::Object(out)
}

/// Skipped checks that a setting or a connection would let run, by that setting.
fn not_measured(skipped: &[Value]) -> Value {
    const WHOLE_SITE: &str = "crawl the whole site: raise --max-urls";
    let mut by_enable: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut other = 0;
    for row in skipped {
        let id = row["id"].as_str().unwrap_or_default();
        let partial = row["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("crawl is partial"));
        let enable = check_hints::for_check(id).and_then(|hint| hint.enable.as_deref());
        match partial.then_some(WHOLE_SITE).or(enable) {
            Some(enable) => by_enable.entry(enable).or_default().push(id),
            None => other += 1,
        }
    }
    let mut groups: Vec<Value> = by_enable
        .into_iter()
        .map(|(enable, checks)| json!({"enable": enable, "checks": checks}))
        .collect();
    groups.sort_by_key(|group| -(group["checks"].as_array().map_or(0, Vec::len) as i64));
    json!({"can_be_enabled": groups, "not_applicable_or_unavailable": other})
}

/// What a person judges better than any check, with the pages to open.
fn manual_review(facts: &ScanFacts) -> Value {
    let pages: Vec<Value> = facts
        .sections
        .iter()
        .take(REVIEW_SECTIONS)
        .map(|(name, pages, url)| json!({"section": name, "pages": pages, "open": url}))
        .collect();
    json!({
        "open_one_page_per_section": pages,
        "on_each_page": [
            "On a phone and on a desktop: does the first screen say what this is and for whom?",
            "Is the text written for people, up to date and free of machine translation?",
            "Does the main button, form or phone link work, and is it clear what happens next?",
            "Search for the main phrase of the page: does the page answer what the top results answer?"
        ],
    })
}

/// The steps after the crawl, as commands for this site.
fn next_steps(facts: &ScanFacts, scan: &str, partial: bool) -> Vec<Value> {
    let site = shell_word(&facts.start_url);
    let scan = shell_word(scan);
    let mut steps = Vec::new();
    let mut step = |why: &str, command: String| {
        steps.push(json!({"why": why, "command": command}));
    };
    if partial || facts.queued > 0 {
        step(
            "The crawl did not cover the whole site; conclusions about it are not final.",
            format!("spiderhead crawl-site --url {site} --max-urls 10000"),
        );
    }
    let sample = facts
        .sections
        .iter()
        .find(|(name, ..)| name.ends_with("/*"))
        .map_or(facts.start_url.as_str(), |(_, _, url)| url.as_str());
    step(
        "Does the content depend on JavaScript? Repeat for one page of each section.",
        format!("spiderhead render-check --url {}", shell_word(sample)),
    );
    step(
        "Which pages and queries bring traffic: fix those first. Needs access to Search Console.",
        "spiderhead gsc-query --site-url <property> --dimensions page,query --row-limit 1000"
            .into(),
    );
    step(
        "What crawlers and AI bots really request, from the server log.",
        "spiderhead logs-import --project <project directory> --input <access.log>".into(),
    );
    step(
        "Can AI search read and cite the site?",
        format!("spiderhead agent-readiness-check --url {site}"),
    );
    step(
        "What competitors have that this site lacks: compare the sections of their sitemaps.",
        "spiderhead sitemap-crawl --url https://<competitor>/sitemap.xml".into(),
    );
    step(
        "Every finding of one check with its details.",
        format!("spiderhead scan-findings-page --scan {scan} --query <CHECK>"),
    );
    steps
}

/// The brief of the scan at `path`: `limit` problems, or only those of `check`.
pub fn audit_brief(
    path: &str,
    limit: i64,
    check: Option<&str>,
) -> Result<Map<String, Value>, StoreError> {
    if !(1..=MAX_BRIEF_PROBLEMS).contains(&limit) {
        return Err(invalid(format!(
            "brief limit must be from 1 to {MAX_BRIEF_PROBLEMS}"
        )));
    }
    let scan = std::path::absolute(path).map_err(|e| invalid(format!("{path}: {e}")))?;
    if !audit_v2_path(&scan).exists() {
        return Err(invalid(format!(
            "{} has no saved audit; finish the crawl or reanalyze the scan first",
            scan.display()
        )));
    }
    let facts = scan_facts(&scan)?;
    let reader = AuditV2Reader::new(&scan, true, true, None)?;
    let (filter, parameters) = match check {
        Some(check) => (
            "pointer='/issues' AND json_extract(value_json,'$.check')=?",
            vec![json!(check)],
        ),
        None => ("pointer='/issues'", Vec::new()),
    };
    let (total, matched, kinds, problems) =
        grouped_findings(&reader, 0, i64::MAX, false, filter, &parameters)?;
    let (.., sections) = grouped_findings(&reader, 0, i64::MAX, true, filter, &parameters)?;
    let header = reader.header.clone();
    let skipped: Vec<Value> = if reader.collections.contains_key("/run/checks_skipped") {
        reader.iter_collection("/run/checks_skipped")?
    } else {
        header["run"]["checks_skipped"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    };
    reader.close();
    let shares: BTreeMap<&str, f64> = header["summary"]["implausible_checks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| Some((row["check"].as_str()?, row["share"].as_f64()?)))
        .collect();
    let mut by_severity: IndexMap<String, i64> = IndexMap::new();
    for row in &problems {
        let severity = row["severity"].as_str().unwrap_or_default().to_owned();
        *by_severity.entry(severity).or_default() += row["findings"].as_i64().unwrap_or(0);
    }
    let scan_text = scan.display().to_string();
    let target = HintTarget {
        site: facts.start_url.clone(),
        scan: scan_text.clone(),
        ..HintTarget::default()
    };
    // What fires on most pages is a template or noise: it follows the specific problems.
    let share_of = |row: &Value| row["check"].as_str().and_then(|id| shares.get(id)).copied();
    let (specific, sitewide): (Vec<&Value>, Vec<&Value>) =
        problems.iter().partition(|row| share_of(row).is_none());
    let ordered: Vec<&Value> = specific.into_iter().chain(sitewide).collect();
    let explained: Vec<Value> = ordered
        .iter()
        .take(limit as usize)
        .map(|row| problem(row, &sections, share_of(row), &target))
        .collect();
    let rest: Map<String, Value> = ordered
        .iter()
        .skip(limit as usize)
        .map(|row| {
            let id = row["check"].as_str().unwrap_or_default().to_owned();
            (id, row["findings"].clone())
        })
        .collect();
    let partial = header["run"]["crawl_partial"].as_bool().unwrap_or(false);
    let mut out = json!({
        "ok": true,
        "scan": {
            "path": scan_text,
            "site": facts.start_url,
            "pages": facts.pages,
            "known_but_not_crawled": facts.queued,
            "partial": partial,
            "stopped_reason": header["run"]["crawl_stopped_reason"],
        },
        "findings": {
            "total": total, "matched": matched, "checks": kinds, "by_severity": by_severity
        },
        "problems": explained,
        "more_problems": rest,
    });
    if check.is_none() {
        out["review_by_hand"] = manual_review(&facts);
        out["not_measured"] = not_measured(&skipped);
        out["next_steps"] = json!(next_steps(&facts, &scan.display().to_string(), partial));
    }
    Ok(out.as_object().cloned().unwrap_or_default())
}
