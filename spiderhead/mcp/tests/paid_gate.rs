//! Spend-gate guard for the paid Yandex and Arsenkin tools.
//!
//! Every tool in `PAID_TOOLS` must declare `confirm_paid` and `max_units` in its
//! MCP input schema, and must refuse without `confirm_paid=true` before it reads
//! credentials or sends a request.

use serde_json::{json, Value};
use spiderhead_mcp::handlers::sources_arsenkin::ARSENKIN_PAID_TOOLS;
use spiderhead_mcp::handlers::{dispatch, sources_yandex::PAID_TOOLS};

const TOOLS_JSON: &str = include_str!("../data/tools.json");

fn minimal_args(tool: &str) -> Value {
    match tool {
        "seo_keywords_expand" => json!({"phrase": "seo"}),
        "seo_keywords_seasonality" => json!({
            "phrase": "seo",
            "from_date": "2026-01-01T00:00:00Z",
            "to_date": "2026-03-01T00:00:00Z",
        }),
        "seo_serp_fetch" => json!({"queries": ["one", "two"]}),
        "seo_keywords_exact" => json!({"keywords": ["seo"]}),
        other if other.starts_with("seo_arsenkin_") => arsenkin_minimal_args(other),
        other => panic!("{other} is in PAID_TOOLS but has no minimal arguments in this test"),
    }
}

#[test]
fn every_paid_tool_declares_the_gate_arguments() {
    let catalog: Value = serde_json::from_str(TOOLS_JSON).expect("tools.json parses");
    for tool in all_paid_tools() {
        let spec = catalog["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .map(|entry| &entry["spec"])
            .find(|spec| spec["name"] == tool)
            .unwrap_or_else(|| panic!("{tool} is missing from tools.json"));
        let properties = &spec["inputSchema"]["properties"];
        assert_eq!(properties["confirm_paid"]["type"], "boolean", "{tool}");
        assert!(
            properties.get("max_units").is_some(),
            "{tool} has no max_units"
        );
    }
}

#[test]
fn every_paid_tool_refuses_without_confirmation() {
    for tool in all_paid_tools() {
        let handler = tool.trim_start_matches("seo_");
        let reply = dispatch(handler, &minimal_args(tool)).expect("refusal is a document");
        assert_eq!(reply["ok"], false, "{tool}");
        assert_eq!(reply["state"], "confirmation_required", "{tool}");
        assert!(reply["estimate"]["units"].as_u64().is_some(), "{tool}");
    }
}

#[test]
fn every_paid_tool_honours_max_units_even_when_confirmed() {
    for tool in all_paid_tools() {
        let handler = tool.trim_start_matches("seo_");
        let mut args = minimal_args(tool);
        args["confirm_paid"] = json!(true);
        args["max_units"] = json!(0);
        let reply = dispatch(handler, &args).expect("refusal is a document");
        assert_eq!(reply["state"], "ceiling_exceeded", "{tool}");
    }
}

fn all_paid_tools() -> impl Iterator<Item = &'static str> {
    PAID_TOOLS.into_iter().chain(ARSENKIN_PAID_TOOLS)
}

fn arsenkin_minimal_args(tool: &str) -> Value {
    let queries = json!(["one", "two"]);
    match tool.trim_start_matches("seo_arsenkin_") {
        "clustering" => {
            json!({"queries": queries, "se": 1, "region": 225, "group": "hard", "count": 3})
        }
        "check_top" => json!({"queries": queries, "se": [{"type": 2, "region": 225}]}),
        "positions" => {
            json!({"queries": queries, "url": "https://example.com/", "se": [{"type": 2, "region": 225}]})
        }
        "commerce" => json!({"queries": queries, "se": 1, "region": 225}),
        "relevant_url" => {
            json!({"queries": queries, "host": "example.com", "se": 1, "region": 225})
        }
        "suggest" => json!({"queries": queries, "se": 1, "check": ["nrm"]}),
        "check_h" => json!({"mode": "key", "queries": ["one"], "se": 1, "region": 225}),
        "ai_serp" => json!({"queries": queries, "se": 1, "region": 225, "host": "example.com"}),
        "paa" => json!({"queries": queries, "se": 2, "region": 2643}),
        "iks" => json!({"mode": "key", "queries": queries, "se": 1, "region": 225}),
        "whois" => json!({"queries": queries}),
        other => panic!("{other} has no minimal arguments in this test"),
    }
}
