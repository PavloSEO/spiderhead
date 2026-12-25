//! The first minutes with SpiderHead: `start` says what to do next, `tool_run`
//! lets a client that lists a handful of tools call any of them.

use serde_json::{json, Map, Value};
use spiderhead_formats::check_hints::shell_word;

use super::{control, kwargs, need_str, opt, opt_bool, opt_str};
use crate::catalog::Catalog;
use crate::error::ToolError;
use crate::profile::Profile;

/// Common requests: what a person asks for, the command and what it needs.
const JOBS: [(&str, &str, &str); 14] = [
    ("Check a whole site", "crawl-site", "--url, --scan-out"),
    (
        "Explain what a crawl found and what to fix first",
        "audit-brief",
        "--scan or --project",
    ),
    ("Check one page", "parse", "--url"),
    (
        "Write a report for the owner of the site",
        "report-deck",
        "--template site-audit, --scan, --out",
    ),
    (
        "Prove that fixes worked",
        "compare-crawls",
        "--before, --after: two crawls with the same settings",
    ),
    (
        "See whether AI agents can read the site",
        "agent-readiness-check",
        "--url",
    ),
    ("Check structured data of a page", "schema-check", "--url"),
    (
        "List every broken link and the pages it is on",
        "scan-broken-links",
        "a finished crawl: --scan, --out",
    ),
    (
        "See which bots visited, from a server log",
        "log-analyze",
        "--path",
    ),
    (
        "Queries and clicks from Google",
        "gsc-query",
        "access to Search Console, --site-url, --start-date, --end-date",
    ),
    (
        "Queries and clicks from Yandex",
        "webmaster-url-queries",
        "access to Webmaster, --host-id",
    ),
    ("Audit exports of Screaming Frog", "sf run", "--exports-dir"),
    (
        "Keep crawls and tasks of one site together",
        "project-start",
        "--directory, --target",
    ),
    (
        "Step-by-step instructions for a task",
        "skill-list",
        "nothing; then skill-show --name",
    ),
];

fn step(why: &str, command: String, tool: &str, arguments: Value) -> Value {
    json!({"why": why, "command": command, "tool": tool, "arguments": arguments})
}

/// `start`: where the work on a site stands and the next commands.
pub fn start(args: &Value) -> Result<Value, ToolError> {
    let args = kwargs(args);
    let jobs: Vec<Value> = JOBS
        .iter()
        .map(|(job, command, needs)| json!({"job": job, "command": command, "needs": needs}))
        .collect();
    let (state, next) = match (opt_str(&args, "url"), opt_str(&args, "project")) {
        (Some(url), _) => first_crawl(url),
        (None, Some(project)) => project_steps(project),
        (None, None) => (
            "No site yet. Ask which site to check, then call this again with its address.",
            vec![step(
                "The answer names the first crawl of that site.",
                "spiderhead start --url https://<site>/".to_owned(),
                "seo_start",
                json!({"url": "https://<site>/"}),
            )],
        ),
    };
    let local = opt_str(&args, "url").is_some_and(is_local).then_some(
        "This address is local. The crawl reads it; some single-page checks refuse it until \
         the environment has SEOHEAD_ALLOW_PRIVATE_NETWORKS=1 (for MCP: `claude mcp add -e NAME=VALUE`).",
    );
    Ok(json!({
        "ok": true,
        "note": local,
        "state": state,
        "next": next,
        "jobs": jobs,
        "find_more": "spiderhead tool-catalog --query \"<words>\" --include-arguments",
        "rules": [
            "A finding is a sign: open an example page before changing the site.",
            "A check listed as skipped was not measured; do not report it as clean.",
            "Ask before a command marked paid or destructive.",
        ],
    }))
}

/// `localhost` or an address of a private network.
fn is_local(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = rest.split(['/', ':', '?']).next().unwrap_or_default();
    host == "localhost"
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback() || ip.is_private())
}

fn first_crawl(url: &str) -> (&'static str, Vec<Value>) {
    let scan = "site.sqlite";
    let site = shell_word(url);
    let sitemaps = "--set sitemaps.auto_discover=true";
    (
        "Ready for the first crawl.",
        vec![
            step(
                "Read the whole site by its links and its sitemap: titles, markup, errors. It waits half a second \
                 between requests, so 1,000 pages take about ten minutes.",
                format!("spiderhead crawl-site --url {site} {sitemaps} --scan-out {scan}"),
                "seo_crawl_site",
                json!({"url": url, "scan_out": scan,
                       "overrides": {"sitemaps.auto_discover": true}}),
            ),
            step(
                "What is wrong, in order, with evidence, the fix and the command that confirms it.",
                format!("spiderhead audit-brief --scan {scan}"),
                "seo_audit_brief",
                json!({"input_path": scan}),
            ),
            step(
                "After the fixes: crawl again with the same settings and compare.",
                format!(
                    "spiderhead crawl-site --url {site} {sitemaps} --scan-out after.sqlite && \
                     spiderhead compare-crawls --before {scan} --after after.sqlite"
                ),
                "seo_compare_crawls",
                json!({"before": scan, "after": "after.sqlite"}),
            ),
        ],
    )
}

