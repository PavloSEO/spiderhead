//! What a site offers an agent beyond the page itself: agent DNS records,
//! discovery documents, a readable product catalogue, payment protocols, a
//! sample of pages from the sitemap, and the readiness level.

use std::collections::BTreeSet;

use regex::Regex;
use serde_json::{json, Value as Json};

use super::{found, is_markdown, looks_like_html, Check, Site, Status};
use crate::net_client::{ReconClient, DOH_ENDPOINTS};

/// DNS names an agent looks up: `(prefix, record type, IANA type number, what it points to)`.
const DNS_NAMES: [(&str, &str, u64, &str); 5] = [
    ("_index._agents", "SVCB", 64, "index of agents (DNS-AID)"),
    ("_mcp._agents", "SVCB", 64, "MCP server (DNS-AID)"),
    ("_a2a._agents", "SVCB", 64, "A2A agent (DNS-AID)"),
    ("_catalog._agents", "TXT", 16, "AI catalog"),
    ("_search._agents", "SRV", 33, "agent search"),
];
const A2A_FIELDS: [&str; 6] = [
    "name",
    "version",
    "description",
    "supportedInterfaces",
    "capabilities",
    "skills",
];
/// Sitemap files read while sampling: an index and one child.
const SITEMAP_HOPS: usize = 2;

fn empty(value: &Json) -> bool {
    match value {
        Json::Null => true,
        Json::String(s) => s.trim().is_empty(),
        Json::Array(a) => a.is_empty(),
        _ => false,
    }
}

fn missing<'a>(document: &Json, fields: &[&'a str]) -> Vec<&'a str> {
    fields
        .iter()
        .filter(|f| empty(&document[**f]))
        .copied()
        .collect()
}

fn absent(path: &str) -> (Status, Json) {
    (
        Status::Na,
        json!({"present": false, "path": path, "reason": "not published; optional"}),
    )
}

/// Records of one name, or `None` when no resolver answered.
fn dns_query(client: &dyn ReconClient, name: &str, kind: &str, code: u64) -> Option<Vec<String>> {
    let headers = [("Accept".to_owned(), "application/dns-json".to_owned())];
    let params = [
        ("name".to_owned(), name.to_owned()),
        ("type".to_owned(), kind.to_owned()),
    ];
    for endpoint in DOH_ENDPOINTS {
        let Ok(response) = client.get(endpoint, &headers, &params) else {
            continue;
        };
        let Ok(body) = response.json() else { continue };
        // 0 is an answer, 3 is "no such name"; anything else is a resolver failure.
        if response.status_code != 200 || !matches!(body["Status"].as_u64(), Some(0 | 3)) {
            continue;
        }
        return Some(
            body["Answer"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|a| a["type"].as_u64() == Some(code))
                .filter_map(|a| a["data"].as_str().map(str::to_owned))
                .collect(),
        );
    }
    None
}

/// Agent records in DNS. Their absence is a gap only for a site that runs an
/// agent endpoint worth pointing at.
pub(super) fn dns(client: &dyn ReconClient, host: &str, has_endpoint: bool) -> (Status, Json) {
    let domain = host.strip_prefix("www.").unwrap_or(host);
    let mut rows = Vec::new();
    let (mut present, mut measured) = (false, false);
    for (prefix, kind, code, purpose) in DNS_NAMES {
        let name = format!("{prefix}.{domain}");
        let records = dns_query(client, &name, kind, code);
        measured |= records.is_some();
        present |= records.as_ref().is_some_and(|r| !r.is_empty());
        rows.push(json!({"name": name, "type": kind, "purpose": purpose,
            "present": records.as_ref().map(|r| !r.is_empty()), "records": records}));
    }
    let evidence = |reason: Option<&str>| json!({"records": rows, "reason": reason});
    match (measured, present, has_endpoint) {
        (false, _, _) => (Status::Na, evidence(Some("no DNS resolver answered"))),
        (_, true, _) => (Status::Pass, evidence(None)),
        (_, false, true) => (
            Status::Fail,
            evidence(Some(
                "an agent endpoint is published, but DNS does not point to it",
            )),
        ),
        (_, false, false) => (
            Status::Na,
            evidence(Some("no agent endpoint to point to; optional")),
        ),
    }
}

