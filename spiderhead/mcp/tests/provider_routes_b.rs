//! Provider routes behind `seo_provider_collect` and the free sources of
//! `seo_backlinks_profile`: Bing Webmaster, DataForSEO backlinks, GSC batch inspection.
//!
//! Every provider host is re-aimed at a scripted loopback server (`SPIDERHEAD_PROVIDER_LOOPBACK`)
//! under an isolated `HOME` with only the synthetic credentials below, so no real endpoint or
//! key is touched. The process environment is global, hence one sequential test.

#[path = "../../cli/tests/common/fake_net.rs"]
mod fake_net;

use serde_json::{json, Value};
use spiderhead_mcp::handlers::dispatch;

const BING_KEY: &str = "bing-secret-key-123";

fn collect(provider: &str, operation: &str, request: Value) -> Value {
    dispatch(
        "provider_collect",
        &json!({"provider": provider, "operation": operation, "request": request}),
    )
    .unwrap_or_else(|e| panic!("{provider}.{operation}: {e}"))
}

/// The evidence envelope: provider rows are restricted artifacts and stay out of the reply.
fn status_of(reply: &Value) -> &str {
    reply["evidence"]["status"].as_str().unwrap_or("")
}

fn returned(reply: &Value) -> i64 {
    reply["evidence"]["row_counts"]["returned"]
        .as_i64()
        .unwrap_or(-1)
}

fn not_routed(reply: &Value) -> bool {
    reply.to_string().contains("not available in this build")
}

fn requests_to(server: &fake_net::FakeProviders, host: &str) -> Vec<Value> {
    server
        .requests()
        .into_iter()
        .filter(|r| r["host"] == host)
        .collect()
}

