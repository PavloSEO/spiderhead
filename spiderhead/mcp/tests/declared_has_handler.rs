//! Every tool declared in `data/tools.json` resolves to a handler in
//! `handlers::registry()`; otherwise `tools/call` answers "not yet available".
//!
//! `KNOWN_UNWIRED` is today's exact gap list. The test fails both when a new
//! declared tool has no handler and when a listed tool becomes wired, so the
//! list only ever shrinks.

use std::collections::BTreeSet;

use spiderhead_mcp::catalog::Catalog;
use spiderhead_mcp::handlers;

/// Declared tools with no handler today (tool names, `seo_` prefix included).
const KNOWN_UNWIRED: [&str; 4] = [
    "seo_gsc_archive",
    "seo_images_optimize",
    "seo_render_check",
    "seo_scan_structured_blocks",
];

/// The handler name a tool dispatches to: the tool name minus its `seo_` prefix.
fn handler_name(tool: &str) -> &str {
    tool.strip_prefix("seo_").unwrap_or(tool)
}

#[test]
fn every_declared_tool_has_a_handler() {
    let wired: BTreeSet<&str> = handlers::registry().into_iter().map(|(n, _)| n).collect();
    let declared: BTreeSet<String> = Catalog::global()
        .specs()
        .filter_map(|spec| spec["name"].as_str().map(str::to_owned))
        .collect();
    assert!(!declared.is_empty(), "catalog declares no tools");

    let unwired: BTreeSet<String> = declared
        .iter()
        .filter(|tool| !wired.contains(handler_name(tool)))
        .cloned()
        .collect();
    let known: BTreeSet<String> = KNOWN_UNWIRED.iter().map(|s| (*s).to_owned()).collect();

    let new_gaps: Vec<_> = unwired.difference(&known).collect();
    assert!(
        new_gaps.is_empty(),
        "declared tools without a handler in handlers::registry(): {new_gaps:?}"
    );
    let stale: Vec<_> = known.difference(&unwired).collect();
    assert!(
        stale.is_empty(),
        "KNOWN_UNWIRED lists tools that are now wired (or no longer declared); remove them: {stale:?}"
    );
}
