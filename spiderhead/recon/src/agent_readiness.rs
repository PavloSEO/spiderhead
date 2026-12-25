//! Agent-readiness check (`agent-readiness-check`): how well a site serves AI
//! agents across discoverability, content, bot access control and capabilities,
//! plus the server-level basics an agent-facing site still needs.
//!
//! Every check reports `pass`, `fail` or `na` with evidence. Failing checks
//! become findings whose severity, message and fix hint come from the check
//! registry, so the hints live in one place.

use std::collections::BTreeSet;

use regex::Regex;
use serde_json::{json, Map, Value as Json};
use spiderhead_formats::check_registry;
use spiderhead_parse::url_parse::urlsplit;

use crate::ai_bots::check_ai_access;
use crate::llms_txt::check_llms_txt_with;
use crate::net_client::{http_client, normalize_url, FetchError, ReconClient, Response};
use crate::robots_txt::parse_robots;
use crate::security::check_security_with;

mod surface;

/// Scored dimensions, in report order. `server` is reported beside them and
/// never changes the agent score.
const DIMENSIONS: [&str; 4] = ["discoverability", "content", "bot_access", "capabilities"];
const MAX_HOPS: usize = 5;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Pass,
    Fail,
    Na,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Na => "na",
        }
    }
}

struct Check {
    key: &'static str,
    finding: &'static str,
    dimension: &'static str,
    title: &'static str,
    scored: bool,
    status: Status,
    evidence: Json,
}

/// Wraps a client so one host gets extra request headers (staging basic auth).
/// Redirects are followed here, same-host only, so a credential never travels
/// to another host.
pub struct HostHeaders<'a> {
    inner: &'a dyn ReconClient,
    host: String,
    headers: Vec<(String, String)>,
}

impl<'a> HostHeaders<'a> {
    /// Add `headers` to every request whose host equals `host`.
    pub fn new(inner: &'a dyn ReconClient, host: &str, headers: Vec<(String, String)>) -> Self {
        Self {
            inner,
            host: host.to_ascii_lowercase(),
            headers,
        }
    }

    fn same_host(&self, url: &str) -> bool {
        url::Url::parse(url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
            .is_some_and(|h| h == self.host)
    }

    fn merged(&self, url: &str, headers: &[(String, String)]) -> Vec<(String, String)> {
        let mut all = headers.to_vec();
        if self.same_host(url) {
            all.extend(self.headers.iter().cloned());
        }
        all
    }
}

impl ReconClient for HostHeaders<'_> {
    fn get(
        &self,
        url: &str,
        headers: &[(String, String)],
        params: &[(String, String)],
    ) -> Result<Response, FetchError> {
        self.request("GET", url, headers, params)
    }

    fn request(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        params: &[(String, String)],
    ) -> Result<Response, FetchError> {
        if !self.same_host(url) {
            return self.inner.request(method, url, headers, params);
        }
        let mut current = url.to_owned();
        for _ in 0..=MAX_HOPS {
            let response =
                self.inner
                    .request_single(method, &current, &self.merged(&current, headers))?;
            if !response.is_redirect() {
                return Ok(response);
            }
            let next = url::Url::parse(&current)
                .ok()
                .and_then(|base| {
                    base.join(response.header("location").unwrap_or_default())
                        .ok()
                })
                .map(String::from);
            match next {
                Some(next) if self.same_host(&next) => current = next,
                _ => return Ok(response),
            }
        }
        Err(FetchError::Transport("too many redirects".to_owned()))
    }

    fn post_json(
        &self,
        url: &str,
        headers: &[(String, String)],
        body: &str,
    ) -> Result<Response, FetchError> {
        self.inner.post_json(url, &self.merged(url, headers), body)
    }

    fn request_single(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
    ) -> Result<Response, FetchError> {
        self.inner
            .request_single(method, url, &self.merged(url, headers))
    }
}

struct Site<'a> {
    client: &'a dyn ReconClient,
    origin: String,
}

impl Site<'_> {
    fn at(&self, path: &str) -> String {
        format!("{}{path}", self.origin)
    }

    fn get(&self, url: &str, accept: Option<&str>) -> Option<Response> {
        let headers: Vec<(String, String)> = accept
            .map(|a| vec![("accept".to_owned(), a.to_owned())])
            .unwrap_or_default();
        self.client.get(url, &headers, &[]).ok()
    }

    /// A 200 JSON object at `path`, if the site serves one.
    fn json_at(&self, path: &str) -> Option<(Response, Json)> {
        let response = self.get(&self.at(path), Some("application/json"))?;
        if response.status_code != 200 {
            return None;
        }
        let body = response.json().ok().filter(Json::is_object)?;
        Some((response, body))
    }
}

fn is_markdown(response: &Response) -> bool {
    response.status_code == 200
        && response
            .header("content-type")
            .is_some_and(|t| t.to_ascii_lowercase().contains("text/markdown"))
}

fn looks_like_html(response: &Response) -> bool {
    let head = response.text();
    let head = head.trim_start();
    head.starts_with('<') || head.to_ascii_lowercase().starts_with("<!doctype")
}

