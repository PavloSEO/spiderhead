//! Duplicate finding keys fold the same way whether the audit is an in-memory
//! document or a source-backed audit.v2 reader: worst severity, summed
//! occurrences, and a `duplicate_keys` counter in the compare output.

use indexmap::IndexMap;
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use spiderhead_sf_import::compare_store::compare_to_files;
use spiderhead_sf_import::verification::AuditSource;
use spiderhead_store::audit_v2::{write_audit_v2, AuditV2Reader};
use std::fs;
use std::path::{Path, PathBuf};

fn pages() -> Vec<Value> {
    vec![json!({"url": "https://example.test/a", "status_code": 200})]
}

fn header(issues: &[Value]) -> Map<String, Value> {
    json!({
        "groups": [],
        "issues": issues,
        "pages": pages(),
        "run": {"crawl_config": {"limits.max_depth": 5, "rendering": false},
                "crawl_valid": true, "generated_at": "2026-01-01T10:00:00+00:00",
                "source": "https://example.test/"},
        "schema_version": "1.0",
        "summary": {"check_coverage": {"checks_silent_ids": []}, "evidence_contract": {}},
    })
    .as_object()
    .cloned()
    .expect("header")
}

fn before_issues() -> Vec<Value> {
    vec![
        json!({"check": "TITLE_MISSING", "target_url": "https://example.test/a",
               "severity": "warning", "occurrences_count": 1, "locations": [{"n": 1}]}),
        json!({"check": "TITLE_MISSING", "target_url": "https://example.test/a",
               "severity": "critical", "occurrences_count": 2, "locations": [{"n": 2}]}),
    ]
}

fn after_issues() -> Vec<Value> {
    vec![
        json!({"check": "TITLE_MISSING", "target_url": "https://example.test/a",
                "severity": "warning", "occurrences_count": 1}),
    ]
}

fn reader(dir: &Path, name: &str, issues: &[Value]) -> AuditV2Reader {
    let scan = dir.join(format!("{name}.sqlite"));
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/golden/raw-scans/basic/scan.sqlite");
    fs::copy(fixture, &scan).expect("copy scan");
    let binding = {
        let con = Connection::open_with_flags(&scan, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("open");
        let (uuid, rev, ver, wrev): (String, i64, String, String) = con
            .query_row(
                "SELECT scan_uuid,evidence_revision,writer_version,writer_revision FROM scan WHERE singleton=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .expect("scan row");
        json!({"scan_uuid": uuid, "evidence_revision": rev,
               "analyzer_version": ver, "analyzer_revision": wrev})
    };
    let mut colls = IndexMap::new();
    colls.insert("/issues".to_owned(), issues.to_vec());
    colls.insert("/pages".to_owned(), pages());
    write_audit_v2(
        &scan,
        &header(&[]),
        &colls,
        binding.as_object().expect("binding"),
    )
    .expect("write audit");
    AuditV2Reader::new(&scan, true, false, None).expect("reader")
}

/// The retained rows of one compare output file, one JSON row per line.
fn rows_of(out: &Path, file: &str) -> Vec<Value> {
    let manifest: Value =
        serde_json::from_str(&fs::read_to_string(out.join("compare.json")).expect("manifest"))
            .expect("manifest json");
    let rel = manifest["files"][file]["path"].as_str().expect("file path");
    fs::read_to_string(out.join(rel))
        .expect("rows")
        .lines()
        .map(|line| serde_json::from_str(line).expect("row"))
        .collect()
}

fn check_result(result: &Map<String, Value>, out: &Path) {
    assert_eq!(result["duplicate_keys"], json!({"before": 1, "after": 0}));
    assert_eq!(
        result["conservation"]["before_issues"],
        json!(1),
        "the repeated key is one compared finding"
    );
    assert_eq!(
        result["policies"]["duplicates"]
            .as_str()
            .map(|text| text.contains("fold") && text.contains("duplicate_keys")),
        Some(true)
    );
    // The key exists on both sides, so it is unchanged; its before-side
    // evidence carries the folded severity and count, not the first row's.
    let unchanged = rows_of(out, "unchanged");
    assert_eq!(unchanged.len(), 1);
    let before = &unchanged[0]["before"];
    assert_eq!(before["severity"], json!("critical"));
    assert_eq!(before["occurrences_count"], json!(3));
}

#[test]
fn document_mode_folds_and_counts_duplicate_keys() {
    let dir = tempfile::tempdir().expect("tmp");
    let (b, a) = (header(&before_issues()), header(&after_issues()));
    let out = dir.path().join("out");
    let result = compare_to_files(
        &AuditSource::Document(&b),
        &AuditSource::Document(&a),
        &out,
        false,
        None,
        "none",
        false,
        None,
        None,
    )
    .expect("compare");
    check_result(&result, &out);
}

#[test]
fn reader_mode_folds_and_counts_duplicate_keys() {
    let dir = tempfile::tempdir().expect("tmp");
    let before = reader(dir.path(), "before", &before_issues());
    let after = reader(dir.path(), "after", &after_issues());
    let out = dir.path().join("out");
    let result = compare_to_files(
        &AuditSource::Reader(&before),
        &AuditSource::Reader(&after),
        &out,
        false,
        None,
        "none",
        false,
        None,
        None,
    )
    .expect("compare");
    check_result(&result, &out);
}
