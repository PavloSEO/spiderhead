//! Google demand and SERP handlers over DataForSEO (the reference suite):
//! the offline price quote, keyword volume/ideas/difficulty and live SERP.

use serde_json::{json, Map, Value};

use spiderhead_sources::dataforseo::{
    competitors_domain, estimate, instant_pages, keyword_difficulty, keyword_ideas, lighthouse,
    ranked_keywords, relevant_pages, search_volume, serp, Client, ClientArgs, DfsEnv, EstimateArgs,
    GeoArgs, IdeasArgs, LabsArgs, PageArgs, SerpArgs,
};

use crate::error::ToolError;

use super::sources_net::{environment, fail, present, run, transport};
use super::{kwargs, opt, opt_bool};

/// `dataforseo_estimate`: quote supplied prices offline, or read the free
/// account price list first when `refresh_prices` is set.
pub fn dataforseo_estimate(args: &Value) -> Result<Value, ToolError> {
    let args = kwargs(args);
    let (host, root) = environment();
    let transport = transport()?;
    let env = DfsEnv::live(&host, &root, &transport);
    let Some(operation) = opt(&args, "operation") else {
        return Err(super::missing_option(
            "dataforseo-estimate",
            "operation",
            &[
                "operation",
                "query_count",
                "row_limit",
                "cache_hits",
                "prices",
                "env",
                "refresh_prices",
                "query",
            ],
        ));
    };
    let mut prices = opt(&args, "prices").cloned();
    if opt_bool(&args, "refresh_prices").unwrap_or(false) {
        let client = Client::new(
            &env,
            &ClientArgs {
                env_name: opt(&args, "env"),
                ..ClientArgs::default()
            },
        );
        let balance = match client {
            Ok(client) => run(client.balance())?,
            Err(error) => Err(error),
        };
        match balance {
            Ok(account) => prices = account.get("prices").cloned(),
            Err(error) => {
                return Ok(json!({
                    "ok": false,
                    "state": "unavailable",
                    "reason": "free account price lookup failed",
                    "error": error.to_string(),
                }))
            }
        }
    }
    let quote = estimate(
        &env,
        operation,
        &EstimateArgs {
            query_count: opt(&args, "query_count"),
            row_limit: opt(&args, "row_limit"),
            cache_hits: opt(&args, "cache_hits"),
            prices: prices.as_ref(),
            env: opt(&args, "env"),
            query: opt(&args, "query"),
        },
    )
    .map_err(fail)?;
    let complete = quote.get("state") == Some(&json!("complete"));
    let mut out = Map::new();
    out.insert("ok".to_owned(), json!(complete));
    if let Value::Object(fields) = quote {
        out.extend(fields);
    }
    Ok(Value::Object(out))
}

fn geo<'a>(args: &'a Map<String, Value>, prices: Option<&'a Value>) -> GeoArgs<'a> {
    GeoArgs {
        location_code: opt(args, "location_code"),
        language: opt(args, "language"),
        country: opt(args, "country"),
        env: opt(args, "env"),
        confirm_paid: opt(args, "confirm_paid"),
        spend_ceiling_usd: opt(args, "spend_ceiling_usd"),
        prices,
    }
}

