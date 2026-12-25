//! The command surface as clap declarations: every command, flag, choice and
//! default of the `spiderhead` CLI, in one tree built with the builder API.
//!
//! [`command`] assembles the whole tree; parsing and the mapping back to
//! [`crate::ParsedCommand`] live in [`crate::parse`]. The declarations are the
//! single source of truth for names, types and defaults — help screens, usage
//! errors and exit codes come from clap itself.

mod base;
mod crawl;
mod project;
mod scan;
mod semantics;
mod sf;
mod sources;

use std::collections::HashMap;
use std::ffi::OsStr;
use std::sync::OnceLock;

use clap::builder::{Arg, ArgAction, Command, PossibleValue, TypedValueParser};
use clap::error::{Error as ClapError, ErrorKind};

use crate::convert::{self, Kind};

/// Terminal width help and usage wrap at: `$COLUMNS` when positive, else 80 —
/// the same resolution the previous surface used.
pub fn width() -> usize {
    std::env::var("COLUMNS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&c| c > 0)
        .unwrap_or(80)
}

/// The whole command tree, rooted at `spiderhead`.
pub fn command() -> Command {
    // `sf` reports its version like the root does, with the same long-only spelling.
    let mut buckets = [
        base::commands(),
        crawl::commands(),
        scan::commands(),
        project::commands(),
        sources::commands(),
        sf::commands(),
        semantics::commands(),
    ];
    for bucket in buckets.iter_mut() {
        for cmd in bucket.iter_mut() {
            if cmd.get_name() == "sf" {
                *cmd = cmd.clone().disable_version_flag(true).arg(version_flag());
            }
        }
    }
    let mut root = Command::new("spiderhead")
        .version(crate::TOOLKIT_VERSION)
        .about("Local-first SEO toolkit: CLI and MCP server.")
        .disable_help_subcommand(true)
        .disable_version_flag(true)
        .term_width(width())
        .arg(version_flag());
    for cmds in buckets {
        root = root.subcommands(cmds);
    }
    for path in NOT_BUILT {
        root = hidden(root, path);
    }
    described(root).override_help(root_help())
}

/// What a command does, as `--help` lists it.
pub fn about(name: &str) -> &'static str {
    static ABOUT: OnceLock<HashMap<String, String>> = OnceLock::new();
    ABOUT
        .get_or_init(|| {
            let root = command();
            let text = |sub: &Command| sub.get_about().map(ToString::to_string);
            root.get_subcommands()
                .map(|sub| (sub.get_name().to_owned(), text(sub).unwrap_or_default()))
                .collect()
        })
        .get(name)
        .map_or("", String::as_str)
}

/// Whether a command has the flag `--<key>`, dashes or underscores alike.
pub fn has_flag(path: &[String], key: &str) -> bool {
    let mut sub = command();
    for step in path {
        match sub.find_subcommand(step) {
            Some(next) => sub = next.clone(),
            None => return false,
        }
    }
    let flag = key.replace('_', "-");
    let found = sub
        .get_arguments()
        .any(|arg| arg.get_long() == Some(flag.as_str()));
    found
}

/// The first screen: tasks, not three hundred names.
fn root_help() -> String {
    format!(
        "Local-first SEO toolkit: CLI and MCP server.\n\n\
         Usage: spiderhead <command> [options]\n\n\
         Start here:\n\
         \x20 spiderhead start --url https://example.com/   the next step for a site\n\
         \x20 spiderhead find broken links                  the command for a task, in English or Russian\n\
         \x20 spiderhead <command> --help                   options of one command\n\n\
         {}\n\n\
         spiderhead commands crawl          one section\n\
         spiderhead commands --for devops   sections for one role: {}\n\
         spiderhead commands --all          everything\n",
        sections_text(None),
        spiderhead_mcp::guide::ROLES.join(", "),
    )
}

/// The sections with their first commands, for everyone or for one role.
pub fn sections_text(role: Option<&str>) -> String {
    let guide = spiderhead_mcp::guide::guide();
    let mut lines = vec!["Commands by task:".to_owned()];
    for section in &guide.sections {
        if role.is_some_and(|role| !section.roles.iter().any(|r| r == role)) {
            continue;
        }
        let names: Vec<&str> = guide
            .of_section(&section.id)
            .map(|entry| entry.command.as_str())
            .collect();
        let shown = names.len().min(3);
        let more = match names.len() - shown {
            0 => String::new(),
            rest => format!(" and {rest} more"),
        };
        lines.push(format!("  {:<9} {}", section.id, section.task));
        lines.push(format!("            {}{more}", names[..shown].join(", ")));
    }
    lines.join("\n")
}

