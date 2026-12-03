//! Per-tool request contracts for the Arsenkin task tools driven through `set_task`.
//!
//! One table (`TOOLS`) names each tool's fields and constraints, so required-field and range
//! checks run before any spend gate or request: a payload the provider would answer with a 422
//! is refused locally. Result parsing is limited to shapes the provider documents.

use super::*;

/// How one request field is typed on the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A non-empty string.
    Text,
    /// An integer.
    Int,
    /// A boolean.
    Bool,
    /// A list of non-empty strings.
    TextList,
    /// A list of search-engine objects: `{type, region[, depth]}`.
    EngineList,
}

/// One request field of a tool.
#[derive(Clone, Copy, Debug)]
pub struct Field {
    /// Provider field name.
    pub name: &'static str,
    /// Wire type.
    pub kind: Kind,
    /// Refused locally when absent.
    pub required: bool,
    /// Allowed integer or text values when the provider documents a closed set.
    pub allowed: &'static [&'static str],
}

/// One Arsenkin tool: its provider `tools_name` and request fields.
#[derive(Clone, Copy, Debug)]
pub struct ToolSpec {
    /// Provider `tools_name`, also the suffix of the `arsenkin-<tool>` command.
    pub name: &'static str,
    /// Request fields other than the shared gate arguments.
    pub fields: &'static [Field],
    /// Most entries `queries` may hold.
    pub max_queries: usize,
}

const fn f(name: &'static str, kind: Kind, required: bool) -> Field {
    Field {
        name,
        kind,
        required,
        allowed: &[],
    }
}

const fn closed(
    name: &'static str,
    kind: Kind,
    required: bool,
    allowed: &'static [&'static str],
) -> Field {
    Field {
        name,
        kind,
        required,
        allowed,
    }
}

const QUERIES: Field = f("queries", Kind::TextList, true);
const SE: Field = f("se", Kind::Int, true);
const REGION: Field = f("region", Kind::Int, true);
const MODE: Field = closed("mode", Kind::Text, true, &["key", "url"]);

/// `max_queries` for tools the provider documents without a lower cap.
const MANY: usize = 10_000;

/// Every wired tool in priority order.
pub const TOOLS: [ToolSpec; 11] = [
    ToolSpec {
        name: "clustering",
        fields: &[
            QUERIES,
            SE,
            REGION,
            closed("group", Kind::Text, true, &["hard", "soft"]),
            f("count", Kind::Int, true),
            closed("depth", Kind::Int, false, &["10", "20", "30"]),
            closed(
                "ws",
                Kind::TextList,
                false,
                &["base", "quoted", "overal", "exact"],
            ),
        ],
        max_queries: MANY,
    },
    ToolSpec {
        name: "check-top",
        fields: &[
            QUERIES,
            closed(
                "se",
                Kind::EngineList,
                true,
                &["1", "2", "3", "11", "12", "20", "21"],
            ),
            f("depth", Kind::Int, false),
            f("is_snippet", Kind::Bool, false),
        ],
        max_queries: MANY,
    },
    ToolSpec {
        name: "positions",
        fields: &[
            QUERIES,
            f("url", Kind::Text, true),
            closed("se", Kind::EngineList, true, &["2", "11", "12"]),
            closed("format", Kind::Int, false, &["0", "1"]),
        ],
        max_queries: MANY,
    },
    ToolSpec {
        name: "commerce",
        fields: &[QUERIES, SE, REGION],
        max_queries: MANY,
    },
    ToolSpec {
        name: "relevant-url",
        fields: &[QUERIES, f("host", Kind::Text, true), SE, REGION],
        max_queries: MANY,
    },
    ToolSpec {
        name: "suggest",
        fields: &[
            QUERIES,
            closed("se", Kind::Int, true, &["1", "2", "3"]),
            closed(
                "check",
                Kind::TextList,
                true,
                &[
                    "nrm", "spc", "lat", "cyr", "dig", "loc", "sho", "quo", "otzyv",
                ],
            ),
            f("region", Kind::Int, false),
            closed("depth", Kind::Int, false, &["1", "2", "3"]),
        ],
        max_queries: MANY,
    },
    ToolSpec {
        name: "check-h",
        fields: &[MODE, QUERIES, SE, REGION, f("depth", Kind::Int, false)],
        // The provider rejects more than one phrase per task with a 500.
        max_queries: 1,
    },
    ToolSpec {
        name: "ai-serp",
        fields: &[
            QUERIES,
            SE,
            REGION,
            f("host", Kind::Text, true),
            f("brands", Kind::TextList, false),
        ],
        max_queries: MANY,
    },
    ToolSpec {
        name: "paa",
        fields: &[
            QUERIES,
            SE,
            REGION,
            closed("depth", Kind::Int, false, &["2", "3"]),
            f("count", Kind::Int, false),
        ],
        max_queries: MANY,
    },
    ToolSpec {
        name: "iks",
        fields: &[MODE, QUERIES, SE, REGION, f("depth", Kind::Int, false)],
        max_queries: MANY,
    },
    ToolSpec {
        name: "whois",
        fields: &[QUERIES],
        max_queries: 500,
    },
];

