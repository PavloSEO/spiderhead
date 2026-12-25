//! base command declarations (the clap builder tree).

use clap::builder::{ArgAction, Command};

use super::{c, posc, poso, sw, v, ArgExt, Py};

/// Every top-level command of the bucket, fully nested.
pub(crate) fn commands() -> Vec<Command> {
    vec![
        c("version", "core version, formats and commands")
            .arg(sw("json", "--json", "print machine-readable core info"))
            .arg(v(
                "required_core_revision",
                "--required-core-revision",
                "compare this exact packaged Desktop core revision with the running core",
                Py::TEXT,
            )),
        c("doctor", "inspect local core prerequisites without writes")
            .arg(sw("json", "--json", "print machine-readable diagnostics"))
            .arg(v(
                "projects_directory",
                "--projects-directory",
                "existing projects directory to inspect",
                Py::TEXT,
            ))
            .arg(v("config", "--config", "SF configuration path", Py::TEXT).def("config.json"))
            .arg(v(
                "sf_cli",
                "--sf-cli",
                "explicit Screaming Frog CLI path",
                Py::TEXT,
            ))
            .arg(v(
                "mcp_http_port",
                "--mcp-http-port",
                "port the MCP HTTP bind check probes (default 8321)",
                Py::INT,
            )),
        c("update-check", "check core releases after explicit consent")
            .arg(sw("consent", "--consent", "").req())
            .arg(sw(
                "automatic",
                "--automatic",
                "reuse a fresh result for a consented daily check",
            ))
            .arg(v("max_releases", "--max-releases", "", Py::INT).def("5")),
        c(
            "update-download",
            "download a checksummed core release asset",
        )
        .arg(sw("consent", "--consent", "").req())
        .arg(v("tag", "--tag", "", Py::TEXT).req())
        .arg(v("asset", "--asset", "", Py::TEXT).id_("asset_name").req())
        .arg(v("out", "--out", "", Py::TEXT).req())
        .arg(v("max_bytes", "--max-bytes", "", Py::INT).def("262144000")),
        c("parse", "Parse.")
            .arg(v(
                "input",
                "--input",
                "JSON object mapped onto the handler arguments",
                Py::TEXT,
            ))
            .arg(v("url", "--url", "target URL", Py::TEXT))
            .arg(v("urls", "--urls", "comma-separated URL list", Py::TEXT)),
        c(
            "find",
            "Find the command for a task in plain words, English or Russian.",
        )
        .arg(
            clap::Arg::new("words")
                .help("what you want to do, for example: broken links")
                .action(ArgAction::Append)
                .num_args(1..)
                .required(true)
                .value_parser(Py::TEXT),
        )
        .arg(v("limit", "--limit", "commands to show", Py::INT).def("5")),
        c("commands", "List the commands by section.")
            .arg(poso("section", "section to list, for example: crawl"))
            .arg(v(
                "role",
                "--for",
                "sections for one role",
                Py::TEXT.ch(&spiderhead_mcp::guide::ROLES),
            ))
            .arg(sw("all", "--all", "every command of every section")),
        c(
            "mcp",
            "run the MCP server over stdio, or show how to connect a client",
        )
        .arg(v(
            "profile",
            "--profile",
            "tools to offer (default: full)",
            Py::TEXT.ch(&["full", "audit", "infra", "quick-check", "router"]),
        ))
        .arg(
            v(
                "transport",
                "--transport",
                "stdio, the only transport",
                Py::TEXT.ch(&["stdio"]),
            )
            .def("stdio"),
        )
        .arg(posc(
            "action",
            "config: print the settings for --client instead of starting the server",
            Py::TEXT.ch(&["config"]),
        ))
        .arg(v(
            "client",
            "--client",
            "client to print the settings for",
            Py::TEXT.ch(&["claude-code", "claude-desktop", "codex", "cursor"]),
        )),
    ]
}
