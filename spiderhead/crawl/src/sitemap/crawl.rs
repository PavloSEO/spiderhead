//! Networked crawl: fetch, redirect handling, traversal and per-root capture.

use super::parse::*;
use super::stream::{stream_elements, validate_document, StreamEvent, StreamScan};
use super::urls::*;
use super::xml::decode_bytes;
use serde_json::{json, Map, Value};
use spiderhead_parse::url_parse;

/// One fetched and decompressed document, or the transport or HTTP reason it could not be read.
pub struct Document {
    /// Final URL after redirects (relative references resolve against it).
    pub url: String,
    /// Decompressed body, bounded by `MAX_XML_BYTES`.
    pub body: Vec<u8>,
}

/// Fetches one sitemap document. Follows up to `MAX_REDIRECTS` redirect hops and returns
/// `HTTP <code>` on a non-2xx answer, or the too-large message past the byte cap.
/// Sends a document Accept header and the shared user agent, not the crawl headers.
pub async fn fetch_document(
    client: &reqwest::Client,
    user_agent: &str,
    url: &str,
) -> Result<Document, String> {
    let mut target = url.to_owned();
    for _hop in 0..MAX_REDIRECTS {
        let request = client
            .get(&target)
            .header("User-Agent", user_agent)
            .header("Accept", "application/xml,text/xml,application/gzip,*/*");
        let outcome = request.send().await;
        let response = match outcome {
            Ok(response) => response,
            Err(error) if error.is_timeout() => return Err("Timeout".to_owned()),
            Err(error) => {
                let message = error.to_string().trim().to_owned();
                return Err(if message.is_empty() {
                    "Connection failed".to_owned()
                } else {
                    message
                });
            }
        };
        if response.status().is_redirection() {
            let location = response
                .headers()
                .get("Location")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned();
            target = url_parse::urljoin(&target, &location).unwrap_or(target);
            continue;
        }
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(format!("HTTP {status}"));
        }
        // Read chunk by chunk so an over-cap answer stops at the cap instead of
        // being downloaded whole first (issue #107).
        let mut response = response;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
            if body.len() + chunk.len() > MAX_XML_BYTES {
                return Err(TOO_LARGE_MSG.to_owned());
            }
            body.extend_from_slice(&chunk);
        }
        let final_url = target;
        let body = maybe_gunzip(&final_url, &body);
        if body.len() > MAX_XML_BYTES {
            return Err(TOO_LARGE_MSG.to_owned());
        }
        return Ok(Document {
            url: final_url,
            body,
        });
    }
    Err(format!("Too many redirects (max {MAX_REDIRECTS})"))
}

/// `MAX_REDIRECTS`: redirect hops one sitemap fetch may follow.
pub const MAX_REDIRECTS: usize = 8;

/// One fetched document and what its streaming produced. Index children were
/// already enqueued and urlset entries already accepted; the kind carries the
/// document's own counters for the per-document `sitemaps` record.
pub(super) struct ParsedDoc {
    url: String,
    kind: ParsedKind,
    bytes: usize,
}

pub(super) enum ParsedKind {
    /// A sitemapindex: `declared` counts every valid child of the document.
    Index {
        declared: usize,
    },
    /// A urlset or text sitemap: `declared` counts every delivered entry.
    Entries {
        declared: usize,
        doc_type: &'static str,
    },
    Unknown,
    Failed(String),
}

/// The traversal state shared by `crawl` and the per-root capture.
pub(super) struct Walk {
    visited: std::collections::BTreeSet<String>,
    queued: std::collections::BTreeSet<String>,
    frontier: Vec<String>,
    source_of: std::collections::BTreeMap<String, String>,
    sitemaps: Vec<Value>,
    errors: Vec<Value>,
    truncated: bool,
    parsed_documents: usize,
}

