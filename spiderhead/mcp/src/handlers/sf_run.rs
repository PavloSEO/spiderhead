//! `sf run` and `sf save-config`: one pipeline from a directory of Screaming
//! Frog exports to `audit.json` and `audit.md`. The crawl modes only add the
//! step that makes the directory, by starting the installed, licensed crawler.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};
use spiderhead_checks::audit as engine;
use spiderhead_core::host::SystemHost;
use spiderhead_formats::models::{AuditResult, Group, Issue, SkippedCheck};
use spiderhead_sf_import::config::{apply_profile, load_config, validate_config};
use spiderhead_sf_import::context::{AddOpts, AuditContext, ContextError, PageHandle};
use spiderhead_sf_import::export_manifest::is_full_manifest;
use spiderhead_sf_import::loader::{load_exports, LoadedExports, EXPORT_MATCHERS};
use spiderhead_sf_import::normalize::{find_column, INTERNAL_FIELD_MAP};
use spiderhead_sf_import::sitemap_coverage::{run_sitemap, SitemapOptions};
use spiderhead_sf_import::{
    eeat, heuristics, inlinks, markup_rules, mobile_checks, render_checks, spiderconfig,
};

use crate::error::ToolError;

use super::{opt, opt_float, opt_str};

/// Exports that answer one check each: one finding per listed address.
const EXPORT_CHECKS: [(&str, &str); 8] = [
    ("security_mixed", "MIXED_CONTENT"),
    ("security_hsts", "MISSING_HSTS"),
    ("structured_data_missing", "STRUCTURED_DATA_MISSING"),
    ("images_over_kb", "IMG_OVER_KB"),
    ("images_missing_size", "IMG_MISSING_DIMENSIONS"),
    ("images_missing_alt", "IMG_MISSING_ALT"),
    ("titles_multiple", "TITLE_MULTIPLE"),
    ("hreflang", "HREFLANG_ERROR"),
];

/// Checks no export set can answer, with the reason reported for each.
const NOT_FROM_EXPORTS: [(&str, &str); 8] = [
    (
        "HTTP1_ONLY",
        "the export names the HTTP version the crawler asked for, not what the server offers; \
         `agent-readiness-check` reports HTTP/2",
    ),
    ("MIXED_LINK_REL", "exports keep no rel-token evidence"),
    (
        "OUTBOUND_SPONSORED_WITHOUT_DISCLOSURE",
        "exports keep no rel-token evidence",
    ),
    ("BROKEN_BOOKMARK", "exports keep no page bodies"),
    ("SEMANTICALLY_SIMILAR", "exports keep no page bodies"),
    ("LOW_RELEVANCE_CONTENT", "exports keep no page bodies"),
    (
        "JS_CONSOLE_ERRORS",
        "needs a native crawl with browser rendering",
    ),
    (
        "MISSING_HSTS_ON_REDIRECT_HOP",
        "needs the native redirect-hop probe",
    ),
];

fn fail(error: impl std::fmt::Display) -> ToolError {
    ToolError::Failed(error.to_string())
}

