//! Bounded read-only Topvisor API access using central provider credentials.
//!
//! One `fetch` entry point reads an allowlisted `get` endpoint; it never launches checks. List operations are
//! paged to completion: the continuation signal is the presence of `nextOffset`, never a comparison of the
//! result length with the limit. When paging stops early the answer says `truncated: true` and carries the
//! `nextOffset` to resume from, so a partial read is never presented as complete. 429/5xx answers are retried.

use crate::credentials::{self, CredentialError};
use crate::http::{Request, Response, Sleeper, Transport, TransportError, DEFAULT_ATTEMPTS};
use crate::text_rules;
use serde_json::{Map, Value};

/// Provider label written to the spend log.
pub const SOURCE: &str = "topvisor";

const ENDPOINTS: [(&str, &str); 6] = [
    ("projects", "projects_2/projects"),
    ("competitors", "projects_2/competitors"),
    ("groups", "keywords_2/groups"),
    ("keywords", "keywords_2/keywords"),
    ("history", "positions_2/history"),
    ("summary", "positions_2/summary"),
];

/// List operations return arrays; history and summary return objects.
const LIST_OPERATIONS: [&str; 4] = ["projects", "competitors", "groups", "keywords"];

/// Provider envelope keys preserved verbatim when present.
const PAGE_META: [&str; 2] = ["total", "limitedBy"];

/// Most pages one `fetch` reads before it stops and reports `truncated`.
pub const MAX_PAGES: usize = 50;
/// Most list rows one `fetch` collects before it stops and reports `truncated`.
pub const MAX_ROWS: usize = 100_000;

/// Errors surfaced by this module, each tagged with its error class.
#[derive(Debug, thiserror::Error)]
pub enum TopvisorError {
    /// Redacted provider or transport error.
    #[error("{0}")]
    Provider(String),
    /// Invalid input, rejected before any request.
    #[error("{0}")]
    Invalid(String),
    /// `MissingCredential` and friends from the credential store.
    #[error("{0}")]
    Credential(#[from] CredentialError),
}

impl TopvisorError {
    /// Stable error class name reported to callers.
    pub fn error_class(&self) -> &'static str {
        match self {
            TopvisorError::Provider(_) => "TopvisorError",
            TopvisorError::Invalid(_) => "ValueError",
            TopvisorError::Credential(e) => e.error_class(),
        }
    }
}

/// Fetch an allowlisted get endpoint, paging list operations to completion (`topvisor.fetch`).
///
/// `params` is the request body object; `limit`/`offset` default to 100/0. See [`fetch_with`].
pub async fn fetch<T: Transport>(
    host: &dyn spiderhead_core::host::Host,
    root: &std::path::Path,
    transport: &T,
    operation: &str,
    params: Option<&Map<String, Value>>,
) -> Result<Value, TopvisorError> {
    fetch_with(host, root, transport, &Sleeper::Real, operation, params).await
}

