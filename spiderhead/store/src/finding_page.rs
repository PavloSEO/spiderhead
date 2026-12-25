//! Bounded findings browse over one retained scan through its project history.
//!
//! Paged findings for one project, resolved through its scan catalog.
//! and its group and projection lookups.
//! project's `scans/` catalog or from one named scan file, the audit.v2 companion answers the
//! page in SQL, and grouped findings answer for every member URL.

use spiderhead_core::filesystem::RealPath as _;
use std::path::Path;

use indexmap::IndexMap;
use serde_json::{json, Map, Value};

use crate::audit_v2::{audit_v2_path, AuditV2Reader};
use crate::error::StoreError;
use crate::history::catalog;

/// Default page size (`FINDING_PAGE_SIZE`).
pub const FINDING_PAGE_SIZE: i64 = 50;
/// Page size ceiling (`MAX_FINDING_PAGE_SIZE`).
pub const MAX_FINDING_PAGE_SIZE: i64 = 100;
/// Ways a findings page can group its rows.
pub const FINDING_GROUPS: [&str; 2] = ["check", "section"];
/// Items a list inside a finding's `details` keeps.
const DETAIL_LIST_ITEMS: usize = 5;
/// Characters a text inside a finding's `details` keeps.
const DETAIL_TEXT_CHARS: usize = 500;
/// Example URLs a finding group quotes.
const GROUP_EXAMPLES: usize = 3;
/// Severities, most serious first.
const SEVERITIES: [&str; 6] = [
    "critical",
    "error",
    "warning",
    "notice",
    "opportunity",
    "info",
];
/// Sort fields a findings page accepts.
pub const FINDING_SORTS: [&str; 4] = ["severity", "check", "target_url", "id"];

fn invalid(message: impl Into<String>) -> StoreError {
    StoreError::Invalid(message.into())
}

/// `projects.workspace._directory`: an existing, non-symlink directory, resolved.
fn resolve_directory(path: &str, label: &str) -> Result<std::path::PathBuf, StoreError> {
    if path.is_empty() {
        return Err(invalid(format!("{label} is required")));
    }
    let value = Path::new(path);
    let meta = std::fs::symlink_metadata(value)
        .map_err(|_| invalid(format!("{label} must be an existing non-symlink directory")))?;
    if meta.is_symlink() || !meta.is_dir() {
        return Err(invalid(format!(
            "{label} must be an existing non-symlink directory"
        )));
    }
    value.real_path().map_err(|e| {
        invalid(format!(
            "{label} must be an existing non-symlink directory: {e}"
        ))
    })
}

/// Host and target check for a project site; accepts the public
/// hostnames a project manifest records, with the same bounds and scheme rules as ingest.
fn site_identity(site: &Value) -> Result<(), StoreError> {
    let Some(site) = site.as_object() else {
        return Err(invalid("project site identity is invalid"));
    };
    if site.len() != 3 || !site.contains_key("host") || !site.contains_key("label") {
        return Err(invalid("project site identity is invalid"));
    }
    let target = site["target"].as_str().unwrap_or("");
    if target.chars().count() > 2048
        || !(target.starts_with("http://") || target.starts_with("https://"))
    {
        return Err(invalid("project site identity is invalid"));
    }
    if let Some(label) = site["label"].as_str() {
        if label.trim().is_empty() || label.chars().count() > 128 {
            return Err(invalid("project site identity is invalid"));
        }
    } else if !site["label"].is_null() {
        return Err(invalid("project site identity is invalid"));
    }
    Ok(())
}