fn absolute(path: &Path) -> String {
    std::path::absolute(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .display()
        .to_string()
}

fn expected_exports() -> String {
    let optional: Vec<&str> = EXPORT_MATCHERS
        .iter()
        .map(|(name, _)| *name)
        .filter(|name| *name != "internal_all")
        .collect();
    format!(
        "expected Screaming Frog CSV/XLSX exports: internal_all (Internal:All, required); \
         optional: {}",
        optional.join(", ")
    )
}

/// Run one validated request. `mode` and `input` were checked by the caller.
pub(super) fn run(mode: &str, input: &str, args: &Map<String, Value>) -> Result<Value, ToolError> {
    let flag = |name: &str| opt(args, name) == Some(&Value::Bool(true));
    if flag("inspect_gsc") || flag("gsc_inspect") {
        return Err(fail(
            "live Search Console inspection is not available for `sf run`",
        ));
    }
    if opt_str(args, "auth").is_some() {
        return Err(fail(
            "`--auth` is not supported; save an authentication profile in Screaming Frog \
             and pass it with `--auth-config`",
        ));
    }
    let formats: Vec<&str> = opt_str(args, "format")
        .unwrap_or("json,md")
        .split(',')
        .map(str::trim)
        .filter(|f| !f.is_empty())
        .collect();
    if formats.is_empty() || formats.iter().any(|f| !["json", "md"].contains(f)) {
        return Err(fail("format must list json and/or md"));
    }
    let tasks = flag("tasks");

    let config_path = opt_str(args, "config");
    let mut cfg = load_config(config_path.or(Some("config.json"))).map_err(|e| fail(e.0))?;
    if let Some(profile) = opt_str(args, "profile") {
        cfg["profile"] = json!(profile);
    }
    let mut cfg = apply_profile(&cfg).map_err(|e| fail(e.0))?;
    if opt(args, "fetch_all_inlinks") == Some(&Value::Bool(true)) {
        cfg["exports"]["fetch_all_inlinks"] = json!(true);
    }
    let sitemap = opt_str(args, "sitemap");
    let crawling = mode != "parse-exports";
    // A live crawl rechecks robots.txt and the sitemap unless told otherwise.
    match opt(args, "live_recheck").and_then(Value::as_bool) {
        Some(enabled) => cfg["live_recheck"]["enabled"] = json!(enabled),
        None if crawling && sitemap.is_none() => cfg["live_recheck"]["enabled"] = json!(true),
        None => {}
    }
    validate_config(&cfg).map_err(|e| fail(e.0))?;

    let out = PathBuf::from(opt_str(args, "out").unwrap_or("report"));
    let exports_dir = if crawling {
        crawl(mode, input, args, &cfg, &out)?
    } else {
        PathBuf::from(input)
    };
    let derive = crawling && is_full_manifest(&cfg["exports"]).map_err(fail)?;
    let loaded = load_exports(&exports_dir, &[], derive)
        .map_err(|e| fail(format!("{e}; {}", expected_exports())))?;
    if loaded.get("internal_all").is_none_or(|t| t.is_empty()) {
        return Err(fail(format!(
            "no usable Internal:All export in {}; {}",
            absolute(&exports_dir),
            expected_exports()
        )));
    }

    let mut run = Map::new();
    run.insert("input_mode".into(), json!(mode));
    run.insert("source".into(), json!(input));
    run.insert("exports_dir".into(), json!(absolute(&exports_dir)));
    run.insert(
        "generated_at".into(),
        json!(jiff::Timestamp::now()
            .strftime("%Y-%m-%dT%H:%M:%SZ")
            .to_string()),
    );
    run.insert("profile".into(), cfg["profile"].clone());
    run.insert("exports_used".into(), json!(loaded.found));
    run.insert("exports_missing".into(), json!(loaded.missing));
    run.insert(
        "exports_encodings".into(),
        json!(loaded.encodings.iter().collect::<BTreeMap<_, _>>()),
    );
    run.insert("crawl_partial".into(), json!(false));

    let result = analyze(loaded, &cfg, run, sitemap).map_err(fail)?;

    std::fs::create_dir_all(&out).map_err(fail)?;
    let mut document = Map::new();
    let json_path = out.join("audit.json");
    let md_path = out.join("audit.md");
    if formats.contains(&"json") || tasks {
        spiderhead_reports::sf_reporters::write_json(&result, &json_path.display().to_string())
            .map_err(fail)?;
        document.insert("audit_json".into(), json!(absolute(&json_path)));
    }
    if formats.contains(&"md") {
        spiderhead_reports::sf_reporters::write_markdown(&result, &md_path.display().to_string())
            .map_err(fail)?;
        document.insert("audit_md".into(), json!(absolute(&md_path)));
    }
    if tasks {
        let built = super::sf::sf_audit_tasks(&json!({
            "json_path": json_path.display().to_string(),
            "out": out.display().to_string(),
            "config": config_path,
        }))?;
        for key in ["tasks_json", "tasks_md"] {
            if let Some(path) = built.get(key) {
                document.insert(key.into(), path.clone());
            }
        }
    }
    summarize(mode, &result, &mut document);
    let fail_on = opt_str(args, "fail_on").unwrap_or("none");
    let present = |severity: &str| result.issues.iter().any(|i| i.severity == severity);
    let failed = match fail_on {
        "critical" => present("critical"),
        "warning" => present("critical") || present("warning"),
        _ => false,
    };
    document.insert("ok".into(), json!(!failed));
    if failed {
        document.insert("failed_on".into(), json!(fail_on));
    }
    Ok(Value::Object(document))
}

/// The compact answer: severity counts, coverage and the written paths.
fn summarize(mode: &str, result: &AuditResult, out: &mut Map<String, Value>) {
    out.insert("mode".into(), json!(mode));
    for key in ["project", "exports_dir"] {
        out.insert(
            key.into(),
            result.run.get(key).cloned().unwrap_or(Value::Null),
        );
    }
    for key in [
        "health_score",
        "health_score_reason",
        "by_severity",
        "totals",
    ] {
        if let Some(value) = result.summary.get(key) {
            out.insert(key.into(), value.clone());
        }
    }
    let top: Map<String, Value> = result
        .summary
        .get("by_check")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .take(15)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        })
        .unwrap_or_default();
    out.insert("top_checks".into(), Value::Object(top));
    let mut skipped: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for check in &result.skipped {
        skipped.entry(&check.reason).or_default().push(&check.id);
    }
    out.insert(
        "coverage".into(),
        json!({
            "exports_found": result.run.get("exports_used"),
            "exports_missing": result.run.get("exports_missing"),
            "checks_skipped": skipped,
        }),
    );
}

