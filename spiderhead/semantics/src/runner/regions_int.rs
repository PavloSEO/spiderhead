//! Stage execution glue for the runner: region count parsing, engine availability
//! per stage, and stage dispatch with captured output.

use super::*;
use crate::providers::PaidProviders;

pub(super) fn regions_int(cfg: &Cfg) -> i64 {
    let first = cfg
        .get("regions")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .cloned()
        .unwrap_or(json!(225));
    match first {
        Value::Number(n) => n.as_i64().unwrap_or(225),
        Value::String(text) => text.parse().unwrap_or(225),
        _ => 225,
    }
}

pub(super) fn engine_available(stage: &str) -> Value {
    match stage {
        "collect" | "synonyms" => json!(["yandex_wordstat"]),
        "cluster" => json!(["yandex_search"]),
        _ => json!(["arsenkin_wordstat"]),
    }
}

/// Run one registered stage and return its document plus captured stdout
/// Printed lines are rebuilt from the stage results with fixed wording.
pub fn execute(stage: &str, project: &str, options: &Options) -> Result<Execution, Error> {
    execute_with(stage, project, options, None)
}

/// [`execute`] with the live providers that a confirmed paid stage needs.
pub fn execute_with(
    stage: &str,
    project: &str,
    options: &Options,
    providers: Option<&dyn PaidProviders>,
) -> Result<Execution, Error> {
    if !STAGES.contains(&stage) {
        return Err(Error::Config(format!(
            "stage must be one of: {}",
            STAGES.join(", ")
        )));
    }
    let directory = config::data_dir(project)?;
    if PAID_STAGES.contains(&stage) {
        let estimate = paid_estimate(stage, project, options)?;
        if options.dry_run || !options.confirm_paid {
            return Ok(Execution {
                result: json!({
                    "contract": "spiderhead.semantics.operation.v1",
                    "mode": if options.dry_run { "estimate" } else { "confirmation_required" },
                    "state": "complete",
                    "project": project,
                    "stage": stage,
                    "paid": true,
                    "estimate": estimate,
                    "requires_confirmation": !options.dry_run,
                }),
                logs: Vec::new(),
            });
        }
        if providers.is_none() {
            return Err(Error::Config(format!("{stage} needs a paid provider")));
        }
        if stage == "collect" && options.max_seeds <= 0 {
            return Err(Error::Config(
                "say how many requests may be paid: --max-seeds N (max_seeds); every phrase \
                 found can be expanded in turn, up to max_depth"
                    .to_owned(),
            ));
        }
    }
    if stage == "mine" {
        return Err(Error::Config(
            "mine is not yet available in this build".to_owned(),
        ));
    }
    if stage == "insights" || stage == "insights-tasks" {
        return Err(Error::Config(format!(
            "{stage} is not yet available in this build"
        )));
    }
    if stage == "init" {
        config::ensure_project(project)?;
        let store = open_store(project, true, false)?;
        let run_id = store
            .start_stage("init", None)
            .map_err(|e| Error::Config(e.to_string()))?;
        let result = json!({"directory": directory.to_string_lossy()});
        store
            .finish_stage(run_id, "done", Some(&result), None)
            .map_err(|e| Error::Config(e.to_string()))?;
        return Ok(Execution {
            result: json!({
                "project": project,
                "stage": "init",
                "directory": directory.to_string_lossy(),
            }),
            logs: vec![format!("init OK: {}\n", directory.display())],
        });
    }
    let out: PathBuf = match &options.out {
        Some(out) => PathBuf::from(out),
        None => directory.clone(),
    };
    let readonly_stages = [
        "status",
        "clusters",
        "cluster-show",
        "cluster-queries",
        "insights",
        "clusters-google",
        "marks-google",
    ];
    let dry_read =
        options.dry_run && matches!(stage, "import" | "export" | "excel" | "insights-tasks");
    let store = open_store(project, false, readonly_stages.contains(&stage) || dry_read)?;
    match stage {
        "status" => {
            let mut result = status_doc(&store, project, &config::db_path(project)?)?;
            let google = crate::google::status(&store);
            let mut logs = Vec::new();
            if google.as_object().is_some_and(|g| !g.is_empty()) {
                if let Some(doc) = result.as_object_mut() {
                    doc.insert("google".into(), google.clone());
                }
            }
            if !options.json {
                let counts = result
                    .get("counts")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                let pairs: Vec<String> = counts
                    .iter()
                    .map(|(key, value)| {
                        let rendered = match value {
                            Value::String(text) => text.clone(),
                            other => other.to_string(),
                        };
                        format!("{key}={rendered}")
                    })
                    .collect();
                logs.push(format!("=== {project} ===\n"));
                logs.push(format!("{}\n", pairs.join(" | ")));
                let spend = result.get("spend").cloned().unwrap_or(Value::Null);
                let spend_text = match spend.as_object() {
                    Some(object) => py_repr_flat(object),
                    None => spend.to_string(),
                };
                logs.push(format!("provider units: {spend_text}\n"));
                if let Some(g) = google.as_object().filter(|g| !g.is_empty()) {
                    logs.push(format!(
                        "google: phrases={} rankings={} serp={} topics={} cost_usd={}\n",
                        g["phrases"],
                        g["rankings"],
                        g["serp_snapshots"],
                        g["topics"],
                        g["cost_usd"]
                    ));
                    for l in g["by_locale"].as_array().into_iter().flatten() {
                        logs.push(format!(
                            "  {} / {}: {}\n",
                            l["language"].as_str().unwrap_or(""),
                            l["location_code"],
                            l["n"]
                        ));
                    }
                }
                logs.push(format!(
                    "next: seohead semantics {} --project {project}\n",
                    result
                        .get("next_stage")
                        .and_then(Value::as_str)
                        .unwrap_or("cluster")
                ));
            }
            Ok(Execution { result, logs })
        }
        "export" => {
            let scope = options.scope.clone();
            let mut result = store
                .export(&out, &scope, options.dry_run)
                .map_err(|e| Error::Config(e.to_string()))?;
            if !options.dry_run {
                // The write path returns the bare row count.
                let rows = if result.is_number() {
                    result.clone()
                } else {
                    result.get("rows").cloned().unwrap_or(json!(0))
                };
                result = json!({
                    "contract": "spiderhead.semantics.operation.v1",
                    "mode": "write",
                    "state": "complete",
                    "scope": scope,
                    "rows": rows,
                    "files": [
                        out.join("pool.csv").to_string_lossy(),
                        out.join("pool.json").to_string_lossy(),
                    ],
                });
            }
            // Project and stage keys come first, then the export document's keys;
            // the result is an ordered object.
            let mut merged = Map::new();
            merged.insert("project".into(), json!(project));
            merged.insert("stage".into(), json!("export"));
            if let Some(object) = result.as_object() {
                for (key, value) in object {
                    merged.insert(key.clone(), value.clone());
                }
            }
            Ok(Execution {
                result: Value::Object(merged),
                logs: Vec::new(),
            })
        }
        "import" if options.dry_run => {
            let file = options
                .file
                .as_deref()
                .ok_or_else(|| Error::Config("import requires --file".to_owned()))?;
            let result = crate::stages::import::plan(
                &store,
                &config::load(project)?,
                Path::new(file),
                options.sheet.as_deref(),
                options.mapping.as_ref(),
                &options.merge,
            )
            .map_err(|e| Error::Config(e.to_string()))?;
            Ok(Execution {
                result,
                logs: Vec::new(),
            })
        }
        "excel" if options.dry_run => {
            let (clause, params) = store
                .scope_clause(&options.scope, "p")
                .map_err(|e| Error::Config(e.to_string()))?;
            let count = store
                .q1(
                    &format!("SELECT COUNT(*) n FROM phrases p {clause}"),
                    &params,
                )?
                .and_then(|r| r["n"].as_i64())
                .unwrap_or(0);
            let project_name = config::load(project)?
                .get("_project")
                .and_then(Value::as_str)
                .unwrap_or("project")
                .to_owned();
            Ok(Execution {
                result: json!({
                    "contract": "spiderhead.semantics.operation.v1",
                    "mode": "preview",
                    "state": "complete",
                    "format": "spiderhead.semantics.export-plan.v1",
                    "scope": options.scope,
                    "rows": count,
                    "planned_files": [
                        out.join(format!("{project_name}_semantic_core.xlsx")).to_string_lossy()
                    ],
                }),
                logs: Vec::new(),
            })
        }
        "marks-google" => Ok(Execution {
            result: crate::google::marks_google(
                &store,
                &crate::google::MarkFilter {
                    language: options.language.as_deref(),
                    location: options.location,
                    status: options.mark_status.as_deref(),
                    page: options.page.as_deref(),
                    offset: options.offset,
                    limit: options.limit,
                },
            )?,
            logs: Vec::new(),
        }),
        "clusters-google" => Ok(Execution {
            result: crate::google::clusters_google(
                &store,
                options.language.as_deref(),
                options.location,
                options.offset,
                options.limit,
            )?,
            logs: Vec::new(),
        }),
        "clusters" | "cluster-show" | "cluster-queries" | "set-landing" => {
            let journaled = stage == "set-landing";
            let run_id = if journaled {
                Some(
                    store
                        .start_stage(stage, None)
                        .map_err(|e| Error::Config(e.to_string()))?,
                )
            } else {
                None
            };
            let built: Result<Value, Error> = {
                match stage {
                    "clusters" => read_model::clusters(&store, options.offset, options.limit),
                    "cluster-show" => match reference_of(options) {
                        Some(reference) => read_model::cluster_show(&store, &reference),
                        None => Err(Error::Config("set-landing requires --cluster".to_owned())),
                    },
                    "cluster-queries" => match reference_of(options) {
                        Some(reference) => read_model::cluster_queries(
                            &store,
                            &reference,
                            options.offset,
                            options.limit,
                            Some(project),
                        ),
                        None => Err(Error::Config(
                            "cluster-queries requires --cluster".to_owned(),
                        )),
                    },
                    _ => match reference_of(options) {
                        Some(reference) => match options.url.clone() {
                            Some(url) => read_model::set_landing(&store, &reference, &url),
                            None => Err(Error::Config("set-landing requires --url".to_owned())),
                        },
                        None => Err(Error::Config("set-landing requires --cluster".to_owned())),
                    },
                }
            };
            match built {
                Ok(result) => {
                    if let Some(run_id) = run_id {
                        store
                            .finish_stage(run_id, "done", Some(&result), None)
                            .map_err(|e| Error::Config(e.to_string()))?;
                    }
                    Ok(Execution {
                        result,
                        logs: Vec::new(),
                    })
                }
                Err(error) => {
                    if let Some(run_id) = run_id {
                        let _ = store.rollback();
                        let _ =
                            store.finish_stage(run_id, "failed", None, Some(&error.to_string()));
                    }
                    Err(error)
                }
            }
        }
        "init" => unreachable!("init handled above"),
        _ => {
            let cfg = config::load(project)?;
            let estimate = if PAID_STAGES.contains(&stage) {
                Some(
                    paid_estimate(stage, project, options)
                        .map_err(|e| Error::Config(e.to_string()))?,
                )
            } else {
                None
            };
            let run_id = store
                .start_stage(stage, estimate.as_ref())
                .map_err(|e| Error::Config(e.to_string()))?;
            let summary = match providers.filter(|_| PAID_STAGES.contains(&stage)) {
                Some(live) => run_paid_stage(stage, &store, &cfg, options, live),
                None => run_stage(stage, &store, &cfg, &out, options, project),
            };
            match summary {
                Ok(summary) => {
                    store
                        .finish_stage(run_id, "done", Some(&summary), None)
                        .map_err(|e| Error::Config(e.to_string()))?;
                    if EXPORTING.contains(&stage) {
                        store
                            .export(&out, "all", false)
                            .map_err(|e| Error::Config(e.to_string()))?;
                    }
                    // The stage modules print their own progress lines (the CLI's
                    // human output); the runner carries no copies of them.
                    let logs = Vec::new();
                    Ok(Execution {
                        result: json!({
                            "contract": "spiderhead.semantics.operation.v1",
                            "mode": "write",
                            "state": if summary.get("stopped").is_some() { "stopped" } else { "complete" },
                            "project": project,
                            "stage": stage,
                            "result": summary,
                            "estimate": estimate,
                            "counts": store.counts().map_err(|e| Error::Config(e.to_string()))
                                .map(|c| Value::Object(
                                    c.iter().map(|(k, v)| (k.clone(), json!(v))).collect()
                                ))?,
                            "spend": store.spend().map_err(|e| Error::Config(e.to_string()))?,
                        }),
                        logs,
                    })
                }
                Err(error) => {
                    let _ = store.rollback();
                    let _ = store.finish_stage(run_id, "failed", None, Some(&error.to_string()));
                    Err(error)
                }
            }
        }
    }
}

