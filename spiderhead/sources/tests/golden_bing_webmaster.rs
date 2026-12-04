//! Golden-diff test for the Bing Webmaster client against `bing_webmaster_golden.json`,
//! recorded by the reference suite running the reference implementation.

mod common;

use common::{assert_scenario, load_fixture, scenario_host, StubTransport};
use serde_json::Value;
use spiderhead_sources::bing_webmaster;

#[tokio::test(flavor = "current_thread")]
async fn golden_bing_webmaster() {
    for scenario in load_fixture("bing_webmaster_golden.json") {
        let (host, root) = scenario_host(&scenario);
        let responses = scenario
            .get("responses")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let transport = StubTransport::new(&responses);
        let args = scenario.get("args").cloned().unwrap_or_default();
        let operation = args.get("operation").and_then(Value::as_str).unwrap_or("");
        let site_url = args.get("site_url").and_then(Value::as_str).unwrap_or("");
        let link = args.get("link").and_then(Value::as_str);
        let api_key = args.get("api_key").and_then(Value::as_str);
        let actual = bing_webmaster::collect(
            &host,
            &root,
            &transport,
            operation,
            bing_webmaster::Call {
                site_url,
                page: args.get("page"),
                link,
                api_key,
            },
        )
        .await
        .map_err(|e| (e.error_class().to_owned(), e.to_string()));
        assert_scenario(&scenario, &transport, &[], actual);
    }
}

/// A failure never carries the API key, whether the transport echoes the request URL into
/// its error text or the provider answers with an error status.
#[tokio::test(flavor = "current_thread")]
async fn errors_never_contain_the_api_key() {
    const KEY: &str = "SECRET-KEY-XYZ";
    let (host, root) = scenario_host(&serde_json::json!({}));
    for response in [
        serde_json::json!({"transport_error": format!("error sending request for url (https://ssl.bing.com/GetUserSites?apikey={KEY})")}),
        serde_json::json!({"status": 403, "body": format!("denied apikey={KEY}")}),
        serde_json::json!({"status": 200, "body": format!("not json apikey={KEY}")}),
    ] {
        let transport = StubTransport::new(&[response]);
        let out = bing_webmaster::collect(
            &host,
            &root,
            &transport,
            "sites",
            bing_webmaster::Call {
                api_key: Some(KEY),
                ..Default::default()
            },
        )
        .await
        .expect("envelope");
        assert_eq!(out["ok"], false);
        assert!(!out.to_string().contains(KEY), "{out}");
    }
}