/// A listing line that only repeats the name, or was cut in the middle, gives
/// way to the first sentence of the tool's own description.
fn described(root: Command) -> Command {
    let names: Vec<String> = root
        .get_subcommands()
        .filter(|sub| {
            let about = sub.get_about().map(ToString::to_string).unwrap_or_default();
            repeats_name(sub.get_name(), &about) || (about.len() > 90 && !about.ends_with('.'))
        })
        .map(|sub| sub.get_name().to_owned())
        .collect();
    names.into_iter().fold(
        root,
        |root, name| match spiderhead_mcp::handlers::control::summary_of(&name) {
            Some(summary) => root.mut_subcommand(&name, |sub| sub.about(summary)),
            None => root,
        },
    )
}

/// Whether a description says nothing beyond the name of the command.
pub fn repeats_name(name: &str, about: &str) -> bool {
    let letters = |text: &str| {
        text.chars()
            .filter(char::is_ascii_alphanumeric)
            .collect::<String>()
            .to_ascii_lowercase()
    };
    letters(name) == letters(about)
}

/// Declared commands with no code behind them yet. They stay out of `--help`:
/// an agent must not plan its work around a command that only refuses.
pub const NOT_BUILT: [&[&str]; 4] = [
    &["gsc-archive"],
    &["images-optimize"],
    &["scan-structured-blocks"],
    &["sf", "import"],
];

fn hidden(cmd: Command, path: &'static [&'static str]) -> Command {
    match path {
        [] => cmd.hide(true),
        [head, rest @ ..] => cmd.mut_subcommand(head, |sub| hidden(sub, rest)),
    }
}

/// `--version` without the `-V` short: the surface keeps one spelling.
fn version_flag() -> Arg {
    Arg::new("version")
        .long("version")
        .action(ArgAction::Version)
        .help("show the version and exit")
}

/// A command with its listing label; every command wraps help at [`width`]
/// and refuses a repeated flag: keeping only the last value dropped the others in silence.
#[allow(non_snake_case)]
fn c(name: &'static str, about: &'static str) -> Command {
    Command::new(name)
        .about(about)
        .infer_long_args(true)
        .term_width(width())
}

/// One value-taking option: `--url URL`, `--limit N`, ...
#[allow(non_snake_case)]
fn v(dest: &'static str, long: &'static str, help: &'static str, py: Py) -> Arg {
    Arg::new(dest)
        .long(long.trim_start_matches('-'))
        .value_parser(py)
        .help(help)
        .allow_negative_numbers(true)
}

/// A switch: `--json` stays absent-false in the parsed values.
#[allow(non_snake_case)]
fn sw(dest: &'static str, long: &'static str, help: &'static str) -> Arg {
    Arg::new(dest)
        .long(long.trim_start_matches('-'))
        .action(ArgAction::SetTrue)
        .default_value("false")
        .help(help)
}

/// A switch whose declared default was null, not false (`sf run --live-recheck`).
#[allow(non_snake_case)]
fn swx(dest: &'static str, long: &'static str, help: &'static str) -> Arg {
    Arg::new(dest)
        .long(long.trim_start_matches('-'))
        .action(ArgAction::SetTrue)
        .help(help)
}

/// The negative half of a `--x` / `--no-x` switch pair (`--no-live-recheck`).
#[allow(non_snake_case)]
fn swf(dest: &'static str, long: &'static str, help: &'static str) -> Arg {
    Arg::new(dest)
        .long(long.trim_start_matches('-'))
        .action(ArgAction::SetFalse)
        .help(help)
}

/// A repeatable option collecting a list (`--set PATH=VALUE`).
#[allow(non_snake_case)]
fn lst(dest: &'static str, long: &'static str, help: &'static str) -> Arg {
    Arg::new(dest)
        .long(long.trim_start_matches('-'))
        .action(ArgAction::Append)
        .value_parser(Py::TEXT)
        .help(help)
        .allow_negative_numbers(true)
}

/// A required positional.
#[allow(non_snake_case)]
fn pos(dest: &'static str, help: &'static str) -> Arg {
    Arg::new(dest)
        .required(true)
        .value_parser(Py::TEXT)
        .help(help)
        .allow_negative_numbers(true)
}

/// An optional positional.
#[allow(non_snake_case)]
fn poso(dest: &'static str, help: &'static str) -> Arg {
    Arg::new(dest)
        .value_parser(Py::TEXT)
        .help(help)
        .allow_negative_numbers(true)
}

/// A positional with restricted values (`mcp status`).
#[allow(non_snake_case)]
fn posc(dest: &'static str, help: &'static str, py: Py) -> Arg {
    Arg::new(dest)
        .value_parser(py)
        .help(help)
        .allow_negative_numbers(true)
}