pub(super) fn reference_of(options: &Options) -> Option<String> {
    options.cluster.clone()
}

/// Run one confirmed paid stage with its live provider.
fn run_paid_stage(
    stage: &str,
    store: &Store,
    cfg: &Cfg,
    options: &Options,
    live: &dyn PaidProviders,
) -> Result<Value, Error> {
    match stage {
        "collect" => {
            let folder = cfg.get("_dir").and_then(Value::as_str).unwrap_or(".");
            let file = Path::new(folder).join(config::cfg_str(cfg, "seeds_file", "seeds.txt"));
            let text = std::fs::read_to_string(&file)
                .map_err(|e| Error::Io(format!("{e}: {}", file.display())))?;
            let seeds: Vec<String> = text
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect();
            live.demand(&mut |demand| {
                crate::stages::collect::run(
                    store,
                    cfg,
                    &seeds,
                    options.max_seeds,
                    options.max_phrases,
                    options.resume,
                    demand,
                )
            })
        }
        "synonyms" => live.demand(&mut |demand| crate::stages::synonyms::run(store, cfg, demand)),
        "cluster" => live.serp(&mut |serp| {
            crate::stages::cluster::run(store, cfg, options.limit, 10, &options.method, serp)
        }),
        _ => live.arsenkin(&mut |arsenkin| {
            crate::stages::exact::run(store, cfg, options.yes, options.limit, arsenkin)
        }),
    }
}