#[test]
fn provider_routes_answer_through_the_gates() {
    let home = tempfile::tempdir().expect("home");
    std::env::set_var("HOME", home.path());
    std::env::set_var("SPIDERHEAD_SPEND_LOG", home.path().join("spend.jsonl"));
    std::env::set_var("NO_PROXY", "127.0.0.1");
    std::env::set_var("no_proxy", "127.0.0.1");
    std::env::set_var("BING_WEBMASTER_API_KEY", BING_KEY);
    std::env::set_var("DATAFORSEO_LOGIN", "synthetic-login");
    std::env::set_var("DATAFORSEO_PASSWORD", "synthetic-password");
    std::env::set_var("GSC_ACCESS_TOKEN", "synthetic-gsc-token");
    std::env::set_var("YANDEX_WEBMASTER_TOKEN", "synthetic-wm-token");
    std::env::remove_var("DATAFORSEO_ENV");
    let server = fake_net::FakeProviders::start(&json!([
        {"host": "ssl.bing.com", "path": "/webmaster/api.svc/json/GetUrlLinks", "responses": [
            {"status": 200, "body": {"d": {"TotalPages": 1, "Details": [
                {"Url": "https://donor.example/post", "AnchorText": "example"}
            ]}}}
        ]},
        {"host": "ssl.bing.com", "path": "/webmaster/api.svc/json/GetUserSites", "responses": [
            {"status": 200, "body": {"d": [{"Url": "https://example.com/"}]}}
        ]},
        {"host": "ssl.bing.com", "path": "/webmaster/api.svc/json/GetCrawlIssues", "responses": [
            {"status": 403, "body": format!("forbidden apikey={BING_KEY}")}
        ]},
        {"host": "sandbox.dataforseo.com", "method": "POST", "path": "/v3/backlinks/backlinks/live", "responses": [
            {"status": 200, "body": {"status_code": 20000, "cost": 0.0, "tasks": [
                {"status_code": 20000, "result": [{"items": [
                    {"url_from": "https://donor.example/", "url_to": "https://example.com/"}
                ]}]}
            ]}}
        ]},
        {"host": "searchconsole.googleapis.com", "method": "POST", "path": "/v1/urlInspection/index:inspect", "responses": [
            {"status": 200, "body": {"inspectionResult": {"indexStatusResult": {
                "verdict": "PASS", "coverageState": "Submitted and indexed"
            }}}}
        ]},
        {"host": "api.webmaster.yandex.net", "path": "/v4/user/1/hosts/h/links/external/samples", "responses": [
            {"status": 200, "body": {"count": 1, "links": [
                {"source_url": "https://ydonor.example/a", "destination_url": "https://example.com/p"}
            ]}}
        ]}
    ]));
    std::env::set_var("SPIDERHEAD_PROVIDER_LOOPBACK", &server.origin);

    // Bing: all six methods are routed; the key travels only in the request.
    let reply = collect(
        "bing_webmaster",
        "url_links",
        json!({"site_url": "https://example.com/", "link": "https://example.com/", "page": 0}),
    );
    assert!(!not_routed(&reply), "{reply}");
    assert_eq!(status_of(&reply), "complete", "{reply}");
    assert_eq!(returned(&reply), 1, "{reply}");
    let reply = collect("bing_webmaster", "sites", json!({}));
    assert_eq!(returned(&reply), 1, "{reply}");
    let reply = collect(
        "bing_webmaster",
        "crawl",
        json!({"site_url": "https://example.com/"}),
    );
    assert!(!not_routed(&reply), "{reply}");
    assert_ne!(status_of(&reply), "complete", "{reply}");
    assert!(!reply.to_string().contains(BING_KEY), "{reply}");
    // The key is never accepted from a request, only from the credential store.
    let rejected = dispatch(
        "provider_collect",
        &json!({"provider": "bing_webmaster", "operation": "sites", "request": {"api_key": "override"}}),
    );
    assert!(rejected.is_err() || status_of(&rejected.unwrap()) != "complete");
    let sent = requests_to(&server, "ssl.bing.com");
    assert!(sent[0]["query"].as_str().unwrap().contains(BING_KEY));
    let bing_requests = sent.len();

    // DataForSEO backlinks: refused without confirm_paid, capped by max_units, then billed once.
    let call = |extra: Value| {
        let mut request = json!({
            "target": "example.com", "enabled": true, "account_eligible": true,
            "cache_key": "k", "limit": 5,
        });
        request
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        collect("dataforseo_backlinks", "backlinks", request)
    };
    let refused = call(json!({}));
    assert!(!not_routed(&refused), "{refused}");
    assert!(
        refused.to_string().contains("requires confirm_paid=true"),
        "{refused}"
    );
    let capped = call(json!({"confirm_paid": true, "max_units": 2}));
    assert!(capped.to_string().contains("above max_units=2"), "{capped}");
    assert!(requests_to(&server, "sandbox.dataforseo.com").is_empty());
    let done = call(json!({"confirm_paid": true, "max_units": 5}));
    assert_eq!(status_of(&done), "complete", "{done}");
    assert_eq!(returned(&done), 1, "{done}");
    assert_eq!(requests_to(&server, "sandbox.dataforseo.com").len(), 1);
    for operation in [
        "backlinks_summary",
        "referring_domains",
        "backlinks_history",
        "domain_pages_summary",
    ] {
        let reply = collect(
            "dataforseo_backlinks",
            operation,
            json!({"target": "example.com"}),
        );
        assert!(!not_routed(&reply), "{operation}: {reply}");
    }

    // GSC batch inspection.
    let reply = collect(
        "gsc",
        "inspection",
        json!({"site_url": "https://example.com/", "urls": ["https://example.com/a"]}),
    );
    assert!(!not_routed(&reply), "{reply}");
    assert_eq!(status_of(&reply), "complete", "{reply}");
    assert_eq!(
        requests_to(&server, "searchconsole.googleapis.com").len(),
        1
    );

    // backlinks-profile collects the free sources itself.
    let profile = dispatch(
        "backlinks_profile",
        &json!({
            "domain": "example.com",
            "observed_at": "2026-12-01T00:00:00+00:00",
            "sources": [
                {"source": "bing_webmaster"},
                {"source": "yandex_webmaster", "user_id": "1", "host_id": "h"},
            ],
        }),
    )
    .expect("profile");
    let text = profile.to_string();
    assert!(requests_to(&server, "ssl.bing.com").len() > bing_requests);
    assert!(text.contains("https://donor.example/post"), "{text}");
    assert!(text.contains("https://ydonor.example/a"), "{text}");
    assert!(!text.contains(BING_KEY));
    let refused = dispatch(
        "backlinks_profile",
        &json!({"domain": "example.com", "sources": [{"source": "dataforseo"}]}),
    );
    assert!(refused.is_err());
}
