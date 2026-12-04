//! Logs API export over the stub transport: evaluate, create/reuse, poll with backoff,
//! multi-part streaming into the output file, clean, and the refusal paths.

mod common;

use std::path::PathBuf;

use serde_json::{json, Value};
use spiderhead_core::host::FakeHost;
use spiderhead_sources::http::Sleeper;
use spiderhead_sources::metrika::{MetrikaClient, MetrikaEnv, SpendSink, ROW_CAP};
use spiderhead_sources::metrika_logs::{export_logs, LogsFail, LogsOutcome, LogsRequest};

use common::{absent_config_root, StubTransport};

struct Run {
    result: Result<LogsOutcome, LogsFail>,
    urls: Vec<String>,
    sleeps: Vec<f64>,
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("metrika-logs-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn ok(body: Value) -> Value {
    json!({"status": 200, "body": body})
}

fn text(body: &str) -> Value {
    json!({"status": 200, "body": body})
}

fn go(responses: Vec<Value>, out: &std::path::Path, source: &str, fields: &[&str]) -> Run {
    let transport = StubTransport::new(&responses);
    let (sleeper, pauses) = Sleeper::recording();
    let host = FakeHost::default();
    let root = absent_config_root();
    let spend = |_: &spiderhead_sources::spend::Record| Ok(json!({"ok": true}));
    let spend: &SpendSink = &spend;
    let env = MetrikaEnv {
        host: &host,
        root: &root,
        transport: &transport,
        sleeper: &sleeper,
        spend: Some(spend),
        now: Some(1_789_000_000),
        zoneinfo: None,
        row_cap: ROW_CAP,
    };
    let counter = json!("123");
    let request = LogsRequest {
        counter: &counter,
        source,
        date1: "2026-11-01",
        date2: "2026-11-02",
        fields: fields.iter().map(|f| (*f).to_owned()).collect(),
        out,
    };
    let result = futures_block(async {
        let client = MetrikaClient::new(&env, Some("tok")).map_err(LogsFail::from)?;
        export_logs(&env, &client, &request).await
    });
    let urls = transport
        .recorded()
        .iter()
        .map(|r| {
            format!(
                "{} {}",
                r["method"].as_str().unwrap(),
                r["url"].as_str().unwrap()
            )
        })
        .collect();
    let sleeps = pauses.lock().unwrap().clone();
    Run {
        result,
        urls,
        sleeps,
    }
}

fn futures_block<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

fn evaluation(possible: bool) -> Value {
    ok(json!({"log_request_evaluation": {
        "possible": possible, "max_possible_day_quantity": 1, "log_request_sum_max_size": 1000}}))
}

fn request_json(status: &str, parts: usize) -> Value {
    json!({
        "request_id": 77, "status": status, "source": "visits",
        "date1": "2026-11-01", "date2": "2026-11-02",
        "fields": ["ym:s:clientID", "ym:s:visitID", "ym:s:dateTime", "ym:s:startURL", "ym:s:lastTrafficSource"],
        "parts": (0..parts).map(|i| json!({"part_number": i, "size": 10})).collect::<Vec<_>>(),
    })
}

#[test]
fn multi_part_export_streams_all_parts_and_cleans() {
    let dir = scratch("multi");
    let out = dir.join("visits.tsv");
    let run = go(
        vec![
            evaluation(true),
            ok(json!({"requests": []})),
            ok(json!({"log_request": request_json("created", 0)})),
            ok(json!({"requests": [request_json("created", 0)]})),
            ok(json!({"requests": [request_json("processed", 3)]})),
            text("a\tb\n1\t2\n"),
            text("a\tb\n3\t4\n5\t6\n"),
            text("a\tb\n7\t8\n"),
            ok(json!({"log_request": request_json("cleaned_by_user", 3)})),
        ],
        &out,
        "visits",
        &[],
    );
    let done = run.result.expect("export succeeds");
    assert_eq!((done.rows, done.parts), (4, 3));
    assert!(done.cleaned && !done.reused);
    assert_eq!(
        std::fs::read_to_string(&out).unwrap(),
        "a\tb\n1\t2\n3\t4\n5\t6\n7\t8\n"
    );
    assert!(!dir.join("visits.tsv.partial").exists());
    assert_eq!(run.sleeps, vec![2.0, 4.0]);
    let methods: Vec<&str> = run
        .urls
        .iter()
        .map(|u| u.split('?').next().unwrap())
        .collect();
    assert!(methods[0].ends_with(
        "GET https://api-metrika.yandex.net/management/v1/counter/123/logrequests/evaluate"
    ));
    assert!(
        run.urls[0].contains("fields=ym%3As%3AclientID"),
        "default fields sent"
    );
    assert!(methods[2].starts_with("POST") && methods[2].ends_with("/logrequests"));
    assert!(methods[5].ends_with("/logrequest/77/part/0/download"));
    assert!(methods[7].ends_with("/logrequest/77/part/2/download"));
    assert!(methods[8].starts_with("POST") && methods[8].ends_with("/logrequest/77/clean"));
}

#[test]
fn evaluate_false_refuses_with_the_api_reason_and_creates_nothing() {
    let dir = scratch("eval");
    let out = dir.join("visits.tsv");
    let run = go(vec![evaluation(false)], &out, "visits", &[]);
    match run.result {
        Err(LogsFail::Refused(reason)) => {
            assert!(reason.contains("cannot build"), "{reason}");
            assert!(reason.contains("1 day"), "{reason}");
        }
        other => panic!("expected refusal, got {other:?}"),
    }
    assert_eq!(run.urls.len(), 1, "only the evaluate call is made");
    assert!(!out.exists());
}

#[test]
fn an_identical_existing_request_is_reused() {
    let dir = scratch("reuse");
    let out = dir.join("visits.csv");
    let run = go(
        vec![
            evaluation(true),
            ok(json!({"requests": [request_json("processed", 1)]})),
            text("url\tnote\nhttps://x/?a=1,2\tsay \"hi\"\n"),
            ok(json!({"log_request": request_json("cleaned_by_user", 1)})),
        ],
        &out,
        "visits",
        &[],
    );
    let done = run.result.expect("export succeeds");
    assert!(done.reused);
    assert_eq!(done.format, "csv");
    assert!(run
        .urls
        .iter()
        .all(|u| !u.starts_with("POST") || u.contains("/clean")));
    assert_eq!(
        std::fs::read_to_string(&out).unwrap(),
        "url,note\n\"https://x/?a=1,2\",\"say \"\"hi\"\"\"\n"
    );
}

#[test]
fn quota_exhaustion_lists_existing_requests_and_leaves_them() {
    let dir = scratch("quota");
    let out = dir.join("visits.tsv");
    let mut other = request_json("processed", 1);
    other["date1"] = json!("2026-01-01");
    let run = go(
        vec![
            evaluation(true),
            ok(json!({"requests": [other]})),
            json!({"status": 400, "body": {"message": "Log requests quota exceeded"}}),
        ],
        &out,
        "visits",
        &[],
    );
    match run.result {
        Err(LogsFail::Refused(reason)) => {
            assert!(reason.contains("77 (processed)"), "{reason}");
            assert!(reason.contains("untouched"), "{reason}");
        }
        other => panic!("expected refusal, got {other:?}"),
    }
    assert!(run.urls.iter().all(|u| !u.contains("/clean")));
}

#[test]
fn a_failed_download_removes_the_partial_file_and_cleans_our_request() {
    let dir = scratch("fail");
    let out = dir.join("visits.tsv");
    let run = go(
        vec![
            evaluation(true),
            ok(json!({"requests": []})),
            ok(json!({"log_request": request_json("processed", 2)})),
            text("a\tb\n1\t2\n"),
            json!({"status": 404, "body": {"message": "part gone"}}),
            ok(json!({"log_request": request_json("cleaned_by_user", 2)})),
        ],
        &out,
        "visits",
        &[],
    );
    assert!(matches!(run.result, Err(LogsFail::Metrika(_))));
    assert!(!out.exists() && !dir.join("visits.tsv.partial").exists());
    assert!(run.urls.last().unwrap().ends_with("/clean"));
}

#[test]
fn bad_input_is_refused_before_any_request() {
    let dir = scratch("input");
    let existing = dir.join("there.tsv");
    std::fs::write(&existing, "x").unwrap();
    for (out, source, fields) in [
        (existing.clone(), "visits", vec![]),
        (dir.join("a.tsv"), "pages", vec![]),
        (dir.join("b.tsv"), "visits", vec!["ym:pv:URL"]),
    ] {
        let run = go(vec![], &out, source, &fields);
        assert!(matches!(run.result, Err(LogsFail::Refused(_))));
        assert!(run.urls.is_empty());
    }
    assert_eq!(std::fs::read_to_string(&existing).unwrap(), "x");
}