/// Most `brands` the `ai-serp` tool accepts.
pub const AI_SERP_MAX_BRANDS: usize = 10;

/// The spec for a provider tool name.
pub fn tool_spec(name: &str) -> Option<&'static ToolSpec> {
    TOOLS.iter().find(|spec| spec.name == name)
}

/// A request that passed local validation.
#[derive(Clone, Debug)]
pub struct ToolRequest {
    /// The `/set` `data` object.
    pub payload: Value,
    /// Unit count for the spend estimate: the number of queries.
    pub queries: usize,
}

fn int_of(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) if text_rules::is_int(value) => n.as_i64(),
        Value::String(s) => {
            let t = s.trim();
            t.parse::<i64>().ok().filter(|_| !t.is_empty())
        }
        _ => None,
    }
}

fn check_allowed(spec: &Field, text: &str, tool: &str) -> Result<(), String> {
    if spec.allowed.is_empty() || spec.allowed.contains(&text) {
        return Ok(());
    }
    Err(format!(
        "arsenkin-{tool}: {} must be one of {}, got {text}",
        spec.name,
        spec.allowed.join(", ")
    ))
}

fn text_list(value: &Value, label: &str) -> Result<Vec<String>, String> {
    let Some(items) = value.as_array() else {
        return Err(format!("{label} must be a list of strings"));
    };
    let mut out = Vec::new();
    for item in items {
        let Some(text) = item.as_str() else {
            return Err(format!("{label} must be a list of strings"));
        };
        let text = text.trim();
        if !text.is_empty() {
            out.push(text.to_owned());
        }
    }
    Ok(out)
}

/// One `se` entry: `type` and `region` ints, `depth` optional; allowed `type` values per tool.
fn engine_entry(
    entry: &Value,
    field: &Field,
    tool: &str,
    allow_depth: bool,
) -> Result<Value, String> {
    let Some(object) = entry.as_object() else {
        return Err(format!(
            "arsenkin-{tool}: each se entry must be an object like {{\"type\": 2, \"region\": 225}}"
        ));
    };
    let Some(kind) = object.get("type").and_then(int_of) else {
        return Err(format!(
            "arsenkin-{tool}: every se entry needs an integer type"
        ));
    };
    check_allowed(field, &kind.to_string(), tool)?;
    let Some(region) = object.get("region").and_then(int_of) else {
        return Err(format!(
            "arsenkin-{tool}: every se entry needs an integer region"
        ));
    };
    let mut out = Map::new();
    out.insert("type".to_owned(), json!(kind));
    out.insert("region".to_owned(), json!(region));
    if let Some(depth) = object.get("depth").filter(|v| !v.is_null()) {
        if !allow_depth {
            return Err(format!(
                "arsenkin-{tool}: depth belongs outside se for this tool"
            ));
        }
        let Some(depth) = int_of(depth) else {
            return Err(format!("arsenkin-{tool}: se depth must be an integer"));
        };
        if ![30, 50, 100].contains(&depth) {
            return Err(format!(
                "arsenkin-{tool}: se depth must be one of 30, 50, 100, got {depth}"
            ));
        }
        out.insert("depth".to_owned(), json!(depth));
    }
    Ok(Value::Object(out))
}

