//! Fetch a page and match its headers, HTML, cookies and scripts against technology fingerprints.

use super::*;

/// Fingerprints occur early; cap memory on oversized pages
pub fn max_html_bytes() -> usize {
    TABLES.max_html_bytes
}

pub(super) fn generator_re() -> &'static Regex {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)<meta[^>]+name=["']generator["'][^>]+content=["']([^"']+)"#)
            .unwrap_or_else(|e| panic!("generator regex: {e}"))
    });
    &RE
}

pub(super) fn version_re() -> &'static Regex {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(\d+\.\d+(?:\.\d+)?)").unwrap_or_else(|e| panic!("{e}")));
    &RE
}

/// What a page says about its own technology, lower-cased and split by place.
pub(super) struct Page {
    /// The whole document.
    html: String,
    /// Names and values of attributes, hosts of links, and inline scripts. The text of the
    /// page, descriptions of images and paths of links are left out: they are its content.
    marked: String,
    /// `src` of every script, as written.
    pub scripts: Vec<String>,
    scripts_low: String,
}

/// Attributes that hold content and not code.
const CONTENT_ATTRIBUTES: [&str; 8] = [
    "alt",
    "title",
    "content",
    "value",
    "placeholder",
    "summary",
    "aria-label",
    "aria-description",
];

pub(super) fn read_page(html: &str) -> Page {
    let soup = Soup::parse_document(html);
    let all = scraper::Selector::parse("*").unwrap_or_else(|e| panic!("{e}"));
    let mut marked = String::new();
    let mut scripts = Vec::new();
    for tag in soup.select(&all) {
        let name = tag.value().name();
        for (attribute, value) in tag.value().attrs() {
            if CONTENT_ATTRIBUTES.contains(&attribute) {
                continue;
            }
            marked.push(' ');
            marked.push_str(attribute);
            marked.push(' ');
            if name == "a" && attribute == "href" {
                marked.push_str(&_host(value));
            } else {
                marked.push_str(value);
            }
        }
        if name != "script" {
            continue;
        }
        match tag.value().attr("src") {
            Some(src) => scripts.push(src.to_string()),
            None => {
                let text: String = tag.text().collect();
                let data = tag
                    .value()
                    .attr("type")
                    .is_some_and(|kind| kind.contains("json"));
                // Next.js sends the text of the page inside such scripts.
                if !data && !text.contains("__next_f") {
                    marked.push(' ');
                    marked.push_str(&text);
                }
            }
        }
    }
    Page {
        html: html.to_lowercase(),
        marked: marked.to_lowercase(),
        scripts_low: scripts.join(" ").to_lowercase(),
        scripts,
    }
}

/// Response headers that name the software behind a site. Others, such as a content security
/// policy, list addresses the site only uses.
const SOFTWARE_HEADERS: [&str; 8] = [
    "server",
    "via",
    "x-powered-by",
    "x-powered-cms",
    "x-generator",
    "x-cdn",
    "x-server",
    "x-backend-server",
];

/// Whether `marker` stands in `text` and does not start inside another word; with `whole` it
/// does not run on into one either (`jquery` is in `jquery3.js`, not in `jqueryish.js`).
fn stands_in(text: &str, marker: &str, whole: bool) -> bool {
    let starts_word = marker.starts_with(|c: char| c.is_alphanumeric());
    let ends_word = whole && marker.ends_with(|c: char| c.is_alphanumeric());
    text.match_indices(marker).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + marker.len()..].chars().next();
        !(starts_word && before.is_some_and(char::is_alphanumeric)
            || ends_word && after.is_some_and(char::is_alphabetic))
    })
}

/// Human-readable evidence when a fingerprint matches.
fn evidence(
    kind: &str,
    marker: &str,
    page: &Page,
    headers: &BTreeMap<String, String>,
    cookies: &BTreeMap<String, String>,
) -> Option<String> {
    let low = marker.to_lowercase();
    match kind {
        "header" => headers
            .contains_key(&low)
            .then(|| format!("header {marker}")),
        "value" => SOFTWARE_HEADERS.iter().find_map(|name| {
            let value = headers.get(*name)?;
            stands_in(&value.to_lowercase(), &low, false).then(|| {
                let shown: String = value.chars().take(60).collect();
                format!("{name}: {shown}")
            })
        }),
        "cookie" => cookies
            .keys()
            .find(|name| name.to_lowercase().contains(&low))
            .map(|name| format!("cookie {name}")),
        "html" => {
            // A bare word is looked for in the code of the page, an address anywhere.
            let word = low
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'));
            let text = if word { &page.marked } else { &page.html };
            stands_in(text, &low, word).then(|| format!("HTML: {marker}"))
        }
        "script" => stands_in(&page.scripts_low, &low, true).then(|| format!("script: {marker}")),
        _ => None,
    }
}

