//! `data/tool_reference.json` is hand-curated next to `data/tools.json`; this
//! keeps the two from drifting: the same tools, the same argument names, and
//! no flag that contradicts a tool's annotations (issue #83).

use std::collections::BTreeSet;

use serde_json::Value;

const TOOLS: &str = include_str!("../data/tools.json");
const REFERENCE: &str = include_str!("../data/tool_reference.json");

const FIX: &str =
    "update spiderhead/mcp/data/tool_reference.json to match spiderhead/mcp/data/tools.json";

#[test]
fn reference_names_the_same_tools_and_arguments_as_the_catalogue() {
    let tools: Value = serde_json::from_str(TOOLS).unwrap();
    let reference: Value = serde_json::from_str(REFERENCE).unwrap();
    let specs: Vec<&Value> = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| &t["spec"])
        .collect();
    let entries = reference.as_array().unwrap();
    let spec_names: BTreeSet<&str> = specs.iter().filter_map(|s| s["name"].as_str()).collect();
    let entry_names: BTreeSet<&str> = entries.iter().filter_map(|e| e["name"].as_str()).collect();
    assert_eq!(spec_names, entry_names, "{FIX}: tool sets differ");
    // A second entry under one name would make `tool-catalog` count more tools
    // than `tools/list` serves.
    assert_eq!(entries.len(), specs.len(), "{FIX}: an entry is repeated");
    let mut drift = Vec::new();
    for spec in &specs {
        let name = spec["name"].as_str().unwrap();
        let entry = entries.iter().find(|e| e["name"] == name).unwrap();
        let declared: BTreeSet<&str> = spec["inputSchema"]["properties"]
            .as_object()
            .map(|p| p.keys().map(String::as_str).collect())
            .unwrap_or_default();
        let listed: BTreeSet<&str> = entry["arguments"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|a| a["name"].as_str())
            .collect();
        if declared != listed {
            drift.push(format!(
                "{name}: missing {:?}, extra {:?}",
                declared.difference(&listed).collect::<Vec<_>>(),
                listed.difference(&declared).collect::<Vec<_>>()
            ));
        }
        for (hint, field) in [
            ("destructiveHint", "destructive"),
            ("idempotentHint", "idempotent"),
        ] {
            if let Some(value) = spec["annotations"].get(hint) {
                if entry[field] != *value {
                    drift.push(format!("{name}: {field} contradicts {hint}"));
                }
            }
        }
    }
    assert!(drift.is_empty(), "{FIX}:\n{}", drift.join("\n"));
}