/// `google_keywords`: Google volume for a keyword list, or ideas for a seed.
pub fn google_keywords(args: &Value) -> Result<Value, ToolError> {
    let args = kwargs(args);
    let (host, root) = environment();
    let transport = transport()?;
    let env = DfsEnv::live(&host, &root, &transport);
    let mut prices = opt(&args, "prices").cloned();
    // A spend ceiling needs prices: when none was supplied, pull the free
    // appendix/user_data snapshot the way `dataforseo-estimate --refresh-prices`
    // does, so the gate can run without a manual snapshot (issue #34). A failed
    // lookup falls through to the caller's own unpriced-ceiling refusal.
    if prices.is_none()
        && opt(&args, "spend_ceiling_usd").is_some_and(|v| !v.is_null())
        && opt(&args, "env").and_then(Value::as_str) == Some("prod")
    {
        let client = Client::new(
            &env,
            &ClientArgs {
                env_name: opt(&args, "env"),
                ..ClientArgs::default()
            },
        );
        if let Ok(client) = client {
            if let Ok(account) = run(client.balance())? {
                prices = account.get("prices").cloned();
            }
        }
    }
    let prices = prices.as_ref();
    let ceiling = opt(&args, "spend_ceiling_usd");
    let seed = present(&args, "seed");
    let difficulty = opt_bool(&args, "difficulty").unwrap_or(false);
    if let (Some(_), true, Some(ceiling_value)) = (seed, difficulty, ceiling) {
        let mut quotes = Vec::new();
        for operation in ["keyword_ideas", "keyword_difficulty"] {
            quotes.push(
                estimate(
                    &env,
                    &json!(operation),
                    &EstimateArgs {
                        row_limit: opt(&args, "limit"),
                        prices,
                        env: opt(&args, "env"),
                        ..EstimateArgs::default()
                    },
                )
                .map_err(fail)?,
            );
        }
        let costs: Vec<Option<f64>> = quotes
            .iter()
            .map(|quote| quote.get("cost_usd").and_then(Value::as_f64))
            .collect();
        if costs.iter().any(Option::is_none) {
            return Ok(json!({
                "ok": false,
                "state": "unavailable",
                "reason": "both operation prices are required to enforce the combined ceiling",
                "estimate": quotes,
            }));
        }
        let total: f64 = costs.iter().flatten().sum();
        if total > ceiling_value.as_f64().unwrap_or(f64::INFINITY) {
            return Ok(json!({
                "ok": false,
                "state": "spend_limit_exceeded",
                "reason": "combined expansion and difficulty estimate exceeds ceiling before request",
                "estimate": quotes,
            }));
        }
    }
    if let Some(seed) = seed {
        let g = geo(&args, prices);
        let mut ideas = run(keyword_ideas(
            &env,
            &json!(seed),
            &IdeasArgs {
                location_code: g.location_code,
                language: g.language,
                limit: opt(&args, "limit"),
                country: g.country,
                env: g.env,
                confirm_paid: g.confirm_paid,
                spend_ceiling_usd: g.spend_ceiling_usd,
                prices: g.prices,
            },
        ))?
        .map_err(fail)?;
        if !difficulty || ideas.get("ok") != Some(&json!(true)) {
            return Ok(ideas);
        }
        let expanded: Vec<Value> = ideas
            .get("keywords")
            .and_then(Value::as_array)
            .map(|rows| {
                rows.iter()
                    .filter_map(|row| row.get("phrase"))
                    .filter(|phrase| truthy(phrase))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        if expanded.is_empty() {
            return Ok(ideas);
        }
        let mut remaining = ceiling.cloned();
        if let Some(limit) = ceiling.and_then(Value::as_f64) {
            let Some(actual) = ideas.get("cost_usd").and_then(Value::as_f64) else {
                let mut partial = ideas.clone();
                partial["ok"] = json!(false);
                partial["state"] = json!("partial");
                partial["reason"] = json!(
                    "expansion cost is unknown; cannot enforce remaining ceiling for difficulty"
                );
                return Ok(partial);
            };
            remaining = Some(json!((limit - actual).max(0.0)));
        }
        let mut scored_geo = geo(&args, prices);
        scored_geo.spend_ceiling_usd = remaining.as_ref();
        let scored = run(keyword_difficulty(
            &env,
            &Value::Array(expanded),
            &scored_geo,
        ))?
        .map_err(fail)?;
        if scored.get("ok") == Some(&json!(false)) {
            ideas["ok"] = json!(false);
        }
        ideas["difficulty"] = scored;
        return Ok(ideas);
    }
    let Some(keywords) = opt(&args, "keywords").filter(|value| truthy(value)) else {
        return Err(fail("keywords or seed required"));
    };
    let g = geo(&args, prices);
    if difficulty {
        run(keyword_difficulty(&env, keywords, &g))?.map_err(fail)
    } else {
        let answer = run(search_volume(&env, keywords, &g))?.map_err(fail)?;
        with_districts(&env, "keywords_data", answer)
    }
}

/// A refusal for a country that has data by district only, with the districts to choose from.
fn with_districts<T: spiderhead_sources::http::Transport>(
    env: &DfsEnv<'_, T>,
    service: &str,
    mut answer: Value,
) -> Result<Value, ToolError> {
    if answer["unsupported_geo"] != json!("BY") {
        return Ok(answer);
    }
    answer["next"] = json!("repeat with the location_code of a district");
    match run(spiderhead_sources::dataforseo::districts(
        env, service, "by",
    ))? {
        Ok(places) => answer["districts"] = json!(places),
        Err(error) => answer["districts_error"] = json!(error.to_string()),
    }
    Ok(answer)
}

/// `google_serp`: Google organic results for a query in one market.
pub fn google_serp(args: &Value) -> Result<Value, ToolError> {
    let args = kwargs(args);
    let Some(query) = present(&args, "query") else {
        return Err(fail("query required"));
    };
    let (host, root) = environment();
    let transport = transport()?;
    let env = DfsEnv::live(&host, &root, &transport);
    let answer = run(serp(
        &env,
        &json!(query),
        &SerpArgs {
            location_code: opt(&args, "location_code"),
            language: opt(&args, "language"),
            depth: opt(&args, "depth"),
            country: opt(&args, "country"),
            env: opt(&args, "env"),
            confirm_paid: opt(&args, "confirm_paid"),
            spend_ceiling_usd: opt(&args, "spend_ceiling_usd"),
            prices: opt(&args, "prices"),
        },
    ))?
    .map_err(fail)?;
    with_districts(&env, "serp", answer)
}

/// A JSON-array argument the CLI passes as JSON text: `--filters '[["etv",">",10]]'`.
fn json_list(args: &Map<String, Value>, key: &str) -> Result<Option<Value>, ToolError> {
    match opt(args, key) {
        Some(Value::String(text)) if !text.trim().is_empty() => {
            match serde_json::from_str::<Value>(text) {
                Ok(list) if list.is_array() => Ok(Some(list)),
                _ => Err(fail(format!("{key} must be a JSON array"))),
            }
        }
        Some(Value::String(_)) | None => Ok(None),
        Some(value) => Ok(Some(value.clone())),
    }
}

/// Shared body of the three Labs tools: `target` plus geo, limit, filters and the gate.
fn labs(args: &Value, which: &str) -> Result<Value, ToolError> {
    let args = kwargs(args);
    let Some(target) = present(&args, "target") else {
        return Err(fail("target required"));
    };
    let filters = json_list(&args, "filters")?;
    let order_by = json_list(&args, "order_by")?;
    let (host, root) = environment();
    let transport = transport()?;
    let env = DfsEnv::live(&host, &root, &transport);
    let labs_args = LabsArgs {
        location_code: opt(&args, "location_code"),
        language: opt(&args, "language"),
        limit: opt(&args, "limit"),
        filters: filters.as_ref(),
        order_by: order_by.as_ref(),
        country: opt(&args, "country"),
        env: opt(&args, "env"),
        confirm_paid: opt(&args, "confirm_paid"),
        spend_ceiling_usd: opt(&args, "spend_ceiling_usd"),
        prices: opt(&args, "prices"),
    };
    let target = json!(target);
    match which {
        "ranked_keywords" => run(ranked_keywords(&env, &target, &labs_args))?,
        "relevant_pages" => run(relevant_pages(&env, &target, &labs_args))?,
        _ => run(competitors_domain(&env, &target, &labs_args))?,
    }
    .map_err(fail)
}

/// `google_ranked_keywords`: Labs keywords a domain ranks for.
pub fn google_ranked_keywords(args: &Value) -> Result<Value, ToolError> {
    labs(args, "ranked_keywords")
}

/// `google_relevant_pages`: Labs pages of a domain that carry organic traffic.
pub fn google_relevant_pages(args: &Value) -> Result<Value, ToolError> {
    labs(args, "relevant_pages")
}

/// `google_competitors`: Labs domains that rank for the same keywords.
pub fn google_competitors(args: &Value) -> Result<Value, ToolError> {
    labs(args, "competitors_domain")
}

/// Shared body of the two single-URL OnPage tools.
fn onpage(args: &Value, lighthouse_run: bool) -> Result<Value, ToolError> {
    let args = kwargs(args);
    let Some(url) = present(&args, "url") else {
        return Err(fail("url required"));
    };
    let categories = json_list(&args, "categories")?;
    let (host, root) = environment();
    let transport = transport()?;
    let env = DfsEnv::live(&host, &root, &transport);
    let page = PageArgs {
        for_mobile: opt(&args, "for_mobile"),
        categories: categories.as_ref(),
        env: opt(&args, "env"),
        confirm_paid: opt(&args, "confirm_paid"),
        spend_ceiling_usd: opt(&args, "spend_ceiling_usd"),
        prices: opt(&args, "prices"),
    };
    let url = json!(url);
    if lighthouse_run {
        run(lighthouse(&env, &url, &page))?
    } else {
        run(instant_pages(&env, &url, &page))?
    }
    .map_err(fail)
}

/// `onpage_instant_pages`: one-URL OnPage audit.
pub fn onpage_instant_pages(args: &Value) -> Result<Value, ToolError> {
    onpage(args, false)
}

/// `onpage_lighthouse`: one live Lighthouse run.
pub fn onpage_lighthouse(args: &Value) -> Result<Value, ToolError> {
    onpage(args, true)
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}
