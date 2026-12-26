//! `render_check`: the raw server HTML against the DOM after JavaScript runs,
//! from one local Chromium render. The gap is what a non-rendering crawler
//! loses: an empty SPA shell, text and internal links that only exist after
//! script, and a title, canonical or JSON-LD set by script.

use serde_json::{json, Value};
use spiderhead_parse::models::ParsedPage;
use spiderhead_parse::parser::{fetch_html, FetchOutcome};
use spiderhead_parse::{parse_html, ParseOptions};

use super::parse::HttpFetcher;
use super::{kwargs, need_str, opt_str};
use crate::error::ToolError;

const ACCEPTED: [&str; 5] = ["url", "viewport", "wait", "user_agent", "transport_config"];

/// `render_check`: raw versus rendered comparison of one URL.
pub fn render_check(args: &Value) -> Result<Value, ToolError> {
    let args = kwargs(args);
    let url = need_str(&args, "url", "render-check", &ACCEPTED)?.to_owned();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(ToolError::Failed("url must be an http(s) URL".to_owned()));
    }
    // The local render is desktop, default identity, read at `load`; other
    // shapes are refused by name instead of being measured differently.
    for (name, supported) in [("viewport", "desktop"), ("wait", "load")] {
        if let Some(value) = opt_str(&args, name).filter(|v| *v != supported) {
            return Err(ToolError::Failed(format!(
                "render-check {name}={value} is not supported yet; only {name}={supported}"
            )));
        }
    }
    for name in ["user_agent", "transport_config"] {
        if args.get(name).is_some_and(|v| !v.is_null()) {
            return Err(ToolError::Failed(format!(
                "render-check {name} is not supported yet; the local render uses the default identity"
            )));
        }
    }
    let options = ParseOptions::default();
    // Comparing an error page with the rendered one would report the whole page
    // as JavaScript-only, so a failed raw fetch ends the check.
    let fetcher = HttpFetcher::new().map_err(ToolError::Failed)?;
    let (raw_html, final_url, status_code) = match fetch_html(&fetcher, &url, None) {
        FetchOutcome::Completed {
            html,
            final_url,
            status_code,
            ..
        } if (200..300).contains(&status_code) => (html, final_url, status_code),
        FetchOutcome::Completed { status_code, .. } => {
            return Err(ToolError::Failed(format!(
                "raw fetch returned {status_code}; nothing to compare the rendered page with"
            )))
        }
        FetchOutcome::Failed { error, .. } => {
            return Err(ToolError::Failed(format!("raw fetch failed: {error}")))
        }
    };
    let raw_page = parse_html(&raw_html, &final_url, &options)
        .map_err(|e| ToolError::Failed(e.to_string()))?;
    let rendered_html = super::net::block_on(spiderhead_render::render_document(
        &final_url,
        spiderhead_core::user_agents::DEFAULT_USER_AGENT,
        30.0,
    ))
    .map_err(ToolError::Failed)?
    .map_err(|e| ToolError::Failed(format!("render failed: {e}")))?;
    let rendered = parse_html(&rendered_html, &final_url, &options)
        .map_err(|e| ToolError::Failed(e.to_string()))?;
    let raw_summary = summary(&raw_page, raw_html.len());
    let rendered_summary = summary(&rendered, rendered_html.len());
    if incomplete(&rendered, rendered_html.len(), raw_html.len()) {
        return Ok(json!({
            "ok": false,
            "reason": "incomplete_render",
            "url": url,
            "final_url": final_url,
            "raw": raw_summary,
            "rendered": rendered_summary,
        }));
    }
    Ok(json!({
        "ok": true,
        "url": url,
        "final_url": final_url,
        "status_code": status_code,
        "raw": raw_summary,
        "rendered": rendered_summary,
        "diff": diff(&raw_page, &rendered),
    }))
}

fn internal_links(page: &ParsedPage) -> std::collections::BTreeSet<&str> {
    page.links
        .iter()
        .filter(|l| !l.external)
        .map(|l| l.href.as_str())
        .collect()
}

fn h1(page: &ParsedPage) -> Vec<String> {
    page.headings.get("h1").cloned().unwrap_or_default()
}

fn jsonld_types(page: &ParsedPage) -> Vec<String> {
    let mut types: Vec<String> = page
        .jsonld
        .iter()
        .flat_map(|node| match node.get("@type") {
            Some(Value::String(t)) => vec![t.clone()],
            Some(Value::Array(list)) => list
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            _ => Vec::new(),
        })
        .collect();
    types.sort();
    types.dedup();
    types
}