/// One finding per address of each single-check export.
fn export_checks(ctx: &mut AuditContext, native: &HashSet<&str>) -> Result<(), ContextError> {
    for (key, check) in EXPORT_CHECKS {
        if native.contains(check) {
            continue;
        }
        let Some(table) = ctx.exports.get(key).filter(|t| !t.is_empty()).cloned() else {
            ctx.skip(check, &format!("missing export: {key}"));
            continue;
        };
        let Some(column) = find_column(table.columns(), &["Address", "URL", "Image URL", "Image"])
            .and_then(|name| table.column(name))
        else {
            ctx.skip(check, &format!("{key} export has no address column"));
            continue;
        };
        let file = ctx.exports.files.get(key).cloned();
        for url in column
            .into_iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|u| !u.is_empty())
        {
            let mut evidence = Map::new();
            evidence.insert("export".into(), json!(file));
            ctx.add(
                check,
                AddOpts {
                    target_url: Some(url.to_owned()),
                    evidence,
                    ..AddOpts::default()
                },
            )?;
        }
    }
    Ok(())
}

/// Robots.txt and sitemap reads for the opt-in live recheck.
fn fetch_bytes(url: &str) -> Option<Vec<u8>> {
    spiderhead_core::net::validate_url(url, &SystemHost, None).ok()?;
    super::net::block_on(async {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .ok()?;
        let response = client.get(url).send().await.ok()?.error_for_status().ok()?;
        response.bytes().await.ok().map(|body| body.to_vec())
    })
    .ok()
    .flatten()
}