fn project_steps(project: &str) -> (&'static str, Vec<Value>) {
    let dir = shell_word(project);
    let crawl = |why: &str| {
        step(
            why,
            format!("spiderhead crawl-site --project {dir}"),
            "seo_crawl_site",
            json!({"project": project}),
        )
    };
    if control::latest_project_scan(project).is_err() {
        return (
            "This project has no finished crawl.",
            vec![crawl("The first crawl; everything else reads it.")],
        );
    }
    (
        "This project has a crawl to work from.",
        vec![
            step(
                "What is wrong, in order, with evidence, the fix and the command that confirms it.",
                format!("spiderhead audit-brief --project {dir}"),
                "seo_audit_brief",
                json!({"project": project}),
            ),
            step(
                "A finished report from the same crawl.",
                format!(
                    "spiderhead report-deck --template site-audit --project {dir} --out audit.pdf"
                ),
                "seo_report_deck",
                json!({"template": "site-audit", "project": project, "out": "audit.pdf"}),
            ),
            crawl("After the fixes: a new crawl to compare with this one."),
        ],
    )
}

/// `tool_run`: call any tool of the catalogue by its tool or command name.
pub fn tool_run(args: &Value) -> Result<Value, ToolError> {
    let args = kwargs(args);
    let asked = need_str(&args, "name", "tool-run", &["name", "arguments", "confirm"])?;
    let entry = control::tool_reference()
        .iter()
        .find(|tool| tool["name"] == asked || tool["command"] == asked);
    let name = entry
        .and_then(|tool| tool["name"].as_str())
        .unwrap_or(asked);
    let catalog = Catalog::global();
    let Some(spec) = catalog
        .find(Profile::Full, name)
        .filter(|_| name != "seo_tool_run")
    else {
        return Err(ToolError::Failed(format!(
            "no tool or command named {asked}; search with seo_tool_catalog"
        )));
    };
    let flag = |key: &str| entry.is_some_and(|tool| tool[key] == json!(true));
    let reasons: Vec<&str> = [
        ("paid", "spends money"),
        ("destructive", "deletes or overwrites"),
    ]
    .into_iter()
    .filter_map(|(key, reason)| flag(key).then_some(reason))
    .collect();
    if !reasons.is_empty() && opt_bool(&args, "confirm") != Some(true) {
        return Err(ToolError::Failed(format!(
            "{name} {}; ask the person first, then repeat with confirm: true",
            reasons.join(" and ")
        )));
    }
    let mut call = match opt(&args, "arguments") {
        None => Value::Object(Map::new()),
        Some(Value::String(text)) => serde_json::from_str(text).map_err(|error| {
            ToolError::Failed(format!("arguments is not a JSON object: {error}"))
        })?,
        Some(value) => value.clone(),
    };
    if !call.is_object() {
        return Err(ToolError::Failed("arguments must be a JSON object".into()));
    }
    if let Some(schema) = catalog.effective_input_schema(spec) {
        if let Ok(cwd) = std::env::current_dir() {
            crate::discovery::rename_scan(&schema, &mut call);
            if call.get("scan_file").is_none() {
                crate::discovery::fill_project(name, &schema, &mut call, &cwd);
            }
        }
        call = crate::validation::validate_arguments(&schema, &call).map_err(ToolError::Failed)?;
    }
    crate::server::call_tool(name, call)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_job_and_step_names_a_real_tool() {
        let reference = control::tool_reference();
        for (job, command, _) in JOBS {
            assert!(
                reference.iter().any(|tool| tool["command"] == command),
                "{job}: {command}"
            );
        }
        for request in [json!({}), json!({"url": "https://example.com/"})] {
            let answer = start(&request).unwrap();
            for next in answer["next"].as_array().unwrap() {
                let tool = next["tool"].as_str().unwrap();
                let spec = Catalog::global().find(Profile::Full, tool).expect(tool);
                let schema = Catalog::global().effective_input_schema(spec).unwrap();
                crate::validation::validate_arguments(&schema, &next["arguments"]).expect(tool);
            }
        }
    }

    #[test]
    fn tool_run_takes_both_names_and_guards_money() {
        for name in ["seo_tool_catalog", "tool-catalog"] {
            let request = json!({"name": name, "arguments": {"query": "redirect", "limit": 1}});
            assert_eq!(tool_run(&request).unwrap()["ok"], json!(true));
        }
        let error = |request: Value| tool_run(&request).unwrap_err().to_string();
        assert!(
            error(json!({"name": "tool-catalog", "arguments": {"qurey": "x"}})).contains("qurey")
        );
        assert!(error(json!({"name": "no-such"})).contains("seo_tool_catalog"));
        assert!(error(json!({"name": "seo_tool_run"})).contains("no tool"));
        let paid = error(json!({"name": "serp-fetch", "arguments": {"query": "x"}}));
        assert!(paid.contains("confirm: true"), "{paid}");
    }
}
