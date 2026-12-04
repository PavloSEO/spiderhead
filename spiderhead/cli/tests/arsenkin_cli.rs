//! The `arsenkin-*` commands on the CLI surface: flag shaping, validation before the spend
//! gate, and the gate itself. No request is sent: every case stops before the network.

use serde_json::Value;
use spiderhead_cli::{run, Output};

fn invoke(args: &[&str]) -> (i64, Value, String) {
    let argv: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    let mut out = Output::default();
    let code = run(&argv, &spiderhead_cli::registry(), &mut out).expect("run");
    let json = serde_json::from_str(&out.stdout).unwrap_or(Value::Null);
    (i64::from(code.0), json, out.stderr)
}

#[test]
fn soft_clustering_without_base_is_refused_with_no_request() {
    let (code, _, stderr) = invoke(&[
        "arsenkin-clustering",
        "--queries",
        "a b,c d",
        "--se",
        "1",
        "--region",
        "225",
        "--group",
        "soft",
        "--count",
        "3",
        "--ws",
        "exact",
        "--confirm-paid",
    ]);
    assert_ne!(code, 0);
    assert!(stderr.contains("requires ws to include base"), "{stderr}");
}

#[test]
fn comma_lists_count_as_the_estimate_and_the_gate_refuses() {
    let (code, doc, _) = invoke(&[
        "arsenkin-clustering",
        "--queries",
        "a b,c d,e f",
        "--se",
        "1",
        "--region",
        "225",
        "--group",
        "soft",
        "--count",
        "3",
        "--ws",
        "base,exact",
    ]);
    assert_eq!(code, 1);
    assert_eq!(doc["state"], "confirmation_required");
    assert_eq!(doc["estimate"]["units"], 3);
}

#[test]
fn engine_list_flag_takes_json() {
    let (_, doc, _) = invoke(&[
        "arsenkin-check-top",
        "--queries",
        "a b",
        "--se",
        "[{\"type\":2,\"region\":225}]",
    ]);
    assert_eq!(doc["state"], "confirmation_required");
    let (code, _, stderr) = invoke(&["arsenkin-check-top", "--queries", "a b", "--se", "nope"]);
    assert_ne!(code, 0);
    assert!(stderr.contains("--se must be JSON"), "{stderr}");
}

#[test]
fn required_fields_are_named() {
    let (code, _, stderr) = invoke(&[
        "arsenkin-relevant-url",
        "--queries",
        "a",
        "--se",
        "1",
        "--region",
        "1",
    ]);
    assert_ne!(code, 0);
    assert!(stderr.contains("host required"), "{stderr}");
}
