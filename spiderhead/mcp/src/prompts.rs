//! MCP prompts: reusable, parameterised task briefs served from `data/prompts.json`.
//!
//! A prompt is a user message with `{{name}}` placeholders; `prompts/get`
//! fills them from the caller's arguments and refuses a missing required one.

use std::sync::LazyLock;

use serde_json::{json, Value};

const PACKAGED: &str = include_str!("../data/prompts.json");

static PROMPTS: LazyLock<Vec<Value>> = LazyLock::new(|| {
    serde_json::from_str(PACKAGED).unwrap_or_else(|e| panic!("embedded prompts are invalid: {e}"))
});

/// The `prompts/list` entries: name, title, description and arguments.
pub fn list() -> Vec<Value> {
    PROMPTS
        .iter()
        .map(|p| {
            json!({
                "name": p["name"], "title": p["title"],
                "description": p["description"], "arguments": p["arguments"],
            })
        })
        .collect()
}

/// The `prompts/get` result, or the message of the refusal.
pub fn get(name: &str, arguments: &Value) -> Result<Value, String> {
    let prompt = PROMPTS
        .iter()
        .find(|p| p["name"] == name)
        .ok_or_else(|| format!("Unknown prompt: {name}"))?;
    let mut text = prompt["template"].as_str().unwrap_or_default().to_owned();
    for argument in prompt["arguments"].as_array().into_iter().flatten() {
        let key = argument["name"].as_str().unwrap_or_default();
        let value = arguments
            .get(key)
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty());
        match value {
            Some(v) => text = text.replace(&format!("{{{{{key}}}}}"), v),
            None if argument["required"] == json!(true) => {
                return Err(format!("Missing required argument: {key}"))
            }
            None => text = text.replace(&format!("{{{{{key}}}}}"), "(not given)"),
        }
    }
    Ok(json!({
        "description": prompt["description"],
        "messages": [{"role": "user", "content": {"type": "text", "text": text}}],
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_prompt_declares_its_placeholders() {
        assert!(!list().is_empty());
        for p in PROMPTS.iter() {
            let template = p["template"].as_str().unwrap_or_default();
            let declared: Vec<&str> = p["arguments"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| a["name"].as_str())
                .collect();
            for d in &declared {
                assert!(
                    template.contains(&format!("{{{{{d}}}}}")),
                    "{} lacks {d}",
                    p["name"]
                );
            }
            let rest = declared.iter().fold(template.to_owned(), |t, d| {
                t.replace(&format!("{{{{{d}}}}}"), "")
            });
            assert!(
                !rest.contains("{{"),
                "{} has an undeclared placeholder",
                p["name"]
            );
        }
    }

    #[test]
    fn get_fills_arguments_and_requires_the_mandatory_ones() {
        let ok = get(
            "agent-readiness-audit",
            &json!({"url": "https://example.com"}),
        )
        .unwrap();
        assert!(ok["messages"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("https://example.com"));
        assert!(get("agent-readiness-audit", &json!({})).is_err());
        assert!(get("nope", &json!({})).is_err());
    }
}