/// RFC 8288 `Link` values as `(target, rel, type)`.
fn parse_link_header(values: &[&str]) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let part = Regex::new(r#"<([^>]*)>([^<]*)"#).ok();
    let attr = Regex::new(r#"(?i)\b(rel|type)\s*=\s*"?([^";,]+)"?"#).ok();
    let (Some(part), Some(attr)) = (part, attr) else {
        return out;
    };
    for value in values {
        for m in part.captures_iter(value) {
            let (mut rel, mut kind) = (String::new(), String::new());
            for a in attr.captures_iter(&m[2]) {
                match a[1].to_ascii_lowercase().as_str() {
                    "rel" => rel = a[2].trim().to_ascii_lowercase(),
                    _ => kind = a[2].trim().to_ascii_lowercase(),
                }
            }
            out.push((m[1].to_owned(), rel, kind));
        }
    }
    out
}

fn push(
    checks: &mut Vec<Check>,
    key: &'static str,
    finding: &'static str,
    dimension: &'static str,
    title: &'static str,
    scored: bool,
    (status, evidence): (Status, Json),
) {
    checks.push(Check {
        key,
        finding,
        dimension,
        title,
        scored,
        status,
        evidence,
    });
}

fn found(ok: bool, evidence: Json) -> (Status, Json) {
    (if ok { Status::Pass } else { Status::Fail }, evidence)
}

fn first_http_url(value: &Json) -> Option<String> {
    match value {
        Json::String(s) if s.starts_with("http") || s.starts_with('/') => Some(s.clone()),
        Json::Object(map) => ["endpoint", "url", "server_url", "transport", "remotes"]
            .iter()
            .find_map(|k| map.get(*k).and_then(first_http_url)),
        Json::Array(items) => items.iter().find_map(first_http_url),
        _ => None,
    }
}

/// Parse a JSON-RPC reply that arrives as plain JSON or as one SSE `data:` event.
fn rpc_body(response: &Response) -> Option<Json> {
    if let Ok(v) = response.json() {
        return Some(v);
    }
    response
        .text()
        .lines()
        .filter_map(|l| l.strip_prefix("data:"))
        .find_map(|d| serde_json::from_str(d.trim()).ok())
}

/// Live MCP handshake: `initialize` then `tools/list`.
fn probe_mcp(client: &dyn ReconClient, endpoint: &str) -> (Status, Json) {
    let accept = (
        "accept".to_owned(),
        "application/json, text/event-stream".to_owned(),
    );
    let init = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "spiderhead-agent-readiness", "version": "1"}}});
    let response =
        match client.post_json(endpoint, std::slice::from_ref(&accept), &init.to_string()) {
            Ok(r) => r,
            Err(e) => {
                return (
                    Status::Fail,
                    json!({"endpoint": endpoint, "error": e.to_string()}),
                )
            }
        };
    if matches!(response.status_code, 401 | 403) {
        return (
            Status::Na,
            json!({"endpoint": endpoint, "status_code": response.status_code,
                   "www_authenticate": response.header("www-authenticate"),
                   "reason": "the endpoint requires authorization; the handshake was not measured"}),
        );
    }
    let reply = rpc_body(&response);
    let server = reply
        .as_ref()
        .and_then(|r| r["result"]["serverInfo"]["name"].as_str());
    let Some(server) = server else {
        return (
            Status::Fail,
            json!({"endpoint": endpoint, "status_code": response.status_code,
                   "error": "initialize returned no serverInfo"}),
        );
    };
    let mut headers = vec![accept];
    if let Some(session) = response.header("mcp-session-id") {
        headers.push(("mcp-session-id".to_owned(), session.to_owned()));
    }
    let list = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}});
    let tools = client
        .post_json(endpoint, &headers, &list.to_string())
        .ok()
        .as_ref()
        .and_then(rpc_body)
        .and_then(|r| r["result"]["tools"].as_array().cloned());
    match tools {
        Some(tools) => (
            Status::Pass,
            json!({"endpoint": endpoint, "server": server, "tools": tools.len(),
                   "tool_names": tools.iter().take(10).filter_map(|t| t["name"].as_str()).collect::<Vec<_>>()}),
        ),
        None => (
            Status::Fail,
            json!({"endpoint": endpoint, "server": server, "error": "tools/list returned no tools array"}),
        ),
    }
}

