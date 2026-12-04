//! Labs (`ranked_keywords`, `relevant_pages`, `competitors_domain`) and OnPage
//! (`instant_pages`, Lighthouse `live/json`) through the DataForSEO gate, against
//! sandbox-shaped fixture bodies. No network: every request is served by the stub transport.

mod common;

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use spiderhead_sources::credentials::CredentialError;
use spiderhead_sources::dataforseo::{self, DfsEnv, DfsError, EstimateArgs, LabsArgs, PageArgs};
use spiderhead_sources::http::Sleeper;
use spiderhead_sources::metrika::SpendSink;
use spiderhead_sources::spend::Record;

use common::{scenario_host, StubTransport};

const FIXTURE: &str = include_str!("fixtures/dataforseo_labs_onpage.json");

fn body(kind: &str) -> Value {
    serde_json::from_str::<Value>(FIXTURE).unwrap()[kind].clone()
}

/// Run `op` with a stub that answers with `responses`; returns the outcome, the recorded
/// requests and the spend records.
async fn drive<F>(
    responses: Vec<Value>,
    op: F,
) -> (Result<Value, DfsError>, Vec<Value>, Vec<String>)
where
    F: for<'a> FnOnce(
        &'a DfsEnv<'a, StubTransport>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Value, DfsError>> + 'a>,
    >,
{
    let transport = StubTransport::new(
        &responses
            .into_iter()
            .map(|b| json!({"status": 200, "body": b}))
            .collect::<Vec<_>>(),
    );
    let (host, root) = scenario_host(&json!({}));
    let (sleeper, _) = Sleeper::recording();
    let spends = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink_spends = spends.clone();
    let sink = move |rec: &Record| {
        sink_spends.lock().unwrap().push(rec.operation.clone());
        Ok(json!({"ok": true}))
    };
    let spend: &SpendSink = &sink;
    let login = || Ok::<_, CredentialError>("login".to_owned());
    let password = || Ok::<_, CredentialError>("password".to_owned());
    let today = || 0i64;
    let env = DfsEnv {
        host: &host,
        root: &root,
        transport: &transport,
        sleeper: &sleeper,
        spend: Some(spend),
        login: Some(&login),
        password: Some(&password),
        today: Some(&today),
    };
    let outcome = op(&env).await;
    let spent = spends.lock().unwrap().clone();
    (outcome, transport.recorded(), spent)
}

fn sent(request: &Value) -> Value {
    serde_json::from_str(request["body"].as_str().unwrap()).unwrap()
}

fn prices() -> Value {
    json!({
        "dataforseo_labs": {"google": {
            "ranked_keywords": {"live": {"priority_normal": [
                {"cost_type": "per_request", "cost": 0.01},
                {"cost_type": "per_result", "cost": 0.0001}]}},
            "relevant_pages": {"live": {"priority_normal": [
                {"cost_type": "per_request", "cost": 0.01},
                {"cost_type": "per_result", "cost": 0.0001}]}},
            "competitors_domain": {"live": {"priority_normal": [
                {"cost_type": "per_request", "cost": 0.01},
                {"cost_type": "per_result", "cost": 0.0001}]}},
        }},
        "on_page": {
            "instant_pages": {"priority_normal": [{"cost_type": "per_request", "cost": 0.000125}]},
            "lighthouse": {"live": {"json": {"priority_normal": [
                {"cost_type": "per_request", "cost": 0.00425}]}}},
        },
    })
}

#[tokio::test(flavor = "current_thread")]
async fn ranked_keywords_sandbox_shapes_rows() {
    let filters = json!([["keyword_data.keyword_info.search_volume", ">", 100]]);
    let sent_filters = filters.clone();
    let (out, requests, spent) = drive(vec![body("ranked_keywords")], |env| {
        Box::pin(async move {
            dataforseo::ranked_keywords(
                env,
                &json!("example.com"),
                &LabsArgs {
                    limit: Some(&json!(2)),
                    filters: Some(&filters),
                    ..LabsArgs::default()
                },
            )
            .await
        })
    })
    .await;
    let out = out.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0]["url"],
        "https://sandbox.dataforseo.com/v3/dataforseo_labs/google/ranked_keywords/live"
    );
    assert_eq!(
        sent(&requests[0]),
        json!([{"target": "example.com", "location_code": 2840, "language_code": "en",
                "limit": 2, "filters": sent_filters}])
    );
    assert_eq!(out["ok"], json!(true));
    assert_eq!(out["env"], json!("sandbox"));
    assert_eq!(out["found"], json!(2));
    assert_eq!(
        out["keywords"][0],
        json!({"keyword": "blue widgets", "volume": 1900, "difficulty": 31,
               "intent": "commercial", "position": 3,
               "url": "https://example.com/widgets/blue", "etv": 412.5})
    );
    assert_eq!(out["keywords"][1]["difficulty"], Value::Null);
    assert_eq!(spent, vec!["ranked_keywords.sandbox"]);
}