/// [`fetch`] with an injectable retry sleeper.
///
/// The answer echoes the first requested `limit`/`offset`, `pages` read, and `total`/`limitedBy` from the
/// provider. `truncated` is false only when Topvisor sent no further `nextOffset`; otherwise it is true and
/// `nextOffset` (plus `stopped` naming why) tells the caller where to resume. Operations whose result is an
/// object (`history`, `summary`) cannot be merged, so a `nextOffset` there is returned as truncated.
pub async fn fetch_with<T: Transport>(
    host: &dyn spiderhead_core::host::Host,
    root: &std::path::Path,
    transport: &T,
    sleeper: &Sleeper,
    operation: &str,
    params: Option<&Map<String, Value>>,
) -> Result<Value, TopvisorError> {
    let Some(endpoint) = ENDPOINTS
        .iter()
        .find(|(name, _)| *name == operation)
        .map(|(_, path)| *path)
    else {
        return Err(TopvisorError::Invalid(
            "Unsupported read operation".to_owned(),
        ));
    };
    let mut body = params.cloned().unwrap_or_default();
    body.entry("limit".to_owned())
        .or_insert_with(|| json_int(100));
    body.entry("offset".to_owned())
        .or_insert_with(|| json_int(0));
    for (key, low, high) in [("limit", 1i64, 1000i64), ("offset", 0i64, 1_000_000i64)] {
        let value = body.get(key);
        let ok = text_rules::as_strict_i64(value)
            .map(|v| (low..=high).contains(&v))
            .unwrap_or(false);
        if !ok {
            return Err(TopvisorError::Invalid(format!(
                "{key} must be an integer between {low} and {high}"
            )));
        }
    }
    if operation != "projects" && !text_rules::truthy(body.get("project_id")) {
        return Err(TopvisorError::Invalid("project_id is required".to_owned()));
    }
    let token = credentials::topvisor_token(host, root)?;
    let user_id = credentials::topvisor_user_id(host, root)?;
    if !text_rules::is_ascii_decimal(&user_id) {
        return Err(TopvisorError::Invalid(
            "Topvisor user_id must contain only ASCII digits".to_owned(),
        ));
    }
    if token.chars().any(text_rules::isspace) {
        return Err(TopvisorError::Invalid(
            "Topvisor token contains whitespace".to_owned(),
        ));
    }
    let is_list_op = LIST_OPERATIONS.contains(&operation);
    let first_limit = body.get("limit").cloned().unwrap_or(json_int(100));
    let first_offset = body.get("offset").cloned().unwrap_or(json_int(0));
    let mut rows: Vec<Value> = Vec::new();
    let mut last_result = Value::Null;
    let mut meta = Map::new();
    let mut pages = 0usize;
    let mut next: Option<Value> = None;
    let mut stopped: Option<String> = None;
    loop {
        let request = Request::new(
            "POST",
            format!("https://api.topvisor.com/v2/json/get/{endpoint}"),
        )
        .header("Content-Type", "application/json")
        .header("User-Id", user_id.clone())
        .header("Authorization", format!("bearer {token}"))
        .body(crate::json_wire::dumps(&Value::Object(body.clone())).into_bytes())
        .timeout(30.0);
        let step = read_page(
            transport, sleeper, &request, operation, is_list_op, &token, &user_id,
        )
        .await;
        let (result, page_meta) = match step {
            Ok(page) => page,
            // A later page failing keeps what was read, flagged as truncated with the resume offset.
            Err(e) if pages > 0 => {
                stopped = Some(e.to_string());
                break;
            }
            Err(e) => return Err(e),
        };
        pages += 1;
        for (key, value) in page_meta
            .iter()
            .filter(|(key, _)| key.as_str() != "nextOffset")
        {
            meta.insert(key.clone(), value.clone());
        }
        next = page_meta.get("nextOffset").cloned();
        match result {
            Value::Array(items) => rows.extend(items),
            other => last_result = other,
        }
        let Some(next_offset) = next.clone() else {
            break;
        };
        let current = text_rules::as_strict_i64(body.get("offset")).unwrap_or(0);
        let advance = text_rules::as_strict_i64(Some(&next_offset));
        if !is_list_op {
            stopped = Some("operation result cannot be merged across pages".to_owned());
            break;
        }
        if !advance.is_some_and(|n| n > current) {
            stopped = Some("provider nextOffset did not advance".to_owned());
            break;
        }
        if pages >= MAX_PAGES || rows.len() >= MAX_ROWS {
            stopped = Some(format!(
                "page cap reached ({MAX_PAGES} pages / {MAX_ROWS} rows)"
            ));
            break;
        }
        body.insert("offset".to_owned(), next_offset);
    }
    let truncated = next.is_some();
    let mut page = Map::new();
    page.insert("ok".to_owned(), Value::Bool(true));
    page.insert("operation".to_owned(), Value::String(operation.to_owned()));
    page.insert("limit".to_owned(), first_limit);
    page.insert("offset".to_owned(), first_offset);
    page.insert("pages".to_owned(), json_int(pages as i64));
    page.insert("truncated".to_owned(), Value::Bool(truncated));
    page.insert(
        "result".to_owned(),
        if is_list_op {
            Value::Array(rows)
        } else {
            last_result
        },
    );
    for (key, value) in meta {
        page.insert(key, value);
    }
    if let Some(next) = next.filter(|_| truncated) {
        page.insert("nextOffset".to_owned(), next);
    }
    if let Some(reason) = stopped {
        page.insert("stopped".to_owned(), Value::String(reason));
    }
    Ok(Value::Object(page))
}