/// `projects.workspace._load`: validate one project directory and return its root.
fn load_project(directory: &str) -> Result<std::path::PathBuf, StoreError> {
    let root = resolve_directory(directory, "project directory")?;
    for name in ["scans", "reports"] {
        let child = root.join(name);
        let meta = std::fs::symlink_metadata(&child);
        let ok = meta.as_ref().is_ok_and(|m| m.is_dir() && !m.is_symlink());
        if !ok {
            return Err(invalid(format!(
                "project {name} directory is missing or unsafe"
            )));
        }
    }
    let log = root.join("log.md");
    let log_ok = std::fs::symlink_metadata(&log).is_ok_and(|m| m.is_file() && !m.is_symlink());
    if !log_ok {
        return Err(invalid("project log is missing or unsafe"));
    }
    let manifest = root.join("project.json");
    let manifest_ok =
        std::fs::symlink_metadata(&manifest).is_ok_and(|m| m.is_file() && !m.is_symlink());
    if !manifest_ok {
        return Err(invalid(
            "project.json is missing, unsafe, or exceeds its byte limit",
        ));
    }
    let text = std::fs::read_to_string(&manifest)
        .map_err(|_| invalid("project.json is not valid JSON"))?;
    let document: Value =
        serde_json::from_str(&text).map_err(|_| invalid("project.json is not valid JSON"))?;
    let Some(document) = document.as_object() else {
        return Err(invalid("project.json has an unsupported shape"));
    };
    let expected: [&str; 9] = [
        "format",
        "version",
        "project_uuid",
        "created_at",
        "site",
        "facts",
        "template_references",
        "profile_references",
        "artifact_directories",
    ];
    let own = document.len() - usize::from(document.contains_key("schema_version"));
    if own != expected.len() || !expected.iter().all(|key| document.contains_key(*key)) {
        return Err(invalid("project.json has an unsupported shape"));
    }
    if !spiderhead_core::formats::matches(
        document["format"].as_str(),
        spiderhead_core::artifacts::PROJECT_V1,
    ) || document["version"] != json!(1)
    {
        return Err(invalid("project.json format or version is unsupported"));
    }
    site_identity(&document["site"])?;
    if !document["facts"].is_array()
        || !document["template_references"].is_array()
        || !document["profile_references"].is_array()
    {
        return Err(invalid("project.json has an unsupported shape"));
    }
    if document["artifact_directories"]
        != json!({"scans": "scans", "reports": "reports", "log": "log.md"})
    {
        return Err(invalid(
            "project artifact references must remain portable relative paths",
        ));
    }
    Ok(root)
}

/// Resolve one retained scan through the project catalog.
fn scan_row(directory: &Path, scan_uuid: Option<&str>) -> Result<Map<String, Value>, StoreError> {
    let (items, _errors) = catalog(&directory.join("scans"))?;
    if items.is_empty() {
        return Err(invalid("project has no retained scans"));
    }
    let Some(uuid) = scan_uuid else {
        return Ok(items[0].clone());
    };
    items
        .iter()
        .find(|item| item["uuid"] == json!(uuid))
        .cloned()
        .ok_or_else(|| invalid("retained scan is not part of this project"))
}

/// Group ids whose member list includes the URL.
fn group_ids_including(reader: &AuditV2Reader, url: &str) -> Vec<String> {
    let member = if reader.storage_version == 2 {
        " EXISTS (SELECT 1 FROM json_each(json_extract(items.value_json,'$.urls')) member\
         \n WHERE member.value=?)"
            .to_string()
    } else {
        " EXISTS (SELECT 1 FROM group_members member\
         \n WHERE member.group_ordinal=items.ordinal\
         \n AND json_extract(member.value_json,'$')=?)"
            .to_string()
    };
    let sql = format!(
        "SELECT DISTINCT json_extract(items.value_json,'$.group_id') FROM items\
         \n WHERE pointer='/groups' AND{member}"
    );
    reader
        .con
        .query_row(&sql, [url], |row| row.get::<_, String>(0))
        .ok()
        .into_iter()
        .collect()
}

/// Member counts for the named groups.
fn group_sizes(reader: &AuditV2Reader, wanted: &[String]) -> Map<String, Value> {
    let unique: Vec<&String> = {
        let mut seen = std::collections::BTreeSet::new();
        wanted
            .iter()
            .filter(|id| seen.insert((*id).clone()))
            .collect()
    };
    let mut out = Map::new();
    if unique.is_empty() {
        return out;
    }
    let placeholders: Vec<&str> = unique.iter().map(|_| "?").collect();
    let sql = format!(
        "SELECT json_extract(value_json,'$.group_id'),\
         \n COALESCE(json_extract(value_json,'$.urls.count'),\
         \n json_array_length(json_extract(value_json,'$.urls')))\
         \n FROM items WHERE pointer='/groups'\
         \n AND json_extract(value_json,'$.group_id') IN ({})",
        placeholders.join(",")
    );
    let params: Vec<String> = unique.iter().map(|id| (*id).clone()).collect();
    let Ok(mut rows) = reader.con.prepare(&sql) else {
        return out;
    };
    if let Ok(iter) = rows.query_map(rusqlite::params_from_iter(params), |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    }) {
        for pair in iter.flatten() {
            out.insert(pair.0, json!(pair.1));
        }
    }
    out
}