/// The `se` list: given explicitly, or built from the `se_type` + `region` shorthand.
fn engines(args: &Map<String, Value>, field: &Field, tool: &str) -> Result<Option<Value>, String> {
    let allow_depth = tool == "positions";
    if let Some(list) = args.get("se").filter(|v| !v.is_null()) {
        let Some(entries) = list.as_array() else {
            return Err(format!(
                "arsenkin-{tool}: se must be a list of {{\"type\", \"region\"}} objects"
            ));
        };
        if entries.is_empty() {
            return Err(format!("arsenkin-{tool}: se must not be empty"));
        }
        let built: Result<Vec<Value>, String> = entries
            .iter()
            .map(|entry| engine_entry(entry, field, tool, allow_depth))
            .collect();
        return built.map(|items| Some(Value::Array(items)));
    }
    let Some(kind) = args.get("se_type").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let mut entry = Map::new();
    entry.insert("type".to_owned(), kind.clone());
    if let Some(region) = args.get("region").filter(|v| !v.is_null()) {
        entry.insert("region".to_owned(), region.clone());
    }
    if allow_depth {
        if let Some(depth) = args.get("depth").filter(|v| !v.is_null()) {
            entry.insert("depth".to_owned(), depth.clone());
        }
    }
    engine_entry(&Value::Object(entry), field, tool, allow_depth)
        .map(|item| Some(Value::Array(vec![item])))
}

/// Validate `args` against the tool's table and build the `/set` payload.
///
/// `args` may also carry an `extra` object of provider fields the table does not model; it
/// is merged in but cannot overwrite a validated field. Gate and runtime arguments
/// (`confirm_paid`, `max_units`, `wait`, `timeout`) are not part of the payload.
pub fn build_request(tool: &str, args: &Map<String, Value>) -> Result<ToolRequest, String> {
    let Some(spec) = tool_spec(tool) else {
        return Err(format!("unknown Arsenkin tool {tool}"));
    };
    let mut payload = Map::new();
    for field in spec.fields {
        let given = args.get(field.name).filter(|v| !v.is_null());
        if field.kind == Kind::EngineList {
            match engines(args, field, tool)? {
                Some(list) => {
                    payload.insert(field.name.to_owned(), list);
                }
                None if field.required => {
                    return Err(format!(
                        "arsenkin-{tool}: se required (a list of {{\"type\", \"region\"}} objects, or se_type with region)"
                    ));
                }
                None => {}
            }
            continue;
        }
        let Some(value) = given else {
            if field.required {
                return Err(format!("arsenkin-{tool}: {} required", field.name));
            }
            continue;
        };
        let label = format!("arsenkin-{tool}: {}", field.name);
        match field.kind {
            Kind::Text => {
                let Some(text) = value.as_str().map(str::trim).filter(|t| !t.is_empty()) else {
                    return Err(format!("{label} must be a non-empty string"));
                };
                check_allowed(field, text, tool)?;
                payload.insert(field.name.to_owned(), json!(text));
            }
            Kind::Int => {
                let Some(number) = int_of(value) else {
                    return Err(format!("{label} must be an integer"));
                };
                check_allowed(field, &number.to_string(), tool)?;
                payload.insert(field.name.to_owned(), json!(number));
            }
            Kind::Bool => {
                let Some(flag) = value.as_bool() else {
                    return Err(format!("{label} must be a boolean"));
                };
                payload.insert(field.name.to_owned(), json!(flag));
            }
            Kind::TextList => {
                let items = text_list(value, &label)?;
                if items.is_empty() {
                    return Err(format!("{label} must not be empty"));
                }
                for item in &items {
                    check_allowed(field, item, tool)?;
                }
                payload.insert(field.name.to_owned(), json!(items));
            }
            Kind::EngineList => {}
        }
    }
    tool_rules(tool, &payload)?;
    let queries = payload
        .get("queries")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    if queries > spec.max_queries {
        return Err(format!(
            "arsenkin-{tool}: {queries} queries given, the provider accepts at most {} per task",
            spec.max_queries
        ));
    }
    if let Some(extra) = args.get("extra").filter(|v| !v.is_null()) {
        let Some(extra) = extra.as_object() else {
            return Err(format!("arsenkin-{tool}: extra must be an object"));
        };
        for (key, value) in extra {
            if payload.contains_key(key) {
                return Err(format!(
                    "arsenkin-{tool}: extra.{key} would overwrite a validated field; set {key} directly"
                ));
            }
            payload.insert(key.clone(), value.clone());
        }
    }
    Ok(ToolRequest {
        payload: Value::Object(payload),
        queries,
    })
}