impl Walk {
    /// Enqueue one sitemap document. `false` when the `MAX_SITEMAPS` ceiling
    /// refused it: the queue is bounded (issue #46), the walk is truncated,
    /// and documents past the ceiling are never fetched.
    fn enqueue(&mut self, target: String, source: &str) -> bool {
        if self.visited.contains(&target) || self.queued.contains(&target) {
            return true;
        }
        if self.visited.len() + self.frontier.len() >= MAX_SITEMAPS {
            self.truncated = true;
            return false;
        }
        self.frontier.push(target.clone());
        self.queued.insert(target.clone());
        self.source_of.insert(target, source.to_owned());
        true
    }
}

/// Stream one fetched sitemap document: index children enqueue and urlset
/// entries accept as the parser yields them, so nothing buffers the document's
/// tree (issue #46). Well-formed XML streams through quick-xml; anything it
/// refuses falls back to the tolerant document parse, bounded by the
/// fetched-body cap.
fn parse_target(
    walk: &mut Walk,
    accepted: &mut Accepted,
    target: &str,
    fetched: Result<Document, String>,
) -> ParsedDoc {
    let document = match fetched {
        Ok(document) => document,
        Err(error) => {
            return ParsedDoc {
                url: target.to_owned(),
                kind: ParsedKind::Failed(error),
                bytes: 0,
            };
        }
    };
    let bytes = document.body.len();
    let kind = stream_document(walk, accepted, &document.body, &document.url);
    ParsedDoc {
        url: target.to_owned(),
        kind,
        bytes,
    }
}

/// Stream one fetched document into the walk. Synchronous: no awaits between
/// the first and last child, so the accepted order stays document order.
fn stream_document(
    walk: &mut Walk,
    accepted: &mut Accepted,
    body: &[u8],
    base_url: &str,
) -> ParsedKind {
    // Plain-text sitemap: one URL per line. A body without '<' is not XML
    // (an empty body is a text sitemap with no entries, like the document
    // parse answers).
    let head: Vec<u8> = body
        .iter()
        .copied()
        .skip_while(|b| b.is_ascii_whitespace())
        .take(512)
        .collect();
    if body.is_empty() || (!head.is_empty() && !head.contains(&b'<')) {
        let mut declared = 0usize;
        stream_text_sitemap(body, base_url, &mut |entry| {
            declared += 1;
            accept_one(accepted, base_url, &entry);
        });
        return ParsedKind::Entries {
            declared,
            doc_type: "text",
        };
    }

    let text = decode_bytes(body);
    match validate_document(&text) {
        StreamScan::Clean => {
            let mut root: Option<&'static str> = None;
            let mut declared = 0usize;
            stream_elements(&text, &mut |event| match event {
                StreamEvent::Root(name) => {
                    root = match name.as_str() {
                        "sitemapindex" => Some("index"),
                        "urlset" => Some("urlset"),
                        _ => Some("unknown"),
                    };
                }
                StreamEvent::Child(child) => match root {
                    Some("index") => {
                        if child.name != "sitemap" {
                            return;
                        }
                        let Some(loc) = child.child_text("loc").filter(|loc| !loc.is_empty())
                        else {
                            return;
                        };
                        declared += 1;
                        let joined =
                            url_parse::urljoin(base_url, &loc).unwrap_or_else(|_| loc.clone());
                        if let Ok(norm) = normalize_url(&joined) {
                            walk.enqueue(norm, base_url);
                        }
                    }
                    Some("urlset") => {
                        if child.name != "url" {
                            return;
                        }
                        let Some(entry) = urlset_entry(&child, base_url) else {
                            return;
                        };
                        declared += 1;
                        accept_one(accepted, base_url, &entry);
                    }
                    _ => {}
                },
            });
            match root {
                Some("index") => ParsedKind::Index { declared },
                Some("urlset") => ParsedKind::Entries {
                    declared,
                    doc_type: "urlset",
                },
                _ => ParsedKind::Unknown,
            }
        }
        StreamScan::NoRoot => ParsedKind::Failed("XML parse error: empty document".to_owned()),
        StreamScan::Malformed => tolerant_fallback(walk, accepted, body, base_url),
    }
}