/// What one audit.v2 findings page reads: source count, matched count, the
/// selected `(ordinal, finding)` rows, group sizes and the via-group ids.
type FindingsPage = Result<
    (
        i64,
        i64,
        Vec<(i64, Map<String, Value>)>,
        Map<String, Value>,
        Vec<String>,
    ),
    StoreError,
>;

/// The `items` predicate selecting findings by text and URL, its parameters, and
/// the ids of the groups that match only through a member URL.
fn finding_filter(
    reader: &AuditV2Reader,
    query: &str,
    url: Option<&str>,
) -> (String, Vec<Value>, Vec<String>) {
    let fields = [
        "id",
        "check",
        "severity",
        "target_url",
        "url",
        "message",
        "text",
    ];
    let expression = fields
        .iter()
        .map(|field| format!("COALESCE(json_extract(value_json,'$.{field}'),'')"))
        .collect::<Vec<_>>()
        .join(" || ' ' || ");
    let mut predicate = format!("pointer='/issues' AND instr(casefold({expression}),?)>0");
    let mut parameters: Vec<Value> = vec![json!(query.trim().to_lowercase())];
    let mut via_group_ids: Vec<String> = Vec::new();
    if let Some(url) = url {
        let target = "COALESCE(NULLIF(json_extract(value_json,'$.target_url'),''),\
                      \njson_extract(value_json,'$.url'))=?"
            .to_string();
        via_group_ids = group_ids_including(reader, url);
        if via_group_ids.is_empty() {
            predicate += &format!(" AND {target}");
        } else {
            let grouped = format!(
                "json_extract(value_json,'$.group_id') IN ({})",
                vec!["?"; via_group_ids.len()].join(",")
            );
            predicate += &format!(" AND ({target} OR {grouped})");
        }
        parameters.push(json!(url));
        parameters.extend(via_group_ids.iter().map(|id| json!(id.clone())));
    }
    (predicate, parameters, via_group_ids)
}