/// Cross-field rules the provider enforces with a 422.
fn tool_rules(tool: &str, payload: &Map<String, Value>) -> Result<(), String> {
    match tool {
        "clustering" => {
            let count = payload.get("count").and_then(Value::as_i64).unwrap_or(0);
            if !(2..=10).contains(&count) {
                return Err(format!(
                    "arsenkin-clustering: count must be 2 to 10, got {count}"
                ));
            }
            if payload.get("group") == Some(&json!("soft")) {
                let has_base = payload
                    .get("ws")
                    .and_then(Value::as_array)
                    .is_some_and(|ws| ws.contains(&json!("base")));
                if !has_base {
                    return Err(
                        "arsenkin-clustering: group=soft requires ws to include base \
                         (the provider answers 422 otherwise); pass ws=[\"base\"] or [\"base\", \"exact\"]"
                            .to_owned(),
                    );
                }
            }
        }
        "check-top" => {
            if let Some(depth) = payload.get("depth").and_then(Value::as_i64) {
                if !(1..=100).contains(&depth) {
                    return Err(format!(
                        "arsenkin-check-top: depth must be 1 to 100, got {depth}"
                    ));
                }
            }
        }
        "ai-serp" => {
            let brands = payload
                .get("brands")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            if brands > AI_SERP_MAX_BRANDS {
                return Err(format!(
                    "arsenkin-ai-serp: at most {AI_SERP_MAX_BRANDS} brands, got {brands}"
                ));
            }
        }
        "paa" => {
            if let Some(count) = payload.get("count").and_then(Value::as_i64) {
                if count < 1 {
                    return Err(format!(
                        "arsenkin-paa: count must be at least 1, got {count}"
                    ));
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// The clusters of a finished `clustering` task, from the documented shape
/// `clustering.clustered = {name: {words: {phrase: {ws, ws_strict, agregators, toponim}}}}`.
pub fn parse_clustering(result: &Value) -> Value {
    let mut node = result;
    if node.get("clustering").is_none() {
        if let Some(inner) = node.get("result").or_else(|| node.get("data")) {
            node = inner;
        }
    }
    let clustered = node
        .get("clustering")
        .and_then(|c| c.get("clustered"))
        .and_then(Value::as_object);
    let Some(clustered) = clustered else {
        return json!({
            "clusters": [],
            "warnings": ["clustering result has no clustering.clustered mapping to parse"],
        });
    };
    let mut clusters = Vec::new();
    let mut warnings: Vec<Value> = Vec::new();
    for (name, body) in clustered {
        let Some(words) = body.get("words").and_then(Value::as_object) else {
            warnings.push(json!(format!("cluster {name}: no words mapping")));
            continue;
        };
        let queries: Vec<Value> = words
            .iter()
            .map(|(phrase, stats)| {
                json!({
                    "query": phrase,
                    "ws": stats.get("ws").cloned().unwrap_or(Value::Null),
                    "ws_strict": stats.get("ws_strict").cloned().unwrap_or(Value::Null),
                    "agregators": stats.get("agregators").cloned().unwrap_or(Value::Null),
                    "toponim": stats.get("toponim").cloned().unwrap_or(Value::Null),
                })
            })
            .collect();
        clusters.push(json!({"name": name, "size": queries.len(), "queries": queries}));
    }
    json!({"clusters": clusters, "warnings": warnings})
}

/// The parsed form of a finished task, where the provider documents its shape.
pub fn parse_tool_result(tool: &str, result: &Value) -> Option<Value> {
    match tool {
        "clustering" => Some(parse_clustering(result)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn soft_clustering_without_base_is_refused() {
        let base = json!({
            "queries": ["a b"], "se": 1, "region": 225, "group": "soft", "count": 3,
        });
        let err = build_request("clustering", &args(base.clone())).expect_err("no ws");
        assert!(err.contains("requires ws to include base"), "{err}");
        let mut exact = base.clone();
        exact["ws"] = json!(["exact"]);
        assert!(build_request("clustering", &args(exact)).is_err());
        let mut ok = base;
        ok["ws"] = json!(["base", "exact"]);
        let request = build_request("clustering", &args(ok)).expect("soft with base");
        assert_eq!(request.payload["ws"], json!(["base", "exact"]));
        assert_eq!(request.queries, 1);
    }

    #[test]
    fn hard_clustering_needs_no_ws() {
        let request = build_request(
            "clustering",
            &args(
                json!({"queries": ["a", "b"], "se": 1, "region": 225, "group": "hard", "count": 2}),
            ),
        )
        .expect("hard");
        assert_eq!(request.queries, 2);
        assert!(request.payload.get("ws").is_none());
    }

    #[test]
    fn engine_shorthand_builds_one_entry() {
        let request = build_request(
            "positions",
            &args(json!({"queries": ["a"], "url": "https://example.com/", "se_type": 2, "region": 213, "depth": 50})),
        )
        .expect("shorthand");
        assert_eq!(
            request.payload["se"],
            json!([{"type": 2, "region": 213, "depth": 50}])
        );
        let bad = build_request(
            "positions",
            &args(json!({"queries": ["a"], "url": "u", "se": [{"type": 3, "region": 1}]})),
        );
        assert!(bad
            .expect_err("type 3")
            .contains("must be one of 2, 11, 12"));
    }

    #[test]
    fn check_h_takes_one_query() {
        let err = build_request(
            "check-h",
            &args(json!({"mode": "key", "queries": ["a", "b"], "se": 1, "region": 225})),
        )
        .expect_err("two queries");
        assert!(err.contains("at most 1"), "{err}");
    }

    #[test]
    fn required_fields_and_closed_sets_are_checked_per_tool() {
        assert!(build_request("whois", &args(json!({}))).is_err());
        assert!(build_request("suggest", &args(json!({"queries": ["a"], "se": 1}))).is_err());
        assert!(build_request(
            "iks",
            &args(json!({"mode": "x", "queries": ["a"], "se": 1, "region": 1}))
        )
        .is_err());
        assert!(build_request(
            "relevant-url",
            &args(json!({"queries": ["a"], "se": 1, "region": 1}))
        )
        .is_err());
        let too_many = vec!["d.example"; 501];
        assert!(build_request("whois", &args(json!({"queries": too_many}))).is_err());
    }

    #[test]
    fn extra_cannot_overwrite_validated_fields() {
        let err = build_request(
            "commerce",
            &args(json!({"queries": ["a"], "se": 1, "region": 225, "extra": {"region": 2}})),
        )
        .expect_err("overwrite");
        assert!(err.contains("extra.region"));
        let request = build_request(
            "commerce",
            &args(json!({"queries": ["a"], "se": 1, "region": 225, "extra": {"main": true}})),
        )
        .expect("extra");
        assert_eq!(request.payload["main"], json!(true));
    }

    #[test]
    fn every_tool_has_a_unique_name_and_required_queries() {
        let mut names: Vec<&str> = TOOLS.iter().map(|t| t.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), TOOLS.len());
        assert!(TOOLS
            .iter()
            .all(|t| t.fields.iter().any(|f| f.name == "queries" && f.required)));
    }
}