/// The tolerant document parse, the pinned behaviour for input quick-xml
/// refuses. Bounded by the fetched-body cap, so buffering it is transient.
fn tolerant_fallback(
    walk: &mut Walk,
    accepted: &mut Accepted,
    body: &[u8],
    base_url: &str,
) -> ParsedKind {
    let parsed = parse_sitemap(body, base_url);
    if parsed.get("ok") != Some(&json!(true)) {
        let error = parsed
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("parse error")
            .to_owned();
        return ParsedKind::Failed(error);
    }
    match parsed.get("type").and_then(Value::as_str) {
        Some("index") => {
            let children = parsed
                .get("sitemaps")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for child in &children {
                if let Ok(norm) =
                    normalize_url(child.get("loc").and_then(Value::as_str).unwrap_or_default())
                {
                    walk.enqueue(norm, base_url);
                }
            }
            ParsedKind::Index {
                declared: children.len(),
            }
        }
        Some("urlset") | Some("text") => {
            let entries = parsed
                .get("urls")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let declared = entries.len();
            accept_entries(accepted, base_url, &entries);
            ParsedKind::Entries {
                declared,
                doc_type: if parsed.get("type").and_then(Value::as_str) == Some("text") {
                    "text"
                } else {
                    "urlset"
                },
            }
        }
        _ => ParsedKind::Unknown,
    }
}

/// What one traversal accepted: the members (joined, per-root deduplicated)
/// and the counters the result documents report.
pub(super) struct Accepted {
    urls: Vec<Value>,
    /// Normalized members seen so far — the same-set test the list scan used
    /// to do linearly, which turned a large tree into a quadratic crawl.
    seen: std::collections::BTreeSet<String>,
    duplicates: Vec<String>,
    duplicate_sources: Map<String, Value>,
    /// True once the duplicate lists hit their cap and stopped recording.
    duplicates_truncated: bool,
    extension_counts: [i64; 3],
}

/// Recorded duplicate members are capped: a sitemap tree that repeats its
/// URLs across thousands of documents must not grow the answer without bound.
pub(super) const MAX_DUPLICATES: usize = 100_000;

/// Accept a parsed document's entries in order (the tolerant fallback path and
/// the unit tests); the streaming path calls [`accept_one`] per entry instead.
pub(super) fn accept_entries(accepted: &mut Accepted, target: &str, entries: &[Value]) {
    for entry in entries {
        accept_one(accepted, target, entry);
    }
}

/// Accept one entry, applying the shared truncation limits. Entries past the
/// member cap are drained, never appended.
pub(super) fn accept_one(accepted: &mut Accepted, target: &str, entry: &Value) {
    let raw_loc = entry.get("loc").and_then(Value::as_str).unwrap_or_default();
    let Ok(norm_loc) = normalize_url(raw_loc) else {
        return;
    };
    if !accepted.seen.insert(norm_loc.clone()) {
        if accepted.duplicates.len() < MAX_DUPLICATES {
            accepted.duplicates.push(norm_loc.clone());
            let sources = accepted
                .duplicate_sources
                .entry(norm_loc.clone())
                .or_insert_with(|| json!([target]));
            if let Some(list) = sources.as_array_mut() {
                if !list.iter().any(|s| s.as_str() == Some(target)) {
                    list.push(json!(target));
                }
            }
        } else {
            accepted.duplicates_truncated = true;
        }
        return;
    }
    if accepted.urls.len() >= MAX_URLS {
        // `truncated` is a walk-level flag, read by the caller after the document.
        // Entries past the cap are drained, never appended.
        return;
    }
    let mut stored = json!({
        "loc": raw_loc,
        "loc_normalized": norm_loc,
        "lastmod": entry.get("lastmod").cloned().unwrap_or(Value::Null),
        "changefreq": entry.get("changefreq").cloned().unwrap_or(Value::Null),
        "priority": entry.get("priority").cloned().unwrap_or(Value::Null),
    });
    for name in ["images", "news", "videos", "alternates"] {
        if let Some(value) = entry.get(name) {
            if value.as_array().is_some_and(|a| !a.is_empty())
                || value.as_object().is_some_and(|o| !o.is_empty())
            {
                stored[name] = value.clone();
            }
        }
    }
    accepted.extension_counts[0] += stored
        .get("images")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0) as i64;
    accepted.extension_counts[1] += i64::from(
        stored
            .get("news")
            .is_some_and(|n| n.as_object().is_some_and(|o| !o.is_empty())),
    );
    accepted.extension_counts[2] += stored
        .get("videos")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0) as i64;
    accepted.urls.push(stored);
}

