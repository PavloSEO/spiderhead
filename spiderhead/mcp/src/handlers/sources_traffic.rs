//! Search-performance handlers (the reference suite, the reference suite):
//! Google Search Console, Yandex Webmaster URL queries and the local
//! provider-day store sync.

use serde_json::{json, Value};

use spiderhead_sources::gsc;
use spiderhead_sources::sources_db::{self, SyncArgs, SyncEnv};
use spiderhead_sources::yandex_webmaster::{url_queries, UrlQueriesArgs, WmEnv, WmError};

use crate::error::ToolError;

use super::sources_net::{environment, fail, present, run, transport};
use super::{kwargs, opt, opt_bool, opt_str};

/// `gsc_query`: search performance, or Google's indexing verdict for one URL.
pub fn gsc_query(args: &Value) -> Result<Value, ToolError> {
    let args = kwargs(args);
    let Some(site_url) = present(&args, "site_url") else {
        return Err(fail("site_url required"));
    };
    let (host, root) = environment();
    let transport = transport()?;
    let mode = opt_str(&args, "mode").unwrap_or("search_analytics");
    if mode == "inspect_url" {
        let Some(inspection_url) = present(&args, "inspection_url") else {
            return Err(fail("inspection_url required for mode=inspect_url"));
        };
        return run(gsc::inspect_url(
            &host,
            &root,
            site_url,
            inspection_url,
            None,
            None,
            &transport,
        ))?
        .map_err(fail);
    }
    if mode == "per_page" {
        return gsc_per_page(&args, site_url, &host, &root, &transport);
    }
    if mode != "search_analytics" {
        return Err(fail(
            "mode must be search_analytics, per_page or inspect_url",
        ));
    }
    let analytics = gsc::Analytics {
        start_date: Some(opt_str(&args, "start_date").unwrap_or("28daysAgo")),
        end_date: Some(opt_str(&args, "end_date").unwrap_or("today")),
        dimensions: opt(&args, "dimensions").cloned(),
        dimension_filter_groups: opt(&args, "dimension_filter_groups").cloned(),
        row_limit: opt(&args, "row_limit").cloned().unwrap_or(json!(1000)),
        max_rows: opt(&args, "max_rows").and_then(Value::as_i64),
        sleeper: None,
        token: None,
        now: None,
        service_account: None,
    };
    run(gsc::search_analytics(
        &host, &root, site_url, &analytics, &transport,
    ))?
    .map_err(fail)
}

/// Most URLs one `per_page` run will query.
const MAX_PER_PAGE_URLS: usize = 5000;

/// The page list of a `per_page` run: `urls` (a list or comma-separated text)
/// or `urls_file` (one URL per line; blank lines and `#` comments skipped).
fn per_page_urls(args: &serde_json::Map<String, Value>) -> Result<Vec<String>, ToolError> {
    let mut urls: Vec<String> = match opt(args, "urls") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        Some(Value::String(text)) => text.split(',').map(str::to_owned).collect(),
        _ => Vec::new(),
    };
    if let Some(path) = opt_str(args, "urls_file") {
        let text = std::fs::read_to_string(path)
            .map_err(|error| fail(format!("cannot read urls_file {path}: {error}")))?;
        urls.extend(text.lines().map(str::to_owned));
    }
    let mut seen = std::collections::BTreeSet::new();
    urls.retain(|url| {
        let url = url.trim();
        !url.is_empty() && !url.starts_with('#') && seen.insert(url.to_owned())
    });
    let urls: Vec<String> = urls.into_iter().map(|url| url.trim().to_owned()).collect();
    if urls.is_empty() {
        return Err(fail("mode=per_page needs urls or urls_file"));
    }
    if urls.len() > MAX_PER_PAGE_URLS {
        return Err(fail(format!(
            "mode=per_page takes at most {MAX_PER_PAGE_URLS} URLs, got {}",
            urls.len()
        )));
    }
    Ok(urls)
}

/// The `dimensionFilterGroups` that narrow one call to a single page.
fn page_equals(url: &str) -> Value {
    json!([{"filters": [{"dimension": "page", "operator": "equals", "expression": url}]}])
}

