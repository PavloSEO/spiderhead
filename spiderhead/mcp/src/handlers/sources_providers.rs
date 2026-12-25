//! Provider lifecycle handlers (the reference suite, the reference suite):
//! credentials, OAuth grants, discovery, verification, bounded collection,
//! joins and replay. Provider calls go through one dispatch table backed by the
//! same clients the dedicated commands use.

use serde_json::{Map, Value};

use spiderhead_core::host::SystemHost;
use spiderhead_sources::credentials;
use spiderhead_sources::dataforseo::{
    BacklinkArgs as DfsBacklinkArgs, Client as DfsClient, ClientArgs as DfsArgs, DfsEnv,
};
use spiderhead_sources::gsc;
use spiderhead_sources::oauth;
use spiderhead_sources::providers::{self, DispatchError, ProviderEnv};
use spiderhead_sources::providers_lifecycle;
use spiderhead_sources::topvisor;
use spiderhead_sources::yandex_webmaster::{collect as wm_collect, CollectArgs, WmEnv};

use crate::error::ToolError;

mod google;

use super::net::ProviderTransport;
use super::sources_net::{environment, fail, run, transport};
use super::{kwargs, opt, opt_bool, opt_str};

/// Drive one provider future; a runtime that cannot start is a dispatch error.
fn go_<F: std::future::Future>(future: F) -> Result<F::Output, DispatchError> {
    super::net::block_on(future).map_err(|message| dispatch_error("RuntimeError", message))
}

fn dispatch_error(class: &str, message: String) -> DispatchError {
    let mut error = DispatchError::plain(class, &message);
    error.missing_credential = class == "MissingCredential";
    error
}