/// Dispatch one free stage to its module.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_stage(
    stage: &str,
    store: &Store,
    cfg: &Cfg,
    out: &Path,
    options: &Options,
    project: &str,
) -> Result<Value, Error> {
    match stage {
        "clean" => crate::stages::clean::run(store, cfg),
        "graph" => crate::stages::graph::run(store, cfg, out),
        "competitors" => crate::stages::competitors::run(store, cfg, out),
        "report" => crate::stages::report::run(store, cfg, out),
        "excel" => crate::stages::excel::run(store, cfg, out, &options.scope),
        "sitematch" => crate::stages::sitematch::run(store, cfg),
        "relevance" => crate::stages::relevance::run(store, cfg, 10),
        "cluster-google" => crate::google::cluster_google(
            store,
            project,
            options.language.as_deref(),
            options.location,
            options.min_shared,
            options.top,
        ),
        "import-dataforseo" => {
            let dir = options
                .dir
                .as_deref()
                .ok_or_else(|| Error::Config("import-dataforseo requires --dir".to_owned()))?;
            crate::google::import_dataforseo(store, Path::new(dir), options.dry_run)
        }
        "import-google-csv" => {
            let file = options
                .file
                .as_deref()
                .ok_or_else(|| Error::Config("import-google-csv requires --file".to_owned()))?;
            crate::google::import_google_csv(store, Path::new(file))
        }
        "mark-google" => crate::google::mark_google(
            store,
            options.file.as_deref().map(Path::new),
            options.rows.as_deref(),
            options.dry_run,
        ),
        "import-topics" => {
            let file = options
                .file
                .as_deref()
                .ok_or_else(|| Error::Config("import-topics requires --file".to_owned()))?;
            crate::google::import_topics(store, Path::new(file))
        }
        "import" => {
            let file = options
                .file
                .as_deref()
                .ok_or_else(|| Error::Config("import requires --file".to_owned()))?;
            crate::stages::import::run(
                store,
                cfg,
                Path::new(file),
                options.sheet.as_deref(),
                options.mapping.as_ref(),
                &options.merge,
            )
            .map_err(|e| Error::Config(e.to_string()))
        }
        other => Err(Error::Config(format!(
            "stage {other} is not wired in this build"
        ))),
    }
}

