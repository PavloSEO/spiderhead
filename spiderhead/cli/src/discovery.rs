//! Project autodiscovery for the command line, plus the `init`, `update` and
//! `mcp` commands that sit outside the declared command tree.

use serde_json::Value;

use crate::{ExitCode, Output, ParsedCommand};

/// Commands whose directory names something to create.
fn creates(path: &[String]) -> bool {
    matches!(path.join(" ").as_str(), "project new" | "project-new")
}

/// Fill an unset `project` / `directory` option from the working directory.
pub fn fill_project(cmd: &mut ParsedCommand) {
    if creates(&cmd.path) {
        return;
    }
    // An explicit `--audit` pins the report source: the working-directory
    // project must not override it, or a site mismatch would refuse a report
    // the caller never asked to bind (issue #29).
    if cmd.path == ["report-build"]
        && cmd
            .values
            .get("audit")
            .is_some_and(|value| !value.is_null())
    {
        return;
    }
    // A crawl that names its own target, list, config or resume artifact is a
    // plain-route run: the working-directory project must not take it over
    // and swap in the project's start URL.
    let given = |key: &str| {
        cmd.values
            .get(key)
            .is_some_and(|value| !value.is_null() && value.as_bool() != Some(false))
    };
    if cmd.path == ["crawl-site"]
        && ["url", "urls", "urls_file", "config", "sitemap", "resume"]
            .into_iter()
            .any(given)
    {
        return;
    }
    let unset = |cmd: &ParsedCommand, key: &str| cmd.values.get(key).is_some_and(Value::is_null);
    let keys: Vec<&str> = ["project", "directory"]
        .into_iter()
        .filter(|k| unset(cmd, k))
        .collect();
    // Commands that take both keep them distinct: fill only an unambiguous single one.
    if keys.len() != 1 || cmd.values.contains_key("project") && cmd.values.contains_key("directory")
    {
        return;
    }
    if let Some(found) = spiderhead_core::project_root::discover_here() {
        cmd.values.insert(
            keys[0].to_owned(),
            Value::String(found.to_string_lossy().into_owned()),
        );
    }
}

/// True for the arguments that start the stdio server: none, or `--transport stdio`.
fn serves_stdio(args: &[String]) -> bool {
    match args {
        [] => true,
        [flag, mode] => flag == "--transport" && mode == "stdio",
        _ => false,
    }
}

/// `spiderhead mcp`, `init` and `update`, handled before parsing.
pub fn builtin(argv: &[String], out: &mut Output) -> Option<ExitCode> {
    match argv.first().map(String::as_str) {
        // Bare `spiderhead mcp` (optionally `--transport stdio`) starts the stdio server;
        // any other `mcp` invocation keeps the registered command's parsing and help.
        Some("mcp") if serves_stdio(&argv[1..]) => Some(ExitCode(spiderhead_mcp::stdio::run(
            "spiderhead mcp",
            argv[1..].iter().cloned(),
        ))),
        Some("init") => Some(init(&argv[1..], out)),
        Some("update") => Some(update(&argv[1..], out)),
        _ => None,
    }
}

const INIT_USAGE: &str = "usage: spiderhead init [--site URL] [--directory DIR]\n\n\
Create a project in DIR/seo (DIR defaults to the current directory).";

fn init(args: &[String], out: &mut Output) -> ExitCode {
    let mut site = None;
    let mut directory = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--site" => site = it.next().cloned(),
            "--directory" => directory = it.next().cloned(),
            "-h" | "--help" => {
                out.println(INIT_USAGE);
                return ExitCode::SUCCESS;
            }
            other => {
                out.eprintln(INIT_USAGE);
                out.eprintln(&format!("spiderhead init: unknown argument: {other}"));
                return ExitCode::USAGE;
            }
        }
    }
    let dir = directory
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    match spiderhead_projects::workspace::init_project(&dir, site.as_deref()) {
        Ok(created) => {
            out.println(&serde_json::to_string_pretty(&created).unwrap_or_default());
            ExitCode::SUCCESS
        }
        Err(error) => {
            out.eprintln(&format!("error: {error}"));
            ExitCode::FAILURE
        }
    }
}