/// Read response cookies without letting a malformed `Set-Cookie` abort the
/// fingerprint: a valueless name is kept with an empty value and reported
/// Returns `(cookies, malformed_names)`.
pub fn response_cookies(jar: &[Cookie]) -> (BTreeMap<String, String>, Vec<String>) {
    let mut cookies: BTreeMap<String, String> = BTreeMap::new();
    let mut malformed: Vec<String> = Vec::new();
    for cookie in jar {
        match &cookie.value {
            None => {
                malformed.push(cookie.name.clone());
                cookies.entry(cookie.name.clone()).or_default();
            }
            Some(value) => {
                cookies.insert(cookie.name.clone(), value.clone());
            }
        }
    }
    malformed.sort();
    malformed.dedup();
    (cookies, malformed)
}

/// Fetch one page and detect technologies with a single request
pub fn detect_tech(url: &str, timeout: f64) -> Json {
    let target = normalize_url(url);
    if target.is_empty() {
        return json!({"ok": false, "error": format!("Not a valid URL: {}", crate::net_client::py_repr(url))});
    }
    let Ok((client, _)) = http_client(timeout) else {
        return json!({"ok": false, "error": "HTTP client unavailable"});
    };
    detect_tech_with(&client, &target)
}

/// [`detect_tech`] with an injected client.
pub fn detect_tech_with(client: &dyn ReconClient, target: &str) -> Json {
    let resp = match client.get(target, &[], &[]) {
        Ok(resp) => resp,
        Err(error) => return json!({"ok": false, "url": target, "error": error.to_string()}),
    };
    let html: String = resp.text().chars().take(max_html_bytes()).collect();
    let (cookies, malformed) = response_cookies(&resp.cookies);
    let headers: BTreeMap<String, String> = resp
        .headers
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    analyze_tech(
        &html,
        &AnalyzeInput {
            headers,
            cookies,
            malformed_cookies: malformed,
            url: target.to_string(),
            final_url: Some(resp.url.clone()),
            status_code: Some(resp.status_code),
            rendered: false,
        },
    )
}

/// Inputs to [`analyze_tech`] beside the document itself.
#[derive(Default)]
pub struct AnalyzeInput {
    /// Response headers (names are lowercased inside).
    pub headers: BTreeMap<String, String>,
    /// Response cookies.
    pub cookies: BTreeMap<String, String>,
    /// Cookie names the site sent with no value.
    pub malformed_cookies: Vec<String>,
    /// Requested URL.
    pub url: String,
    /// Final URL after redirects (defaults to `url`).
    pub final_url: Option<String>,
    /// HTTP status code.
    pub status_code: Option<u16>,
    /// Whether `html` is a rendered DOM snapshot.
    pub rendered: bool,
}

