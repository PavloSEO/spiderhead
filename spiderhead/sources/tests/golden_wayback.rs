//! Golden-diff test for the Wayback CDX client against `wayback_golden.json`.

mod common;

use common::{assert_scenario, load_fixture, StubTransport};
use serde_json::Value;
use spiderhead_sources::wayback;

#[tokio::test(flavor = "current_thread")]
async fn golden_wayback() {
    for scenario in load_fixture("wayback_golden.json") {
        let responses = scenario
            .get("responses")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let transport = StubTransport::new(&responses);
        let (sleeper, pauses) = spiderhead_sources::http::Sleeper::recording();
        let args = scenario.get("args").cloned().unwrap_or_default();
        let url = args.get("url").and_then(Value::as_str).unwrap_or_default();
        let actual = wayback::history_with(
            &transport,
            &sleeper,
            url,
            args.get("limit"),
            args.get("from_date").and_then(Value::as_str),
            args.get("to_date").and_then(Value::as_str),
        )
        .await
        .map_err(|e| (e.error_class().to_owned(), e.to_string()));
        let pauses = pauses.lock().unwrap().clone();
        assert_scenario(&scenario, &transport, &pauses, actual);
    }
}
