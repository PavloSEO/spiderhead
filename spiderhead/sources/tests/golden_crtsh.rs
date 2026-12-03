//! Golden-diff test for the crt.sh client against `crtsh_golden.json`.

mod common;

use common::{assert_scenario, load_fixture, StubTransport};
use serde_json::Value;
use spiderhead_sources::crtsh;

#[tokio::test(flavor = "current_thread")]
async fn golden_crtsh() {
    for scenario in load_fixture("crtsh_golden.json") {
        let responses = scenario
            .get("responses")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let transport = StubTransport::new(&responses);
        let (sleeper, pauses) = spiderhead_sources::http::Sleeper::recording();
        let domain = scenario
            .get("args")
            .and_then(|a| a.get("domain"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let actual = crtsh::subdomains_with(&transport, &sleeper, domain)
            .await
            .map_err(|e| (e.error_class().to_owned(), e.to_string()));
        let pauses = pauses.lock().unwrap().clone();
        assert_scenario(&scenario, &transport, &pauses, actual);
    }
}
