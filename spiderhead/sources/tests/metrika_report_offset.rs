//! `MetrikaClient::report` with a user `offset`: paginated downloads start at
//! the offset and the row cap counts downloaded rows, not the row position.

mod common;

use std::collections::VecDeque;
use std::sync::Mutex;

use serde_json::{json, Value};
use spiderhead_core::host::FakeHost;
use spiderhead_sources::http::{Request, Response, Sleeper, Transport, TransportError};
use spiderhead_sources::metrika::{MetrikaClient, MetrikaEnv, ROW_CAP};

use common::absent_config_root;

/// Serves scripted JSON bodies and records the request URLs.
struct Script {
    bodies: Mutex<VecDeque<Value>>,
    urls: Mutex<Vec<String>>,
}

impl Transport for Script {
    async fn send(&self, request: &Request) -> Result<Response, TransportError> {
        self.urls.lock().unwrap().push(request.url.clone());
        let body = self
            .bodies
            .lock()
            .unwrap()
            .pop_front()
            .expect("scripted body");
        Ok(Response {
            status: 200,
            headers: Vec::new(),
            body: serde_json::to_vec(&body).unwrap(),
        })
    }
}

fn rows(count: usize) -> Vec<Value> {
    (0..count)
        .map(|i| json!({"dimensions": [{"name": format!("p{i}")}], "metrics": [1]}))
        .collect()
}

async fn report(
    bodies: Vec<Value>,
    params: Value,
    limit: i64,
    offset: i64,
    row_cap: i64,
) -> (Value, Vec<String>) {
    let script = Script {
        bodies: Mutex::new(bodies.into()),
        urls: Mutex::new(Vec::new()),
    };
    let (sleeper, _pauses) = Sleeper::recording();
    let host = FakeHost::default();
    let root = absent_config_root();
    let mut env = MetrikaEnv::live(&host, &root, &script);
    env.sleeper = &sleeper;
    env.row_cap = row_cap;
    let client = MetrikaClient::new(&env, Some("tok")).expect("client");
    let body = client
        .report(&params, true, limit, offset)
        .await
        .expect("report");
    let urls = script.urls.lock().unwrap().clone();
    (body, urls)
}

#[tokio::test]
async fn paginate_starts_at_offset_and_cap_counts_downloaded_rows() {
    // 1000 rows total, offset 951 -> 50 rows left; the cap of 100 is not hit.
    let page = json!({"total_rows": 1000, "data": rows(50), "sampled": true, "sample_share": 0.25});
    let (body, urls) = report(
        vec![page],
        json!({"ids": "1", "metrics": "ym:s:visits"}),
        100,
        951,
        100,
    )
    .await;
    assert_eq!(urls.len(), 1);
    assert!(urls[0].contains("offset=951"), "{}", urls[0]);
    assert_eq!(body["data"].as_array().unwrap().len(), 50);
    assert_eq!(body["capped"], json!(false));
    assert_eq!(body["query"]["offset"], json!(951));
    // sampling info of the first page survives pagination.
    assert_eq!(body["sampled"], json!(true));
    assert_eq!(body["sample_share"], json!(0.25));
}

#[tokio::test]
async fn paginate_cap_is_a_budget_of_rows_not_a_position() {
    // Offset 500 with a cap of 100: before the fix `collected` started at 499,
    // so the budget was already spent and nothing was requested.
    let page = json!({"total_rows": 10000, "data": rows(100)});
    let (body, urls) = report(
        vec![page],
        json!({"ids": "1", "metrics": "ym:s:visits"}),
        100,
        500,
        100,
    )
    .await;
    assert_eq!(urls.len(), 1);
    assert!(
        urls[0].contains("offset=500") && urls[0].contains("limit=100"),
        "{}",
        urls[0]
    );
    assert_eq!(body["data"].as_array().unwrap().len(), 100);
    assert_eq!(body["capped"], json!(true));
}

#[tokio::test]
async fn user_accuracy_overrides_the_full_default() {
    let page = json!({"total_rows": 1, "data": rows(1)});
    let (_, urls) = report(
        vec![page],
        json!({"ids": "1", "metrics": "ym:s:visits", "accuracy": "low"}),
        100,
        1,
        ROW_CAP,
    )
    .await;
    assert!(urls[0].contains("accuracy=low"), "{}", urls[0]);
    assert!(!urls[0].contains("accuracy=full"), "{}", urls[0]);
}