/// The export pipeline. The page rules live in the native rule engine, the
/// export-shaped checks (inlinks, sitemaps, evidence, weight) in the import
/// side; both report into one engine context, which scores the run.
fn analyze(
    loaded: LoadedExports,
    cfg: &Value,
    mut run: Map<String, Value>,
    sitemap: Option<&str>,
) -> Result<AuditResult, ContextError> {
    let fields: BTreeSet<String> = loaded
        .get("internal_all")
        .map(|table| {
            INTERNAL_FIELD_MAP
                .iter()
                .filter(|(field, names)| {
                    *field != "http_version" && find_column(table.columns(), names).is_some()
                })
                .map(|(field, _)| (*field).to_owned())
                .collect()
        })
        .unwrap_or_default();
    let available: Vec<String> = loaded.frames.keys().cloned().collect();
    let available: HashSet<&str> = available.iter().map(String::as_str).collect();
    let mut native: HashSet<&str> = HashSet::new();
    if fields.contains("structured_data_parsed") {
        native.insert("STRUCTURED_DATA_MISSING");
    }

    let mut sf = AuditContext::new(loaded, cfg.clone(), None, false)?;
    sf.skip_unsupported(&available, &native);
    for (check, reason) in NOT_FROM_EXPORTS {
        sf.skip(check, reason);
    }
    markup_rules::check_document_markup(&mut sf)?;
    mobile_checks::check_mobile_render_layout(&mut sf)?;
    render_checks::check_rendered_elements(&mut sf)?;
    export_checks(&mut sf, &native)?;
    inlinks::run_inlinks(&mut sf)?;
    eeat::run_eeat(&mut sf)?;
    let size_stats = heuristics::check_html_weight(&mut sf)?;
    heuristics::check_dom(&mut sf)?;
    heuristics::check_content_duplication(&mut sf)?;
    heuristics::check_templated_titles(&mut sf)?;
    let options = SitemapOptions {
        sitemap_url: sitemap.map(str::to_owned),
        ..SitemapOptions::new()
    };
    let sitemap_summary = run_sitemap(&mut sf, &options, &fetch_bytes);

    let mut pages: Vec<_> = sf.pages_iter().iter().map(PageHandle::to_page).collect();
    let rule_pages: Vec<engine::Page> = pages
        .iter_mut()
        .map(|page| {
            let rec = match page.metrics.remove("_record") {
                Some(Value::Object(rec)) => rec,
                _ => Map::new(),
            };
            engine::Page {
                url: page.url.clone(),
                status_code: page.status_code,
                content_type: page.content_type.clone().unwrap_or_default(),
                indexability: page.indexability.clone().unwrap_or_default(),
                indexability_status: page.indexability_status.clone().unwrap_or_default(),
                metrics: page.metrics.clone().into(),
                rec: rec.into(),
                ..engine::Page::default()
            }
        })
        .collect();
    run.insert(
        "project".into(),
        json!(rule_pages
            .iter()
            .find_map(|p| p.url.split('/').nth(2))
            .unwrap_or("unknown")),
    );

    let mut ctx = engine::AuditContext::new(rule_pages);
    ctx.config = cfg.as_object().cloned().unwrap_or_default();
    if let Some(thresholds) = cfg.get("thresholds").and_then(Value::as_object) {
        ctx.thresholds.apply(thresholds);
    }
    ctx.requirements = cfg
        .get("requirements")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    ctx.fields = fields;
    // Both sides number their groups from one, so the import side's get a suffix.
    let group_id = |id: String| format!("{id}-X");
    for issue in sf.issues_iter() {
        ctx.adopt(engine::Issue {
            check: issue.check,
            severity: issue.severity,
            source: issue.source,
            message: issue.message,
            fix_hint: issue.fix_hint,
            target_url: issue.target_url,
            status_code: issue.status_code,
            occurrences_count: issue.occurrences_count,
            details: issue.details,
            locations: issue.locations.into_iter().map(Value::Object).collect(),
            group_id: issue.group_id.map(group_id),
            id: None,
            fingerprint: None,
            evidence: issue.evidence,
        });
    }
    for group in sf.groups_iter() {
        ctx.groups.push(engine::Group {
            group_id: group_id(group.group_id),
            check: group.check,
            value: group.value,
            urls: group.urls,
        });
    }
    // Before the rules: a rule that fires withdraws the skip, and the import
    // side's reason wins over a generic one.
    for check in &sf.skipped {
        ctx.skip(&check.id, &check.reason);
    }
    engine::run_rules(&mut ctx);
    // An export run has no project, so no synced provider data to join.
    engine::run_provider(&mut ctx, None);
    // Stubs written for native scans do not describe an export run: a measured
    // column is not skipped, and the rest say where the evidence is missing.
    let measured: HashMap<&str, bool> = [
        ("TITLE_PIXELS_OVER", ctx.has_column("title_px")),
        ("TITLE_PIXELS_BELOW", ctx.has_column("title_px")),
        ("DESC_PIXELS_OVER", ctx.has_column("desc_px")),
        ("DESC_PIXELS_BELOW", ctx.has_column("desc_px")),
        ("TITLE_MULTIPLE", available.contains("titles_multiple")),
    ]
    .into_iter()
    .collect();
    ctx.skipped
        .retain(|s| measured.get(s.id.as_str()) != Some(&true));
    for check in &mut ctx.skipped {
        if check.reason.contains("native crawl") && check.reason.starts_with("not measured") {
            check.reason = "not measured from Screaming Frog exports".to_owned();
        }
    }
    ctx.sitemap_summary = sitemap_summary;
    ctx.internal_linking = sf.internal_linking.clone();
    ctx.trust_evidence = sf.trust_evidence.clone();
    ctx.asset_measurements.extend(sf.asset_measurements.clone());

    engine::aggregate(&mut ctx);
    let document = engine::finalize(&mut ctx, &mut run);
    let mut summary = document.summary;
    if !size_stats.is_empty() {
        summary.insert("size_stats_bytes".into(), Value::Object(size_stats));
    }

    let backlinks: HashMap<&str, &engine::Page> =
        ctx.pages.iter().map(|p| (p.url.as_str(), p)).collect();
    pages.retain_mut(|page| {
        let Some(found) = backlinks.get(page.url.as_str()) else {
            return false;
        };
        page.issues = found.issues.iter().map(|id| (*id).to_owned()).collect();
        page.issue_ids = found.finding_ids();
        true
    });
    Ok(AuditResult {
        run,
        summary,
        issues: document
            .issues
            .into_vec()
            .into_iter()
            .map(|issue| Issue {
                check: issue.check,
                severity: issue.severity,
                source: issue.source,
                message: issue.message,
                id: issue.id,
                fingerprint: issue.fingerprint,
                target_url: issue.target_url,
                status_code: issue.status_code,
                occurrences_count: issue.occurrences_count,
                locations: issue
                    .locations
                    .into_iter()
                    .filter_map(|l| match l {
                        Value::Object(map) => Some(map),
                        _ => None,
                    })
                    .collect(),
                details: issue.details,
                group_id: issue.group_id,
                fix_hint: issue.fix_hint,
                evidence: issue.evidence,
            })
            .collect(),
        pages,
        groups: ctx
            .groups
            .iter()
            .map(|g| Group {
                group_id: g.group_id.clone(),
                check: g.check.clone(),
                value: g.value.clone(),
                count: g.urls.len() as i64,
                urls: g.urls.clone(),
            })
            .collect(),
        skipped: document
            .skipped
            .into_iter()
            .map(|s| SkippedCheck {
                id: s.id,
                reason: s.reason,
            })
            .collect(),
        disabled: Vec::new(),
        suppressed_issues: Vec::new(),
    })
}

