//! The Arsenkin task tools against a scripted loopback provider: validation before the
//! gate, the spend gate, task creation with journaled `task_id` and cost, `wait=false`,
//! timeouts that leave the paid result recoverable, and the free `arsenkin_result`.
//! No real provider is called.

#[path = "../../cli/tests/common/fake_net.rs"]
mod fake_net;

use std::sync::Mutex;

use serde_json::{json, Value};
use spiderhead_mcp::handlers::dispatch;
use spiderhead_mcp::handlers::sources_arsenkin::ARSENKIN_PAID_TOOLS;
use spiderhead_sources::arsenkin::TOOLS;

use fake_net::FakeProviders;

const TOOLS_JSON: &str = include_str!("../data/tools.json");

/// Process-wide environment is shared by every case.
static ENV: Mutex<()> = Mutex::new(());

fn route(path: &str, responses: Value) -> Value {
    json!({"host": "arsenkin.ru", "method": "POST", "path": format!("/api/tools/{path}"), "responses": responses})
}

fn ok(body: Value) -> Value {
    json!({"status": 200, "body": body})
}

fn happy(result: Value) -> Value {
    json!([
        route(
            "set",
            json!([ok(json!({"code": "SET_TASK_OK", "task_id": 77, "cost": 9}))])
        ),
        route(
            "check",
            json!([ok(json!({"status": "finish", "progress": 100}))])
        ),
        route(
            "get",
            json!([ok(json!({"code": "TASK_RESULT", "result": result}))])
        ),
    ])
}