/// The sitemaps a site declares in robots.txt, in declaration order, once each.
pub async fn declared_in_robots(
    client: &reqwest::Client,
    user_agent: &str,
    site: &str,
) -> Result<Vec<String>, String> {
    let robots_url = url_parse::urljoin(site, "/robots.txt").map_err(|e| e.to_string())?;
    let document = fetch_document(client, user_agent, &robots_url).await?;
    let text = String::from_utf8_lossy(&document.body);
    let (_groups, declared) = spiderhead_fetch::robots::parse_robots(&text);
    let mut sitemaps: Vec<String> = Vec::new();
    for entry in declared {
        let normalized = url_parse::urljoin(&robots_url, entry.trim())
            .ok()
            .and_then(|joined| normalize_url(&joined).ok());
        if let Some(url) = normalized.filter(|url| !sitemaps.contains(url)) {
            sitemaps.push(url);
        }
    }
    Ok(sitemaps)
}

/// The robots.txt discovery answers of a site-root crawl.
pub(super) async fn discover_roots(
    client: &reqwest::Client,
    user_agent: &str,
    root: &str,
    root_parts: &url_parse::SplitUrl,
    walk: &mut Walk,
    discovery_errors: &mut Vec<Value>,
) {
    let robots_url = format!("{}://{}/robots.txt", root_parts.scheme, root_parts.netloc);
    let mut discovered: Vec<String> = Vec::new();
    match fetch_document(client, user_agent, &robots_url).await {
        Ok(document) => {
            let text = String::from_utf8_lossy(&document.body);
            let (_groups, sitemaps) = spiderhead_fetch::robots::parse_robots(&text);
            for declared in sitemaps {
                match url_parse::urljoin(root, declared.trim())
                    .ok()
                    .and_then(|joined| normalize_url(&joined).ok())
                {
                    Some(normalized) => discovered.push(normalized),
                    None => discovery_errors.push(json!({"url": declared, "error": "Invalid URL"})),
                }
            }
        }
        Err(error) => discovery_errors.push(json!({"url": robots_url, "error": error})),
    }
    let mut seen = std::collections::BTreeSet::new();
    for target in discovered {
        if seen.insert(target.clone()) {
            walk.enqueue(target, "robots.txt");
        }
    }
    if walk.frontier.is_empty() {
        walk.enqueue(
            format!("{}://{}/sitemap.xml", root_parts.scheme, root_parts.netloc),
            "sitemap.xml fallback",
        );
    }
}

