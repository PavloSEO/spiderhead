//! The three commands whose terminal shape is their own: `doctor` (a component
//! list or `--json`), `update-check` and `update-download` (the bare result
//! document, no `spiderhead: <cmd>` banner). They call the shared handlers.

use serde_json::{json, Map, Value};

use spiderhead_mcp::error::ToolError;

use crate::exit::handler_failed;
use crate::registry::{CommandHandler, Registry};
use crate::{CliError, ExitCode, Output, ParsedCommand};

/// Register the terminal-shape commands over the shared handlers.
pub fn register(registry: &mut Registry) {
    registry.register("doctor", Box::new(Doctor));
    // `sf doctor` takes the same --config / --sf-cli and reports the same checks.
    registry.register("sf doctor", Box::new(Doctor));
    registry.register("version", Box::new(Version));
    registry.register("mcp", Box::new(Mcp));
    registry.register("update-check", Box::new(Update("update_check")));
    registry.register("update-download", Box::new(Update("update_download")));
}

/// `spiderhead mcp`: the stdio server with a profile, or the client settings.
struct Mcp;

impl CommandHandler for Mcp {
    fn run(&self, cmd: &ParsedCommand, out: &mut Output) -> Result<ExitCode, CliError> {
        let text = |name: &str| cmd.values.get(name).and_then(Value::as_str);
        let mut args = Vec::new();
        if let Some(profile) = text("profile") {
            args.extend(["--profile".to_owned(), profile.to_owned()]);
        }
        if text("action") != Some("config") {
            return Ok(ExitCode(spiderhead_mcp::stdio::run(
                "spiderhead mcp",
                args.into_iter(),
            )));
        }
        let program = std::env::current_exe()
            .map_or_else(|_| "spiderhead".to_owned(), |p| p.display().to_string());
        out.println(&client_settings(
            text("client").unwrap_or("claude-code"),
            &program,
            &args,
        ));
        Ok(ExitCode::SUCCESS)
    }
}

/// What to run or paste so that `client` starts this program as an MCP server.
fn client_settings(client: &str, program: &str, args: &[String]) -> String {
    let mut words = vec!["mcp".to_owned()];
    words.extend_from_slice(args);
    if let "claude-code" | "codex" = client {
        let tool = if client == "codex" { "codex" } else { "claude" };
        // A single-quoted path survives spaces in any POSIX shell.
        let program = if program.contains([' ', '\'']) {
            format!("'{}'", program.replace('\'', "'\\''"))
        } else {
            program.to_owned()
        };
        return format!("{tool} mcp add spiderhead -- {program} {}", words.join(" "));
    }
    let entry = json!({"mcpServers": {"spiderhead": {"command": program, "args": words}}});
    serde_json::to_string_pretty(&entry).unwrap_or_default()
}

/// `spiderhead version`: the core version, output formats and command count of
/// this build — the answer `--version` cannot give.
struct Version;

impl CommandHandler for Version {
    fn run(&self, _cmd: &ParsedCommand, out: &mut Output) -> Result<ExitCode, CliError> {
        out.emit(&json!({
            "ok": true,
            "version": env!("CARGO_PKG_VERSION"),
            "formats": ["json", "csv", "table"],
            "commands": spiderhead_mcp::handlers::registry().len(),
        }));
        Ok(ExitCode::SUCCESS)
    }
}

/// The set options of a command as handler kwargs, renaming dests to parameter names.
fn collect(cmd: &ParsedCommand, renames: &[(&str, &str)]) -> Value {
    let mut kwargs = Map::new();
    for (dest, name) in renames {
        match cmd.values.get(*dest) {
            Some(value) if !value.is_null() && value.as_str() != Some("==SUPPRESS==") => {
                kwargs.insert((*name).to_owned(), value.clone());
            }
            _ => {}
        }
    }
    Value::Object(kwargs)
}

fn handler_error(error: ToolError, out: &mut Output) -> ExitCode {
    let message = match error {
        ToolError::Failed(message) => message,
        ToolError::NotYetAvailable(name) => format!("{name} is not yet available in this build"),
    };
    out.eprintln(&format!("error: {message}"));
    ExitCode::FAILURE
}

struct Doctor;

impl CommandHandler for Doctor {
    fn run(&self, cmd: &ParsedCommand, out: &mut Output) -> Result<ExitCode, CliError> {
        let kwargs = collect(
            cmd,
            &[
                ("projects_directory", "projects_directory"),
                ("config", "config_path"),
                ("sf_cli", "sf_cli"),
                ("mcp_http_port", "mcp_http_port"),
            ],
        );
        let result = match spiderhead_mcp::handlers::dispatch("doctor", &kwargs) {
            Ok(result) => result,
            Err(error) => return Ok(handler_error(error, out)),
        };
        if cmd.values.get("json") == Some(&json!(true)) {
            out.emit(&result);
            return Ok(ExitCode::SUCCESS);
        }
        for (name, component) in result.as_object().into_iter().flatten() {
            if name == "format" {
                continue;
            }
            let Some(fields) = component.as_object() else {
                continue;
            };
            if let Some(state) = fields.get("state") {
                out.println(&format!("{name}: {}", text(state)));
                reason_line(fields, "  ", out);
            } else {
                out.println(&format!("{name}:"));
                for (sub, subcomponent) in fields {
                    if let Some(sub_fields) = subcomponent.as_object() {
                        if let Some(state) = sub_fields.get("state") {
                            out.println(&format!("  {sub}: {}", text(state)));
                            reason_line(sub_fields, "    ", out);
                        }
                    }
                }
            }
        }
        Ok(ExitCode::SUCCESS)
    }
}

fn text(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

fn reason_line(fields: &Map<String, Value>, indent: &str, out: &mut Output) {
    if let Some(reason) = fields.get("reason").and_then(Value::as_str) {
        if !reason.is_empty() {
            out.println(&format!("{indent}{reason}"));
        }
    }
}

/// `update-check` / `update-download`: the result document, exit 1 unless `ok`.
struct Update(&'static str);

impl CommandHandler for Update {
    fn run(&self, cmd: &ParsedCommand, out: &mut Output) -> Result<ExitCode, CliError> {
        let kwargs = collect(
            cmd,
            &[
                ("consent", "consent"),
                ("automatic", "automatic"),
                ("max_releases", "max_releases"),
                ("tag", "tag"),
                ("asset_name", "asset_name"),
                ("out", "out"),
                ("max_bytes", "max_bytes"),
            ],
        );
        match spiderhead_mcp::handlers::dispatch(self.0, &kwargs) {
            Ok(result) => {
                out.emit(&result);
                Ok(if handler_failed(&result) || result.get("ok").is_none() {
                    ExitCode::FAILURE
                } else {
                    ExitCode::SUCCESS
                })
            }
            Err(error) => Ok(handler_error(error, out)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_settings_start_this_program() {
        let profile = ["--profile".to_owned(), "audit".to_owned()];
        assert_eq!(
            client_settings("claude-code", "/opt/my apps/spiderhead", &profile),
            "claude mcp add spiderhead -- '/opt/my apps/spiderhead' mcp --profile audit"
        );
        let cursor: Value =
            serde_json::from_str(&client_settings("cursor", "/bin/spiderhead", &[])).unwrap();
        assert_eq!(
            cursor["mcpServers"]["spiderhead"],
            json!({"command": "/bin/spiderhead", "args": ["mcp"]})
        );
    }
}
