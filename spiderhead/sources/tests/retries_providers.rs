//! Shared retry (429/5xx with `Retry-After`) and Topvisor paging, over the stub transport.

mod common;

use common::{absent_config_root, StubTransport};
use serde_json::{json, Value};
use spiderhead_core::host::FakeHost;
use spiderhead_sources::http::Sleeper;
use spiderhead_sources::yandex_webmaster::{LiveWmCall, WmCall};
use spiderhead_sources::{crtsh, topvisor, wayback};

fn host() -> FakeHost {
    FakeHost {
        env: [
            ("TOPVISOR_TOKEN".to_owned(), "test-token-123".to_owned()),
            ("TOPVISOR_USER_ID".to_owned(), "123".to_owned()),
        ]
        .into(),
        ..Default::default()
    }
}

fn ok(body: Value) -> Value {
    json!({"status": 200, "body": body})
}

fn limited(status: u16, retry_after: &str) -> Value {
    json!({"status": status, "headers": {"Retry-After": retry_after}, "body": "slow down"})
}

async fn topvisor_fetch(responses: &[Value], params: Value) -> (Value, StubTransport, Vec<f64>) {
    let transport = StubTransport::new(responses);
    let (sleeper, pauses) = Sleeper::recording();
    let params = params.as_object().cloned();
    let page = topvisor::fetch_with(
        &host(),
        &absent_config_root(),
        &transport,
        &sleeper,
        "projects",
        params.as_ref(),
    )
    .await
    .expect("fetch");
    let pauses = pauses.lock().unwrap().clone();
    (page, transport, pauses)
}

#[tokio::test(flavor = "current_thread")]
async fn topvisor_retries_429_with_retry_after_seconds() {
    let responses = [limited(429, "7"), ok(json!({"result": [{"id": 1}]}))];
    let (page, transport, pauses) = topvisor_fetch(&responses, json!({})).await;
    assert_eq!(pauses, vec![7.0]);
    assert_eq!(transport.recorded().len(), 2);
    assert_eq!(page["result"], json!([{"id": 1}]));
    assert_eq!(page["truncated"], json!(false));
}

#[tokio::test(flavor = "current_thread")]
async fn topvisor_retry_after_http_date_in_the_past_uses_backoff() {
    let responses = [
        limited(503, "Sun, 06 Nov 1994 08:49:37 GMT"),
        ok(json!({"result": []})),
    ];
    let (_, _, pauses) = topvisor_fetch(&responses, json!({})).await;
    assert_eq!(pauses, vec![1.0]);
}

#[tokio::test(flavor = "current_thread")]
async fn topvisor_pages_to_completion() {
    let responses = [
        ok(json!({"result": [{"id": 1}, {"id": 2}], "nextOffset": 2, "total": 5})),
        ok(json!({"result": [{"id": 3}, {"id": 4}], "nextOffset": 4, "total": 5})),
        ok(json!({"result": [{"id": 5}], "total": 5})),
    ];
    let (page, transport, _) = topvisor_fetch(&responses, json!({"limit": 2})).await;
    let ids: Vec<i64> = page["result"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids, vec![1, 2, 3, 4, 5]);
    assert_eq!(page["pages"], json!(3));
    assert_eq!(page["truncated"], json!(false));
    assert!(page.get("nextOffset").is_none());
    let offsets: Vec<String> = transport
        .recorded()
        .iter()
        .map(|r| r["body"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        offsets,
        vec![
            r#"{"limit": 2, "offset": 0}"#,
            r#"{"limit": 2, "offset": 2}"#,
            r#"{"limit": 2, "offset": 4}"#
        ]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn topvisor_failed_later_page_is_flagged_truncated_with_resume_offset() {
    let responses = [
        ok(json!({"result": [{"id": 1}], "nextOffset": 1})),
        json!({"status": 403, "body": "no"}),
    ];
    let (page, _, _) = topvisor_fetch(&responses, json!({"limit": 1})).await;
    assert_eq!(page["truncated"], json!(true));
    assert_eq!(page["nextOffset"], json!(1));
    assert_eq!(page["result"], json!([{"id": 1}]));
    assert!(page["stopped"].as_str().unwrap().contains("HTTP 403"));
}

#[tokio::test(flavor = "current_thread")]
async fn topvisor_stuck_offset_stops_instead_of_looping() {
    let responses = [
        ok(json!({"result": [{"id": 1}], "nextOffset": 0})),
        ok(json!({"result": [{"id": 1}], "nextOffset": 0})),
    ];
    let (page, transport, _) = topvisor_fetch(&responses, json!({})).await;
    assert_eq!(transport.recorded().len(), 1);
    assert_eq!(page["truncated"], json!(true));
}

#[tokio::test(flavor = "current_thread")]
async fn wayback_retries_429_then_succeeds() {
    let transport = StubTransport::new(&[
        limited(429, "4"),
        ok(json!([
            ["timestamp", "original"],
            ["20200101000000", "http://x.test/"]
        ])),
    ]);
    let (sleeper, pauses) = Sleeper::recording();
    let out = wayback::history_with(&transport, &sleeper, "x.test", None, None, None)
        .await
        .unwrap();
    assert_eq!(out["ok"], json!(true));
    assert_eq!(out["count"], json!(1));
    assert_eq!(*pauses.lock().unwrap(), vec![4.0]);
}

#[tokio::test(flavor = "current_thread")]
async fn crtsh_retries_5xx_and_gives_up_after_the_cap() {
    let transport = StubTransport::new(&[
        json!({"status": 502, "body": "bad gateway"}),
        ok(json!([{"common_name": "a.x.test", "name_value": "a.x.test"}])),
    ]);
    let (sleeper, pauses) = Sleeper::recording();
    let out = crtsh::subdomains_with(&transport, &sleeper, "x.test")
        .await
        .unwrap();
    assert_eq!(out["subdomains"], json!(["a.x.test"]));
    assert_eq!(pauses.lock().unwrap().len(), 1);

    let down: Vec<Value> = (0..10).map(|_| limited(429, "1")).collect();
    let transport = StubTransport::new(&down);
    let (sleeper, pauses) = Sleeper::recording();
    let out = crtsh::subdomains_with(&transport, &sleeper, "x.test")
        .await
        .unwrap();
    assert_eq!(out["ok"], json!(false));
    assert_eq!(transport.recorded().len(), 4);
    assert_eq!(pauses.lock().unwrap().len(), 3);
}

#[tokio::test(flavor = "current_thread")]
async fn webmaster_get_retries_429_then_succeeds() {
    let transport = StubTransport::new(&[limited(429, "5"), ok(json!({"user_id": 42}))]);
    let (sleeper, pauses) = Sleeper::recording();
    let mut call = LiveWmCall(&transport, &sleeper);
    let token = json!("tok");
    let text = call
        .send(
            "GET",
            "https://api.webmaster.yandex.net/v4/user",
            None,
            &token,
        )
        .await
        .unwrap();
    assert!(text.contains("42"));
    assert_eq!(*pauses.lock().unwrap(), vec![5.0]);
}