/// `/.well-known/ai-catalog.json` and the verdict on its entries.
pub(super) fn ai_catalog(site: &Site) -> ((Status, Json), Option<Json>) {
    let hit = ["/.well-known/ai-catalog.json", "/.well-known/ard.json"]
        .iter()
        .find_map(|p| site.json_at(p).map(|(_, body)| (*p, body)));
    let Some((path, body)) = hit else {
        return (absent("/.well-known/ai-catalog.json"), None);
    };
    let entries = body["entries"].as_array().cloned().unwrap_or_default();
    let broken: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, e)| {
            !missing(e, &["identifier", "type"]).is_empty() || empty(&e["url"]) == empty(&e["data"])
        })
        .map(|(i, _)| i)
        .collect();
    let verdict = found(
        !entries.is_empty() && broken.is_empty(),
        json!({"present": true, "path": path, "legacy_path": path.ends_with("ard.json"),
               "entries": entries.len(), "broken_entries": broken}),
    );
    (verdict, Some(body))
}

/// The MCP server card: the current place is `<mcp url>/server-card`, listed in
/// the AI catalog; the `.well-known` copies are older spellings still in use.
pub(super) fn mcp_card(site: &Site, catalog: Option<&Json>) -> Option<(String, bool, Json)> {
    let listed = catalog
        .and_then(|c| c["entries"].as_array())
        .into_iter()
        .flatten()
        .filter(|e| e["type"].as_str().is_some_and(|t| t.contains("mcp")))
        .filter_map(|e| e["url"].as_str())
        .find_map(|url| {
            let target = if url.starts_with('/') {
                site.at(url)
            } else {
                url.to_owned()
            };
            let response = site
                .get(&target, Some("application/mcp-server-card+json"))
                .filter(|r| r.status_code == 200)?;
            let body = response.json().ok().filter(Json::is_object)?;
            Some((url.to_owned(), false, body))
        });
    listed.or_else(|| {
        [
            ("/mcp/server-card", false),
            ("/.well-known/mcp.json", true),
            ("/.well-known/mcp/server-card.json", true),
        ]
        .iter()
        .find_map(|(p, legacy)| site.json_at(p).map(|(_, b)| ((*p).to_owned(), *legacy, b)))
    })
}

pub(super) fn a2a_card(site: &Site) -> (Status, Json) {
    let path = "/.well-known/agent-card.json";
    let Some((_, body)) = site.json_at(path) else {
        return absent(path);
    };
    let gaps = missing(&body, &A2A_FIELDS);
    found(
        gaps.is_empty(),
        json!({"present": true, "path": path, "name": body["name"], "missing": gaps}),
    )
}

pub(super) fn auth_md(site: &Site) -> (Status, Json) {
    let Some(text) = site
        .get(&site.at("/auth.md"), None)
        .filter(|r| r.status_code == 200 && !looks_like_html(r))
        .map(|r| r.text())
    else {
        return absent("/auth.md");
    };
    let title = text
        .lines()
        .find_map(|l| l.strip_prefix("# "))
        .map(str::trim);
    found(
        title.is_some_and(|t| t.to_ascii_lowercase().contains("auth.md")),
        json!({"present": true, "path": "/auth.md", "title": title}),
    )
}

