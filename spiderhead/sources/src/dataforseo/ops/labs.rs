//! Labs domain intelligence (`ranked_keywords`, `relevant_pages`, `competitors_domain`) and
//! single-URL OnPage (`instant_pages`, Lighthouse `live/json`) wrappers.
//!
//! All five go through the shared gate: `geo_guard` (Labs only) → payload → `preflight`
//! (production needs `confirm_paid`; a spend ceiling needs a price snapshot) → `call`.

use super::*;

/// Labs row cap per request (the provider's own `limit` maximum).
pub const LABS_MAX_LIMIT: i64 = 1000;

/// Arguments of the three Labs domain operations.
#[derive(Debug, Default)]
pub struct LabsArgs<'a> {
    /// `location_code` (`2840` — the United States).
    pub location_code: Option<&'a Value>,
    /// `language` (`"en"` → `language_code`).
    pub language: Option<&'a Value>,
    /// `limit` (`100`, bounded 1–1000); also the billed-row estimate input.
    pub limit: Option<&'a Value>,
    /// `filters` — a provider filter expression, an array, forwarded untouched.
    pub filters: Option<&'a Value>,
    /// `order_by` — provider sort rules, an array of strings.
    pub order_by: Option<&'a Value>,
    /// `country` — advisory text for `geo_guard`.
    pub country: Option<&'a Value>,
    /// `env`.
    pub env: Option<&'a Value>,
    /// `confirm_paid`.
    pub confirm_paid: Option<&'a Value>,
    /// `spend_ceiling_usd`.
    pub spend_ceiling_usd: Option<&'a Value>,
    /// `prices` snapshot.
    pub prices: Option<&'a Value>,
}

/// Arguments of the single-URL OnPage operations.
#[derive(Debug, Default)]
pub struct PageArgs<'a> {
    /// `for_mobile` (Lighthouse only; default mobile).
    pub for_mobile: Option<&'a Value>,
    /// `categories` (Lighthouse only): `performance`, `seo`, `accessibility`, `best_practices`.
    pub categories: Option<&'a Value>,
    /// `env`.
    pub env: Option<&'a Value>,
    /// `confirm_paid`.
    pub confirm_paid: Option<&'a Value>,
    /// `spend_ceiling_usd`.
    pub spend_ceiling_usd: Option<&'a Value>,
    /// `prices` snapshot.
    pub prices: Option<&'a Value>,
}

/// Walk `item` along `path`; a missing or non-object step is `null`.
fn at(item: &Value, path: &[&str]) -> Value {
    let mut node = item;
    for key in path {
        match node.get(*key) {
            Some(next) => node = next,
            None => return Value::Null,
        }
    }
    node.clone()
}

fn target_text(target: &Value) -> Result<String, DfsError> {
    let text = target.as_str().map(text_rules::strip).unwrap_or_default();
    if text.is_empty() {
        return Err(value_err("target required"));
    }
    if text.contains("://") || text.contains('/') {
        return Err(value_err(
            "target must be a bare domain such as example.com, without scheme or path",
        ));
    }
    Ok(text.to_owned())
}

fn page_url(url: &Value) -> Result<String, DfsError> {
    let text = url.as_str().map(text_rules::strip).unwrap_or_default();
    if !(text.starts_with("http://") || text.starts_with("https://")) || text.contains(' ') {
        return Err(value_err("url must be an absolute http(s) URL"));
    }
    Ok(text.to_owned())
}