/// Score `url`'s site for AI-agent readiness over the given client.
pub fn check_agent_readiness_with(
    client: &dyn ReconClient,
    url: &str,
    brand: Option<&str>,
    probe_live_mcp: bool,
    pages: usize,
) -> Json {
    let base = normalize_url(url);
    if base.is_empty() {
        return json!({"ok": false, "error": format!("Not a valid HTTP(S) URL: {}", crate::net_client::py_repr(url))});
    }
    let parts = urlsplit(&base).unwrap_or_default();
    let site = Site {
        client,
        origin: format!("{}://{}", parts.scheme, parts.netloc),
    };
    let page_url = base.clone();
    let path = if parts.path.is_empty() {
        "/"
    } else {
        parts.path.as_str()
    };
    let mut checks: Vec<Check> = Vec::new();

    let home = match site.get(&page_url, Some("text/html")) {
        Some(r) => r,
        None => {
            return json!({"ok": false, "url": page_url,
                "error": "the page could not be fetched; nothing was measured"});
        }
    };
    let html = home.text();
    let document = scraper::Html::parse_document(&html);

    // Discoverability.
    let robots = site.get(&site.at("/robots.txt"), None);
    let robots_text = robots
        .as_ref()
        .filter(|r| r.status_code == 200 && !looks_like_html(r))
        .map(Response::text);
    push(
        &mut checks,
        "robots_txt",
        "AGENT_ROBOTS_TXT_MISSING",
        "discoverability",
        "robots.txt is served",
        true,
        found(
            robots_text.is_some(),
            json!({"status_code": robots.as_ref().map(|r| r.status_code)}),
        ),
    );
    let parsed = robots_text.as_deref().map(parse_robots);
    let sitemaps: Vec<&str> = parsed
        .as_ref()
        .and_then(|p| p["sitemaps"].as_array())
        .map(|a| a.iter().filter_map(Json::as_str).collect())
        .unwrap_or_default();
    push(
        &mut checks,
        "sitemap_declared",
        "AGENT_SITEMAP_NOT_DECLARED",
        "discoverability",
        "robots.txt declares a sitemap",
        true,
        match robots_text {
            None => (Status::Na, json!({"reason": "robots.txt unavailable"})),
            Some(_) => found(!sitemaps.is_empty(), json!({"sitemaps": sitemaps})),
        },
    );
    let access = robots_text.as_deref().map(check_ai_access);
    let bots = access
        .as_ref()
        .and_then(|a| a["bots"].as_array().cloned())
        .unwrap_or_default();
    let tokens_where = |f: &dyn Fn(&Json) -> bool| -> Vec<String> {
        bots.iter()
            .filter(|b| f(b))
            .filter_map(|b| b["token"].as_str().map(str::to_owned))
            .collect()
    };
    let declared = tokens_where(&|b| b["declared_in_robots"] == json!(true));
    push(
        &mut checks,
        "ai_bot_rules",
        "AGENT_AI_BOT_RULES_MISSING",
        "discoverability",
        "robots.txt states a policy for named AI bots",
        true,
        match robots_text {
            None => (Status::Na, json!({"reason": "robots.txt unavailable"})),
            Some(_) => found(!declared.is_empty(), json!({"declared": declared})),
        },
    );
    let blocked_live = tokens_where(&|b| {
        b["status"] == json!("blocked") && matches!(b["type"].as_str(), Some("retrieval" | "user"))
    });
    let blocked_training =
        tokens_where(&|b| b["status"] == json!("blocked") && b["type"] == json!("training"));
    push(
        &mut checks,
        "ai_bot_access",
        "AGENT_AI_BOTS_BLOCKED",
        "discoverability",
        "Answer and user-fetch AI bots are not blocked",
        true,
        match robots_text {
            None => (Status::Na, json!({"reason": "robots.txt unavailable"})),
            Some(_) => found(
                blocked_live.is_empty(),
                json!({"blocked_retrieval_or_user": blocked_live, "blocked_training": blocked_training}),
            ),
        },
    );
    let links = parse_link_header(&home.header_list("link"));
    let agent_rels: Vec<Json> = links
        .iter()
        .filter(|(_, rel, kind)| {
            [
                "api-catalog",
                "ai-catalog",
                "ard",
                "describedby",
                "service-desc",
                "service-doc",
            ]
            .contains(&rel.as_str())
                || (rel == "alternate" && kind.contains("markdown"))
        })
        .map(|(target, rel, kind)| json!({"rel": rel, "type": kind, "target": target}))
        .collect();
    push(
        &mut checks,
        "link_headers",
        "AGENT_LINK_HEADERS_MISSING",
        "discoverability",
        "Link response headers advertise agent resources (RFC 8288)",
        true,
        found(
            !agent_rels.is_empty(),
            json!({"links": agent_rels, "link_headers_seen": links.len()}),
        ),
    );

    // Content.
    let negotiated = site.get(&page_url, Some("text/markdown, text/html;q=0.5"));
    let negotiation_ok = negotiated.as_ref().is_some_and(is_markdown);
    let vary = negotiated
        .as_ref()
        .and_then(|r| r.header("vary"))
        .unwrap_or_default()
        .to_owned();
    push(
        &mut checks,
        "markdown_negotiation",
        "AGENT_MARKDOWN_NEGOTIATION_MISSING",
        "content",
        "Accept: text/markdown returns markdown",
        true,
        found(
            negotiation_ok,
            json!({
                "status_code": negotiated.as_ref().map(|r| r.status_code),
                "content_type": negotiated.as_ref().and_then(|r| r.header("content-type")),
                "x_markdown_tokens": negotiated.as_ref().and_then(|r| r.header("x-markdown-tokens")),
            }),
        ),
    );
    push(
        &mut checks,
        "markdown_vary",
        "AGENT_MARKDOWN_VARY_MISSING",
        "content",
        "Negotiated responses send Vary: Accept",
        false,
        if negotiation_ok {
            found(
                vary.to_ascii_lowercase().contains("accept"),
                json!({"vary": vary}),
            )
        } else {
            (Status::Na, json!({"reason": "no markdown negotiation"}))
        },
    );
    let trimmed = path.trim_end_matches('/');
    let mut candidates = vec![site.at("/index.md")];
    if !trimmed.is_empty() {
        candidates.insert(0, site.at(&format!("{trimmed}.md")));
        candidates.insert(1, site.at(&format!("{trimmed}/index.md")));
    }
    let md_url = candidates.iter().find(|u| {
        site.get(u, None).is_some_and(|r| {
            r.status_code == 200
                && !looks_like_html(&r)
                && r.header("content-type").is_some_and(|t| {
                    let t = t.to_ascii_lowercase();
                    t.contains("markdown") || t.contains("text/plain")
                })
        })
    });
    push(
        &mut checks,
        "markdown_url",
        "AGENT_MARKDOWN_URL_MISSING",
        "content",
        "A .md or /index.md URL serves the page as markdown",
        true,
        found(
            md_url.is_some(),
            json!({"url": md_url, "tried": candidates}),
        ),
    );
    let alt_sel = scraper::Selector::parse("link[rel~=alternate]").ok();
    let alternate = alt_sel
        .as_ref()
        .and_then(|sel| {
            document.select(sel).find(|e| {
                e.value()
                    .attr("type")
                    .is_some_and(|t| t.to_ascii_lowercase().contains("markdown"))
            })
        })
        .and_then(|e| e.value().attr("href").map(str::to_owned))
        .or_else(|| {
            links
                .iter()
                .find(|(_, rel, kind)| rel == "alternate" && kind.contains("markdown"))
                .map(|(target, _, _)| target.clone())
        });
    push(
        &mut checks,
        "markdown_alternate_link",
        "AGENT_MARKDOWN_ALTERNATE_LINK_MISSING",
        "content",
        "Page links its markdown twin (rel=alternate type=text/markdown)",
        true,
        found(alternate.is_some(), json!({"href": alternate})),
    );
    let llms = check_llms_txt_with(client, &site.origin, brand);
    let llms_exists = llms["exists"] == json!(true);
    push(
        &mut checks,
        "llms_txt",
        "AGENT_LLMS_TXT_MISSING",
        "content",
        "llms.txt exists and is usable",
        true,
        if llms["ok"] == json!(false) {
            (Status::Na, json!({"reason": llms["error"]}))
        } else {
            found(
                llms_exists && llms["score"].as_f64().unwrap_or(0.0) >= 4.0,
                json!({"exists": llms_exists, "score": llms["score"], "grade": llms["grade"]}),
            )
        },
    );
    let full = site.get(&site.at("/llms-full.txt"), None);
    push(
        &mut checks,
        "llms_full_txt",
        "AGENT_LLMS_FULL_TXT_MISSING",
        "content",
        "llms-full.txt exists",
        false,
        found(
            full.as_ref()
                .is_some_and(|r| r.status_code == 200 && !looks_like_html(r)),
            json!({"status_code": full.as_ref().map(|r| r.status_code)}),
        ),
    );
    let section = trimmed
        .trim_start_matches('/')
        .split('/')
        .next()
        .unwrap_or_default()
        .to_owned();
    push(
        &mut checks,
        "section_llms_txt",
        "AGENT_SECTION_LLMS_TXT_MISSING",
        "content",
        "Section llms.txt exists for the page's section",
        false,
        if section.is_empty() {
            (Status::Na, json!({"reason": "the URL has no section path"}))
        } else {
            let s = site.get(&site.at(&format!("/{section}/llms.txt")), None);
            found(
                s.as_ref()
                    .is_some_and(|r| r.status_code == 200 && !looks_like_html(r)),
                json!({"path": format!("/{section}/llms.txt")}),
            )
        },
    );
    let meta_sel = scraper::Selector::parse("meta[name]").ok();
    let agent_meta: Vec<String> = meta_sel
        .as_ref()
        .map(|sel| {
            document
                .select(sel)
                .filter_map(|e| e.value().attr("name"))
                .filter(|n| n.to_ascii_lowercase().starts_with("agent:"))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let front_matter = negotiated
        .as_ref()
        .is_some_and(|r| r.text().starts_with("---"));
    push(
        &mut checks,
        "agent_meta",
        "AGENT_META_TAGS_MISSING",
        "content",
        "agent:* meta tags or markdown front matter",
        false,
        found(
            !agent_meta.is_empty() || front_matter,
            json!({"meta_names": agent_meta, "markdown_front_matter": front_matter}),
        ),
    );

    // Bot access control.
    let signal_re = Regex::new(r"(?im)^\s*content-(?:signal|usage)\s*:\s*(.+?)\s*$").ok();
    let signal_line = robots_text.as_deref().and_then(|t| {
        signal_re
            .as_ref()
            .and_then(|re| re.captures(t))
            .map(|c| c[1].to_owned())
    });
    let signals: Map<String, Json> = signal_line
        .as_deref()
        .unwrap_or_default()
        .split(',')
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| {
            (
                k.trim().to_ascii_lowercase(),
                json!(v.trim().to_ascii_lowercase()),
            )
        })
        .collect();
    push(
        &mut checks,
        "content_signal_robots",
        "AGENT_CONTENT_SIGNAL_ROBOTS_MISSING",
        "bot_access",
        "robots.txt declares Content-Signal or Content-Usage",
        true,
        match robots_text {
            None => (Status::Na, json!({"reason": "robots.txt unavailable"})),
            Some(_) => found(!signals.is_empty(), json!({"signals": signals})),
        },
    );
    push(
        &mut checks,
        "content_signal_header",
        "AGENT_CONTENT_SIGNAL_HEADER_MISSING",
        "bot_access",
        "Responses carry a Content-Signal header",
        false,
        found(
            home.header("content-signal").is_some(),
            json!({"content_signal": home.header("content-signal")}),
        ),
    );
    let bot_auth = site.get(
        &site.at("/.well-known/http-message-signatures-directory"),
        None,
    );
    push(
        &mut checks,
        "web_bot_auth",
        "AGENT_WEB_BOT_AUTH_MISSING",
        "bot_access",
        "Web Bot Auth key directory is published (informational)",
        false,
        found(
            bot_auth
                .as_ref()
                .is_some_and(|r| r.status_code == 200 && !looks_like_html(r)),
            json!({"path": "/.well-known/http-message-signatures-directory"}),
        ),
    );

    // Capabilities.
    let (catalog_verdict, ai_catalog) = surface::ai_catalog(&site);
    push(
        &mut checks,
        "ai_catalog",
        "AGENT_AI_CATALOG_INVALID",
        "capabilities",
        "AI catalog lists the site's agent resources",
        false,
        catalog_verdict,
    );
    let card = surface::mcp_card(&site, ai_catalog.as_ref());
    push(
        &mut checks,
        "mcp_server_card",
        "AGENT_MCP_SERVER_CARD_MISSING",
        "capabilities",
        "MCP server card is published",
        true,
        found(
            card.is_some(),
            json!({"path": card.as_ref().map(|c| c.0.as_str()),
            "legacy_path": card.as_ref().map(|c| c.1),
            "name": card.as_ref().and_then(|c| c.2["name"].as_str().or(c.2["serverInfo"]["name"].as_str()))}),
        ),
    );
    let endpoint = card.as_ref().and_then(|c| first_http_url(&c.2)).map(|e| {
        if e.starts_with('/') {
            site.at(&e)
        } else {
            e
        }
    });
    push(
        &mut checks,
        "mcp_live",
        "AGENT_MCP_ENDPOINT_FAILS",
        "capabilities",
        "The declared MCP endpoint answers initialize and tools/list",
        false,
        match (&endpoint, probe_live_mcp) {
            (Some(e), true) => probe_mcp(client, e),
            (Some(e), false) => (
                Status::Na,
                json!({"endpoint": e, "reason": "live probe disabled"}),
            ),
            (None, _) => (Status::Na, json!({"reason": "no MCP endpoint declared"})),
        },
    );
    let catalog = site
        .get(
            &site.at("/.well-known/api-catalog"),
            Some("application/linkset+json"),
        )
        .filter(|r| r.status_code == 200)
        .and_then(|r| r.json().ok().filter(|b: &Json| b.get("linkset").is_some()));
    push(
        &mut checks,
        "api_catalog",
        "AGENT_API_CATALOG_MISSING",
        "capabilities",
        "API catalog is published (RFC 9727)",
        true,
        found(
            catalog.is_some(),
            json!({"entries": catalog.as_ref().and_then(|c| c["linkset"].as_array().map(Vec::len))}),
        ),
    );
    let skills = site.json_at("/.well-known/agent-skills/index.json");
    push(
        &mut checks,
        "agent_skills",
        "AGENT_SKILLS_INDEX_MISSING",
        "capabilities",
        "Agent skills index is published",
        true,
        found(
            skills.is_some(),
            json!({"skills": skills.as_ref().and_then(|s| s.1["skills"].as_array().map(Vec::len))}),
        ),
    );
    let oauth = [
        "/.well-known/oauth-authorization-server",
        "/.well-known/oauth-protected-resource",
        "/.well-known/openid-configuration",
    ]
    .iter()
    .find(|p| site.json_at(p).is_some());
    let foreign_endpoint = endpoint
        .as_deref()
        .is_some_and(|e| !e.starts_with(&site.origin));
    let needs_oauth = (card.is_some() && !foreign_endpoint) || catalog.is_some();
    push(
        &mut checks,
        "oauth_discovery",
        "AGENT_OAUTH_DISCOVERY_MISSING",
        "capabilities",
        "OAuth discovery metadata (RFC 8414 / RFC 9728)",
        false,
        match (oauth, needs_oauth) {
            (Some(p), _) => (Status::Pass, json!({"path": p})),
            (None, true) => (
                Status::Fail,
                json!({"reason": "an MCP card or API catalog is published without OAuth metadata"}),
            ),
            (None, false) => (
                Status::Na,
                json!({"reason": "no declared API or MCP surface"}),
            ),
        },
    );
    push(
        &mut checks,
        "auth_md",
        "AGENT_AUTH_MD_INVALID",
        "capabilities",
        "auth.md tells an agent how to sign in",
        false,
        surface::auth_md(&site),
    );
    let a2a = surface::a2a_card(&site);
    let has_endpoint = card.is_some() || a2a.0 == Status::Pass;
    push(
        &mut checks,
        "a2a_agent_card",
        "AGENT_A2A_CARD_INVALID",
        "capabilities",
        "A2A agent card is published and complete",
        false,
        a2a,
    );
    push(
        &mut checks,
        "dns_agent_records",
        "AGENT_DNS_RECORDS_MISSING",
        "capabilities",
        "DNS points agents to the site's endpoints",
        false,
        surface::dns(
            client,
            parts.netloc.split(':').next().unwrap_or_default(),
            has_endpoint,
        ),
    );
    let search_url = site.at("/.well-known/search?q=test");
    let search = site
        .get(&search_url, Some("application/json"))
        .filter(|r| r.status_code == 200 && !looks_like_html(r));
    let query_status = client
        .request("QUERY", &search_url, &[], &[])
        .ok()
        .map(|r| r.status_code);
    push(
        &mut checks,
        "search_endpoint",
        "AGENT_SEARCH_ENDPOINT_MISSING",
        "capabilities",
        "Search endpoint at /.well-known/search (GET or QUERY)",
        false,
        found(
            search.is_some() || query_status.is_some_and(|s| (200..300).contains(&s)),
            json!({"get": search.is_some(), "query_status": query_status}),
        ),
    );
    let webmcp = Regex::new(
        r"(?:navigator|document)\.modelContext|\btoolManager\b|registerTool\s*\(|\btoolname\s*=",
    )
    .ok()
    .is_some_and(|re| re.is_match(&html));
    push(
        &mut checks,
        "webmcp",
        "AGENT_WEBMCP_HINTS_MISSING",
        "capabilities",
        "Page exposes WebMCP tools",
        false,
        found(webmcp, json!({"detected": webmcp})),
    );
    let shop = surface::shop_signals(&html, &document);
    let sampled = surface::sample(&site, &sitemaps, pages);
    push(
        &mut checks,
        "product_data",
        "AGENT_PRODUCT_DATA_INCOMPLETE",
        "content",
        "A product page states name, price and availability in JSON-LD",
        false,
        surface::catalogue(&site, &page_url, &html, &document, &shop, &sampled),
    );
    push(
        &mut checks,
        "commerce",
        "AGENT_COMMERCE_SIGNALS",
        "capabilities",
        "An agent can pay: UCP, ACP, MPP or x402 (informational)",
        false,
        surface::payments(&site, &shop),
    );
    push(
        &mut checks,
        "markdown_pages",
        "AGENT_MARKDOWN_PAGES_MISSING",
        "content",
        "Pages sampled from the sitemap return markdown too",
        false,
        surface::pages(&site, &sampled, negotiation_ok),
    );

    // Server level.
    let encoded = site
        .client
        .get(
            &page_url,
            &[("accept-encoding".to_owned(), "gzip, br, zstd".to_owned())],
            &[],
        )
        .ok();
    let encoding = encoded
        .as_ref()
        .and_then(|r| r.header("content-encoding"))
        .map(str::to_owned);
    push(
        &mut checks,
        "compression",
        "AGENT_SERVER_COMPRESSION_MISSING",
        "server",
        "HTML responses are compressed",
        false,
        if encoded.as_ref().is_some_and(|r| r.content.len() < 1024) && encoding.is_none() {
            (Status::Na, json!({"reason": "body under 1 KiB"}))
        } else {
            found(encoding.is_some(), json!({"content_encoding": encoding}))
        },
    );
    let cache = home.header("cache-control");
    push(
        &mut checks,
        "caching",
        "AGENT_SERVER_CACHING_MISSING",
        "server",
        "Caching headers are present (Cache-Control, ETag or Last-Modified)",
        false,
        found(
            cache.is_some()
                || home.header("etag").is_some()
                || home.header("last-modified").is_some(),
            json!({"cache_control": cache, "etag": home.header("etag").is_some()}),
        ),
    );
    let h2 = home.http_version.starts_with("HTTP/2")
        || home.http_version.starts_with("HTTP/3")
        || home.header("alt-svc").is_some_and(|v| v.contains("h3"));
    push(
        &mut checks,
        "http2",
        "AGENT_SERVER_HTTP2_MISSING",
        "server",
        "HTTP/2 or HTTP/3 is served",
        false,
        found(
            h2,
            json!({"http_version": home.http_version, "alt_svc": home.header("alt-svc")}),
        ),
    );
    let https = home.url.starts_with("https://");
    push(
        &mut checks,
        "tls",
        "AGENT_SERVER_TLS_WEAK",
        "server",
        "HTTPS with HSTS",
        false,
        found(
            https && home.header("strict-transport-security").is_some(),
            json!({"final_url": home.url, "hsts": home.header("strict-transport-security")}),
        ),
    );
    let security = check_security_with(client, &page_url, false);
    let sec_score = security["score"].as_u64();
    push(
        &mut checks,
        "security_headers",
        "AGENT_SERVER_SECURITY_HEADERS_WEAK",
        "server",
        "Security headers reach grade C or better",
        false,
        match sec_score {
            None => (Status::Na, json!({"reason": security["error"]})),
            Some(score) => found(
                score >= 60,
                json!({"score": score, "grade": security["grade"],
                "missing": security["headers_missing"].as_array().map(|m| m.iter().filter_map(|h| h["header"].as_str()).collect::<Vec<_>>())}),
            ),
        },
    );

    report(&page_url, &site.origin, checks)
}

fn percent(passed: usize, failed: usize) -> Json {
    match passed + failed {
        0 => Json::Null,
        n => json!(((passed as f64 / n as f64) * 1000.0).round() / 10.0),
    }
}

fn grade(score: &Json) -> Json {
    let Some(score) = score.as_f64() else {
        return Json::Null;
    };
    json!(match score {
        s if s >= 85.0 => "A",
        s if s >= 70.0 => "B",
        s if s >= 50.0 => "C",
        s if s >= 30.0 => "D",
        _ => "F",
    })
}

fn report(url: &str, origin: &str, checks: Vec<Check>) -> Json {
    let mut findings = Vec::new();
    let mut rows = Vec::new();
    let mut dimensions = Map::new();
    for dimension in DIMENSIONS.iter().chain(["server"].iter()) {
        let (mut passed, mut failed, mut na) = (0, 0, 0);
        let mut keys = BTreeSet::new();
        for c in checks.iter().filter(|c| c.dimension == *dimension) {
            keys.insert(c.key);
            match (c.status, c.scored) {
                (Status::Na, _) => na += 1,
                (Status::Pass, true) => passed += 1,
                (Status::Fail, true) => failed += 1,
                _ => {}
            }
        }
        // `server` has no scored checks of its own: its basics count as one family.
        if *dimension == "server" {
            passed = checks
                .iter()
                .filter(|c| c.dimension == "server" && c.status == Status::Pass)
                .count();
            failed = checks
                .iter()
                .filter(|c| c.dimension == "server" && c.status == Status::Fail)
                .count();
        }
        let score = percent(passed, failed);
        dimensions.insert((*dimension).to_owned(), json!({
            "score": score, "grade": grade(&score), "passed": passed, "failed": failed, "na": na,
            "checks": keys,
        }));
    }
    let (mut passed, mut failed) = (0, 0);
    for c in checks
        .iter()
        .filter(|c| c.scored && c.dimension != "server")
    {
        match c.status {
            Status::Pass => passed += 1,
            Status::Fail => failed += 1,
            Status::Na => {}
        }
    }
    for c in &checks {
        let meta = check_registry::agent_meta(c.finding);
        let fix = meta.and_then(|m| m.fix.clone());
        rows.push(json!({
            "id": c.key, "dimension": c.dimension, "title": c.title, "status": c.status.as_str(),
            "scored": c.scored, "evidence": c.evidence, "finding": c.finding, "fix": fix,
        }));
        if c.status == Status::Fail {
            findings.push(json!({
                "check": c.finding,
                "severity": meta.map(|m| m.severity.as_str()).unwrap_or("notice"),
                "message": meta.map(|m| m.message.clone()).unwrap_or_else(|| c.title.to_owned()),
                "fix": fix, "scored": c.scored,
            }));
        }
    }
    let score = percent(passed, failed);
    json!({
        "ok": true, "url": url, "origin": origin, "level": surface::level(&checks),
        "score": score, "grade": grade(&score), "passed": passed, "failed": failed,
        "dimensions": dimensions, "inventory": surface::inventory(&checks),
        "checks": rows, "findings": findings,
        "commerce_note": "payment protocols are informational and never scored",
    })
}

/// Live entry: `headers` (for example staging basic auth from the crawl config)
/// go to the site's own host only.
pub fn check_agent_readiness(
    url: &str,
    brand: Option<&str>,
    headers: Vec<(String, String)>,
    probe_live_mcp: bool,
    pages: usize,
    timeout: f64,
) -> Json {
    let Ok((client, _)) = http_client(timeout) else {
        return json!({"ok": false, "url": url, "error": "HTTP client unavailable"});
    };
    let host = url::Url::parse(&normalize_url(url))
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned));
    if headers.is_empty() {
        check_agent_readiness_with(&client, url, brand, probe_live_mcp, pages)
    } else {
        let wrapped = HostHeaders::new(&client, host.as_deref().unwrap_or_default(), headers);
        check_agent_readiness_with(&wrapped, url, brand, probe_live_mcp, pages)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    type Route = dyn Fn(
        &str,
        &str,
        &[(String, String)],
    ) -> Option<(u16, Vec<(&'static str, &'static str)>, String)>;

    struct Fixture(Box<Route>);

    impl ReconClient for Fixture {
        fn get(
            &self,
            url: &str,
            h: &[(String, String)],
            _: &[(String, String)],
        ) -> Result<Response, FetchError> {
            self.request("GET", url, h, &[])
        }
        fn request(
            &self,
            m: &str,
            url: &str,
            h: &[(String, String)],
            _: &[(String, String)],
        ) -> Result<Response, FetchError> {
            let (status, headers, body) = (self.0)(m, url, h).unwrap_or((
                404,
                vec![("content-type", "text/html")],
                "<html>nope</html>".into(),
            ));
            Ok(Response {
                status_code: status,
                url: url.to_owned(),
                headers: headers
                    .into_iter()
                    .map(|(k, v)| (k.to_owned(), v.to_owned()))
                    .collect(),
                content: body.into_bytes(),
                cookies: Vec::new(),
                http_version: "HTTP/2".into(),
                elapsed: Duration::ZERO,
            })
        }
        fn post_json(
            &self,
            url: &str,
            h: &[(String, String)],
            body: &str,
        ) -> Result<Response, FetchError> {
            let method = if body.contains("tools/list") {
                "POST-LIST"
            } else {
                "POST-INIT"
            };
            self.request(method, url, h, &[])
        }
    }

    fn wants_markdown(h: &[(String, String)]) -> bool {
        h.iter()
            .any(|(k, v)| k == "accept" && v.starts_with("text/markdown"))
    }

    fn ready_site() -> Fixture {
        Fixture(Box::new(|m, url, h| {
            let path = url.trim_start_matches("https://site.test");
            let json = vec![("content-type", "application/json")];
            Some(match (m, path) {
                ("GET", "/robots.txt") => (200, vec![("content-type", "text/plain")],
                    "User-agent: *\nContent-Signal: ai-train=no, search=yes, ai-input=yes\nAllow: /\n\nUser-agent: GPTBot\nDisallow: /\n\nUser-agent: ClaudeBot\nAllow: /\n\nSitemap: https://site.test/sitemap.xml\n".into()),
                ("GET", "/llms.txt") => (200, vec![("content-type", "text/plain")],
                    "# Site Platform\n\n> Site is a platform.\n\n## Product\n- [Pricing](https://site.test/pricing): plans\n- [Product](https://site.test/p): the product\n\n## Docs\n- [Docs](https://site.test/docs): API guide\n\n## Cases\n- [Customer cases](https://site.test/cases): proof\n".into()),
                ("GET", "/index.md") => (200, vec![("content-type", "text/markdown")], "---\ntitle: x\n---\n# Site".into()),
                ("GET", "/.well-known/mcp.json") => (200, json, r#"{"name":"site","endpoint":"https://site.test/mcp"}"#.into()),
                ("POST-INIT", "/mcp") => (200, vec![("content-type", "application/json"), ("mcp-session-id", "s1")],
                    r#"{"jsonrpc":"2.0","id":1,"result":{"serverInfo":{"name":"site-mcp"}}}"#.into()),
                ("POST-LIST", "/mcp") => (200, vec![("content-type", "text/event-stream")],
                    "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[{\"name\":\"search\"}]}}\n\n".into()),
                ("GET", "/.well-known/api-catalog") => (200, vec![("content-type", "application/linkset+json")], r#"{"linkset":[{"anchor":"https://site.test/api"}]}"#.into()),
                ("GET", "/" | "") if wants_markdown(h) => (200, vec![("content-type", "text/markdown; charset=utf-8"), ("vary", "Accept"), ("x-markdown-tokens", "120")], "# Site\n".into()),
                ("GET", "/" | "") => (200, vec![
                    ("content-type", "text/html"),
                    ("link", "</.well-known/api-catalog>; rel=\"api-catalog\", </index.md>; rel=\"alternate\"; type=\"text/markdown\""),
                    ("content-signal", "ai-train=no"), ("cache-control", "max-age=60"),
                    ("content-encoding", "gzip"), ("strict-transport-security", "max-age=1"),
                ], format!("<html><head><link rel=\"alternate\" type=\"text/markdown\" href=\"/index.md\"><meta name=\"agent:summary\" content=\"x\"></head><body>{}</body></html>", "x".repeat(2000))),
                _ => return None,
            })
        }))
    }

    fn status_of(report: &Json, id: &str) -> String {
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == id)
            .unwrap_or_else(|| panic!("no check {id}"))["status"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    #[test]
    fn ready_site_passes_the_agent_checks_with_evidence() {
        let report =
            check_agent_readiness_with(&ready_site(), "https://site.test/", Some("Site"), true, 3);
        assert_eq!(report["ok"], json!(true));
        for id in [
            "robots_txt",
            "sitemap_declared",
            "ai_bot_rules",
            "ai_bot_access",
            "link_headers",
            "markdown_negotiation",
            "markdown_vary",
            "markdown_url",
            "markdown_alternate_link",
            "llms_txt",
            "content_signal_robots",
            "content_signal_header",
            "mcp_server_card",
            "mcp_live",
            "api_catalog",
            "agent_meta",
        ] {
            assert_eq!(status_of(&report, id), "pass", "{id}: {}", report["checks"]);
        }
        let live = report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == "mcp_live")
            .unwrap();
        assert_eq!(live["evidence"]["tool_names"], json!(["search"]));
        assert_eq!(status_of(&report, "agent_skills"), "fail");
        assert_eq!(
            status_of(&report, "oauth_discovery"),
            "fail",
            "a published MCP card needs OAuth metadata"
        );
        assert!(report["score"].as_f64().unwrap() > 80.0);
        // GPTBot is a blocked training bot: a policy, not a failure.
        assert_eq!(
            report["checks"][3]["evidence"]["blocked_training"],
            json!(["GPTBot"])
        );
    }

    #[test]
    fn bare_site_fails_with_registry_hints_and_marks_na_honestly() {
        let bare = Fixture(Box::new(|_, url, _| {
            url.ends_with("site.test/").then(|| {
                (
                    200,
                    vec![("content-type", "text/html")],
                    "<html><body>hi</body></html>".into(),
                )
            })
        }));
        let report = check_agent_readiness_with(&bare, "https://site.test/", None, true, 3);
        assert_eq!(status_of(&report, "robots_txt"), "fail");
        assert_eq!(status_of(&report, "sitemap_declared"), "na");
        assert_eq!(status_of(&report, "mcp_live"), "na");
        assert_eq!(status_of(&report, "llms_txt"), "fail");
        let finding = report["findings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["check"] == "AGENT_LLMS_TXT_MISSING")
            .unwrap();
        assert!(finding["fix"].as_str().unwrap().contains("llms.txt"));
        assert!(report["score"].as_f64().unwrap() < 20.0);
        for dim in [
            "discoverability",
            "content",
            "bot_access",
            "capabilities",
            "server",
        ] {
            assert!(report["dimensions"][dim].is_object(), "{dim}");
        }
    }

    #[test]
    fn blocked_answer_bots_fail_access() {
        let site = Fixture(Box::new(|_, url, _| {
            if url.ends_with("/robots.txt") {
                Some((
                    200,
                    vec![("content-type", "text/plain")],
                    "User-agent: OAI-SearchBot\nDisallow: /\n".into(),
                ))
            } else {
                url.ends_with("site.test/").then(|| {
                    (
                        200,
                        vec![("content-type", "text/html")],
                        "<html></html>".into(),
                    )
                })
            }
        }));
        let report = check_agent_readiness_with(&site, "https://site.test/", None, false, 3);
        assert_eq!(status_of(&report, "ai_bot_access"), "fail");
        assert_eq!(status_of(&report, "mcp_live"), "na");
    }

    #[test]
    fn host_headers_reach_only_the_site_host_and_stop_at_foreign_redirects() {
        use std::sync::Mutex;
        struct Spy(Mutex<Vec<(String, bool)>>);
        impl ReconClient for Spy {
            fn get(
                &self,
                url: &str,
                h: &[(String, String)],
                _: &[(String, String)],
            ) -> Result<Response, FetchError> {
                self.request_single("GET", url, h)
            }
            fn request_single(
                &self,
                _m: &str,
                url: &str,
                h: &[(String, String)],
            ) -> Result<Response, FetchError> {
                self.0
                    .lock()
                    .unwrap()
                    .push((url.to_owned(), h.iter().any(|(k, _)| k == "authorization")));
                let headers = if url.contains("staging.test") {
                    vec![("location".to_owned(), "https://other.test/".to_owned())]
                } else {
                    Vec::new()
                };
                Ok(Response {
                    status_code: if headers.is_empty() { 200 } else { 302 },
                    url: url.to_owned(),
                    headers,
                    content: Vec::new(),
                    cookies: Vec::new(),
                    http_version: "HTTP/2".into(),
                    elapsed: Duration::ZERO,
                })
            }
        }
        let spy = Spy(Mutex::new(Vec::new()));
        let wrapped = HostHeaders::new(
            &spy,
            "staging.test",
            vec![("authorization".into(), "Basic eA==".into())],
        );
        let response = wrapped.get("https://staging.test/", &[], &[]).unwrap();
        assert_eq!(
            response.status_code, 302,
            "a foreign redirect is returned, not followed"
        );
        assert_eq!(
            *spy.0.lock().unwrap(),
            vec![("https://staging.test/".to_owned(), true)]
        );
    }

    #[test]
    fn link_header_parser_reads_rel_and_type() {
        let links = parse_link_header(&[
            "</a>; rel=\"api-catalog\", </b.md>; rel=\"alternate\"; type=\"text/markdown\"",
        ]);
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].1, "api-catalog");
        assert_eq!(links[1].2, "text/markdown");
    }
}
