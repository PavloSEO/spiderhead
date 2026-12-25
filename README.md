<p align="center"><img src="docs/assets/spiderhead-hero.svg" alt="SpiderHead: SEO toolkit for people and AI agents. Command line and MCP server" width="100%"></p>

<p align="center">
<img src="https://img.shields.io/badge/Rust-stable-131a17">
<img src="https://img.shields.io/badge/version-0.9.1-131a17">
<img src="https://img.shields.io/badge/MCP-local%20stdio-17693f">
<a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-17693f"></a>
<img src="https://img.shields.io/badge/macOS%20%C2%B7%20Linux-supported-17693f">
<img src="https://img.shields.io/badge/Windows-in%20progress-lightgrey">
</p>

<p align="center">
<a href="https://github.com/PavloSEO/spiderhead"><b>GitHub</b></a> &nbsp;·&nbsp;
<a href="https://spiderhead.dev"><b>Website</b></a> &nbsp;·&nbsp;
<a href="https://spiderhead.dev/guide"><b>Docs</b></a> &nbsp;·&nbsp;
<a href="ROADMAP.md"><b>Roadmap</b></a> &nbsp;·&nbsp;
<a href="https://spiderhead.dev/changelog"><b>Changelog</b></a> &nbsp;·&nbsp;
<a href="CONTRIBUTING.md"><b>Contributing</b></a>
</p>

**SpiderHead gives an AI agent the hands of an SEO specialist.** The agent crawls a site, reads
server logs and search data, and finishes the job: a fix in the code, a brief for a developer, a
task list, a report for the client. People use the same commands in the terminal.

<p align="center"><img src="docs/assets/one-core-two-faces.svg" alt="The command line and the MCP server call one core written in Rust and share one project: scans, findings with evidence, tasks and fixes, rechecks, reports" width="100%"></p>

From a site to finished work in three commands:

```sh
spiderhead crawl-site --url https://example.com --set sitemaps.auto_discover=true --scan-out site.sqlite
spiderhead audit-brief --scan site.sqlite
spiderhead report-deck --template site-audit --scan site.sqlite --out audit.pdf
```

New here? `spiderhead start --url https://example.com` names the next step for a site, and
`spiderhead find broken links` finds the command for a task, in English or Russian.

- **Evidence, not opinions.** `audit-brief` orders the problems and gives each one its evidence, its
  fix, the command that confirms it and the pages a person should open.
- **Finished reports.** `report-deck` writes slides in English or Russian, from a template or from
  slides the agent wrote. What was not measured is named, never guessed.
- **Ready for AI search.** `agent-readiness-check` shows what AI agents find on a site and what is
  missing, from robots.txt and Markdown to DNS records and payment.
- **Projects, not one-off runs.** Results live next to your site in a `seo/` folder, so the next
  session starts where the last one ended.
- **Local-first.** No hosted account, no telemetry; paid providers run only with your key and your
  confirmation.

> **Status: 0.9, first public snapshot.** The command line is the primary, working surface; the MCP
> server works through the same binary. See [ROADMAP.md](ROADMAP.md).

## What works today

| Surface | State |
|---|---|
| `spiderhead` CLI | Primary and working. 270+ commands: **log analysis** (`logs-import`, `logs-summary`, `logs-bots` with IP-range, reverse-DNS and ASN verification of search and AI bots), **crawling** (`crawl-site`), **page parsing** (`parse`), **projects** (`seo/` autodiscovery, `spiderhead init`), data sources, semantics, audits and reports |
| MCP server | `spiderhead mcp` serves the same tools over stdio (`spiderhead-mcp` is kept as an alias) |

Not finished yet: `images-optimize` and a Windows build. Commands without
code behind them are left out of `--help`. See the [roadmap](ROADMAP.md).

<p align="center"><img src="docs/assets/cli-bots.svg" alt="Terminal: spiderhead logs-bots --help, showing bot verification options" width="100%"></p>

## Install

Release 0.9.1 has a build for macOS on Apple silicon. Elsewhere build from source; the next release
adds Intel Macs and Linux.