#[tokio::test(flavor = "current_thread")]
async fn relevant_pages_sandbox_shapes_rows() {
    let (out, requests, _) = drive(vec![body("relevant_pages")], |env| {
        Box::pin(async move {
            dataforseo::relevant_pages(env, &json!("example.com"), &LabsArgs::default()).await
        })
    })
    .await;
    let out = out.unwrap();
    assert_eq!(
        requests[0]["url"],
        "https://sandbox.dataforseo.com/v3/dataforseo_labs/google/relevant_pages/live"
    );
    assert_eq!(sent(&requests[0])[0]["limit"], json!(100));
    assert_eq!(
        out["pages"][0],
        json!({"url": "https://example.com/widgets", "etv": 5120.7, "keywords": 340,
               "top3": 12, "paid_etv": 0.0})
    );
    assert_eq!(out["pages"][1]["paid_etv"], Value::Null);
}

#[tokio::test(flavor = "current_thread")]
async fn competitors_domain_sandbox_shapes_rows() {
    let (out, requests, _) = drive(vec![body("competitors_domain")], |env| {
        Box::pin(async move {
            dataforseo::competitors_domain(
                env,
                &json!("example.com"),
                &LabsArgs {
                    location_code: Some(&json!(2826)),
                    language: Some(&json!("en")),
                    ..LabsArgs::default()
                },
            )
            .await
        })
    })
    .await;
    let out = out.unwrap();
    assert_eq!(
        requests[0]["url"],
        "https://sandbox.dataforseo.com/v3/dataforseo_labs/google/competitors_domain/live"
    );
    assert_eq!(sent(&requests[0])[0]["location_code"], json!(2826));
    assert_eq!(
        out["competitors"][0],
        json!({"domain": "rival.test", "avg_position": 14.2, "intersections": 57,
               "etv": 9000.1, "keywords": 1200})
    );
}

#[tokio::test(flavor = "current_thread")]
async fn instant_pages_sandbox_shapes_page() {
    let (out, requests, _) = drive(vec![body("instant_pages")], |env| {
        Box::pin(async move {
            dataforseo::instant_pages(
                env,
                &json!("https://example.com/widgets"),
                &PageArgs::default(),
            )
            .await
        })
    })
    .await;
    let out = out.unwrap();
    assert_eq!(
        requests[0]["url"],
        "https://sandbox.dataforseo.com/v3/on_page/instant_pages"
    );
    assert_eq!(
        sent(&requests[0]),
        json!([{"url": "https://example.com/widgets"}])
    );
    let page = &out["pages"][0];
    assert_eq!(page["status_code"], json!(200));
    assert_eq!(page["onpage_score"], json!(91.4));
    assert_eq!(page["title"], json!("Widgets"));
    assert_eq!(page["word_count"], json!(640));
    assert_eq!(page["checks"]["is_https"], json!(true));
}