/// Fingerprint an already-fetched document; makes zero network requests
pub fn analyze_tech(html: &str, input: &AnalyzeInput) -> Json {
    let headers: BTreeMap<String, String> = input
        .headers
        .iter()
        .map(|(k, v)| (k.to_lowercase(), v.clone()))
        .collect();
    let cookies = input.cookies.clone();
    let mut malformed = input.malformed_cookies.clone();
    malformed.sort();
    malformed.dedup();
    let html: String = html.chars().take(max_html_bytes()).collect();
    let page_url = input.final_url.clone().unwrap_or_else(|| input.url.clone());
    let page = read_page(&html);

    let mut found: BTreeMap<String, Json> = BTreeMap::new();
    for (category, name, kind, marker) in SIGNATURES.iter() {
        if let Some(hit) = evidence(kind, marker, &page, &headers, &cookies) {
            found
                .entry(name.clone())
                .or_insert_with(|| json!({"name": name, "category": category, "evidence": hit}));
        }
    }

    let generator = generator_re()
        .captures(&html)
        .map(|m| m[1].trim().to_string());
    if let Some(label) = &generator {
        // "Astro v7.5.2" is the Astro of the table with a version, not another technology.
        let label_low = label.to_lowercase();
        let known = SIGNATURES
            .iter()
            .filter(|(_, name, _, _)| {
                label_low
                    .strip_prefix(&name.to_lowercase())
                    .is_some_and(|rest| !rest.starts_with(char::is_alphanumeric))
            })
            .max_by_key(|(_, name, _, _)| name.len());
        let (name, category) = match known {
            Some((category, name, _, _)) => (name.clone(), category.as_str()),
            None => (label.clone(), "cms"),
        };
        let entry = found.entry(name.clone()).or_insert_with(
            || json!({"name": name, "category": category, "evidence": "meta name=generator"}),
        );
        if known.is_some() {
            if let Some(version) = version_re().captures(label) {
                entry["version"] = json!(version[1].to_string());
            }
        }
    }

    if let Some(powered) = headers.get("x-powered-by") {
        let powered_low = powered.to_lowercase();
        let drop_names: Vec<String> = found
            .iter()
            .filter(|(n, e)| {
                e["category"].as_str() == Some("runtime")
                    && powered_low.starts_with(&n.to_lowercase())
            })
            .map(|(n, _)| n.clone())
            .collect();
        for n in drop_names {
            found.remove(&n);
        }
        found.entry(powered.clone()).or_insert_with(|| {
            json!({"name": powered, "category": "runtime", "evidence": format!("x-powered-by: {powered}")})
        });
    }

    // Optional user-supplied fingerprint database; built-in signatures win.
    // A configured database that fails reports `external_db_failed`, never the
    // plain "not configured" state (issue #240).
    let mut external_report = json!({"loaded": false});
    let configured_path = tech_db::get_external_db_path();
    match tech_db::detect_external(
        &html,
        &headers,
        &cookies,
        &page.scripts,
        &page_url,
        configured_path.as_deref(),
    ) {
        Ok(ext) if ext.get("db_loaded").and_then(|v| v.as_bool()) == Some(true) => {
            external_report = json!({
                "loaded": true,
                "path": ext.get("db_path"),
                "technologies_in_db": ext.get("technologies_count"),
            });
            for t in ext
                .get("technologies")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default()
            {
                let name = t["name"].as_str().unwrap_or("").to_string();
                found.entry(name).or_insert(t);
            }
        }
        Ok(_) => {}
        Err(exc) => {
            if let Some(path) = &configured_path {
                external_report = json!({
                    "loaded": false,
                    "state": "external_db_failed",
                    "path": path,
                    "error": exc,
                });
            }
        }
    }

    for (name, pattern) in IDENTIFIER_PATTERNS.iter() {
        if !found.contains_key(name) {
            continue;
        }
        let mut ids: Vec<String> = pattern
            .captures_iter(&html)
            .map(|m| m[1].to_string())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        ids.sort();
        if !ids.is_empty() {
            if let Some(entry) = found.get_mut(name) {
                entry["identifiers"] = json!(ids);
            }
        }
    }

    let mut by_category: BTreeMap<String, Vec<Json>> = BTreeMap::new();
    for entry in found.values() {
        by_category
            .entry(entry["category"].as_str().unwrap_or("").to_string())
            .or_default()
            .push(entry.clone());
    }
    for items in by_category.values_mut() {
        items.sort_by_key(|e| e["name"].as_str().unwrap_or("").to_lowercase());
    }

    let page_host = _host(&page_url);
    let third_party: Vec<String> = page
        .scripts
        .iter()
        .map(|s| _host(s))
        .filter(|h| !h.is_empty() && *h != page_host)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let mut technologies: Vec<Json> = found.into_values().collect();
    technologies.sort_by(|a, b| {
        (
            a["category"].as_str().unwrap_or(""),
            a["name"].as_str().unwrap_or("").to_lowercase(),
        )
            .cmp(&(
                b["category"].as_str().unwrap_or(""),
                b["name"].as_str().unwrap_or("").to_lowercase(),
            ))
    });

    let findings = findings(&by_category, &third_party, &malformed);
    let mut by_cat_json = Map::new();
    for (cat, items) in by_category {
        by_cat_json.insert(cat, Json::Array(items));
    }
    json!({
        "ok": true,
        "url": if input.url.is_empty() { page_url.clone() } else { input.url.clone() },
        "final_url": page_url,
        "status_code": input.status_code,
        "generator": generator,
        "technologies": technologies,
        "by_category": Json::Object(by_cat_json),
        "scripts_total": page.scripts.len(),
        "third_party_hosts": third_party,
        "malformed_cookies": malformed,
        "external_db": external_report,
        "measurement": {
            "representation": if input.rendered { "rendered_dom" } else { "static_markup" },
            "script_executed": input.rendered,
        },
        "findings": findings,
    })
}