const UPDATE_USAGE: &str =
    "usage: spiderhead update [--dry-run] [--rollback] [--feed DIR] [--bin-dir DIR]\n\n\
Fetch the newest stable release, verify its SHA-256 (and signature, once releases are signed) and\n\
replace the running binary atomically, keeping the previous one. --bin-dir DIR replaces\n\
DIR/spiderhead instead; --feed DIR (or SPIDERHEAD_UPDATE_FEED) reads releases from a local\n\
directory laid out as download/<tag>/<assets>; --rollback restores the previous version.\n\
Typing this command is the consent to read the network; --dry-run only reports the plan.";

fn update(args: &[String], out: &mut Output) -> ExitCode {
    let (mut dry_run, mut rollback, mut bin_dir, mut feed) = (false, false, None, None);
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--dry-run" => dry_run = true,
            "--rollback" => rollback = true,
            "--bin-dir" => bin_dir = it.next().map(std::path::PathBuf::from),
            "--feed" => feed = it.next().map(std::path::PathBuf::from),
            "-h" | "--help" => {
                out.println(UPDATE_USAGE);
                return ExitCode::SUCCESS;
            }
            other => {
                out.eprintln(UPDATE_USAGE);
                out.eprintln(&format!("spiderhead update: unknown argument: {other}"));
                return ExitCode::USAGE;
            }
        }
    }
    match spiderhead_mcp::handlers::update::update_install(
        bin_dir.as_deref(),
        feed.as_deref(),
        dry_run,
        rollback,
    ) {
        Ok(result) => {
            out.emit(&result);
            if result["ok"] == true {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(error) => {
            out.eprintln(&format!("error: {error}"));
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Format;

    #[test]
    fn bare_mcp_and_stdio_transport_start_the_server() {
        let args = |list: &[&str]| list.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        assert!(serves_stdio(&args(&[])));
        assert!(serves_stdio(&args(&["--transport", "stdio"])));
        assert!(!serves_stdio(&args(&["--help"])));
        assert!(!serves_stdio(&args(&["--transport", "http"])));
    }

    #[test]
    fn init_creates_the_seo_folder_and_a_gitignore() {
        let dir = std::env::temp_dir().join(format!("sh-init-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut out = Output::new(Format::Json);
        let argv: Vec<String> = ["init", "--site", "https://example.com/", "--directory"]
            .iter()
            .map(|s| s.to_string())
            .chain([dir.to_string_lossy().into_owned()])
            .collect();
        let code = builtin(&argv, &mut out).unwrap();
        assert_eq!(code, ExitCode::SUCCESS, "{}", out.stderr);
        let manifest = std::fs::read_to_string(dir.join("seo/project.json")).unwrap();
        assert!(
            !manifest.contains(dir.to_str().unwrap()),
            "paths stay relative"
        );
        assert!(std::fs::read_to_string(dir.join("seo/.gitignore"))
            .unwrap()
            .contains("scans/"));
        assert!(spiderhead_core::project_root::discover(&dir.join("seo")).is_some());
    }

    /// A crawl naming its own URL keeps the working-directory project out;
    /// a bare crawl still picks it up.
    #[test]
    fn crawl_with_its_own_target_is_not_taken_over_by_the_cwd_project() {
        let dir = std::env::temp_dir().join(format!("sh-fill-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut out = Output::new(Format::Json);
        let argv: Vec<String> = ["init", "--site", "https://example.com/", "--directory"]
            .iter()
            .map(|s| s.to_string())
            .chain([dir.to_string_lossy().into_owned()])
            .collect();
        assert_eq!(builtin(&argv, &mut out).unwrap(), ExitCode::SUCCESS);
        std::env::set_current_dir(dir.join("seo")).unwrap();
        let command = |pairs: &[(&str, Value)]| {
            let mut values = serde_json::Map::new();
            for key in [
                "project",
                "url",
                "urls",
                "urls_file",
                "config",
                "sitemap",
                "resume",
            ] {
                values.insert(key.to_owned(), Value::Null);
            }
            for (key, value) in pairs {
                values.insert((*key).to_owned(), value.clone());
            }
            ParsedCommand {
                path: vec!["crawl-site".to_owned()],
                values,
            }
        };
        let mut listed = command(&[("urls", Value::from("https://a.test/x"))]);
        fill_project(&mut listed);
        assert!(listed.values["project"].is_null());
        let mut bare = command(&[]);
        fill_project(&mut bare);
        assert!(bare.values["project"].is_string());
    }
}