/// `crawl(url, concurrency)`: recursively expand a sitemap tree, in memory.
/// Documents are fetched one at a time in frontier order, and results fold back in queue order,
/// so the accepted sequence and all counts do not depend on concurrency.
pub async fn crawl(
    url: &str,
    concurrency: usize,
    client: &reqwest::Client,
    user_agent: &str,
    mut gate: Option<&mut spiderhead_fetch::throttle::Throttle>,
) -> Value {
    let root = match normalize_url(url) {
        Ok(root) => root,
        Err(error) => {
            return json!({
                "ok": false,
                "root": url,
                "count": 0,
                "urls": [],
                "sitemaps": [],
                "duplicates": [],
                "errors": [{"url": url, "error": error}],
                "truncated": false,
                "loc_entries": 0,
                "image_entries": 0,
                "news_entries": 0,
                "video_entries": 0,
            });
        }
    };
    let root_parts = url_parse::urlsplit(&root).unwrap_or_default();
    let discover_from_root =
        matches!(root_parts.path.as_str(), "" | "/") && root_parts.query.is_empty();

    let mut walk = Walk {
        visited: Default::default(),
        queued: Default::default(),
        frontier: Vec::new(),
        source_of: Default::default(),
        sitemaps: Vec::new(),
        errors: Vec::new(),
        truncated: false,
        parsed_documents: 0,
    };
    let mut accepted = Accepted {
        urls: Vec::new(),
        seen: Default::default(),
        duplicates: Vec::new(),
        duplicate_sources: Map::new(),
        duplicates_truncated: false,
        extension_counts: [0; 3],
    };
    let mut discovery_errors: Vec<Value> = Vec::new();
    if discover_from_root {
        discover_roots(
            client,
            user_agent,
            &root,
            &root_parts,
            &mut walk,
            &mut discovery_errors,
        )
        .await;
    } else {
        walk.enqueue(root.clone(), "explicit");
    }

    while !walk.frontier.is_empty() && !walk.truncated {
        let batch: Vec<String> = walk
            .frontier
            .drain(..)
            .filter(|url| !walk.visited.contains(url))
            .collect();
        for url in &batch {
            walk.visited.insert(url.clone());
            walk.queued.remove(url);
        }
        // A throttled walk fetches one document at a time; otherwise up to
        // `concurrency` are fetched together and streamed in queue order.
        let window = if gate.is_some() {
            1
        } else {
            concurrency.clamp(1, 10)
        };
        for targets in batch.chunks(window) {
            if walk.truncated {
                // The ceiling tripped earlier in this batch: drain, never append.
                break;
            }
            if let Some(gate) = gate.as_deref_mut() {
                gate.wait().await;
            }
            let documents = futures::future::join_all(
                targets
                    .iter()
                    .map(|target| fetch_document(client, user_agent, target)),
            )
            .await;
            for (target, document) in targets.iter().zip(documents) {
                if walk.truncated {
                    break;
                }
                let before = accepted.urls.len();
                let result = parse_target(&mut walk, &mut accepted, target, document);
                match result.kind {
                    ParsedKind::Failed(error) => {
                        walk.errors.push(json!({"url": result.url, "error": error}));
                    }
                    ParsedKind::Unknown => {
                        walk.errors
                            .push(json!({"url": result.url, "error": "Unknown sitemap format"}));
                    }
                    ParsedKind::Index { declared } => {
                        walk.parsed_documents += 1;
                        walk.sitemaps.push(json!({
                            "url": result.url,
                            "source": walk.source_of.get(&result.url).cloned().unwrap_or_else(|| "sitemap index".to_owned()),
                            "type": "index",
                            "count": declared,
                            "bytes": result.bytes,
                            "declared": declared,
                        }));
                    }
                    ParsedKind::Entries { declared, doc_type } => {
                        walk.parsed_documents += 1;
                        if accepted.urls.len() >= MAX_URLS && accepted.urls.len() > before {
                            walk.truncated = true;
                        }
                        walk.sitemaps.push(json!({
                            "url": result.url,
                            "source": walk.source_of.get(&result.url).cloned().unwrap_or_else(|| "sitemap index".to_owned()),
                            "type": doc_type,
                            "count": accepted.urls.len() - before,
                            "declared": declared,
                            "bytes": result.bytes,
                        }));
                    }
                }
            }
        }
    }

    let count = accepted.urls.len();
    let mut result = json!({
        "ok": walk.parsed_documents > 0,
        "root": root,
        "count": count,
        "urls": accepted.urls,
        "sitemaps": walk.sitemaps,
        "duplicates": accepted.duplicates,
        "duplicate_sources": accepted.duplicate_sources,
        "errors": walk.errors,
        "truncated": walk.truncated,
        "loc_entries": count,
        "image_entries": accepted.extension_counts[0],
        "news_entries": accepted.extension_counts[1],
        "video_entries": accepted.extension_counts[2],
    });
    // Present only when it happened: the reference answer has no such field,
    // and a full recording never trips the cap.
    if accepted.duplicates_truncated {
        result["duplicates_truncated"] = json!(true);
    }
    if discover_from_root {
        result["discovery"] = json!({
            "robots_url": format!("{}://{}/robots.txt", root_parts.scheme, root_parts.netloc),
            "fallback": format!("{}://{}/sitemap.xml", root_parts.scheme, root_parts.netloc),
        });
    }
    result
}