/// Every JSON-LD object of a page, nested ones included.
fn json_ld(document: &scraper::Html) -> Vec<Json> {
    fn walk(value: &Json, out: &mut Vec<Json>) {
        match value {
            Json::Array(items) => items.iter().for_each(|v| walk(v, out)),
            Json::Object(map) => {
                if map.contains_key("@type") {
                    out.push(value.clone());
                }
                map.values().for_each(|v| walk(v, out));
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    if let Ok(selector) = scraper::Selector::parse(r#"script[type="application/ld+json"]"#) {
        for script in document.select(&selector) {
            if let Ok(value) = serde_json::from_str::<Json>(&script.text().collect::<String>()) {
                walk(&value, &mut out);
            }
        }
    }
    out
}

fn is_type(object: &Json, names: &[&str]) -> bool {
    match &object["@type"] {
        Json::String(s) => names.contains(&s.as_str()),
        Json::Array(a) => a
            .iter()
            .filter_map(Json::as_str)
            .any(|t| names.contains(&t)),
        _ => false,
    }
}

/// Reasons to treat the site as a shop; empty for any other site.
pub(super) fn shop_signals(html: &str, document: &scraper::Html) -> Vec<String> {
    let mut signals = BTreeSet::new();
    if json_ld(document).iter().any(|o| {
        is_type(
            o,
            &["Product", "ProductGroup", "OnlineStore", "OfferCatalog"],
        )
    }) {
        signals.insert("product or store JSON-LD".to_owned());
    }
    if let Ok(cart) =
        Regex::new(r#"(?i)href=["'][^"']*/(cart|basket|checkout|korzina)(?:[/?#.][^"']*)?["']"#)
    {
        if let Some(m) = cart.captures(html) {
            signals.insert(format!("link to {}", m[1].to_ascii_lowercase()));
        }
    }
    for (needle, name) in [
        ("cdn.shopify.com", "Shopify"),
        ("woocommerce", "WooCommerce"),
        ("catalog/view/theme", "OpenCart"),
    ] {
        if html.contains(needle) {
            signals.insert(name.to_owned());
        }
    }
    signals.into_iter().collect()
}

fn product_data(url: &str, document: &scraper::Html) -> Option<(Status, Json)> {
    let objects = json_ld(document);
    let product = objects
        .iter()
        .find(|o| is_type(o, &["Product", "ProductGroup"]))?;
    let offer = objects
        .iter()
        .find(|o| is_type(o, &["Offer", "AggregateOffer"]))
        .cloned()
        .unwrap_or(Json::Null);
    let price = [&offer["price"], &offer["lowPrice"]]
        .into_iter()
        .find(|p| !empty(p));
    let mut gaps = missing(product, &["name"]);
    if price.is_none() {
        gaps.push("price");
    }
    gaps.extend(missing(&offer, &["priceCurrency", "availability"]));
    Some(found(
        gaps.is_empty(),
        json!({"url": url, "name": product["name"], "price": price,
               "currency": offer["priceCurrency"], "availability": offer["availability"],
               "missing": gaps}),
    ))
}

/// Can an agent read name, price and availability of a product without rendering?
pub(super) fn catalogue(
    site: &Site,
    page_url: &str,
    html: &str,
    document: &scraper::Html,
    shop: &[String],
    sampled: &[String],
) -> (Status, Json) {
    if shop.is_empty() {
        return (
            Status::Na,
            json!({"reason": "no sign of a shop on the page"}),
        );
    }
    if let Some(verdict) = product_data(page_url, document) {
        return verdict;
    }
    let product_path = Regex::new(
        r#"(?i)^https?://[^/]+/(?:[^?#]*/)?(?:products?|item|goods|tovar)/[^/?#]+/?(?:[?#].*)?$"#,
    )
    .ok();
    let base = url::Url::parse(page_url).ok();
    let hrefs = Regex::new(r#"(?i)href=["']([^"'#]+)["']"#).ok();
    let linked = hrefs
        .iter()
        .flat_map(|re| re.captures_iter(html))
        .filter_map(|c| {
            base.as_ref()
                .and_then(|b| b.join(&c[1]).ok())
                .map(String::from)
        });
    let candidate = linked.chain(sampled.iter().cloned()).find(|u| {
        u.starts_with(&site.origin) && product_path.as_ref().is_some_and(|re| re.is_match(u))
    });
    let Some(url) = candidate else {
        return (
            Status::Na,
            json!({"shop": shop, "reason": "no product page found from this page; run the check on a product URL"}),
        );
    };
    match site.get(&url, Some("text/html")).filter(|r| r.status_code == 200) {
        None => (Status::Na, json!({"url": url, "reason": "the product page did not answer 200"})),
        Some(r) => product_data(&url, &scraper::Html::parse_document(&r.text())).unwrap_or((
            Status::Fail,
            json!({"url": url, "missing": ["Product JSON-LD"], "reason": "an agent must guess price and stock from the markup"}),
        )),
    }
}

/// Payment protocols, each with the reason it does not count when it is broken.
pub(super) fn payments(site: &Site, shop: &[String]) -> (Status, Json) {
    let document = |path: &str| site.json_at(path).map(|(_, b)| b);
    let row = |name: &str, path: &str, present: bool, gaps: Vec<&str>| {
        json!({"protocol": name, "path": path, "present": present,
               "valid": present && gaps.is_empty(), "missing": gaps})
    };
    let mut rows = Vec::new();
    let ucp = document("/.well-known/ucp");
    rows.push(row(
        "ucp",
        "/.well-known/ucp",
        ucp.is_some(),
        ucp.as_ref()
            .map(|b| missing(&b["ucp"], &["version", "services", "payment_handlers"]))
            .unwrap_or_default(),
    ));
    let acp = document("/.well-known/acp.json");
    rows.push(row(
        "acp",
        "/.well-known/acp.json",
        acp.is_some(),
        acp.as_ref()
            .map(|b| {
                let mut gaps = missing(b, &["api_base_url", "transports"]);
                if b["protocol"]["name"] != json!("acp") {
                    gaps.push("protocol.name");
                }
                if empty(&b["protocol"]["version"]) {
                    gaps.push("protocol.version");
                }
                if empty(&b["capabilities"]["services"]) {
                    gaps.push("capabilities.services");
                }
                gaps
            })
            .unwrap_or_default(),
    ));
    let mpp = document("/openapi.json").is_some_and(|b| b.to_string().contains("x-payment-info"));
    rows.push(row("mpp", "/openapi.json", mpp, Vec::new()));
    let x402 = site
        .get(&site.at("/.well-known/x402"), None)
        .is_some_and(|r| {
            (r.status_code == 200 && !looks_like_html(&r))
                || (r.status_code == 402 && r.header("payment-required").is_some())
        });
    rows.push(row("x402", "/.well-known/x402", x402, Vec::new()));
    let evidence = json!({"shop": shop, "protocols": rows,
        "note": "x402 normally answers 402 on a paid API route, which this check does not know"});
    let any = |key: &str| rows.iter().any(|r| r[key] == json!(true));
    match (any("present"), any("valid"), shop.is_empty()) {
        (_, true, _) => (Status::Pass, evidence),
        (true, false, _) | (_, _, false) => (Status::Fail, evidence),
        _ => (Status::Na, evidence),
    }
}

fn locations(xml: &str) -> Vec<String> {
    Regex::new(r"(?is)<loc>\s*(?:<!\[CDATA\[)?\s*([^<\]\s]+)")
        .ok()
        .iter()
        .flat_map(|re| re.captures_iter(xml))
        .map(|c| c[1].replace("&amp;", "&"))
        .collect()
}

/// Up to `limit` page addresses spread evenly over the site's own sitemap.
pub(super) fn sample(site: &Site, sitemaps: &[&str], limit: usize) -> Vec<String> {
    if limit == 0 {
        return Vec::new();
    }
    let mut next = sitemaps
        .first()
        .map_or_else(|| site.at("/sitemap.xml"), |s| (*s).to_owned());
    for _ in 0..SITEMAP_HOPS {
        let Some(xml) = site
            .get(&next, None)
            .filter(|r| r.status_code == 200)
            .map(|r| r.text())
        else {
            return Vec::new();
        };
        let urls = locations(&xml);
        if xml.contains("<sitemapindex") {
            match urls.into_iter().next() {
                Some(child) => next = child,
                None => return Vec::new(),
            }
            continue;
        }
        let own: Vec<String> = urls
            .into_iter()
            .filter(|u| u.starts_with(&format!("{}/", site.origin)))
            .collect();
        let step = own.len().div_ceil(limit).max(1);
        return own.into_iter().step_by(step).take(limit).collect();
    }
    Vec::new()
}

/// Fetch each sampled page as HTML and as markdown.
pub(super) fn pages(site: &Site, urls: &[String], home_has_markdown: bool) -> (Status, Json) {
    let mut rows = Vec::new();
    let mut without = 0;
    for url in urls {
        let html = site.get(url, Some("text/html"));
        let status = html.as_ref().map(|r| r.status_code);
        let types: BTreeSet<String> = html
            .as_ref()
            .map(|r| json_ld(&scraper::Html::parse_document(&r.text())))
            .unwrap_or_default()
            .iter()
            .filter_map(|o| o["@type"].as_str().map(str::to_owned))
            .collect();
        let markdown = site
            .get(url, Some("text/markdown, text/html;q=0.5"))
            .as_ref()
            .is_some_and(is_markdown);
        without += usize::from(status == Some(200) && !markdown);
        rows.push(
            json!({"url": url, "status_code": status, "markdown": markdown, "json_ld": types}),
        );
    }
    let evidence = json!({"sampled": rows.len(), "without_markdown": without, "pages": rows});
    if rows.is_empty() {
        return (
            Status::Na,
            json!({"sampled": 0, "reason": "no page addresses were read from the sitemap"}),
        );
    }
    if !home_has_markdown && without == rows.len() {
        // The page-level check already reports a site without markdown.
        return (Status::Na, evidence);
    }
    found(without == 0, evidence)
}

/// Readiness level 0-5, by the rule isitagentready.com publishes in its
/// `scan-site` skill (read 2026-12-25), and what the next level asks for.
pub(super) fn level(checks: &[Check]) -> Json {
    const NAMES: [&str; 6] = [
        "Not Ready",
        "Basic Web Presence",
        "Bot-Aware",
        "Agent-Readable",
        "Agent-Integrated",
        "Agent-Native",
    ];
    const INTEGRATIONS: [&str; 4] = [
        "mcp_server_card",
        "a2a_agent_card",
        "agent_skills",
        "api_catalog",
    ];
    let ok = |key: &str| {
        checks
            .iter()
            .any(|c| c.key == key && c.status == Status::Pass)
    };
    let auth = ok("oauth_discovery") || ok("auth_md");
    let all = INTEGRATIONS.iter().all(|k| ok(k));
    // (how many are needed, the candidates and whether each is there)
    let steps: [(usize, Vec<(&str, bool)>); 5] = [
        (
            2,
            ["robots_txt", "sitemap_declared", "link_headers"]
                .map(|k| (k, ok(k)))
                .to_vec(),
        ),
        (
            2,
            ["ai_bot_rules", "content_signal_robots"]
                .map(|k| (k, ok(k)))
                .to_vec(),
        ),
        (
            1,
            vec![("markdown_negotiation", ok("markdown_negotiation"))],
        ),
        (1, INTEGRATIONS.map(|k| (k, ok(k))).to_vec()),
        (
            2,
            vec![
                ("web_bot_auth", ok("web_bot_auth")),
                ("all_four_integrations", all),
                ("auth_metadata", auth),
            ],
        ),
    ];
    let reached = steps
        .iter()
        .take_while(|(need, have)| have.iter().filter(|(_, ok)| *ok).count() >= *need)
        .count();
    let next = steps.get(reached).map(|(need, have)| {
        let done = have.iter().filter(|(_, ok)| *ok).count();
        json!({"level": reached + 1, "name": NAMES[reached + 1], "still_needed": need - done,
               "choose_from": have.iter().filter(|(_, ok)| !ok).map(|(k, _)| *k).collect::<Vec<_>>()})
    });
    json!({"level": reached, "name": NAMES[reached], "next": next,
           "rule": "isitagentready.com scan-site skill, read 2026-12-25"})
}

/// One line per thing the check looked for: is it there, is it not, or is it unknown.
pub(super) fn inventory(checks: &[Check]) -> Json {
    let state = |c: &Check| match (c.status, c.evidence["present"].as_bool()) {
        (Status::Pass, _) => "yes",
        (Status::Fail, Some(true)) => "broken",
        (Status::Fail, _) => "no",
        (Status::Na, Some(false)) => "no",
        (Status::Na, _) => "not measured",
    };
    let mut rows: Vec<Json> = checks
        .iter()
        .filter(|c| !matches!(c.key, "dns_agent_records" | "commerce"))
        .map(|c| json!({"group": c.dimension, "item": c.key, "state": state(c)}))
        .collect();
    let known = |v: &Json| match v.as_bool() {
        Some(true) => "yes",
        Some(false) => "no",
        None => "not measured",
    };
    for c in checks {
        for r in c.evidence["records"].as_array().into_iter().flatten() {
            if c.key == "dns_agent_records" {
                rows.push(json!({"group": "dns", "item": format!("{} {}", r["type"].as_str().unwrap_or_default(), r["name"].as_str().unwrap_or_default()), "state": known(&r["present"])}));
            }
        }
        for p in c.evidence["protocols"].as_array().into_iter().flatten() {
            if c.key == "commerce" {
                let broken = p["present"] == json!(true) && p["valid"] == json!(false);
                rows.push(json!({"group": "payment", "item": p["protocol"],
                    "state": if broken { "broken" } else { known(&p["present"]) }}));
            }
        }
    }
    Json::Array(rows)
}

#[cfg(test)]
mod tests {
    use super::super::check_agent_readiness_with;
    use crate::net_client::{FetchError, ReconClient, Response};
    use serde_json::{json, Value as Json};
    use std::time::Duration;

    type Page = (u16, &'static str, String);
    type Route = dyn Fn(&str, bool) -> Option<Page>;
    /// `(path or DNS name, wants markdown) -> page`; anything else is an HTML 404.
    struct Canned(Box<Route>);

    impl ReconClient for Canned {
        fn get(
            &self,
            url: &str,
            headers: &[(String, String)],
            params: &[(String, String)],
        ) -> Result<Response, FetchError> {
            let markdown = headers.iter().any(|(_, v)| v.starts_with("text/markdown"));
            let key = params
                .iter()
                .find(|(k, _)| k == "name")
                .map_or_else(|| url.replace("https://shop.test", ""), |(_, v)| v.clone());
            let (status_code, kind, body) =
                (self.0)(&key, markdown).unwrap_or((404, "text/html", "<html>no</html>".into()));
            Ok(Response {
                status_code,
                url: url.to_owned(),
                headers: vec![("content-type".into(), kind.into())],
                content: body.into_bytes(),
                cookies: Vec::new(),
                http_version: "HTTP/2".into(),
                elapsed: Duration::ZERO,
            })
        }
    }

    fn html(body: &str) -> Option<Page> {
        Some((
            200,
            "text/html",
            format!("<html><body>{body}</body></html>"),
        ))
    }

    fn data(value: Json) -> Option<Page> {
        Some((200, "application/json", value.to_string()))
    }

    fn check<'a>(report: &'a Json, id: &str) -> &'a Json {
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == id)
            .unwrap_or_else(|| panic!("no check {id}"))
    }

    fn state(report: &Json, item: &str) -> String {
        report["inventory"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["item"] == item)
            .unwrap_or_else(|| panic!("no inventory row {item}"))["state"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    const PRODUCT: &str = r#"<script type="application/ld+json">{"@graph":[{"@type":"Product","name":"Pump",
        "offers":{"@type":"Offer","price":"120","priceCurrency":"EUR"}}]}</script>"#;

    fn shop(path: &str, markdown: bool) -> Option<Page> {
        match (path, markdown) {
            ("/" | "", false) => html(r#"<a href="/cart/">Cart</a><a href="/product/pump/">Pump</a>"#),
            ("/product/pump/", _) => html(PRODUCT),
            ("/about/", false) => html("About"),
            ("/" | "" | "/about/", true) => Some((200, "text/markdown", "# Shop".into())),
            ("/robots.txt", _) => Some((200, "text/plain",
                "User-agent: GPTBot\nAllow: /\n\nUser-agent: *\nContent-Usage: train-ai=n, search=y\nAllow: /\nSitemap: https://shop.test/sitemap.xml\n".into())),
            ("/sitemap.xml", _) => Some((200, "application/xml",
                "<sitemapindex><sitemap><loc>https://shop.test/pages.xml</loc></sitemap></sitemapindex>".into())),
            ("/pages.xml", _) => Some((200, "application/xml",
                "<urlset><url><loc>https://shop.test/about/</loc></url><url><loc>https://shop.test/product/pump/</loc></url><url><loc>https://else.test/</loc></url></urlset>".into())),
            ("/.well-known/ai-catalog.json", _) => data(json!({"entries": [
                {"identifier": "mcp", "type": "application/mcp-server-card+json", "url": "/api/mcp/server-card"}]})),
            ("/api/mcp/server-card", _) => data(json!({"name": "test.shop/mcp", "remotes": [{"url": "https://shop.test/api/mcp"}]})),
            ("/.well-known/agent-card.json", _) => data(json!({"name": "Shop agent", "version": "1"})),
            ("/.well-known/acp.json", _) => data(json!({"protocol": {"name": "acp", "version": "2026-04-17"}})),
            ("/openapi.json", _) => data(json!({"paths": {"/buy": {"post": {"x-payment-info": {"offers": []}}}}})),
            ("_mcp._agents.shop.test", _) => data(json!({"Status": 0, "Answer": [
                {"type": 5, "data": "alias.test."}, {"type": 64, "data": "0 agent.shop.test."}]})),
            (name, _) if name.ends_with("._agents.shop.test") => data(json!({"Status": 3})),
            _ => None,
        }
    }

    #[test]
    fn a_shop_is_told_what_is_there_what_is_broken_and_what_is_missing() {
        let report = check_agent_readiness_with(
            &Canned(Box::new(shop)),
            "https://shop.test/",
            None,
            false,
            5,
        );
        let product = check(&report, "product_data");
        assert_eq!(product["status"], "fail");
        assert_eq!(product["evidence"]["missing"], json!(["availability"]));
        assert_eq!(
            product["evidence"]["url"],
            "https://shop.test/product/pump/"
        );

        let card = &check(&report, "mcp_server_card")["evidence"];
        assert_eq!(card["path"], "/api/mcp/server-card");
        assert_eq!(card["legacy_path"], false);
        assert_eq!(
            check(&report, "a2a_agent_card")["evidence"]["missing"][0],
            "description"
        );

        assert_eq!(state(&report, "SVCB _mcp._agents.shop.test"), "yes");
        assert_eq!(state(&report, "TXT _catalog._agents.shop.test"), "no");
        assert_eq!(state(&report, "acp"), "broken");
        assert_eq!(state(&report, "mpp"), "yes");
        assert_eq!(state(&report, "ucp"), "no");
        assert_eq!(state(&report, "a2a_agent_card"), "broken");
        assert_eq!(state(&report, "auth_md"), "no");

        let pages = check(&report, "markdown_pages");
        assert_eq!(
            pages["evidence"]["sampled"], 2,
            "another host is not sampled"
        );
        assert_eq!(pages["evidence"]["without_markdown"], 1);
        assert_eq!(pages["status"], "fail");
    }

    #[test]
    fn the_level_stops_at_the_first_gap_and_names_the_next_step() {
        let report = check_agent_readiness_with(
            &Canned(Box::new(shop)),
            "https://shop.test/",
            None,
            false,
            0,
        );
        // robots.txt and sitemap, bot rules and Content-Usage, markdown, an MCP card.
        assert_eq!(report["level"]["level"], 4, "{}", report["level"]);
        assert_eq!(report["level"]["next"]["still_needed"], 2);
        let bare = Canned(Box::new(|path, _| {
            matches!(path, "/" | "").then(|| html("hi")).flatten()
        }));
        let report = check_agent_readiness_with(&bare, "https://shop.test/", None, false, 5);
        assert_eq!(report["level"]["level"], 0);
        assert_eq!(report["level"]["next"]["still_needed"], 2);
    }

    #[test]
    fn an_ordinary_site_gets_no_findings_about_shops_or_agent_dns() {
        let site = |dns: bool| {
            Canned(Box::new(move |path: &str, _| match path {
                "/" | "" => html("hi"),
                name if dns && name.contains("._agents.") => data(json!({"Status": 3})),
                _ => None,
            }))
        };
        let report = check_agent_readiness_with(&site(true), "https://shop.test/", None, false, 5);
        for id in [
            "product_data",
            "commerce",
            "dns_agent_records",
            "markdown_pages",
        ] {
            assert_eq!(check(&report, id)["status"], "na", "{id}");
        }
        assert_eq!(state(&report, "SVCB _mcp._agents.shop.test"), "no");
        // A resolver that did not answer is not the same as "no record".
        let report = check_agent_readiness_with(&site(false), "https://shop.test/", None, false, 5);
        assert_eq!(
            state(&report, "SVCB _mcp._agents.shop.test"),
            "not measured"
        );
    }
}