#[tokio::test(flavor = "current_thread")]
async fn lighthouse_sandbox_shapes_report() {
    let categories = json!(["performance", "seo"]);
    let (out, requests, _) = drive(vec![body("lighthouse")], |env| {
        Box::pin(async move {
            dataforseo::lighthouse(
                env,
                &json!("https://example.com/widgets"),
                &PageArgs {
                    for_mobile: Some(&json!(true)),
                    categories: Some(&categories),
                    ..PageArgs::default()
                },
            )
            .await
        })
    })
    .await;
    let out = out.unwrap();
    assert_eq!(
        requests[0]["url"],
        "https://sandbox.dataforseo.com/v3/on_page/lighthouse/live/json"
    );
    assert_eq!(
        sent(&requests[0]),
        json!([{"url": "https://example.com/widgets", "for_mobile": true,
                "categories": ["performance", "seo"]}])
    );
    let report = &out["reports"][0];
    assert_eq!(report["scores"], json!({"performance": 0.82, "seo": 0.97}));
    assert_eq!(report["metrics"]["lcp_ms"], json!(2310.5));
    assert_eq!(report["metrics"]["cls"], json!(0.04));
    assert_eq!(report["metrics"]["fcp_ms"], Value::Null);
}

/// Every new operation refuses in prod without `confirm_paid` and sends nothing.
#[tokio::test(flavor = "current_thread")]
async fn prod_without_confirm_paid_is_refused_before_any_request() {
    let prod = json!("prod");
    let price_snapshot = prices();
    for op in [
        "ranked_keywords",
        "relevant_pages",
        "competitors_domain",
        "instant_pages",
        "lighthouse",
    ] {
        let prod = prod.clone();
        let price_snapshot = price_snapshot.clone();
        let (out, requests, spent) = drive(vec![], move |env| {
            Box::pin(async move {
                let labs = LabsArgs {
                    env: Some(&prod),
                    prices: Some(&price_snapshot),
                    ..LabsArgs::default()
                };
                let page = PageArgs {
                    env: Some(&prod),
                    prices: Some(&price_snapshot),
                    ..PageArgs::default()
                };
                let domain = json!("example.com");
                let url = json!("https://example.com/");
                match op {
                    "ranked_keywords" => dataforseo::ranked_keywords(env, &domain, &labs).await,
                    "relevant_pages" => dataforseo::relevant_pages(env, &domain, &labs).await,
                    "competitors_domain" => {
                        dataforseo::competitors_domain(env, &domain, &labs).await
                    }
                    "instant_pages" => dataforseo::instant_pages(env, &url, &page).await,
                    _ => dataforseo::lighthouse(env, &url, &page).await,
                }
            })
        })
        .await;
        let out = out.unwrap();
        assert_eq!(out["state"], json!("confirmation_required"), "{op}");
        assert_eq!(out["ok"], json!(false), "{op}");
        assert!(
            requests.is_empty(),
            "{op} sent a request without confirm_paid"
        );
        assert!(spent.is_empty(), "{op}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn prod_confirmed_call_hits_the_production_base_and_respects_the_ceiling() {
    let prod = json!("prod");
    let price_snapshot = prices();
    let confirm = json!(true);
    // Estimate: 0.01 per request + 0.0001 x 100 rows = 0.02 USD; a 0.015 ceiling blocks it.
    let ceiling = json!(0.015);
    let (blocked, requests, _) = drive(vec![], |env| {
        Box::pin(async move {
            dataforseo::ranked_keywords(
                env,
                &json!("example.com"),
                &LabsArgs {
                    env: Some(&prod),
                    confirm_paid: Some(&confirm),
                    spend_ceiling_usd: Some(&ceiling),
                    prices: Some(&price_snapshot),
                    ..LabsArgs::default()
                },
            )
            .await
        })
    })
    .await;
    let blocked = blocked.unwrap();
    assert_eq!(blocked["state"], json!("spend_limit_exceeded"));
    assert_eq!(blocked["estimate"]["cost_usd"], json!(0.02));
    assert!(requests.is_empty());

    let prod = json!("prod");
    let price_snapshot = prices();
    let confirm = json!(true);
    let ceiling = json!(0.05);
    let (ok, requests, spent) = drive(vec![body("ranked_keywords")], |env| {
        Box::pin(async move {
            dataforseo::ranked_keywords(
                env,
                &json!("example.com"),
                &LabsArgs {
                    env: Some(&prod),
                    confirm_paid: Some(&confirm),
                    spend_ceiling_usd: Some(&ceiling),
                    prices: Some(&price_snapshot),
                    ..LabsArgs::default()
                },
            )
            .await
        })
    })
    .await;
    let ok = ok.unwrap();
    assert_eq!(ok["ok"], json!(true));
    assert_eq!(ok["env"], json!("prod"));
    assert_eq!(ok["cost_usd"], json!(0.0102));
    assert_eq!(
        requests[0]["url"],
        "https://api.dataforseo.com/v3/dataforseo_labs/google/ranked_keywords/live"
    );
    assert_eq!(spent, vec!["ranked_keywords.prod"]);
}

#[tokio::test(flavor = "current_thread")]
async fn estimate_quotes_every_new_operation_from_the_snapshot() {
    let (host, root) = scenario_host(&json!({}));
    let transport = StubTransport::new(&[]);
    let (sleeper, _) = Sleeper::recording();
    let env = DfsEnv {
        host: &host,
        root: &root,
        transport: &transport,
        sleeper: &sleeper,
        spend: None,
        login: None,
        password: None,
        today: None,
    };
    let price_snapshot = prices();
    let prod = json!("prod");
    let quote = |op: &str, rows: i64| {
        dataforseo::estimate(
            &env,
            &json!(op),
            &EstimateArgs {
                row_limit: Some(&json!(rows)),
                prices: Some(&price_snapshot),
                env: Some(&prod),
                ..EstimateArgs::default()
            },
        )
        .unwrap()
    };
    for op in ["ranked_keywords", "relevant_pages", "competitors_domain"] {
        let q = quote(op, 1000);
        assert_eq!(q["state"], json!("complete"), "{op}");
        assert_eq!(q["cost_usd"], json!(0.11), "{op}");
    }
    assert_eq!(quote("instant_pages", 1)["cost_usd"], json!(0.000125));
    assert_eq!(quote("lighthouse", 1)["cost_usd"], json!(0.00425));
    // Sandbox is free; no snapshot in prod leaves the quote unavailable rather than invented.
    let sandbox =
        dataforseo::estimate(&env, &json!("lighthouse"), &EstimateArgs::default()).unwrap();
    assert_eq!(sandbox["cost_usd"], json!(0.0));
    let unpriced = dataforseo::estimate(
        &env,
        &json!("relevant_pages"),
        &EstimateArgs {
            env: Some(&prod),
            ..EstimateArgs::default()
        },
    )
    .unwrap();
    assert_eq!(unpriced["state"], json!("unavailable"));
}

#[tokio::test(flavor = "current_thread")]
async fn invalid_input_and_blocked_geo_never_reach_the_network() {
    let cases: Vec<(&str, Value)> = vec![
        ("scheme", json!("https://example.com/")),
        ("empty", json!("  ")),
    ];
    for (label, target) in cases {
        let (out, requests, _) = drive(vec![], |env| {
            Box::pin(async move {
                dataforseo::ranked_keywords(env, &target, &LabsArgs::default()).await
            })
        })
        .await;
        assert!(out.is_err(), "{label}");
        assert!(requests.is_empty(), "{label}");
    }
    let (out, requests, _) = drive(vec![], |env| {
        Box::pin(async move {
            dataforseo::relevant_pages(
                env,
                &json!("example.com"),
                &LabsArgs {
                    limit: Some(&json!(1001)),
                    ..LabsArgs::default()
                },
            )
            .await
        })
    })
    .await;
    assert!(out.is_err() && requests.is_empty());
    let (out, requests, _) = drive(vec![], |env| {
        Box::pin(async move {
            dataforseo::competitors_domain(
                env,
                &json!("example.com"),
                &LabsArgs {
                    location_code: Some(&json!(2643)),
                    ..LabsArgs::default()
                },
            )
            .await
        })
    })
    .await;
    let out = out.unwrap();
    assert_eq!(out["unsupported_geo"], json!("RU"));
    assert!(requests.is_empty());
    let (out, requests, _) = drive(vec![], |env| {
        Box::pin(async move {
            dataforseo::instant_pages(env, &json!("example.com/page"), &PageArgs::default()).await
        })
    })
    .await;
    assert!(out.is_err() && requests.is_empty());
    let (out, requests, _) = drive(vec![], |env| {
        Box::pin(async move {
            dataforseo::lighthouse(
                env,
                &json!("https://example.com/"),
                &PageArgs {
                    categories: Some(&json!(["speed"])),
                    ..PageArgs::default()
                },
            )
            .await
        })
    })
    .await;
    assert!(out.is_err() && requests.is_empty());
}
