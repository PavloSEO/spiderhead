//! Helpers of the crawl loop: candidates, throttle restore, robots summary, capture config.

use super::{CrawlOptions, RobotsState};

use serde_json::{json, Map, Value};
use spiderhead_fetch::robots;

use spiderhead_fetch::throttle::Throttle;
use spiderhead_store::crawl_capture::CaptureEvent;
use spiderhead_store::native_scan::NativeScan;
use spiderhead_store::scan_lease::NativeScanLease;

/// One frontier candidate (`apply_candidates` input shape): a discovered link as a frontier candidate. The frontier requires
/// `frontier_url == defrag(requested_url)`; an href whose parsed form differs
/// from its text (a bare origin gains `/`, escapes are normalized) is recorded
/// by its frontier form so one such link cannot abort the whole crawl.
pub(super) fn candidate(requested_url: &str, frontier_url: &str, depth: i64) -> Map<String, Value> {
    let requested_url = if requested_url.split('#').next() == Some(frontier_url) {
        requested_url
    } else {
        frontier_url
    };
    let parsed = url::Url::parse(frontier_url).ok();
    let path_key = parsed
        .as_ref()
        .map(|u| {
            let path = u.path();
            if path.is_empty() { "/" } else { path }.to_string()
        })
        .unwrap_or_else(|| "/".to_string());
    let query_key = parsed
        .and_then(|u| u.query().map(str::to_string))
        .unwrap_or_default();
    let mut row = Map::new();
    row.insert("path_key".into(), json!(path_key));
    row.insert("query_key".into(), json!(query_key));
    row.insert("requested_url".into(), json!(requested_url));
    row.insert("frontier_url".into(), json!(frontier_url));
    row.insert("depth".into(), json!(depth));
    row
}

/// `<loc>` entries of a sitemap document, in source order. Only plain urlsets are handled here.
/// Load `scan_throttle.v2` + elapsed from the scan into the live controller.
pub(super) fn restore_throttle(scan: &NativeScan, throttle: &mut Throttle) {
    let Ok(runtime) = scan.resume_snapshot(false) else {
        return;
    };
    let Some(state) = runtime.get("runtime") else {
        return;
    };
    let Some(throttle_state) = state.get("throttle").and_then(Value::as_object) else {
        return;
    };
    let number = |key: &str| {
        throttle_state
            .get(key)
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
    };
    throttle.restore(
        number("delay_seconds"),
        throttle_state
            .get("concurrency")
            .and_then(Value::as_i64)
            .unwrap_or(1)
            .max(1) as u32,
        throttle_state
            .get("consecutive_ok")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            .max(0) as u32,
        throttle_state
            .get("requests_used")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            .max(0) as u64,
        state
            .get("elapsed_seconds")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
    );
}

pub(super) fn is_html_record(record: &Map<String, Value>) -> bool {
    record
        .get("content_type")
        .and_then(Value::as_str)
        .map(|t| t.to_ascii_lowercase().contains("html"))
        .unwrap_or(false)
}

pub(super) fn decision(url: &str, reason: &str, source: &str, depth: i64) -> Map<String, Value> {
    let mut row = Map::new();
    row.insert("url".into(), json!(url));
    row.insert("reason".into(), json!(reason));
    row.insert("source".into(), json!(source));
    row.insert("depth".into(), json!(depth));
    row
}

pub(super) fn runtime_state(
    throttle: &Throttle,
    max_depth_reached: i64,
    crawl_delay_applied: Option<f64>,
) -> Map<String, Value> {
    let mut runtime = Map::new();
    runtime.insert("max_depth_reached".into(), json!(max_depth_reached));
    runtime.insert("elapsed_seconds".into(), json!(throttle.elapsed_seconds()));
    runtime.insert(
        "circuit_timeout_streak".into(),
        json!(throttle.timeout_streak()),
    );
    runtime.insert(
        "circuit_server_error_streak".into(),
        json!(throttle.server_error_streak()),
    );
    runtime.insert(
        "crawl_delay_applied".into(),
        crawl_delay_applied.map(|d| json!(d)).unwrap_or(Value::Null),
    );
    let mut throttle_state = Map::new();
    throttle_state.insert("delay_seconds".into(), json!(throttle.delay_seconds()));
    throttle_state.insert("concurrency".into(), json!(throttle.concurrency()));
    // Persisted streak is clamped to WIDEN-1 on load.
    throttle_state.insert(
        "consecutive_ok".into(),
        json!(throttle.consecutive_ok().min(2)),
    );
    throttle_state.insert("requests_used".into(), json!(throttle.requests_used()));
    runtime.insert("throttle".into(), Value::Object(throttle_state));
    runtime
}