fn summary(page: &ParsedPage, bytes: usize) -> Value {
    json!({
        "bytes": bytes,
        "title": page.title,
        "canonical": page.canonical,
        "h1": h1(page),
        "word_count": page.word_count,
        "internal_links": internal_links(page).len(),
        "jsonld_types": jsonld_types(page),
    })
}

/// A render that produced nothing a page has, far smaller than the raw response.
fn incomplete(rendered: &ParsedPage, rendered_bytes: usize, raw_bytes: usize) -> bool {
    rendered.title.as_deref().unwrap_or("").is_empty()
        && rendered.canonical.is_none()
        && h1(rendered).is_empty()
        && rendered.links.is_empty()
        && rendered_bytes * 2 < raw_bytes
}

fn diff(raw: &ParsedPage, rendered: &ParsedPage) -> Value {
    let raw_links = internal_links(raw);
    let rendered_links = internal_links(rendered);
    let js_only_links: Vec<&str> = rendered_links.difference(&raw_links).copied().collect();
    let words_raw = raw.word_count as f64;
    let words_rendered = rendered.word_count as f64;
    let js_only_text_share = if words_rendered > 0.0 {
        ((words_rendered - words_raw).max(0.0) / words_rendered * 1000.0).round() / 1000.0
    } else {
        0.0
    };
    let raw_types = jsonld_types(raw);
    let injected: Vec<String> = jsonld_types(rendered)
        .into_iter()
        .filter(|t| !raw_types.contains(t))
        .collect();
    json!({
        "empty_shell": raw.word_count < 30 && rendered.word_count >= 3 * raw.word_count.max(10),
        "js_only_text_share": js_only_text_share,
        "js_only_internal_links": js_only_links.len(),
        "js_only_internal_link_sample": js_only_links.iter().take(20).collect::<Vec<_>>(),
        "title_changed": raw.title != rendered.title,
        "canonical_changed": raw.canonical != rendered.canonical,
        "h1_changed": h1(raw) != h1(rendered),
        "jsonld_injected_types": injected,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(html: &str) -> ParsedPage {
        parse_html(html, "https://example.test/", &ParseOptions::default()).unwrap()
    }

    #[test]
    fn a_script_filled_shell_shows_up_in_the_diff() {
        let raw =
            page("<html><head><title>App</title></head><body><div id=root></div></body></html>");
        let rendered = page(&format!(
            "<html><head><title>App</title><script type=\"application/ld+json\">{{\"@type\":\"Organization\"}}</script></head>\
             <body><h1>Hello</h1><p>{}</p><a href=\"/about\">About</a></body></html>",
            "word ".repeat(80)
        ));
        let d = diff(&raw, &rendered);
        assert_eq!(d["empty_shell"], true);
        assert_eq!(d["js_only_internal_links"], 1);
        assert_eq!(d["h1_changed"], true);
        assert_eq!(d["title_changed"], false);
        assert_eq!(d["jsonld_injected_types"], json!(["Organization"]));
        assert!(!incomplete(&rendered, 500, 300));
    }

    #[test]
    fn a_refused_raw_request_is_an_error_not_a_javascript_page() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 4096];
            let read = stream.read(&mut request).unwrap();
            stream
                .write_all(
                    b"HTTP/1.1 520 Refused\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                )
                .unwrap();
            String::from_utf8_lossy(&request[..read]).to_lowercase()
        });
        let error = render_check(&json!({ "url": url }))
            .unwrap_err()
            .to_string();
        assert!(error.contains("520"), "{error}");
        assert!(server.join().unwrap().contains("user-agent: mozilla"));
    }

    #[test]
    fn an_empty_render_is_incomplete_not_a_finding() {
        let empty = page("<html><body></body></html>");
        assert!(incomplete(&empty, 30, 5000));
    }

    #[test]
    fn unsupported_shapes_are_refused_by_name_before_any_request() {
        for (args, word) in [
            (
                json!({"url": "https://example.test/", "viewport": "mobile"}),
                "viewport",
            ),
            (
                json!({"url": "https://example.test/", "wait": "networkidle"}),
                "wait",
            ),
            (
                json!({"url": "https://example.test/", "user_agent": "x"}),
                "user_agent",
            ),
            (json!({"url": "ftp://example.test/"}), "http(s)"),
        ] {
            let error = render_check(&args).unwrap_err().to_string();
            assert!(error.contains(word), "{error}");
        }
    }
}