/// The crawler to start: an explicit path must exist, otherwise the same search
/// `sf doctor` runs.
fn crawler(args: &Map<String, Value>, cfg: &Value) -> Result<PathBuf, ToolError> {
    let hint = "set sf_cli.path in config.json or pass --sf-cli, or export from Screaming Frog \
                yourself and use `--exports-dir` (mode parse-exports)";
    if let Some(explicit) = opt_str(args, "sf_cli") {
        let path = PathBuf::from(explicit);
        return if path.is_file() {
            Ok(path)
        } else {
            Err(fail(format!(
                "Screaming Frog CLI not found: {explicit}; {hint}"
            )))
        };
    }
    let cli = &cfg["sf_cli"];
    let configured = (
        cli["path"].as_str().map(str::to_owned),
        cli["search_paths"]
            .as_array()
            .map(|list| {
                list.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
    );
    spiderhead_core::doctor::locate_sf_cli(&SystemHost, configured, None)
        .ok_or_else(|| fail(format!("Screaming Frog CLI not found; {hint}")))
}

/// Start the crawler with an argument vector, never through a shell, and wait.
/// Its output goes to a log file so a long run cannot fill a pipe.
fn launch(program: &Path, args: &[String], log: &Path, limit: Duration) -> Result<(), ToolError> {
    let file = File::create(log).map_err(fail)?;
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(file.try_clone().map_err(fail)?)
        .stderr(file)
        .spawn()
        .map_err(|e| fail(format!("could not start {}: {e}", program.display())))?;
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(fail)? {
            return if status.success() {
                Ok(())
            } else {
                Err(fail(format!(
                    "Screaming Frog CLI failed ({status}); see {}",
                    absolute(log)
                )))
            };
        }
        if started.elapsed() >= limit {
            // Best effort: the process may have exited in between.
            let _ = child.kill();
            let _ = child.wait();
            return Err(fail(format!(
                "Screaming Frog CLI timed out; raise sf_cli.timeout_minutes (log: {})",
                absolute(log)
            )));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// The export names of one group of the configured profile.
fn names<'a>(exports: &'a Value, group: &str) -> Vec<&'a str> {
    exports[group]
        .as_array()
        .map(|list| list.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// A crawl mode: a fresh exports folder under `out` (so an earlier run's files
/// can never pass for this one's), filled by the crawler.
fn crawl(
    mode: &str,
    input: &str,
    args: &Map<String, Value>,
    cfg: &Value,
    out: &Path,
) -> Result<PathBuf, ToolError> {
    let program = crawler(args, cfg)?;
    let source = if mode == "crawl" {
        spiderhead_core::net::validate_url(input, &SystemHost, None).map_err(fail)?
    } else if Path::new(input).exists() {
        absolute(Path::new(input))
    } else {
        return Err(fail(format!("input not found: {input}")));
    };
    let folder = out.join(format!("sf-exports-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&folder).map_err(fail)?;

    let sf = &cfg["sf_cli"];
    let mut command: Vec<String> = vec![
        "--headless".into(),
        format!("--{mode}"),
        source,
        "--output-folder".into(),
        // The crawler does not resolve a relative folder.
        absolute(&folder),
        "--export-format".into(),
        sf["export_format"].as_str().unwrap_or("csv").into(),
        "--timestamped-output".into(),
    ];
    let base = sf["seospiderconfig"]
        .as_str()
        .filter(|p| Path::new(p).is_file());
    // A saved crawl carries its own configuration and no request rate.
    if mode != "load-crawl" {
        if let Some(rate) = opt_float(args, "max_urls_per_second") {
            let derived = spiderconfig::build_throttled_config(
                &folder.join("throttled.seospiderconfig"),
                rate,
                base,
            )
            .map_err(fail)?;
            command.extend(["--config".into(), absolute(&derived)]);
        } else if let Some(base) = base {
            command.extend(["--config".into(), absolute(Path::new(base))]);
        }
    }
    if let Some(profile) = opt_str(args, "auth_config") {
        if !Path::new(profile).is_file() {
            return Err(fail(format!("auth config not found: {profile}")));
        }
        command.extend(["--auth-config".into(), absolute(Path::new(profile))]);
    }
    let exports = &cfg["exports"];
    let mut bulk = names(exports, "bulk");
    if exports["fetch_all_inlinks"] == json!(true) {
        bulk.insert(0, "Links:All Inlinks");
    }
    for (flag, values) in [
        ("--export-tabs", names(exports, "tabs")),
        ("--bulk-export", bulk),
        ("--save-report", names(exports, "reports")),
    ] {
        if !values.is_empty() {
            command.extend([flag.to_owned(), values.join(",")]);
        }
    }
    let minutes = sf["timeout_minutes"].as_f64().unwrap_or(30.0).max(1.0);
    let limit = Duration::try_from_secs_f64(minutes * 60.0).map_err(fail)?;
    launch(&program, &command, &folder.join("sf-cli.log"), limit)?;

    // `--timestamped-output` nests the exports one folder down.
    let nested = std::fs::read_dir(&folder)
        .map_err(fail)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.is_dir());
    Ok(nested.unwrap_or(folder))
}

/// `sf save-config`: copy the newest crawl configuration Screaming Frog kept
/// into a reusable base config.
pub fn sf_save_config(args: &Value) -> Result<Value, ToolError> {
    let args = super::kwargs(args);
    let out = PathBuf::from(opt_str(&args, "out").unwrap_or("audit.seospiderconfig"));
    if out.exists() && opt(&args, "force") != Some(&Value::Bool(true)) {
        return Err(fail(format!(
            "{} already exists; pass --force to overwrite",
            out.display()
        )));
    }
    let source = spiderconfig::find_base_config(None).ok_or_else(|| {
        fail(
            "no Screaming Frog crawl configuration found; run one crawl in Screaming Frog \
             with the modules you need, then repeat this command",
        )
    })?;
    std::fs::copy(&source, &out).map_err(fail)?;
    let blob = std::fs::read(&out).map_err(fail)?;
    let rate = spiderconfig::read_speed(&blob)
        .ok()
        .map(|(enabled, urls_per_second)| {
            json!({"enabled": enabled, "urls_per_second": urls_per_second})
        });
    let modules: Map<String, Value> = spiderconfig::read_module_flags(&blob)
        .into_iter()
        .map(|(name, on)| (name.to_owned(), json!(on)))
        .collect();
    Ok(json!({
        "source": source.display().to_string(),
        "out": absolute(&out),
        "rate_limit": rate,
        "modules": modules,
    }))
}