/// Send one page request and validate its envelope; returns `(result, total/limitedBy/nextOffset)`.
async fn read_page<T: Transport>(
    transport: &T,
    sleeper: &Sleeper,
    request: &Request,
    operation: &str,
    is_list_op: bool,
    token: &str,
    user_id: &str,
) -> Result<(Value, Map<String, Value>), TopvisorError> {
    let data: Value = send_and_parse(transport, sleeper, request).await?;
    let Some(map) = data.as_object() else {
        return Err(TopvisorError::Provider(
            "Topvisor returned an unexpected envelope".to_owned(),
        ));
    };
    if text_rules::truthy(map.get("errors")) {
        let errors = map.get("errors").cloned().unwrap_or(Value::Null);
        // Keep diagnostics useful without exposing echoed credentials.
        let list: Vec<Value> = match errors {
            Value::Array(items) => items,
            single => vec![single],
        };
        let mut details = Vec::new();
        for error in &list {
            if let Value::Object(e) = error {
                let parts: Vec<String> = ["code", "message", "string"]
                    .iter()
                    .filter_map(|k| e.get(*k))
                    .map(text_rules::repr_value)
                    .collect();
                let detail = parts
                    .join(": ")
                    .replace(token, "[redacted]")
                    .replace(user_id, "[redacted]");
                details.push(detail);
            }
        }
        let joined = details.join("; ");
        let joined: String = joined.chars().take(1000).collect();
        let message = if joined.is_empty() {
            "unspecified".to_owned()
        } else {
            joined
        };
        return Err(TopvisorError::Provider(format!(
            "Topvisor API errors: {message}"
        )));
    }
    if !map.contains_key("result") {
        return Err(TopvisorError::Provider(
            "Topvisor response has no result".to_owned(),
        ));
    }
    let result = map.get("result").cloned().unwrap_or(Value::Null);
    if result.is_null() {
        return Err(TopvisorError::Provider(
            "Topvisor returned a null result".to_owned(),
        ));
    }
    if is_list_op && !result.is_array() || !is_list_op && !result.is_object() {
        return Err(TopvisorError::Provider(format!(
            "Topvisor {operation} returned an unexpected result type"
        )));
    }
    let mut meta = Map::new();
    for key in PAGE_META.iter().chain(["nextOffset"].iter()) {
        if let Some(v) = map
            .get(*key)
            .filter(|v| *key != "nextOffset" || !v.is_null())
        {
            meta.insert((*key).to_owned(), v.clone());
        }
    }
    Ok((result, meta))
}

fn json_int(v: i64) -> Value {
    Value::Number(serde_json::Number::from(v))
}

/// Send one request and parse the JSON body, mapping every failure to a provider error.
async fn send_and_parse<T: Transport>(
    transport: &T,
    sleeper: &Sleeper,
    request: &Request,
) -> Result<Value, TopvisorError> {
    let response: Response =
        match crate::http::send_with_retry(transport, request, sleeper, DEFAULT_ATTEMPTS).await {
            Ok(r) => r,
            Err(TransportError::Http(r)) => {
                return Err(TopvisorError::Provider(format!(
                    "Topvisor HTTP {}; response body omitted",
                    r.status
                )));
            }
            Err(TransportError::Connect(_)) | Err(TransportError::InvalidRequest(_)) => {
                return Err(TopvisorError::Provider(
                    "Topvisor connection failed".to_owned(),
                ));
            }
        };
    let raw = response.read(10_000_001);
    if raw.len() > 10_000_000 {
        return Err(TopvisorError::Provider(
            "Response exceeded 10 MB; request fewer rows or fields".to_owned(),
        ));
    }
    let data: Value = match serde_json::from_slice(raw) {
        Ok(v) => v,
        Err(_) => {
            return Err(TopvisorError::Provider(
                "Topvisor returned invalid JSON".to_owned(),
            ));
        }
    };
    Ok(data)
}
