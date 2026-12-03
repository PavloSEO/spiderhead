//! Every CLI leaf command in the clap tree (nested subcommands included)
//! resolves to a registered handler instead of the `NotYetAvailable` fallback.
//!
//! `KNOWN_UNWIRED` is today's exact gap list. The test fails both when a new
//! leaf has no handler and when a listed command becomes wired, so the list
//! only ever shrinks.

use std::collections::BTreeSet;

use serde_json::Map;
use spiderhead_cli::{registry, ParsedCommand};

/// Leaf command paths (words joined by spaces) with no handler today.
const KNOWN_UNWIRED: [&str; 42] = [
    "crawl-profile delete",
    "crawl-profile list",
    "crawl-profile show",
    "gsc-archive",
    "images-optimize",
    "mcp",
    "render-check",
    "scan body-diff",
    "scan content-search",
    "scan content-search-page",
    "scan evidence",
    "scan export",
    "scan extract",
    "scan fragment-links",
    "scan graph",
    "scan import-urls",
    "scan inspect",
    "scan link-inspect",
    "scan list",
    "scan navigation",
    "scan pin",
    "scan prune",
    "scan reanalyze",
    "scan rendered-routes",
    "scan requeue",
    "scan sitemap-generate",
    "scan snapshot",
    "scan status",
    "scan url-detail",
    "scan url-query",
    "scan-structured-blocks",
    "scenario show",
    "sf doctor",
    "sf import",
    "sf run",
    "sf save-config",
    "sf snippet-edits",
    "sf tasks",
    "skill list",
    "skill show",
    "tui",
    "watch",
];

/// Paths of every command that has no subcommands of its own.
fn leaves(cmd: &clap::Command, prefix: &mut Vec<String>, out: &mut Vec<String>) {
    let subs: Vec<&clap::Command> = cmd
        .get_subcommands()
        .filter(|c| c.get_name() != "help")
        .collect();
    if subs.is_empty() {
        out.push(prefix.join(" "));
        return;
    }
    for sub in subs {
        prefix.push(sub.get_name().to_owned());
        leaves(sub, prefix, out);
        prefix.pop();
    }
}

fn parsed(path: &str) -> ParsedCommand {
    ParsedCommand {
        path: path.split(' ').map(str::to_owned).collect(),
        values: Map::new(),
    }
}

#[test]
fn every_cli_leaf_command_has_a_handler() {
    let root = spiderhead_cli::spec::command();
    let mut found = Vec::new();
    for top in root.get_subcommands().filter(|c| c.get_name() != "help") {
        leaves(top, &mut vec![top.get_name().to_owned()], &mut found);
    }
    assert!(found.len() > 50, "walked too few leaves: {}", found.len());

    let registry = registry();
    // What an undeclared path resolves to: the NotYetAvailable fallback.
    // Fat-pointer equality (address and vtable): several handlers are zero-sized, so the
    // address alone would collide with the fallback's.
    let fallback = registry.handler_for(&parsed("no-such-command-zz"));
    let unwired: BTreeSet<String> = found
        .iter()
        .filter(|path| std::ptr::eq(registry.handler_for(&parsed(path)), fallback))
        .cloned()
        .collect();
    let known: BTreeSet<String> = KNOWN_UNWIRED.iter().map(|s| (*s).to_owned()).collect();

    let new_gaps: Vec<_> = unwired.difference(&known).collect();
    assert!(
        new_gaps.is_empty(),
        "CLI leaf commands that fall back to NotYetAvailable: {new_gaps:#?}"
    );
    let stale: Vec<_> = known.difference(&unwired).collect();
    assert!(
        stale.is_empty(),
        "KNOWN_UNWIRED lists commands that are now wired (or no longer declared); remove them: {stale:#?}"
    );
}