struct Case {
    _guard: std::sync::MutexGuard<'static, ()>,
    server: FakeProviders,
    spend: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

fn start(routes: Value) -> Case {
    let guard = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().expect("tempdir");
    let server = FakeProviders::start(&routes);
    let spend = dir.path().join("spend.jsonl");
    std::env::set_var("HOME", dir.path());
    std::env::set_var("ARSENKIN_TOKEN", "test-token");
    std::env::set_var("SEOHEAD_SPEND_LOG", &spend);
    std::env::set_var("SPIDERHEAD_PROVIDER_LOOPBACK", &server.origin);
    Case {
        _guard: guard,
        server,
        spend,
        _dir: dir,
    }
}

fn call(tool: &str, args: Value) -> Result<Value, String> {
    dispatch(tool, &args).map_err(|e| e.to_string())
}

fn paths(case: &Case) -> Vec<String> {
    case.server
        .requests()
        .iter()
        .map(|r| {
            r["path"]
                .as_str()
                .unwrap_or_default()
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .to_owned()
        })
        .collect()
}

fn minimal(tool: &str) -> Value {
    let q = json!(["alpha beta", "gamma"]);
    match tool {
        "clustering" => json!({"queries": q, "se": 1, "region": 225, "group": "hard", "count": 3}),
        "check-top" => json!({"queries": q, "se": [{"type": 2, "region": 225}]}),
        "positions" => {
            json!({"queries": q, "url": "https://example.com/", "se": [{"type": 2, "region": 225, "depth": 30}]})
        }
        "commerce" => json!({"queries": q, "se": 1, "region": 225}),
        "relevant-url" => json!({"queries": q, "host": "example.com", "se": 1, "region": 225}),
        "suggest" => json!({"queries": q, "se": 1, "check": ["nrm"]}),
        "check-h" => json!({"mode": "key", "queries": ["alpha beta"], "se": 1, "region": 225}),
        "ai-serp" => json!({"queries": q, "se": 1, "region": 225, "host": "example.com"}),
        "paa" => json!({"queries": q, "se": 2, "region": 2643}),
        "iks" => json!({"mode": "key", "queries": q, "se": 1, "region": 225}),
        "whois" => json!({"queries": ["example.com", "example.org"]}),
        other => panic!("no minimal arguments for {other}"),
    }
}

fn handler(tool: &str) -> String {
    format!("arsenkin_{}", tool.replace('-', "_"))
}

#[test]
fn every_tool_creates_a_task_returns_the_raw_result_and_journals_the_charge() {
    for spec in TOOLS {
        let case = start(happy(json!({"data": {"rows": [1]}})));
        let mut args = minimal(spec.name);
        args["confirm_paid"] = json!(true);
        let reply = call(&handler(spec.name), args.clone()).expect(spec.name);
        assert_eq!(reply["ok"], true, "{}: {reply}", spec.name);
        assert_eq!(reply["task_id"], 77, "{}", spec.name);
        assert_eq!(reply["cost"], 9, "{}", spec.name);
        assert_eq!(
            reply["result"],
            json!({"data": {"rows": [1]}}),
            "{}",
            spec.name
        );
        let set = &case.server.requests()[0];
        let body: Value = serde_json::from_str(set["body"].as_str().unwrap_or("{}")).expect("body");
        assert_eq!(body["tools_name"], spec.name);
        assert_eq!(body["data"]["queries"], args["queries"]);
        assert_eq!(paths(&case), ["set", "check", "get"], "{}", spec.name);
        let journal = std::fs::read_to_string(&case.spend).expect("spend journal");
        assert!(
            journal.contains("77") && journal.contains(spec.name),
            "{}: {journal}",
            spec.name
        );
    }
}

#[test]
fn every_tool_refuses_without_confirmation_and_sends_nothing() {
    for spec in TOOLS {
        let case = start(happy(json!({})));
        let reply = call(&handler(spec.name), minimal(spec.name)).expect(spec.name);
        assert_eq!(reply["state"], "confirmation_required", "{}", spec.name);
        assert_eq!(reply["estimate"]["unit"], "queries");
        assert!(case.server.requests().is_empty(), "{}", spec.name);
    }
}

#[test]
fn estimate_is_the_query_count_and_max_units_caps_it() {
    let case = start(happy(json!({})));
    let mut args = minimal("whois");
    args["queries"] = json!(["a.example", "b.example", "c.example"]);
    let reply = call("arsenkin_whois", args.clone()).expect("refusal");
    assert_eq!(reply["estimate"], json!({"unit": "queries", "units": 3}));
    args["confirm_paid"] = json!(true);
    args["max_units"] = json!(2);
    let reply = call("arsenkin_whois", args).expect("ceiling");
    assert_eq!(reply["state"], "ceiling_exceeded");
    assert!(case.server.requests().is_empty());
}

#[test]
fn soft_clustering_without_base_is_refused_before_any_request() {
    let case = start(happy(json!({})));
    for ws in [None, Some(json!(["exact"]))] {
        let mut args = minimal("clustering");
        args["group"] = json!("soft");
        args["confirm_paid"] = json!(true);
        if let Some(ws) = ws {
            args["ws"] = ws;
        }
        let error = call("arsenkin_clustering", args).expect_err("soft needs base");
        assert!(
            error.contains("group=soft requires ws to include base"),
            "{error}"
        );
    }
    assert!(case.server.requests().is_empty());
}

#[test]
fn soft_clustering_with_base_is_sent_and_parsed() {
    let result = json!({"clustering": {"clustered": {
        "alpha": {"words": {"alpha beta": {"ws": 100, "ws_strict": 10, "agregators": 5, "toponim": 0},
                            "gamma": {"ws": 7, "ws_strict": 1, "agregators": 0, "toponim": 1}}}
    }}});
    let case = start(happy(result));
    let mut args = minimal("clustering");
    args["group"] = json!("soft");
    args["ws"] = json!(["base", "exact"]);
    args["confirm_paid"] = json!(true);
    let reply = call("arsenkin_clustering", args).expect("soft");
    let cluster = &reply["parsed"]["clusters"][0];
    assert_eq!(cluster["name"], "alpha");
    assert_eq!(cluster["size"], 2);
    assert_eq!(cluster["queries"][0]["query"], "alpha beta");
    assert_eq!(cluster["queries"][0]["ws_strict"], 10);
    let body: Value =
        serde_json::from_str(case.server.requests()[0]["body"].as_str().unwrap_or("{}"))
            .expect("body");
    assert_eq!(body["data"]["ws"], json!(["base", "exact"]));
    assert_eq!(body["data"]["group"], "soft");
}

#[test]
fn provider_422_is_reported_and_creates_no_task() {
    let case = start(json!([route(
        "set",
        json!([{"status": 422, "body": {"code": "JSON_VALIDATION_ERROR", "msg": "bad"}}])
    )]));
    let mut args = minimal("commerce");
    args["confirm_paid"] = json!(true);
    let reply = call("arsenkin_commerce", args).expect("document");
    assert_eq!(reply["ok"], false);
    assert_eq!(reply["code"], "422");
    assert!(reply.get("task_id").is_none());
    assert_eq!(paths(&case), ["set"]);
}

#[test]
fn wait_false_creates_the_task_and_stops() {
    let case = start(happy(json!({})));
    let mut args = minimal("check-top");
    args["confirm_paid"] = json!(true);
    args["wait"] = json!(false);
    let reply = call("arsenkin_check_top", args).expect("created");
    assert_eq!(reply["ok"], true);
    assert_eq!(reply["task_id"], 77);
    assert!(reply.get("result").is_none());
    assert_eq!(paths(&case), ["set"]);
    assert!(std::fs::read_to_string(&case.spend)
        .expect("journal")
        .contains("77"));
}

#[test]
fn a_timeout_keeps_the_task_id_and_cost() {
    let case = start(json!([
        route(
            "set",
            json!([ok(
                json!({"code": "SET_TASK_OK", "task_id": 78, "cost": 30})
            )])
        ),
        route("check", json!([ok(json!({"status": "waiting"}))])),
    ]));
    let mut args = minimal("clustering");
    args["confirm_paid"] = json!(true);
    args["timeout"] = json!(0);
    let reply = call("arsenkin_clustering", args).expect("document");
    assert_eq!(reply["ok"], false);
    assert_eq!(reply["code"], "TIMEOUT");
    assert_eq!(reply["task_id"], 78);
    assert_eq!(reply["cost"], 30);
    assert!(std::fs::read_to_string(&case.spend)
        .expect("journal")
        .contains("78"));
}

#[test]
fn arsenkin_result_collects_a_paid_task_for_free() {
    let result = json!({"clustering": {"clustered": {"a": {"words": {"q": {"ws": 1}}}}}});
    let case = start(json!([
        route(
            "check",
            json!([
                ok(json!({"status": "process"})),
                ok(json!({"status": "finish"}))
            ])
        ),
        route(
            "get",
            json!([ok(json!({"code": "TASK_RESULT", "result": result}))])
        ),
    ]));
    let pending = call("arsenkin_result", json!({"task_id": 77})).expect("pending");
    assert_eq!(pending["finished"], false);
    let done = call(
        "arsenkin_result",
        json!({"task_id": 77, "tool": "clustering"}),
    )
    .expect("done");
    assert_eq!(done["finished"], true);
    assert_eq!(done["parsed"]["clusters"][0]["name"], "a");
    assert!(!paths(&case).contains(&"set".to_owned()));
}

#[test]
fn tool_catalog_matches_the_request_tables() {
    let catalog: Value = serde_json::from_str(TOOLS_JSON).expect("tools.json");
    let tools = catalog["tools"].as_array().expect("tools");
    assert_eq!(ARSENKIN_PAID_TOOLS.len(), TOOLS.len());
    for spec in TOOLS {
        let name = format!("seo_arsenkin_{}", spec.name.replace('-', "_"));
        assert!(ARSENKIN_PAID_TOOLS.contains(&name.as_str()), "{name}");
        let entry = tools
            .iter()
            .map(|t| &t["spec"])
            .find(|s| s["name"] == name.as_str())
            .expect(&name);
        let schema = &entry["inputSchema"];
        let properties = schema["properties"].as_object().expect("properties");
        for field in spec.fields {
            assert!(
                properties.contains_key(field.name),
                "{name} lacks {}",
                field.name
            );
            let required = schema["required"]
                .as_array()
                .expect("required")
                .contains(&json!(field.name));
            assert_eq!(required, field.required, "{name}.{}", field.name);
        }
        for key in ["wait", "timeout", "extra", "confirm_paid", "max_units"] {
            assert!(properties.contains_key(key), "{name} lacks {key}");
        }
    }
}
