//! Arsenkin task tools (clustering, top, positions, ...) behind one generic handler.
//!
//! Every tool validates its required fields, passes the spend gate (the estimate is the
//! number of queries), creates the task, and answers the raw provider result plus a parsed
//! form where the provider documents the shape. The charge and `task_id` are journaled when
//! the task is created, so `wait=false` or a timeout never loses a paid result: collect it
//! later, free, with `arsenkin_result`.

use serde_json::{json, Value};

use spiderhead_sources::arsenkin::{
    build_request, parse_tool_result, ArsEnv, ArsError, Client, ClientArgs, TOOLS,
};
use spiderhead_sources::text_rules;

use crate::error::ToolError;

use super::sources_net::{environment, fail, run, transport};
use super::sources_yandex::{arsenkin_failure, paid_gate};
use super::{kwargs, opt, opt_bool, opt_str};

/// The MCP tools this module gates; each must refuse without `confirm_paid`.
pub const ARSENKIN_PAID_TOOLS: [&str; 11] = [
    "seo_arsenkin_clustering",
    "seo_arsenkin_check_top",
    "seo_arsenkin_positions",
    "seo_arsenkin_commerce",
    "seo_arsenkin_relevant_url",
    "seo_arsenkin_suggest",
    "seo_arsenkin_check_h",
    "seo_arsenkin_ai_serp",
    "seo_arsenkin_paa",
    "seo_arsenkin_iks",
    "seo_arsenkin_whois",
];

/// Validate, gate, create the task and (by default) wait for its result.
fn run_tool(tool: &str, args: &Value) -> Result<Value, ToolError> {
    let args = kwargs(args);
    let request = build_request(tool, &args).map_err(fail)?;
    let operation = format!("arsenkin-{tool}");
    if let Some(refusal) = paid_gate(&args, &operation, "queries", request.queries) {
        return Ok(refusal);
    }
    let wait = opt_bool(&args, "wait").unwrap_or(true);
    let (host, root) = environment();
    let transport = transport()?;
    let env = ArsEnv::live(&host, &root, &transport);
    let client = match Client::new(&env, ClientArgs::default()) {
        Ok(client) => client,
        Err(error) => return arsenkin_failure(error, None),
    };
    let task = match run(client.set_task(&json!(tool), &request.payload))? {
        Ok(task) => task,
        Err(error) => return arsenkin_failure(error, None),
    };
    if !wait {
        return Ok(json!({
            "ok": true,
            "tool": tool,
            "task_id": task["task_id"],
            "cost": task["cost"],
            "queries": request.queries,
            "note": "task created and billed; collect the result later with arsenkin-result and this task_id",
        }));
    }
    let timeout = opt(&args, "timeout").cloned();
    let outcome = run(client.wait(&task["task_id"], timeout.as_ref(), None))?;
    match outcome {
        Ok(result) => {
            let raw = result.get("result").cloned().unwrap_or(result);
            let mut document = json!({
                "ok": true,
                "tool": tool,
                "task_id": task["task_id"],
                "cost": task["cost"],
                "queries": request.queries,
                "result": raw,
            });
            if let Some(parsed) = parse_tool_result(tool, &raw) {
                document["parsed"] = parsed;
            }
            Ok(document)
        }
        Err(error) => arsenkin_failure(error, Some(&task)),
    }
}

macro_rules! arsenkin_tool {
    ($($handler:ident => $tool:literal),* $(,)?) => {
        $(
            #[doc = concat!("`arsenkin-", $tool, "`: paid Arsenkin task, see the module docs.")]
            pub fn $handler(args: &Value) -> Result<Value, ToolError> {
                run_tool($tool, args)
            }
        )*
    };
}

arsenkin_tool! {
    arsenkin_clustering => "clustering",
    arsenkin_check_top => "check-top",
    arsenkin_positions => "positions",
    arsenkin_commerce => "commerce",
    arsenkin_relevant_url => "relevant-url",
    arsenkin_suggest => "suggest",
    arsenkin_check_h => "check-h",
    arsenkin_ai_serp => "ai-serp",
    arsenkin_paa => "paa",
    arsenkin_iks => "iks",
    arsenkin_whois => "whois",
}

/// `arsenkin_result`: collect an already-paid task by `task_id`; free, never creates a task.
pub fn arsenkin_result(args: &Value) -> Result<Value, ToolError> {
    let args = kwargs(args);
    let Some(task_id) = opt(&args, "task_id").filter(|v| !v.is_null()) else {
        return Err(fail("task_id required"));
    };
    let Ok(id) = text_rules::to_int(task_id) else {
        return Err(fail("task_id must be an integer"));
    };
    let tool = opt_str(&args, "tool");
    if let Some(name) = tool {
        if !TOOLS.iter().any(|spec| spec.name == name) {
            return Err(fail(format!("unknown Arsenkin tool {name}")));
        }
    }
    let (host, root) = environment();
    let transport = transport()?;
    let env = ArsEnv::live(&host, &root, &transport);
    let client = match Client::new(&env, ClientArgs::default()) {
        Ok(client) => client,
        Err(error) => return arsenkin_failure(error, None),
    };
    let outcome = run(async {
        let (status, _) = client.check(&json!(id)).await?;
        if status.as_str() != Some("finish") {
            return Ok::<_, ArsError>((status, None));
        }
        let result = client.get(&json!(id)).await?;
        Ok((status, Some(result)))
    })?;
    match outcome {
        Err(error) => arsenkin_failure(error, Some(&json!({"task_id": id, "cost": null}))),
        Ok((status, None)) => Ok(json!({
            "ok": true, "task_id": id, "status": status, "finished": false,
            "note": "the task has not finished; ask again later, nothing is charged for asking",
        })),
        Ok((status, Some(result))) => {
            let raw = result.get("result").cloned().unwrap_or(result);
            let mut document = json!({
                "ok": true, "task_id": id, "status": status, "finished": true, "result": raw,
            });
            if let Some(parsed) = tool.and_then(|name| parse_tool_result(name, &raw)) {
                document["parsed"] = parsed;
            }
            Ok(document)
        }
    }
}