/// Quiet MCP wrapper. Paid stages answer the estimate unless
/// `confirm_paid` is set; failures return `ok: false` instead of raising.
pub fn run_quiet(
    stage: &str,
    project: &str,
    allowed: &[&str],
    confirm_paid: bool,
    options: &Options,
) -> Value {
    run_quiet_with(stage, project, allowed, confirm_paid, options, None)
}

/// [`run_quiet`] with the live providers that a confirmed paid stage needs.
pub fn run_quiet_with(
    stage: &str,
    project: &str,
    allowed: &[&str],
    confirm_paid: bool,
    options: &Options,
    providers: Option<&dyn PaidProviders>,
) -> Value {
    if !allowed.contains(&stage) {
        return json!({
            "ok": false,
            "error": format!(
                "stage must be one of: {}",
                {
                    let mut names: Vec<&str> = allowed.to_vec();
                    names.sort_unstable();
                    names.join(", ")
                }
            ),
        });
    }
    if PAID_STAGES.contains(&stage) && !confirm_paid {
        return match paid_estimate(stage, project, options) {
            Ok(estimate) => json!({
                "ok": true,
                "result": {
                    "stage": stage,
                    "paid": true,
                    "estimate": estimate,
                    "requires_confirmation": true,
                    "paid_calls_made": 0,
                },
                "logs": "",
            }),
            Err(error) => json!({"ok": false, "error": error.to_string(), "paid": true}),
        };
    }
    let mut options = options.clone();
    options.json = true;
    if options.max_seeds == 0 {
        options.max_seeds = 0;
    }
    if options.max_phrases == 0 {
        options.max_phrases = 100_000;
    }
    options.confirm_paid = confirm_paid;
    match execute_with(stage, project, &options, providers) {
        Ok(execution) => json!({
            "ok": execution.result["state"] != json!("stopped"),
            "result": execution.result,
            // The raw stream is captured: each line already ends with \n.
            "logs": execution.logs.concat(),
        }),
        Err(error) => json!({
            "ok": false,
            "error": error.to_string(),
            "logs": "",
        }),
    }
}