/// The shared Labs path: validate, gate, post, then shape each item with `shape`.
async fn labs_call<T: Transport>(
    env: &DfsEnv<'_, T>,
    kind: &str,
    target: &Value,
    args: &LabsArgs<'_>,
    shape: fn(&Value) -> Value,
) -> Result<Value, DfsError> {
    let default_code = json!(2840);
    let default_lang = json!("en");
    let default_limit = json!(100);
    let target = target_text(target)?;
    let code = args.location_code.unwrap_or(&default_code);
    if let Some(blocked) = geo_guard(args.country, Some(code))? {
        return Ok(blocked);
    }
    let limit = args.limit.unwrap_or(&default_limit);
    let limit_i = match text_rules::as_strict_i64(Some(limit)) {
        Some(v) if (1..=LABS_MAX_LIMIT).contains(&v) => v,
        _ => return Err(value_err("limit must be between 1 and 1000")),
    };
    let mut payload = Map::new();
    payload.insert("target".to_owned(), json!(target));
    payload.insert("location_code".to_owned(), code.clone());
    payload.insert(
        "language_code".to_owned(),
        args.language.unwrap_or(&default_lang).clone(),
    );
    payload.insert("limit".to_owned(), json!(limit_i));
    if let Some(filters) = args.filters.filter(|v| !v.is_null()) {
        if !filters.is_array() {
            return Err(value_err("filters must be an array"));
        }
        payload.insert("filters".to_owned(), filters.clone());
    }
    if let Some(order_by) = args.order_by.filter(|v| !v.is_null()) {
        if !order_by.is_array() {
            return Err(value_err("order_by must be an array"));
        }
        payload.insert("order_by".to_owned(), order_by.clone());
    }
    let called = call(
        env,
        kind,
        vec![Value::Object(payload)],
        1,
        &GateArgs {
            env: args.env,
            confirm_paid: args.confirm_paid,
            spend_ceiling_usd: args.spend_ceiling_usd,
            prices: args.prices,
            row_limit: Some(&json!(limit_i)),
        },
    )
    .await?;
    Ok(match called {
        Called::Envelope(v) => v,
        Called::Ran { env_name, outcome } => json!({
            "ok": !outcome.failed,
            "env": env_name,
            "target": target,
            "cost_usd": outcome.cost,
            "errors": outcome.errors,
            "found": outcome.items.len(),
            "items": outcome.items.iter().map(shape).collect::<Vec<_>>(),
        }),
    })
}

fn ranked_row(item: &Value) -> Value {
    let kd = item.get("keyword_data").cloned().unwrap_or(Value::Null);
    let serp = at(item, &["ranked_serp_element", "serp_item"]);
    json!({
        "keyword": at(&kd, &["keyword"]),
        "volume": at(&kd, &["keyword_info", "search_volume"]),
        "difficulty": at(&kd, &["keyword_properties", "keyword_difficulty"]),
        "intent": at(&kd, &["search_intent_info", "main_intent"]),
        "position": at(&serp, &["rank_group"]),
        "url": at(&serp, &["url"]),
        "etv": at(&serp, &["etv"]),
    })
}

fn relevant_row(item: &Value) -> Value {
    json!({
        "url": at(item, &["page_address"]),
        "etv": at(item, &["metrics", "organic", "etv"]),
        "keywords": at(item, &["metrics", "organic", "count"]),
        "top3": at(item, &["metrics", "organic", "pos_1"]),
        "paid_etv": at(item, &["metrics", "paid", "etv"]),
    })
}

fn competitor_row(item: &Value) -> Value {
    json!({
        "domain": at(item, &["domain"]),
        "avg_position": at(item, &["avg_position"]),
        "intersections": at(item, &["intersections"]),
        "etv": at(item, &["metrics", "organic", "etv"]),
        "keywords": at(item, &["metrics", "organic", "count"]),
    })
}

fn rename(mut out: Value, key: &str) -> Value {
    if let Some(map) = out.as_object_mut() {
        if let Some(items) = map.remove("items") {
            map.insert(key.to_owned(), items);
        }
    }
    out
}

/// `ranked_keywords(target, ...)` — keywords a domain ranks for in Google, with position, URL
/// and estimated traffic.
pub async fn ranked_keywords<T: Transport>(
    env: &DfsEnv<'_, T>,
    target: &Value,
    args: &LabsArgs<'_>,
) -> Result<Value, DfsError> {
    let out = labs_call(env, "ranked_keywords", target, args, ranked_row).await?;
    Ok(rename(out, "keywords"))
}

/// `relevant_pages(target, ...)` — the pages of a domain that carry its organic traffic.
pub async fn relevant_pages<T: Transport>(
    env: &DfsEnv<'_, T>,
    target: &Value,
    args: &LabsArgs<'_>,
) -> Result<Value, DfsError> {
    let out = labs_call(env, "relevant_pages", target, args, relevant_row).await?;
    Ok(rename(out, "pages"))
}

/// `competitors_domain(target, ...)` — domains that rank for the same keywords.
pub async fn competitors_domain<T: Transport>(
    env: &DfsEnv<'_, T>,
    target: &Value,
    args: &LabsArgs<'_>,
) -> Result<Value, DfsError> {
    let out = labs_call(env, "competitors_domain", target, args, competitor_row).await?;
    Ok(rename(out, "competitors"))
}