/// One findings page over the audit v2 companion.
fn v2_findings_page(
    reader: &AuditV2Reader,
    offset: i64,
    limit: i64,
    filter: (String, Vec<Value>, Vec<String>),
    sort: &str,
    descending: bool,
) -> FindingsPage {
    let (predicate, mut parameters, via_group_ids) = filter;
    let matched: i64 = reader
        .con
        .query_row(
            &format!("SELECT COUNT(*) FROM items WHERE {predicate}"),
            rusqlite::params_from_iter(parameters.iter().map(json_to_sql)),
            |row| row.get(0),
        )
        .map_err(StoreError::from)?;
    let raw_value = if sort == "target_url" {
        format!(
            "COALESCE(NULLIF(json_extract(value_json,'$.{sort}'),''),\
            \njson_extract(value_json,'$.url'))"
        )
    } else {
        format!("json_extract(value_json,'$.{sort}')")
    };
    let value = if sort == "severity" {
        let cases = SEVERITIES
            .iter()
            .enumerate()
            .map(|(rank, name)| format!("WHEN '{name}' THEN {rank}"))
            .collect::<Vec<_>>()
            .join(" ");
        format!("CASE casefold({raw_value}) {cases} ELSE 99 END")
    } else {
        format!("casefold({raw_value})")
    };
    let direction = if descending { " DESC" } else { " ASC" };
    let order = format!(
        "({raw_value} IS NULL OR {raw_value}='') ASC,{value}{direction},ordinal{direction}"
    );
    let sql = format!(
        "SELECT ordinal,value_json FROM items WHERE {predicate} ORDER BY {order} LIMIT ? OFFSET ?"
    );
    parameters.push(json!(limit));
    parameters.push(json!(offset));
    let mut statement = reader.con.prepare(&sql).map_err(StoreError::from)?;
    let selected = statement
        .query_map(
            rusqlite::params_from_iter(parameters.iter().map(json_to_sql)),
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        )
        .map_err(StoreError::from)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(StoreError::from)?;
    let selected: Vec<(i64, Map<String, Value>)> = selected
        .into_iter()
        .map(|(ordinal, value_json)| {
            let issue: Value = serde_json::from_str(&value_json)
                .map_err(|e| scan_issue("retained finding is not an object", &e))?;
            let Some(map) = issue.as_object().cloned() else {
                return Err(scan_issue("retained finding is not an object", &""));
            };
            Ok((ordinal, map))
        })
        .collect::<Result<_, _>>()?;
    let wanted: Vec<String> = selected
        .iter()
        .filter_map(|(_, issue)| {
            issue
                .get("group_id")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    let sizes = group_sizes(reader, &wanted);
    Ok((
        reader.count("/issues")?,
        matched,
        selected,
        sizes,
        via_group_ids,
    ))
}

fn scan_issue(message: &str, cause: &impl std::fmt::Display) -> StoreError {
    StoreError::Invalid(format!("{message}: {cause}"))
}

/// JSON value → SQLite parameter (numbers/text/null; containers as their JSON text).
fn json_to_sql(value: &Value) -> rusqlite::types::Value {
    use rusqlite::types::Value as Sql;
    match value {
        Value::Null => Sql::Null,
        Value::Bool(flag) => Sql::Integer(*flag as i64),
        Value::Number(number) => number
            .as_i64()
            .map(Sql::Integer)
            .unwrap_or_else(|| Sql::Real(number.as_f64().unwrap_or(0.0))),
        Value::String(text) => Sql::Text(text.clone()),
        other => Sql::Text(serde_json::to_string(other).unwrap_or_default()),
    }
}

/// `value` with long texts and lists cut; `truncated` collects the paths that lost content.
fn bounded(value: &Value, path: &str, truncated: &mut Vec<String>) -> Value {
    match value {
        Value::String(text) if text.chars().count() > DETAIL_TEXT_CHARS => {
            truncated.push(path.to_owned());
            let cut: String = text.chars().take(DETAIL_TEXT_CHARS).collect();
            json!(format!("{cut}\u{2026}"))
        }
        Value::Array(items) => {
            if items.len() > DETAIL_LIST_ITEMS {
                truncated.push(path.to_owned());
            }
            items
                .iter()
                .take(DETAIL_LIST_ITEMS)
                .map(|item| bounded(item, path, truncated))
                .collect()
        }
        Value::Object(map) => map
            .iter()
            .map(|(key, item)| {
                let item = bounded(item, &format!("{path}.{key}"), truncated);
                (key.clone(), item)
            })
            .collect(),
        other => other.clone(),
    }
}

/// The part of a site a URL belongs to: its first folder, without a leading
/// two-letter language folder (`/ru/blog/a` and `/blog/b` are both `/blog/*`).
/// A finding without a URL concerns the whole site.
pub(crate) fn section(url: &str) -> String {
    if url.is_empty() {
        return "whole site".to_owned();
    }
    let path = url.split_once("://").map_or(url, |(_, rest)| {
        rest.find(['/', '?', '#']).map_or("", |at| &rest[at..])
    });
    let path = path.split(['?', '#']).next().unwrap_or("");
    let mut parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    let is_language = |part: &str| {
        let (language, region) = part.split_once('-').unwrap_or((part, "xx"));
        [language, region]
            .iter()
            .all(|code| code.len() == 2 && code.bytes().all(|b| b.is_ascii_alphabetic()))
    };
    if parts.first().is_some_and(|part| is_language(part)) {
        parts.remove(0);
    }
    match parts.as_slice() {
        [] => "/".to_owned(),
        [page] => format!("/{page}"),
        [folder, ..] => format!("/{folder}/*"),
    }
}

/// Findings of one check, on the whole site or in one section of it.
struct FindingGroup {
    check: String,
    severity: String,
    section: Option<String>,
    findings: i64,
    examples: Vec<String>,
    first: i64,
}

/// Findings `(ordinal, check, severity, url)` as groups, the most serious and
/// largest first.
fn grouped(
    keys: impl IntoIterator<Item = (i64, String, String, String)>,
    by_section: bool,
) -> Vec<FindingGroup> {
    let mut groups: IndexMap<(String, String, Option<String>), FindingGroup> = IndexMap::new();
    for (ordinal, check, severity, url) in keys {
        let section = by_section.then(|| section(&url));
        let group = groups
            .entry((check.clone(), severity.clone(), section.clone()))
            .or_insert_with(|| FindingGroup {
                check,
                severity,
                section,
                findings: 0,
                examples: Vec::new(),
                first: ordinal,
            });
        group.findings += 1;
        if !url.is_empty()
            && group.examples.len() < GROUP_EXAMPLES
            && !group.examples.contains(&url)
        {
            group.examples.push(url);
        }
    }
    let mut groups: Vec<FindingGroup> = groups.into_values().collect();
    let rank = |severity: &str| {
        SEVERITIES
            .iter()
            .position(|known| *known == severity)
            .unwrap_or(SEVERITIES.len())
    };
    groups.sort_by_key(|group| (rank(&group.severity), -group.findings, group.first));
    groups
}

/// A group as the answer shows it, described by its first finding.
fn group_row(group: FindingGroup, first: &Value) -> Value {
    let mut truncated = Vec::new();
    json!({
        "check": group.check,
        "severity": group.severity,
        "message": first["message"],
        "section": group.section,
        "findings": group.findings,
        "example_urls": group.examples,
        "example_details": bounded(&first["details"], "details", &mut truncated),
    })
}

/// The page that holds the image or other resource a finding is about: that is
/// where it gets fixed.
fn holder(issue: &Value) -> Option<String> {
    let details = &issue["details"];
    (details["status_scope"] == "resource")
        .then(|| details["source_page"].as_str())
        .flatten()
        .filter(|page| !page.is_empty())
        .map(str::to_owned)
}

/// `grouped_findings` over the `issues` of an audit document held in memory.
pub(crate) fn grouped_issues(issues: &[&Value], by_section: bool) -> Vec<Value> {
    let text = |issue: &Value, key: &str| issue[key].as_str().unwrap_or_default().to_owned();
    let keys = issues.iter().enumerate().map(|(ordinal, issue)| {
        let url = holder(issue)
            .or_else(|| Some(text(issue, "target_url")).filter(|url| !url.is_empty()))
            .unwrap_or_else(|| text(issue, "url"));
        (
            ordinal as i64,
            text(issue, "check"),
            text(issue, "severity"),
            url,
        )
    });
    grouped(keys, by_section)
        .into_iter()
        .map(|group| {
            let first = issues[group.first as usize];
            group_row(group, first)
        })
        .collect()
}

/// Findings grouped by check and severity, and by site section when `by_section`:
/// the most serious first, then the largest. Returns the source, matched and group counts with one page of groups.
pub(crate) fn grouped_findings(
    reader: &AuditV2Reader,
    offset: i64,
    limit: i64,
    by_section: bool,
    predicate: &str,
    parameters: &[Value],
) -> Result<(i64, i64, i64, Vec<Value>), StoreError> {
    let mut statement = reader.con.prepare(&format!(
        "SELECT ordinal,COALESCE(json_extract(value_json,'$.check'),''),\
         COALESCE(json_extract(value_json,'$.severity'),''),\
         COALESCE(CASE WHEN json_extract(value_json,'$.details.status_scope')='resource' \
         THEN NULLIF(json_extract(value_json,'$.details.source_page'),'') END,\
         NULLIF(json_extract(value_json,'$.target_url'),''),\
         json_extract(value_json,'$.url'),'') FROM items WHERE {predicate} ORDER BY ordinal"
    ))?;
    let mut rows = statement.query(rusqlite::params_from_iter(
        parameters.iter().map(json_to_sql),
    ))?;
    let mut keys = Vec::new();
    while let Some(row) = rows.next()? {
        keys.push((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?));
    }
    let matched = keys.len() as i64;
    let groups = grouped(keys, by_section);
    let total = groups.len() as i64;
    let items = groups
        .into_iter()
        .skip(offset as usize)
        .take(limit as usize)
        .map(|group| {
            let first: String = reader.con.query_row(
                "SELECT value_json FROM items WHERE pointer='/issues' AND ordinal=?1",
                [group.first],
                |row| row.get(0),
            )?;
            let first: Value = serde_json::from_str(&first)
                .map_err(|e| scan_issue("retained finding is not an object", &e))?;
            Ok(group_row(group, &first))
        })
        .collect::<Result<Vec<_>, StoreError>>()?;
    Ok((reader.count("/issues")?, matched, total, items))
}

/// The bounded finding row a page returns.
fn finding_summary(
    issue: &Map<String, Value>,
    ordinal: i64,
    affected_urls: Option<&Value>,
    via_group: bool,
) -> Map<String, Value> {
    let mut result = Map::new();
    let mut truncated: Vec<String> = Vec::new();
    let mut put = |result: &mut Map<String, Value>, key: &str, value: Value| {
        if let Some(text) = value.as_str() {
            if text.chars().count() > 4096 {
                let cut: String = text.chars().take(4096).collect();
                result.insert(key.into(), json!(format!("{cut}\u{2026}")));
                truncated.push(key.to_owned());
                return;
            }
        }
        result.insert(key.into(), value);
    };
    put(&mut result, "ordinal", json!(ordinal));
    put(
        &mut result,
        "id",
        issue.get("id").cloned().unwrap_or(Value::Null),
    );
    put(
        &mut result,
        "check",
        issue.get("check").cloned().unwrap_or(Value::Null),
    );
    put(
        &mut result,
        "severity",
        issue.get("severity").cloned().unwrap_or(Value::Null),
    );
    let target = issue
        .get("target_url")
        .cloned()
        .filter(|v| !v.is_null())
        .or_else(|| issue.get("url").cloned())
        .unwrap_or(Value::Null);
    put(&mut result, "target_url", target);
    let message = issue
        .get("message")
        .cloned()
        .filter(|v| !v.is_null())
        .or_else(|| issue.get("text").cloned())
        .unwrap_or(Value::Null);
    put(&mut result, "message", message);
    put(
        &mut result,
        "fingerprint",
        issue.get("fingerprint").cloned().unwrap_or(Value::Null),
    );
    if let Some(details) = issue.get("details").filter(|details| !details.is_null()) {
        let details = bounded(details, "details", &mut truncated);
        result.insert("details".into(), details);
    }
    if let Some(affected) = affected_urls {
        result.insert("affected_urls".into(), affected.clone());
    }
    if via_group {
        result.insert("via_group".into(), json!(true));
    }
    if !truncated.is_empty() {
        truncated.sort();
        truncated.dedup();
        result.insert(
            "truncated_fields".into(),
            Value::Array(truncated.into_iter().map(Value::String).collect()),
        );
    }
    result
}

/// Which retained scan a findings page reads.
pub enum ScanSource<'a> {
    /// A scan from a project's history, the latest one by default.
    Project {
        directory: &'a str,
        scan_uuid: Option<&'a str>,
    },
    /// One scan file, inside a project or not.
    File(&'a Path),
}

/// Browse one retained scan's findings with bounded filter, sort and pagination
/// (`projects.observer.findings_page`). Read-only.
#[allow(clippy::too_many_arguments)]
pub fn findings_page(
    source: ScanSource<'_>,
    offset: i64,
    limit: i64,
    query: &str,
    url: Option<&str>,
    sort: &str,
    descending: bool,
    group_by: Option<&str>,
) -> Result<Map<String, Value>, StoreError> {
    if offset < 0 {
        return Err(invalid("finding offset must be non-negative"));
    }
    if !(1..=MAX_FINDING_PAGE_SIZE).contains(&limit) {
        return Err(invalid("finding limit must be from 1 to 100"));
    }
    if query.chars().count() > 256 {
        return Err(invalid(
            "finding query must be text of at most 256 characters",
        ));
    }
    if let Some(url) = url {
        if url.is_empty() || url.chars().count() > 8192 {
            return Err(invalid(
                "finding URL must be exact nonempty text of at most 8192 characters",
            ));
        }
    }
    if !FINDING_SORTS.contains(&sort) {
        return Err(invalid(
            "finding sort must be severity, check, target_url or id",
        ));
    }
    if group_by.is_some_and(|group| !FINDING_GROUPS.contains(&group)) {
        return Err(invalid("finding group must be check or section"));
    }
    let row = match source {
        ScanSource::Project {
            directory,
            scan_uuid,
        } => scan_row(&load_project(directory)?, scan_uuid)?,
        ScanSource::File(path) => match resource_scan(path)? {
            Some(row) => row,
            None => crate::history::metadata(path)?,
        },
    };
    let path = Path::new(row["path"].as_str().unwrap_or_default());
    if !audit_v2_path(path).exists() {
        return Err(invalid("retained scan audit has no readable finding list"));
    }
    let reader = AuditV2Reader::new(path, true, true, None)?;
    let filter = finding_filter(&reader, query, url);
    let (source_count, matched_count, group_count, items) = if let Some(group) = group_by {
        let by_section = group == "section";
        let (source, matched, groups, items) =
            grouped_findings(&reader, offset, limit, by_section, &filter.0, &filter.1)?;
        (source, matched, Some(groups), items)
    } else {
        let (source, matched, selected, sizes, via) =
            v2_findings_page(&reader, offset, limit, filter, sort, descending)?;
        let items = selected
            .iter()
            .map(|(ordinal, issue)| {
                let group_id = issue.get("group_id").and_then(Value::as_str);
                let affected = group_id.and_then(|id| sizes.get(id));
                let via_flag = group_id.is_some_and(|id| via.iter().any(|v| v == id));
                Value::Object(finding_summary(issue, *ordinal, affected, via_flag))
            })
            .collect();
        (source, matched, None, items)
    };
    reader.close();
    let returned = items.len() as i64;
    let row_count = group_count.unwrap_or(matched_count);
    let next = if offset + returned < row_count {
        Value::from(offset + returned)
    } else {
        Value::Null
    };
    let mut counts = json!({
        "source": source_count, "matched": matched_count, "returned": returned
    });
    let mut order = json!({"field": sort, "direction": if descending { "desc" } else { "asc" }});
    if let Some(groups) = group_count {
        counts["groups"] = json!(groups);
        order = json!({"field": "severity, findings", "direction": "desc"});
    }
    Ok(json!({
        "ok": true,
        "scan": {
            "uuid": row.get("uuid").cloned().unwrap_or(Value::Null),
            "source_kind": row.get("source_kind").cloned().unwrap_or(Value::Null),
            "lifecycle": row.get("lifecycle").cloned().unwrap_or(Value::Null),
            "finish_reason": row.get("finish_reason").cloned().unwrap_or(Value::Null),
            "path": row.get("path").cloned().unwrap_or(Value::Null),
        },
        "query": query,
        "sort": order,
        "counts": counts,
        "pagination": {
            "offset": offset,
            "limit": limit,
            "next_offset": next,
            "previous_offset": if offset > 0 { Value::from(offset.saturating_sub(limit)) } else { Value::Null },
            "truncated": offset + returned < row_count,
        },
        "items": items,
    })
    .as_object()
    .cloned()
    .unwrap_or_default())
}

/// The identity of a `scan.v2` file (a crawl with `resources.fetch`), which the
/// history reader does not open; `None` for every other file.
fn resource_scan(path: &Path) -> Result<Option<Map<String, Value>>, StoreError> {
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY;
    let Ok(con) = rusqlite::Connection::open_with_flags(path, flags) else {
        return Ok(None);
    };
    let version = con.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0));
    if version != Ok(2) {
        return Ok(None);
    }
    let row = con.query_row(
        "SELECT scan_uuid,source_kind,lifecycle,finish_reason FROM scan",
        [],
        |row| {
            let text = |at: usize| row.get::<_, Option<String>>(at);
            Ok(json!({"uuid": text(0)?, "source_kind": text(1)?,
                      "lifecycle": text(2)?, "finish_reason": text(3)?}))
        },
    )?;
    let mut row = row.as_object().cloned().unwrap_or_default();
    let file = path.real_path().unwrap_or_else(|_| path.to_path_buf());
    row.insert("path".into(), json!(file.display().to_string()));
    Ok(Some(row))
}