/// `mode=per_page`: one `dimensions=[query]` call per URL with a `page equals`
/// filter. Multi-dimension `page,query` slices hide the long tail (issue #54);
/// a filtered single-page call returns the full per-page query list.
fn gsc_per_page(
    args: &serde_json::Map<String, Value>,
    site_url: &str,
    host: &spiderhead_core::host::SystemHost,
    root: &std::path::Path,
    transport: &super::net::ProviderTransport,
) -> Result<Value, ToolError> {
    let urls = per_page_urls(args)?;
    let mut pages = Vec::with_capacity(urls.len());
    let (mut knocked, mut errored, mut total_rows) = (0usize, 0usize, 0usize);
    for url in &urls {
        let analytics = gsc::Analytics {
            start_date: Some(opt_str(args, "start_date").unwrap_or("28daysAgo")),
            end_date: Some(opt_str(args, "end_date").unwrap_or("today")),
            dimensions: Some(json!(["query"])),
            dimension_filter_groups: Some(page_equals(url)),
            row_limit: opt(args, "row_limit").cloned().unwrap_or(json!(1000)),
            max_rows: opt(args, "max_rows").and_then(Value::as_i64),
            sleeper: None,
            token: None,
            now: None,
            service_account: None,
        };
        let answer = match run(gsc::search_analytics(
            host, root, site_url, &analytics, transport,
        ))? {
            Ok(value) => value,
            Err(error) => json!({"ok": false, "error": error.to_string()}),
        };
        if answer.get("ok").and_then(Value::as_bool) == Some(true) {
            knocked += 1;
            let rows = answer.get("rows").cloned().unwrap_or(json!([]));
            let count = rows.as_array().map_or(0, Vec::len);
            total_rows += count;
            let mut page = json!({"url": url, "ok": true, "row_count": count, "rows": rows});
            if let Some(reason) = answer.get("truncated_reason") {
                page["truncated_reason"] = reason.clone();
            }
            pages.push(page);
        } else {
            errored += 1;
            let error = answer
                .get("error")
                .cloned()
                .unwrap_or(json!("unknown error"));
            pages.push(json!({"url": url, "ok": false, "error": error}));
        }
    }
    Ok(json!({
        "ok": errored == 0,
        "mode": "per_page",
        "gsc_per_url_knock": true,
        "urls_total": urls.len(),
        "knocked": knocked,
        "errored": errored,
        "rows_total": total_rows,
        "pages": pages,
    }))
}

/// `webmaster_url_queries`: bounded URL-to-query evidence from an own Webmaster host.
pub fn webmaster_url_queries(args: &Value) -> Result<Value, ToolError> {
    let args = kwargs(args);
    let Some(host_id) = present(&args, "host_id") else {
        return Err(fail("host_id required"));
    };
    let (host, root) = environment();
    let transport = transport()?;
    let env = WmEnv::live(&host, &root, &transport);
    let url_args = UrlQueriesArgs {
        url: opt(&args, "url"),
        url_contains: opt(&args, "url_contains"),
        user_id: None,
        max_urls: opt(&args, "max_urls"),
        max_queries_per_url: opt(&args, "max_queries_per_url"),
        start_date: opt(&args, "start_date"),
        end_date: opt(&args, "end_date"),
        token: None,
        transport: None,
    };
    run(url_queries(&json!(host_id), &url_args, &env))?.map_err(|error: WmError| fail(error))
}

/// `sources_sync`: fetch missing or forced days into one local provider database.
pub fn sources_sync(args: &Value) -> Result<Value, ToolError> {
    let args = kwargs(args);
    let Some(source) = present(&args, "source") else {
        let mut names: Vec<&str> = sources_db::SOURCES.iter().map(|(name, _)| *name).collect();
        names.sort_unstable();
        let listed = names
            .iter()
            .map(|name| format!("'{name}'"))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(fail(format!("source required: one of [{listed}]")));
    };
    let path =
        sources_db::db_path(opt_str(&args, "db"), opt_str(&args, "project")).map_err(fail)?;
    let (host, root) = environment();
    let transport = transport()?;
    let env = SyncEnv {
        host: &host,
        root: &root,
        transport: &transport,
        sleeper: None,
    };
    let resource = json!(opt_str(&args, "resource").unwrap_or(""));
    let sync_args = SyncArgs {
        start_date: opt_str(&args, "start_date"),
        end_date: opt_str(&args, "end_date"),
        force: opt_bool(&args, "force").unwrap_or(false),
        now: None,
    };
    run(sources_db::sync(
        &path, source, &resource, &sync_args, None, &env,
    ))?
    .map_err(fail)
}

#[cfg(test)]
mod per_page_tests {
    use super::*;

    fn map(value: Value) -> serde_json::Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn urls_come_from_list_text_and_file_deduplicated() {
        let dir = std::env::temp_dir().join(format!("gsc-per-page-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("urls.txt");
        std::fs::write(&file, "# pages\nhttps://a.test/x\n\nhttps://a.test/y\n").unwrap();
        let args = map(json!({
            "urls": "https://a.test/x, https://a.test/z",
            "urls_file": file.to_str().unwrap(),
        }));
        assert_eq!(
            per_page_urls(&args).unwrap(),
            vec!["https://a.test/x", "https://a.test/z", "https://a.test/y"]
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn per_page_without_urls_is_refused() {
        assert!(per_page_urls(&map(json!({}))).is_err());
    }

    #[test]
    fn filter_narrows_to_one_page() {
        assert_eq!(
            page_equals("https://a.test/x")[0]["filters"][0],
            json!({"dimension": "page", "operator": "equals", "expression": "https://a.test/x"})
        );
    }
}