/// Result of capturing one declared sitemap root: members, completeness and the reason.
pub struct Capture {
    /// Accepted member locations, in accepted order.
    pub members: Vec<String>,
    /// True only when the capture had no errors, no truncation and an ok result.
    pub complete: bool,
    /// First error message or the truncation notice; empty when the capture succeeded.
    pub reason: String,
    /// True when the URL limit stopped the traversal early.
    pub truncated: bool,
    /// Number of errors recorded during the traversal.
    pub errors: usize,
    /// Normalized sitemap root URL that was captured.
    pub root: String,
}

/// Capture one declared root for the scan: crawl it and reduce the result to
/// the member list plus the finish state.
pub async fn capture_root(
    url: &str,
    concurrency: usize,
    client: &reqwest::Client,
    user_agent: &str,
    gate: Option<&mut spiderhead_fetch::throttle::Throttle>,
) -> Capture {
    let result = crawl(url, concurrency, client, user_agent, gate).await;
    let errors = result
        .get("errors")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let truncated = result
        .get("truncated")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let complete = result.get("ok") == Some(&json!(true)) && errors.is_empty() && !truncated;
    let reason = if let Some(first) = errors.first() {
        first
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("sitemap capture failed")
            .to_owned()
    } else if truncated {
        "sitemap URL limit reached".to_owned()
    } else {
        String::new()
    };
    Capture {
        members: result
            .get("urls")
            .and_then(Value::as_array)
            .map(|urls| {
                urls.iter()
                    .filter_map(|entry| entry.get("loc").and_then(Value::as_str).map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        complete,
        reason,
        truncated,
        errors: errors.len(),
        root: result
            .get("root")
            .and_then(Value::as_str)
            .unwrap_or(url)
            .to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(loc: &str) -> Value {
        json!({"loc": loc})
    }

    /// A sitemap tree that repeats its URLs stays linear (a set test, not a
    /// scan of the member list) and caps the recorded duplicate lists instead
    /// of growing them without bound (issue #46: a large tree was killed at
    /// exit 137 with an empty answer).
    #[test]
    fn repeated_urls_are_set_deduplicated_and_duplicate_lists_capped() {
        let mut accepted = Accepted {
            urls: Vec::new(),
            seen: Default::default(),
            duplicates: Vec::new(),
            duplicate_sources: Map::new(),
            duplicates_truncated: false,
            extension_counts: [0; 3],
        };
        // One URL repeated past the duplicate cap: the member list stays at
        // one row and the duplicate recording stops at the cap. With the old
        // per-entry scan over `urls` this volume alone would not finish.
        let repeats: Vec<Value> =
            std::iter::repeat_n(entry("https://site.test/a"), MAX_DUPLICATES + 2).collect();
        accept_entries(&mut accepted, "https://site.test/sitemap.xml", &repeats);
        assert_eq!(accepted.urls.len(), 1);
        assert_eq!(accepted.duplicates.len(), MAX_DUPLICATES);
        assert!(accepted.duplicates_truncated);
        // Distinct URLs still join, and the repeat deduplicates against the set.
        accept_entries(
            &mut accepted,
            "https://site.test/sitemap2.xml",
            &[entry("https://site.test/b"), entry("https://site.test/a")],
        );
        assert_eq!(accepted.urls.len(), 2);
        assert_eq!(accepted.seen.len(), 2);
    }
}