/// The file of a project's named scan, the latest one by default.
pub fn project_scan(directory: &str, scan_uuid: Option<&str>) -> Result<String, StoreError> {
    let row = scan_row(&load_project(directory)?, scan_uuid)?;
    Ok(row["path"].as_str().unwrap_or_default().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_scans_directory_is_named() {
        let base = std::env::temp_dir().join(format!("sh-finding-page-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let error = load_project(base.to_str().unwrap())
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("project scans directory is missing or unsafe"),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_project_with_the_legacy_format_tag_loads() {
        let base = std::env::temp_dir().join(format!("sh-finding-legacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("scans")).unwrap();
        std::fs::create_dir_all(base.join("reports")).unwrap();
        std::fs::write(base.join("log.md"), "").unwrap();
        for format in ["seohead.project.v1", "spiderhead.project.v1"] {
            let manifest = json!({
                "format": format, "version": 1,
                "project_uuid": "f5d60bac-a0fa-44de-adc0-54abc7d9e31f",
                "created_at": "2026-10-24T17:25:11.003179Z",
                "site": {"host": "site.test", "label": "Site", "target": "https://site.test/"},
                "facts": [], "template_references": [], "profile_references": [],
                "artifact_directories": {"log": "log.md", "reports": "reports", "scans": "scans"},
            });
            std::fs::write(base.join("project.json"), manifest.to_string()).unwrap();
            let loaded = load_project(base.to_str().unwrap());
            assert!(loaded.is_ok(), "{format}: {:?}", loaded.err());
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn page_bounds_reject_bad_offset_and_sort() {
        let error = findings_page(
            ScanSource::File(Path::new("x")),
            -1,
            50,
            "",
            None,
            "severity",
            false,
            None,
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            error,
            "invalid artifact: finding offset must be non-negative"
        );
        let error = findings_page(
            ScanSource::File(Path::new("x")),
            0,
            50,
            "",
            None,
            "bogus",
            false,
            None,
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            error,
            "invalid artifact: finding sort must be severity, check, target_url or id"
        );
    }

    #[test]
    fn sections_ignore_the_language_folder() {
        for (url, expected) in [
            ("https://a.test", "/"),
            ("https://a.test/ru", "/"),
            ("https://a.test/ru/blog/post", "/blog/*"),
            ("https://a.test/pt-br/blog/post?x=/y/z", "/blog/*"),
            ("https://a.test/blog/post", "/blog/*"),
            ("https://a.test/about?from=/ru/x", "/about"),
            ("https://a.test/seo-tools/x", "/seo-tools/*"),
        ] {
            assert_eq!(section(url), expected, "{url}");
        }
    }

    #[test]
    fn long_details_are_cut_and_named() {
        let mut truncated = Vec::new();
        let details = json!({"a": [1, 2, 3, 4, 5, 6], "b": {"c": "x".repeat(600)}, "d": 1});
        let cut = bounded(&details, "details", &mut truncated);
        assert_eq!(cut["a"], json!([1, 2, 3, 4, 5]));
        assert_eq!(cut["b"]["c"].as_str().unwrap().chars().count(), 501);
        assert_eq!(cut["d"], 1);
        assert_eq!(truncated, ["details.a", "details.b.c"]);
    }

    #[test]
    fn a_scan_file_outside_a_project_is_read_directly() {
        let dir = std::env::temp_dir().join(format!("sh-finding-file-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let raw =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/golden/raw-scans/errors");
        for name in ["scan.sqlite", "scan.sqlite.audit-v2.sqlite"] {
            std::fs::copy(raw.join(name), dir.join(name)).unwrap();
        }
        let file = dir.join("scan.sqlite");
        let page = findings_page(
            ScanSource::File(&file),
            0,
            5,
            "",
            None,
            "severity",
            false,
            None,
        );
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(page.unwrap()["ok"], true);
    }
}