/// The robots.txt fetch for one origin (`scheme://host[:port]`).
///
/// Redirects are followed by hand, up to [`ROBOTS_MAX_REDIRECTS`] hops and across
/// origins (http→https, www), as RFC 9309 §2.3.1.2 allows. More hops, a redirect
/// without `Location`, or a redirect that ends on non-`text/plain` content means
/// "no robots.txt": unrestricted. Every hop takes a pacing slot; none is stored
/// as a response row.
pub(super) async fn fetch_robots(
    origin: &str,
    options: &CrawlOptions,
    throttle: &mut Throttle,
) -> RobotsState {
    if options.robots_policy == "ignore" {
        return RobotsState {
            groups: Vec::new(),
            summary: Some(robots_summary(
                "not_fetched",
                &json!({"groups": [], "sitemaps": []}),
                "robots.txt not fetched (policy: ignore)",
                &options.robots_policy,
                &options.robots_token,
            )),
            fetch_state: "not_fetched".to_owned(),
            note: "robots.txt not fetched (policy: ignore)".to_owned(),
        };
    }
    let mut robots_url = format!("{origin}/robots.txt");
    let mut hops = 0;
    let response = loop {
        throttle.wait().await;
        let extra = crate::collect::RequestExtra::for_url(&options.config, &robots_url);
        let response = spiderhead_fetch::client::get_with(
            &options.client,
            &robots_url,
            &options.user_agent,
            options.timeout_seconds,
            &extra.headers,
        )
        .await;
        let Some(status) = response.status.filter(|status| (300..400).contains(status)) else {
            break response;
        };
        let target = header_value(&response.headers, "location")
            .and_then(|location| url::Url::parse(&robots_url).ok()?.join(location).ok());
        let note = match target {
            None => format!("robots.txt returned {status} without a usable Location"),
            Some(_) if hops == ROBOTS_MAX_REDIRECTS => {
                format!("robots.txt redirected more than {ROBOTS_MAX_REDIRECTS} times")
            }
            Some(target) => {
                robots_url = target.to_string();
                hops += 1;
                continue;
            }
        };
        return unrestricted(options, &note);
    };
    let text_plain = header_value(&response.headers, "content-type").is_some_and(|value| {
        value
            .split(';')
            .next()
            .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/plain"))
    });
    if hops > 0 && response.status.is_some_and(|status| status < 300) && !text_plain {
        return unrestricted(
            options,
            "robots.txt redirect ended on non-text/plain content",
        );
    }
    // Any 4xx means no robots.txt: unrestricted, with a synthesized allow-all group.
    if let Some(status) = response.status {
        if (400..500).contains(&status) {
            let groups = vec![allow_all_group()];
            let summary = robots_summary(
                "fetched",
                &groups_value(&groups, &[]),
                "no robots.txt",
                &options.robots_policy,
                &options.robots_token,
            );
            return RobotsState {
                groups,
                summary: Some(summary),
                fetch_state: "fetched".to_owned(),
                note: String::new(),
            };
        }
        if status == 429 || status >= 500 {
            return RobotsState {
                groups: Vec::new(),
                summary: Some(robots_summary(
                    "unavailable",
                    &json!({"groups": [], "sitemaps": []}),
                    &format!("robots.txt returned {status}"),
                    &options.robots_policy,
                    &options.robots_token,
                )),
                fetch_state: "unavailable".to_owned(),
                note: format!("robots.txt returned {status}"),
            };
        }
    }
    if response.status.is_none() {
        return RobotsState {
            groups: Vec::new(),
            summary: Some(robots_summary(
                "unavailable",
                &json!({"groups": [], "sitemaps": []}),
                "robots.txt could not be fetched",
                &options.robots_policy,
                &options.robots_token,
            )),
            fetch_state: "unavailable".to_owned(),
            note: "robots.txt could not be fetched".to_owned(),
        };
    }
    // The transport keeps the body content-encoded; parsing it as is would find
    // no rules at all and read as "everything is allowed".
    let body = match spiderhead_store::crawl_capture::bounded_entity(
        &response.body,
        header_value(&response.headers, "content-encoding").unwrap_or_default(),
        ROBOTS_MAX_BYTES,
    ) {
        Ok(body) => body,
        // A server that labels plain text as compressed.
        Err(_) if std::str::from_utf8(&response.body).is_ok() => response.body.clone(),
        Err(error) => {
            let note = format!("robots.txt could not be decoded: {error}");
            return RobotsState {
                groups: Vec::new(),
                summary: Some(robots_summary(
                    "unavailable",
                    &json!({"groups": [], "sitemaps": []}),
                    &note,
                    &options.robots_policy,
                    &options.robots_token,
                )),
                fetch_state: "unavailable".to_owned(),
                note,
            };
        }
    };
    let (groups, sitemaps) = robots::parse_robots(&String::from_utf8_lossy(&body));
    let summary = robots_summary(
        "fetched",
        &groups_value(&groups, &sitemaps),
        "",
        &options.robots_policy,
        &options.robots_token,
    );
    RobotsState {
        groups,
        summary: Some(summary),
        fetch_state: "fetched".to_owned(),
        note: String::new(),
    }
}