/// Keyword arguments of a dispatch request, rejecting names the call does not take.
fn checked_kwargs(
    request: Option<&Value>,
    call: &str,
    accepted: &[&str],
) -> Result<Map<String, Value>, DispatchError> {
    let kwargs = request
        .and_then(|r| r.get("kwargs"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for key in kwargs.keys() {
        if !accepted.contains(&key.as_str()) {
            return Err(dispatch_error(
                "TypeError",
                format!("{call}() got an unexpected keyword argument '{key}'"),
            ));
        }
    }
    Ok(kwargs)
}

/// Keyword arguments of `dataforseo.backlink_call`; `max_units` is enforced here, the rest
/// by the DataForSEO spend gate (`confirm_paid`, estimate, `spend_ceiling_usd`).
const BACKLINK_KWARGS: &[&str] = &[
    "target",
    "limit",
    "offset",
    "enabled",
    "account_eligible",
    "production_approved",
    "cost_approved",
    "confirm_paid",
    "spend_ceiling_usd",
    "cache_key",
    "env",
    "prices",
    "date_from",
    "date_to",
    "max_units",
];

/// The optional `max_units` ceiling for a backlink call, checked before the spend gate: a
/// call consumes one row for the two summary operations and `limit` rows otherwise.
fn backlink_units_gate(operation: &Value, kw: &Map<String, Value>) -> Option<Value> {
    let max_units = kw.get("max_units").and_then(Value::as_i64)?;
    let units = match operation.as_str()? {
        "backlinks_summary" | "domain_pages_summary" => 1,
        _ => kw.get("limit").map_or(Some(100), Value::as_i64)?,
    };
    (units > max_units).then(|| {
        serde_json::json!({
            "ok": false,
            "state": "ceiling_exceeded",
            "operation": operation,
            "error": format!("{} needs {units} rows, above max_units={max_units}", operation.as_str().unwrap_or("")),
            "estimate": {"unit": "rows", "units": units},
        })
    })
}

/// Expose a result list under `rows`, which is where the evidence envelope counts returned
/// rows; without it the DataForSEO `items` and GSC `urls` would report zero rows.
fn with_rows(mut result: Value, list: &str) -> Value {
    if let Some(items) = result.get(list).filter(|v| v.is_array()).cloned() {
        if result.get("rows").is_none() {
            result["rows"] = items;
        }
    }
    result
}

/// The live provider-function dispatch: route name and request document in,
/// provider result out. Routes without a client in this build answer a plain
/// error rather than a guess.
pub(super) fn live_dispatch(route: &str, request: Option<&Value>) -> Result<Value, DispatchError> {
    let (host, root) = environment();
    let transport = ProviderTransport::new()
        .map_err(|error| dispatch_error("RuntimeError", error.to_string()))?;
    let arg = |name: &str| request.and_then(|r| r.get(name));
    match route {
        "gsc.discover_properties" => go_(gsc::discover_properties(
            &host, &root, None, None, &transport,
        ))?
        .map_err(|e| dispatch_error(e.error_class(), e.to_string())),
        "gsc.sitemap_status" => {
            let kw = checked_kwargs(request, "sitemap_status", &["site_url"])?;
            go_(gsc::sitemap_status(
                &host,
                &root,
                kw.get("site_url").and_then(Value::as_str).unwrap_or(""),
                None,
                None,
                &transport,
            ))?
            .map_err(|e| dispatch_error(e.error_class(), e.to_string()))
        }
        "gsc.search_analytics_pages" => {
            let kw = checked_kwargs(
                request,
                "search_analytics_pages",
                &[
                    "site_url",
                    "start_date",
                    "end_date",
                    "dimensions",
                    "row_limit",
                    "max_rows",
                ],
            )?;
            let args = gsc::PagesArgs {
                start_date: kw.get("start_date").and_then(Value::as_str),
                end_date: kw.get("end_date").and_then(Value::as_str),
                dimensions: kw.get("dimensions").cloned(),
                row_limit: kw.get("row_limit").and_then(Value::as_i64).unwrap_or(1000),
                max_rows: kw
                    .get("max_rows")
                    .and_then(Value::as_i64)
                    .unwrap_or(gsc::MAX_ANALYTICS_ROWS),
                token: None,
                now: None,
                service_account: None,
                sleeper: None,
            };
            go_(gsc::search_analytics_pages(
                &host,
                &root,
                kw.get("site_url").and_then(Value::as_str).unwrap_or(""),
                &args,
                &transport,
            ))?
            .map_err(|e| dispatch_error(e.error_class(), e.to_string()))
        }
        "gsc.inspect_urls" => {
            let kw = checked_kwargs(request, "inspect_urls", &["site_url", "urls"])?;
            go_(gsc::inspect_urls(
                &host,
                &root,
                kw.get("site_url").and_then(Value::as_str).unwrap_or(""),
                kw.get("urls").and_then(Value::as_array).map(Vec::as_slice),
                None,
                None,
                &transport,
            ))?
            .map(|result| with_rows(result, "urls"))
            .map_err(|e| dispatch_error(e.error_class(), e.to_string()))
        }
        "bing_webmaster.collect" => {
            // `api_key` is deliberately not accepted: the stored credential is the only source.
            let kw = checked_kwargs(request, "collect", &["site_url", "page", "link"])?;
            let operation = arg("operation").and_then(Value::as_str).unwrap_or("");
            go_(spiderhead_sources::bing_webmaster::collect(
                &host,
                &root,
                &transport,
                operation,
                spiderhead_sources::bing_webmaster::Call {
                    site_url: kw.get("site_url").and_then(Value::as_str).unwrap_or(""),
                    page: kw.get("page"),
                    link: kw.get("link").and_then(Value::as_str),
                    api_key: None,
                },
            ))?
            .map_err(|e| dispatch_error(e.error_class(), e.to_string()))
        }
        "dataforseo.backlink_call" => {
            let kw = checked_kwargs(request, "backlink_call", BACKLINK_KWARGS)?;
            let operation = arg("operation").cloned().unwrap_or(Value::Null);
            if let Some(refusal) = backlink_units_gate(&operation, &kw) {
                return Ok(refusal);
            }
            let env = DfsEnv::live(&host, &root, &transport);
            let args = DfsBacklinkArgs {
                limit: kw.get("limit"),
                offset: kw.get("offset"),
                enabled: kw.get("enabled"),
                account_eligible: kw.get("account_eligible"),
                production_approved: kw.get("production_approved"),
                cost_approved: kw.get("cost_approved"),
                confirm_paid: kw.get("confirm_paid"),
                spend_ceiling_usd: kw.get("spend_ceiling_usd"),
                cache_key: kw.get("cache_key"),
                env: kw.get("env"),
                prices: kw.get("prices"),
                client: None,
                date_from: kw.get("date_from"),
                date_to: kw.get("date_to"),
            };
            let target = kw.get("target").cloned().unwrap_or(Value::Null);
            go_(spiderhead_sources::dataforseo::backlink_call(
                &env, &operation, &target, &args,
            ))?
            .map(|result| with_rows(result, "items"))
            .map_err(|e| dispatch_error(e.error_class(), e.to_string()))
        }
        "yandex_webmaster.collect" => {
            let kw = checked_kwargs(
                request,
                "collect",
                &[
                    "user_id", "host_id", "query_id", "params", "paginate", "max_rows",
                ],
            )?;
            let env = WmEnv::live(&host, &root, &transport);
            let args = CollectArgs {
                user_id: kw.get("user_id"),
                host_id: kw.get("host_id"),
                query_id: kw.get("query_id"),
                params: kw.get("params"),
                paginate: kw.get("paginate"),
                max_rows: kw.get("max_rows"),
                token: None,
                transport: None,
            };
            let operation = arg("operation").and_then(Value::as_str).unwrap_or("");
            go_(wm_collect(operation, &args, &env))?
                .map_err(|e| dispatch_error(e.error_class(), e.to_string()))
        }
        "topvisor.fetch" => {
            let operation = arg("operation")
                .and_then(Value::as_str)
                .unwrap_or("projects");
            let params = arg("params").and_then(Value::as_object);
            go_(topvisor::fetch(&host, &root, &transport, operation, params))?
                .map_err(|e| dispatch_error(e.error_class(), e.to_string()))
        }
        "wayback.history" => {
            let kw = checked_kwargs(
                request,
                "history",
                &["url", "limit", "from_date", "to_date"],
            )?;
            go_(spiderhead_sources::wayback::history(
                &transport,
                kw.get("url").and_then(Value::as_str).unwrap_or(""),
                kw.get("limit"),
                kw.get("from_date").and_then(Value::as_str),
                kw.get("to_date").and_then(Value::as_str),
            ))?
            .map_err(|e| dispatch_error(e.error_class(), e.to_string()))
        }
        "clarity.live_insights" => {
            let kw = checked_kwargs(
                request,
                "live_insights",
                &["api_key", "project_id", "start_date", "end_date"],
            )?;
            go_(spiderhead_sources::clarity::live_insights(
                &transport,
                kw.get("api_key").and_then(Value::as_str).unwrap_or(""),
                kw.get("project_id").and_then(Value::as_str).unwrap_or(""),
                kw.get("start_date").and_then(Value::as_str).unwrap_or(""),
                kw.get("end_date").and_then(Value::as_str).unwrap_or(""),
            ))?
            .map_err(|e| dispatch_error(e.error_class(), e.to_string()))
        }
        "crtsh.subdomains" => {
            let kw = checked_kwargs(request, "subdomains", &["domain"])?;
            go_(spiderhead_sources::crtsh::subdomains(
                &transport,
                kw.get("domain").and_then(Value::as_str).unwrap_or(""),
            ))?
            .map_err(|e| dispatch_error(e.error_class(), e.to_string()))
        }
        "dataforseo.balance" => {
            let env = DfsEnv::live(&host, &root, &transport);
            let client = DfsClient::new(
                &env,
                &DfsArgs {
                    env_name: arg("env"),
                    ..DfsArgs::default()
                },
            )
            .map_err(|e| dispatch_error(e.error_class(), e.to_string()))?;
            go_(client.balance())?.map_err(|e| {
                let mut error = dispatch_error(e.error_class(), e.to_string());
                if let spiderhead_sources::dataforseo::DfsError::Provider { status, .. } = &e {
                    error.status = Some(*status);
                }
                error
            })
        }
        other => google::route(
            other,
            request,
            &host,
            &root,
            &transport,
            &spiderhead_sources::http::Sleeper::Real,
        )
        .unwrap_or_else(|| {
            Err(dispatch_error(
                "RuntimeError",
                format!("provider route {other} is not available in this build"),
            ))
        }),
    }
}

/// Run `f` with the live provider environment (real credentials root, real
/// grant state, live dispatch).
pub(super) fn with_live_env<T>(f: impl FnOnce(&ProviderEnv) -> T) -> T {
    let host = SystemHost;
    let root =
        spiderhead_sources::accounts::credential_root(credentials::default_config_root(&host));
    let service_account_available =
        || super::sources::gsc_service_account_status(&host, &root) == "configured_unverified";
    let service_account_status = || super::sources::gsc_service_account_status(&host, &root);
    let grant_available = |provider: &str| oauth::grant_available(&root, provider);
    let now =
        || spiderhead_sources::datetime::isoformat(spiderhead_sources::datetime::now_micros());
    let started = std::time::Instant::now();
    let monotonic = move || started.elapsed().as_secs_f64();
    let open_scan = |_path: &str| {
        Err(spiderhead_sources::cloudflare::CfError::Os(
            "open_scan is not available in this handler".to_owned(),
        ))
    };
    let env = ProviderEnv {
        host: &host,
        root: &root,
        service_account_available: &service_account_available,
        service_account_status: &service_account_status,
        grant_available: &grant_available,
        now: &now,
        monotonic: &monotonic,
        dispatch: &live_dispatch,
        open_scan: &open_scan,
    };
    f(&env)
}

/// `provider_credential`: inspect, set or revoke a registry-owned credential.
pub fn provider_credential(args: &Value) -> Result<Value, ToolError> {
    let args = kwargs(args);
    let provider = opt_str(&args, "provider").unwrap_or("");
    let component = opt_str(&args, "component").unwrap_or("");
    let action = opt_str(&args, "action").unwrap_or("status");
    let value = opt(&args, "value");
    let replace = opt_bool(&args, "replace").unwrap_or(false);
    if action == "set" && value.is_none() {
        return Err(fail(
            "credential writes require the local CLI stdin channel",
        ));
    }
    if action != "set" && (value.is_some() || replace) {
        return Err(fail(
            "value and replace are valid only for local credential writes",
        ));
    }
    with_live_env(|env| {
        providers::manage_credential(
            env,
            provider,
            component,
            action,
            value,
            replace,
            opt_bool(&args, "confirm").unwrap_or(false),
        )
    })
    .map_err(fail)
}

/// `provider_discover`: account-visible resources, never selected or bound.
pub fn provider_discover(args: &Value) -> Result<Value, ToolError> {
    let args = kwargs(args);
    let provider = opt_str(&args, "provider").unwrap_or("");
    let domain = opt(&args, "domain");
    with_live_env(|env| providers::provider_discover(env, provider, domain)).map_err(fail)
}

/// `provider_verify`: explicit, bounded, read-only credential verification.
pub fn provider_verify(args: &Value) -> Result<Value, ToolError> {
    let args = kwargs(args);
    let provider = opt(&args, "provider").cloned().unwrap_or(Value::Null);
    let request = opt(&args, "request");
    with_live_env(|env| providers_lifecycle::provider_verify(env, &provider, request)).map_err(fail)
}

/// `provider_collect`: one declared read-only operation.
pub fn provider_collect(args: &Value) -> Result<Value, ToolError> {
    let args = kwargs(args);
    let provider = opt_str(&args, "provider").unwrap_or("");
    let operation = opt_str(&args, "operation").unwrap_or("");
    let request = opt(&args, "request").cloned().unwrap_or(Value::Null);
    let artifact_dir = opt_str(&args, "artifact_dir");
    with_live_env(|env| {
        providers_lifecycle::provider_collect(
            env,
            provider,
            operation,
            &request,
            artifact_dir,
            None,
        )
    })
    .map_err(fail)
}

/// `provider_join`: crawl pages joined to supplied evidence rows.
pub fn provider_join(args: &Value) -> Result<Value, ToolError> {
    let args = kwargs(args);
    let list = |name: &str| opt(&args, name).and_then(Value::as_array).cloned();
    let pages = list("crawl_pages").unwrap_or_default();
    let rows = list("evidence_rows").unwrap_or_default();
    let adjustments = list("adjustments");
    providers_lifecycle::provider_join(
        &pages,
        &rows,
        "url",
        "url",
        opt_bool(&args, "review_external_only").unwrap_or(false),
        adjustments.as_deref(),
    )
    .map_err(fail)
}

/// `provider_replay`: offline join of saved evidence to a saved scan.
pub fn provider_replay(args: &Value) -> Result<Value, ToolError> {
    let args = kwargs(args);
    let text = |name: &str| opt_str(&args, name).unwrap_or("");
    with_live_env(|env| {
        providers_lifecycle::provider_replay(
            env,
            text("input_path"),
            text("evidence_file"),
            text("out_dir"),
            opt_str(&args, "url_column").unwrap_or("url"),
            opt_bool(&args, "review_external_only").unwrap_or(false),
        )
    })
    .map_err(fail)
}

/// `provider_auth`: the OAuth grant lifecycle for a provider.
pub fn provider_auth(args: &Value) -> Result<Value, ToolError> {
    let args = kwargs(args);
    let (host, root) = environment();
    let transport = transport()?;
    let provider = opt_str(&args, "provider").unwrap_or("");
    let manage = oauth::Manage {
        action: opt_str(&args, "action").unwrap_or("status"),
        grant_file: opt_str(&args, "grant_file"),
        confirm: opt_bool(&args, "confirm").unwrap_or(false),
        state: opt_str(&args, "state"),
        code: opt_str(&args, "code"),
        now: None,
    };
    run(oauth::manage_grant(
        &host, &root, provider, &manage, &transport,
    ))?
    .map_err(fail)
}