/// Chained tweaks the generated declarations use.
pub(crate) trait ArgExt: Sized {
    /// Rename an argument so its id (the parsed-values key) differs from the long flag.
    fn id_(self, id: &'static str) -> Self;
    /// Attach a short spelling.
    fn sh(self, short: char) -> Self;
    /// A display metavar (`--set PATH=VALUE`).
    fn vm(self, value_name: &'static str) -> Self;
    /// Hide from help and usage while staying parseable.
    fn hid(self) -> Self;
    /// Require the flag.
    fn req(self) -> Self;
    /// The value assumed when the flag is absent (already in parser form).
    fn def(self, value: &'static str) -> Self;
    /// A JSON-encoded default for a repeatable option (`[]`).
    fn defj(self, value: &'static str) -> Self;
    /// An extra long spelling of the same argument, shown in help like the
    /// primary entry it shares a dest with.
    fn al(self, long: &'static str) -> Self;
}

impl ArgExt for Arg {
    fn id_(self, id: &'static str) -> Self {
        self.id(id)
    }

    fn sh(self, short: char) -> Self {
        self.short(short)
    }

    fn vm(self, value_name: &'static str) -> Self {
        self.value_name(value_name)
    }

    fn hid(self) -> Self {
        self.hide(true)
    }

    fn req(self) -> Self {
        self.required(true)
    }

    fn def(self, value: &'static str) -> Self {
        self.default_value(value)
    }

    fn defj(self, value: &'static str) -> Self {
        self.default_value(value)
    }

    fn al(self, long: &'static str) -> Self {
        self.visible_alias(long.trim_start_matches('-'))
    }
}

/// A flag value type with its reference conversion and, when set, the
/// accepted choices.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Py {
    kind: Kind,
    choices: &'static [&'static str],
    int_choices: &'static [&'static str],
}

/// The converted value clap hands back: already a handler-shaped JSON value.
#[derive(Debug, Clone)]
pub(crate) struct PyVal {
    pub value: serde_json::Value,
}

#[allow(non_snake_case)]
impl Py {
    pub const TEXT: Py = Py {
        kind: Kind::Text,
        choices: &[],
        int_choices: &[],
    };
    pub const INT: Py = Py {
        kind: Kind::Int,
        choices: &[],
        int_choices: &[],
    };
    pub const FLOAT: Py = Py {
        kind: Kind::Float,
        choices: &[],
        int_choices: &[],
    };
    pub const JSON: Py = Py {
        kind: Kind::JsonList,
        choices: &[],
        int_choices: &[],
    };

    /// Restrict to these strings; clap rejects foreign values for us (exit
    /// code 2) and lists them in help.
    pub const fn ch(mut self, choices: &'static [&'static str]) -> Py {
        self.choices = choices;
        self
    }

    /// Restrict an integer flag to these numbers.
    pub const fn chn(mut self, choices: &'static [&'static str]) -> Py {
        self.int_choices = choices;
        self
    }
}

impl TypedValueParser for Py {
    type Value = PyVal;

    fn parse_ref(
        &self,
        _cmd: &Command,
        arg: Option<&Arg>,
        value: &OsStr,
    ) -> Result<PyVal, ClapError> {
        let arg = arg.expect("value parser is only used on arguments");
        let raw = value.to_string_lossy().into_owned();
        let value = convert::convert_kind(self.kind, &raw).map_err(|message| {
            ClapError::raw(
                ErrorKind::InvalidValue,
                format!("invalid value {raw:?} for {arg}: {message}\n"),
            )
        })?;
        // clap only renders `possible_values`; the parser owns the rejection,
        // so a foreign choice exits 2 right here, compared after conversion
        // like the reference did.
        if !self.int_choices.is_empty() {
            let hit = value
                .as_i64()
                .is_some_and(|n| self.int_choices.iter().any(|c| c.parse::<i64>() == Ok(n)));
            if !hit {
                return Err(ClapError::raw(
                    ErrorKind::InvalidValue,
                    format!(
                        "invalid value {raw:?} for {arg}: expected one of {}\n",
                        self.int_choices.join(", ")
                    ),
                ));
            }
        } else if !self.choices.is_empty() {
            if let serde_json::Value::String(text) = &value {
                if !self.choices.contains(&text.as_str()) {
                    let list = self
                        .choices
                        .iter()
                        .map(|c| format!("{c:?}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Err(ClapError::raw(
                        ErrorKind::InvalidValue,
                        format!("invalid value {text:?} for {arg}: choose from {list}\n"),
                    ));
                }
            }
        }
        Ok(PyVal { value })
    }

    /// Advertised choices: clap validates against them and shows them in help.
    fn possible_values(&self) -> Option<Box<dyn Iterator<Item = PossibleValue>>> {
        let choices = if !self.choices.is_empty() {
            self.choices
        } else if !self.int_choices.is_empty() {
            self.int_choices
        } else {
            return None;
        };
        Some(Box::new(choices.iter().map(|c| PossibleValue::new(*c))))
    }
}

/// The selector dest each level's subcommand selection lands under; the
/// handler layer drops these selector keys from its kwargs.
pub(crate) fn parser_dest(path: &[String]) -> &'static str {
    match path.last().map(String::as_str) {
        Some("scan") => "scan_command",
        Some("logs") => "logs_command",
        Some("project") => "project_command",
        Some("skill") => "skill_command",
        Some("scenario") => "scenario_command",
        Some("crawl-profile") => "crawl_profile_command",
        Some("semantics") => "stage",
        // root and `sf` select under `command`.
        _ => "command",
    }
}