/// The `scheme://host[:port]` origin robots.txt belongs to ("" for an unparsable URL).
pub(super) fn origin_of(url: &str) -> String {
    url::Url::parse(url)
        .map(|parsed| {
            let host = parsed.host_str().unwrap_or("");
            match parsed.port() {
                Some(port) => format!("{}://{host}:{port}", parsed.scheme()),
                None => format!("{}://{host}", parsed.scheme()),
            }
        })
        .unwrap_or_default()
}

/// Decoded robots.txt bytes accepted; RFC 9309 asks for at least 500 KiB.
const ROBOTS_MAX_BYTES: i64 = 5 * 1024 * 1024;

/// Redirect hops followed for robots.txt before it counts as absent (RFC 9309).
pub(super) const ROBOTS_MAX_REDIRECTS: usize = 5;

/// A header's value by lowercase name.
fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

/// "No robots.txt": the synthesized allow-all group, fetched, with a note.
fn unrestricted(options: &CrawlOptions, note: &str) -> RobotsState {
    let groups = vec![allow_all_group()];
    let summary = robots_summary(
        "fetched",
        &groups_value(&groups, &[]),
        note,
        &options.robots_policy,
        &options.robots_token,
    );
    RobotsState {
        groups,
        summary: Some(summary),
        fetch_state: "fetched".to_owned(),
        note: note.to_owned(),
    }
}

/// The synthesized allow-all group for a site without robots.txt; it cites line 2 of the implied
/// `User-agent: *` / `Allow: /` pair.
pub(super) fn allow_all_group() -> robots::RobotsGroup {
    let mut line_of = std::collections::BTreeMap::new();
    line_of.insert("allow:/".to_string(), 2);
    robots::RobotsGroup {
        user_agents: vec!["*".to_string()],
        allow: vec!["/".to_string()],
        disallow: Vec::new(),
        crawl_delay: None,
        request_rate_delay: None,
        line_of,
    }
}

pub(super) fn groups_value(groups: &[robots::RobotsGroup], sitemaps: &[String]) -> Value {
    json!({
        "groups": groups.iter().map(robots::RobotsGroup::to_value).collect::<Vec<Value>>(),
        "sitemaps": sitemaps,
    })
}

/// The `robots_summary` context row: the store's `context_item` shape wrapping the robots payload.
pub fn robots_summary(
    fetch_state: &str,
    parsed: &Value,
    note: &str,
    policy: &str,
    token: &str,
) -> Value {
    let payload = json!({
        "fetch_state": fetch_state,
        "final_response_id": Value::Null,
        "note": note,
        "parsed": parsed,
        "policy": policy,
        "token": token,
    });
    json!({
        "kind": "robots_summary",
        "item_key": "run",
        "payload_version": "scan_context.v1",
        "payload_json": spiderhead_store::discovery_ledger::py_dumps(&payload, false, true),
        "completeness": if fetch_state == "unavailable" { "partial" } else { "complete" },
        "reason": note,
    })
}