```sh
curl -fsSL https://raw.githubusercontent.com/PavloSEO/spiderhead/main/packaging/get.sh | sh
```

The script downloads the binary for your machine from the latest release, checks it against
`SHA256SUMS` and puts `spiderhead` into `~/.local/bin`. Releases are not signed yet.

To build from source, use the Rust toolchain pinned in `rust-toolchain.toml`:

```sh
git clone https://github.com/PavloSEO/spiderhead.git
cd spiderhead
cargo install --path spiderhead/cli --locked
```

Releases are cut by CI: a push to the `release` branch builds four targets (macOS arm64 and x86_64,
Linux x86_64 and aarch64), packs a `.pkg`, a `.deb` and a `.tar.gz`, and leaves a draft GitHub
Release that is published by hand. See [docs/COMPONENTS.md](docs/COMPONENTS.md).

### Updating

Releases are published on GitHub with a `SHA256SUMS` file; the macOS arm64 CLI binary is
`spiderhead-<version>-aarch64-apple-darwin`. Nothing contacts the network unless you run:

```sh
spiderhead update-check --consent          # read the release feed, report the newest version
spiderhead update [--dry-run] [--bin-dir DIR]   # verify SHA-256 and replace DIR/spiderhead (default ~/.cargo/bin)
```

`update` does nothing when the installed version is current, and keeps the old binary if the
checksum or the downloaded binary's reported version does not match.

## Quick start

```sh
spiderhead --help                  # the commands by task
spiderhead commands --for devops   # the sections for one role

# analyse server logs
spiderhead logs-import --help
spiderhead logs-summary --help
spiderhead logs-bots --help

# crawl a site (read-only, polite by default)
spiderhead crawl-site --help
```

Use it from an AI client: add the server to the client's MCP settings.

```json
{
  "mcpServers": {
    "spiderhead": { "command": "spiderhead", "args": ["mcp", "--profile", "router"] }
  }
}
```

With Claude Code: `claude mcp add spiderhead -- spiderhead mcp --profile router`. `spiderhead mcp config
--client cursor` prints the settings for Claude Code, Claude Desktop, Codex or Cursor with the full path
to the program. The `router` profile lists eight tools and reaches all the others: `seo_tool_catalog`
finds a tool, `seo_tool_run` calls it. Without a profile the server lists every tool at once.

## Project model

A project is a `seo/` folder inside your site's working tree:

```
my-site/
  seo/
    project.json     manifest (schema_version, site, facts); relative paths only
    log.md           project journal
    scans/ reports/  heavy data
    .gitignore       keeps scans/, logs/ and *.db out of git
```

- `spiderhead init [--site URL]` creates `seo/` in the current directory. Without `--site` the directory name is used if it looks like a host name.
- **Autodiscovery.** Like git finds `.git`, the CLI and the MCP server walk up from the current directory to the nearest `seo/project.json` (a `project.json` in the current directory also counts). An explicit `--project` or `--directory` always wins.
- `project.json` carries a `schema_version`; manifests written before it existed load as version 1 and are migrated in memory.

## Roadmap

Milestones and epics are in [ROADMAP.md](ROADMAP.md) and on the
[milestones page](https://github.com/PavloSEO/spiderhead/milestones). Recent changes:
[CHANGELOG.md](CHANGELOG.md).

## Build and test

```sh
cargo build --release
cargo xtask ci        # fmt --check, clippy -D warnings, tests, doctests
cargo xtask layers    # crate layering check
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for the workspace layout and quality gates.

## Contributing, security, license

- [CONTRIBUTING.md](CONTRIBUTING.md) and the [Code of Conduct](CODE_OF_CONDUCT.md).
- Report vulnerabilities privately: [SECURITY.md](SECURITY.md).
- Cite: [CITATION.cff](CITATION.cff).
- MIT. See [LICENSE](LICENSE).

---

<p align="center"><sub><img src="docs/assets/spiderhead-mark.svg" alt="" width="20" height="20" align="absmiddle"> Made with SpiderHead</sub></p>