fn instant_row(item: &Value) -> Value {
    json!({
        "url": at(item, &["url"]),
        "status_code": at(item, &["status_code"]),
        "onpage_score": at(item, &["onpage_score"]),
        "title": at(item, &["meta", "title"]),
        "description": at(item, &["meta", "description"]),
        "canonical": at(item, &["meta", "canonical"]),
        "htags": at(item, &["meta", "htags"]),
        "word_count": at(item, &["meta", "content", "plain_text_word_count"]),
        "size": at(item, &["size"]),
        "page_timing": at(item, &["page_timing"]),
        "checks": at(item, &["checks"]),
    })
}

/// `instant_pages(url, ...)` — one-URL OnPage audit with no crawl task.
pub async fn instant_pages<T: Transport>(
    env: &DfsEnv<'_, T>,
    url: &Value,
    args: &PageArgs<'_>,
) -> Result<Value, DfsError> {
    let url = page_url(url)?;
    let called = call(
        env,
        "instant_pages",
        vec![json!({"url": url})],
        1,
        &GateArgs {
            env: args.env,
            confirm_paid: args.confirm_paid,
            spend_ceiling_usd: args.spend_ceiling_usd,
            prices: args.prices,
            row_limit: Some(&json!(1)),
        },
    )
    .await?;
    Ok(match called {
        Called::Envelope(v) => v,
        Called::Ran { env_name, outcome } => json!({
            "ok": !outcome.failed,
            "env": env_name,
            "url": url,
            "cost_usd": outcome.cost,
            "errors": outcome.errors,
            "pages": outcome.items.iter().map(instant_row).collect::<Vec<_>>(),
        }),
    })
}

const LIGHTHOUSE_CATEGORIES: &[&str] = &["performance", "seo", "accessibility", "best_practices"];
const LIGHTHOUSE_METRICS: &[(&str, &str)] = &[
    ("first-contentful-paint", "fcp_ms"),
    ("largest-contentful-paint", "lcp_ms"),
    ("total-blocking-time", "tbt_ms"),
    ("cumulative-layout-shift", "cls"),
    ("speed-index", "speed_index_ms"),
    ("interactive", "tti_ms"),
    ("server-response-time", "ttfb_ms"),
];

fn lighthouse_row(item: &Value) -> Value {
    let mut scores = Map::new();
    if let Some(categories) = item.get("categories").and_then(Value::as_object) {
        for (name, category) in categories {
            scores.insert(name.clone(), at(category, &["score"]));
        }
    }
    let mut metrics = Map::new();
    for (audit, label) in LIGHTHOUSE_METRICS {
        metrics.insert(
            (*label).to_owned(),
            at(item, &["audits", audit, "numericValue"]),
        );
    }
    json!({
        "final_url": at(item, &["finalUrl"]),
        "lighthouse_version": at(item, &["lighthouseVersion"]),
        "scores": scores,
        "metrics": metrics,
    })
}

/// `lighthouse(url, ...)` — one live Lighthouse run: category scores and the lab metrics.
pub async fn lighthouse<T: Transport>(
    env: &DfsEnv<'_, T>,
    url: &Value,
    args: &PageArgs<'_>,
) -> Result<Value, DfsError> {
    let url = page_url(url)?;
    let mut payload = Map::new();
    payload.insert("url".to_owned(), json!(url));
    if let Some(mobile) = args.for_mobile.filter(|v| !v.is_null()) {
        if !mobile.is_boolean() {
            return Err(value_err("for_mobile must be a boolean"));
        }
        payload.insert("for_mobile".to_owned(), mobile.clone());
    }
    if let Some(categories) = args.categories.filter(|v| !v.is_null()) {
        let ok = categories.as_array().is_some_and(|list| {
            !list.is_empty()
                && list.iter().all(|c| {
                    c.as_str()
                        .is_some_and(|c| LIGHTHOUSE_CATEGORIES.contains(&c))
                })
        });
        if !ok {
            return Err(value_err(
                "categories must be a non-empty list of performance, seo, accessibility, best_practices",
            ));
        }
        payload.insert("categories".to_owned(), categories.clone());
    }
    let called = call(
        env,
        "lighthouse",
        vec![Value::Object(payload)],
        1,
        &GateArgs {
            env: args.env,
            confirm_paid: args.confirm_paid,
            spend_ceiling_usd: args.spend_ceiling_usd,
            prices: args.prices,
            row_limit: Some(&json!(1)),
        },
    )
    .await?;
    Ok(match called {
        Called::Envelope(v) => v,
        Called::Ran { env_name, outcome } => json!({
            "ok": !outcome.failed,
            "env": env_name,
            "url": url,
            "cost_usd": outcome.cost,
            "errors": outcome.errors,
            "reports": outcome.items.iter().map(lighthouse_row).collect::<Vec<_>>(),
        }),
    })
}