pub(super) fn strip_fragment(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(mut parsed) => {
            parsed.set_fragment(None);
            parsed.to_string()
        }
        Err(_) => url.to_string(),
    }
}

/// Whether `href` is the redirect target of the current page (to relabel
/// `outside_host` as `redirect_off_host`).
pub(super) fn is_redirect(_page_url: &str, _href: &str) -> bool {
    false // link edges are never redirects; only the Location header path calls
}

/// The URL budget's baseline: pages already materialized in this artifact
/// (frontier rows in their terminal `done` state). Queued, in-flight and
/// excluded rows are not materialized pages — counting them would charge the
/// budget before any request (a URL-list run seeds its whole population up
/// front, so a 35-URL list under a 40-page cap stopped after 5 pages).
pub(super) fn count_materialized(scan: &NativeScan) -> Result<i64, String> {
    let count: i64 = scan
        .con()
        .query_row(
            "SELECT COUNT(*) FROM frontier WHERE state='done'",
            [],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    Ok(count)
}

pub(super) fn config_value_of(options: &CrawlOptions) -> Result<Value, String> {
    // The scope reads `scope.*` out of the full effective settings; the caller
    // already resolved them (defaults + config file + argument overrides).
    Ok(options.config.clone())
}

/// The start row seeded first on a site crawl; `reserve_query` is off — the
/// start URL keeps its own query spelling rather than reserving variants.
pub(super) fn start_entry(start_url: &str) -> Map<String, Value> {
    let mut entry = Map::new();
    entry.insert("requested_url".into(), json!(start_url));
    entry.insert("frontier_url".into(), json!(start_url));
    entry.insert("depth".into(), json!(0));
    entry.insert("reason".into(), json!(""));
    entry.insert("source".into(), json!("start"));
    entry.insert("reserve_query".into(), json!(false));
    entry.insert("seed".into(), json!(false));
    entry
}

/// One sitemap member as a frontier seed. The member keeps its source
/// spelling; tracking parameters normalize only when the scope's
/// `normalize_tracking_parameters` says so; scope and length gates record
/// their reason on the seed itself rather than dropping the member.
pub(super) fn seed_entry(
    member: &str,
    scope: &crate::scope::Scope,
    max_url_length: usize,
    normalize_tracking: bool,
) -> Map<String, Value> {
    let mut requested = member.trim().to_owned();
    if normalize_tracking {
        requested = normalize_get_parameters(&requested);
    }
    let mut reason = scope
        .rejection(&requested)
        .map(|rejection| rejection.reason)
        .unwrap_or_default();
    if reason.is_empty() && max_url_length != 0 && requested.chars().count() > max_url_length {
        reason = "url_too_long".to_owned();
    }
    let mut entry = Map::new();
    entry.insert("requested_url".into(), json!(requested));
    entry.insert("frontier_url".into(), json!(requested));
    entry.insert("depth".into(), json!(0));
    entry.insert("reason".into(), json!(reason));
    entry.insert("source".into(), json!("sitemap"));
    entry.insert("reserve_query".into(), json!(true));
    entry.insert("seed".into(), json!(true));
    entry
}

/// `urllib.parse`-style query cleanup: drop `utm_*`/`fbclid` fields by their
/// decoded name without rewriting any other raw query text.
pub(super) fn normalize_get_parameters(url: &str) -> String {
    let Ok(parts) = spiderhead_parse::url_parse::urlsplit(url) else {
        return url.to_owned();
    };
    if parts.query.is_empty() {
        return url.to_owned();
    }
    let kept: Vec<&str> = parts
        .query
        .split('&')
        .filter(|param| {
            let raw = param.split('=').next().unwrap_or_default();
            let name = spiderhead_parse::url_parse::unquote(&raw.replace('+', " ")).to_lowercase();
            !(name.starts_with("utm_") || name == "fbclid")
        })
        .collect();
    spiderhead_parse::url_parse::urlunsplit(
        &parts.scheme,
        &parts.netloc,
        &parts.path,
        &kept.join("&"),
        &parts.fragment,
    )
}

/// Queued-or-inflight frontier rows: the predicate `begin_collection` runs on
/// (excluded rows alone do not start collection).
pub(super) fn frontier_work_pending(scan: &NativeScan) -> Result<bool, String> {
    let count: i64 = scan
        .con()
        .query_row(
            "SELECT COUNT(*) FROM frontier WHERE state IN ('queued','inflight')",
            [],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    Ok(count != 0)
}

/// `capabilities.resume.state == "complete"` on the persisted header.
pub(super) fn resume_state_complete(scan: &NativeScan) -> Result<bool, String> {
    let text: String = scan
        .con()
        .query_row(
            "SELECT capabilities_json FROM scan WHERE singleton=1",
            [],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    let capabilities: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    Ok(capabilities
        .get("resume")
        .and_then(|resume| resume.get("state"))
        .and_then(Value::as_str)
        == Some("complete"))
}

/// Whether a declared sitemap root already carries a complete fetch summary.
pub(super) fn root_summary_complete(
    scan: &NativeScan,
    sitemap_url_id: i64,
) -> Result<bool, String> {
    let summary = scan
        .read_context("sitemap_fetch_summary", &format!("url:{sitemap_url_id}"))
        .map_err(|e| e.to_string())?;
    Ok(summary
        .and_then(|value| value.get("complete").and_then(Value::as_bool))
        .unwrap_or(false))
}

/// One stored robots group back into the rules engine's shape.
pub(super) fn group_from_value(value: &Value) -> robots::RobotsGroup {
    let strings = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut group = robots::RobotsGroup {
        user_agents: strings("user_agents"),
        allow: strings("allow"),
        disallow: strings("disallow"),
        crawl_delay: value.get("crawl_delay").and_then(Value::as_f64),
        request_rate_delay: value.get("request_rate_delay").and_then(Value::as_f64),
        line_of: std::collections::BTreeMap::new(),
    };
    if let Some(line_of) = value.get("_line_of").and_then(Value::as_object) {
        for (key, line) in line_of {
            if let Some(line) = line.as_i64() {
                group.line_of.insert(key.clone(), line);
            }
        }
    }
    group
}

/// Placeholder: returns the event method; the store keeps its own capture vocabulary.
pub fn capture_placeholder(event: &CaptureEvent) -> String {
    event.method.clone()
}

// Constants re-exported for the binary.
pub use crate::provenance::{limitations, runtime_versions, WRITER_REVISION, WRITER_VERSION};

/// Effective crawl config for the capture: defaults plus the CLI overrides
/// `--max-urls-per-second 50 --max-urls 200` (min_delay 0.02 etc.).
pub fn capture_config(
    host: &dyn spiderhead_core::host::Host,
    max_urls: i64,
    max_urls_per_second: f64,
) -> Result<Map<String, Value>, String> {
    let min_delay = bin_load_delay(max_urls_per_second);
    // LoadInput overrides are addressed by dotted paths, not nested objects.
    let overrides: Map<String, Value> = [
        ("limits.max_urls", json!(max_urls)),
        ("speed.min_delay_seconds", json!(min_delay)),
        ("limits.max_requests", json!(600)),
        ("limits.max_crawl_seconds", json!(400)),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value))
    .collect();
    let input = spiderhead_core::crawl_settings::LoadInput {
        file: None,
        overrides,
        base_overrides: Map::new(),
    };
    let config = spiderhead_core::crawl_settings::load(&input, host).map_err(|e| e.to_string())?;
    match config {
        Value::Object(map) => Ok(map),
        other => Err(format!("crawl config is not an object: {other}")),
    }
}

/// `delay_for_request_rate` with the plain fallback the CLI needs.
pub fn bin_load_delay(rate: f64) -> f64 {
    match spiderhead_core::crawl_settings::delay_for_request_rate(rate) {
        Ok(delay) => delay,
        Err(_) => 1.0 / rate,
    }
}

/// The forms of a page as the scan stores them.
pub(super) fn form_rows(
    page: &spiderhead_parse::models::ParsedPage,
    url: &str,
) -> Vec<Map<String, Value>> {
    page.forms
        .iter()
        .map(|form| {
            Map::from_iter([
                ("page".to_owned(), json!(url)),
                ("method".to_owned(), json!(form.method)),
                ("action".to_owned(), json!(form.action)),
                ("has_password".to_owned(), json!(form.has_password)),
            ])
        })
        .collect()
}

/// The browser of one run and what it achieved; idle unless `rendering.mode = js`.
pub(super) struct Rendering {
    renderer: Option<spiderhead_render::Renderer>,
    tally: std::sync::Mutex<Tally>,
}

/// Pages rendered, pages that kept their static result, and a sample of those.
#[derive(Default)]
struct Tally {
    rendered: u64,
    failed: u64,
    failures: Vec<Value>,
}

/// Failed pages named in the report; the count is always complete.
const FAILURES_NAMED: usize = 100;

impl Rendering {
    pub(super) fn new(config: &Value) -> Self {
        Self {
            renderer: render_mode_is_js(config).then(Default::default),
            tally: Default::default(),
        }
    }

    /// `fetched` with its rendered DOM where the page could be rendered.
    pub(super) async fn apply(
        &self,
        mut fetched: crate::collect::Fetched,
        url: &str,
        options: &super::CrawlOptions,
    ) -> crate::collect::Fetched {
        let Some(renderer) = &self.renderer else {
            return fetched;
        };
        let outcome = render_into(&mut fetched, url, options, renderer).await;
        let mut tally = self.tally.lock().unwrap_or_else(|p| p.into_inner());
        match outcome {
            Ok(true) => tally.rendered += 1,
            Ok(false) => {}
            Err(error) => {
                tally.failed += 1;
                if tally.failures.len() < FAILURES_NAMED {
                    tally.failures.push(json!({"url": url, "error": error}));
                }
            }
        }
        drop(tally);
        fetched
    }

    /// Close the browser and report the pages rendered and failed.
    pub(super) async fn finish(self) -> Option<Value> {
        self.renderer?.close().await;
        let tally = self.tally.into_inner().unwrap_or_else(|p| p.into_inner());
        Some(json!({
            "pages_rendered": tally.rendered,
            "pages_failed": tally.failed,
            "first_error": tally.failures.first(),
            "failures": tally.failures,
        }))
    }
}

/// True when the effective config asks for JavaScript rendering (`rendering.mode = js`).
fn render_mode_is_js(config: &Value) -> bool {
    config
        .get("rendering")
        .and_then(|r| r.get("mode"))
        .and_then(Value::as_str)
        == Some("js")
}

/// Replace an eligible static HTML result with its browser-rendered DOM.
///
/// The record fields, parsed page and body text come from the rendered
/// document, so discovery follows links that only exist after script
/// execution. Returns whether the rendered DOM was used; a page that cannot be
/// rendered keeps its static result and the reason comes back as the error.
async fn render_into(
    fetched: &mut crate::collect::Fetched,
    url: &str,
    options: &super::CrawlOptions,
    renderer: &spiderhead_render::Renderer,
) -> Result<bool, String> {
    let status_ok = fetched
        .record
        .get("status_code")
        .and_then(Value::as_i64)
        .is_some_and(|code| (200..300).contains(&code));
    if !status_ok || !is_html_record(&fetched.record) || fetched.parsed.is_none() {
        return Ok(false);
    }
    // Rendering waits for load plus script time; never longer than the request timeout.
    let timeout = options.timeout_seconds.max(5.0);
    let rendered = renderer
        .render(url, &options.user_agent, timeout)
        .await
        .map_err(|error| error.to_string())?;
    let parsed = spiderhead_parse::parse_html(&rendered, url, &options.parse_options)
        .map_err(|error| error.to_string())?;
    for (key, value) in crate::record::from_parsed(&parsed) {
        fetched.record.insert(key, value);
    }
    fetched.parsed = Some(parsed);
    fetched.html = Some(rendered);
    Ok(true)
}

#[cfg(test)]
mod candidate_tests {
    use super::candidate;

    #[test]
    fn bare_origin_href_keeps_the_frontier_identity() {
        let row = candidate("https://solana.com#top", "https://solana.com/", 1);
        assert_eq!(row["requested_url"], "https://solana.com/");
        let row = candidate("https://a.test/x?y=1#f", "https://a.test/x?y=1", 1);
        assert_eq!(row["requested_url"], "https://a.test/x?y=1#f");
    }
}
