# SpiderHead



## What works today

| Surface | State |
|---|---|
| `spiderhead` CLI | Primary and working. 250+ commands: **log analysis** (`logs-import`, `logs-summary`, `logs-bots` with IP-range, reverse-DNS and ASN verification of search and AI bots), **crawling** (`crawl-site`), **page parsing** (`parse`), **projects**, **data sources**, semantics, audits and reports |
| MCP server | `spiderhead mcp` serves the same tools over stdio (`spiderhead-mcp` is kept as an alias) |

Not finished yet (see the roadmap): some comparison commands, content and image tools, the Cloudflare Logpush / Instant Logs importers, and a Windows build of every component.

## Install

There are no signed releases yet. Build from source:

```sh
cargo build --release
```


## Quick start

```sh
spiderhead --version
spiderhead --help

# analyse server logs
spiderhead logs-import --help
spiderhead logs-summary --help
spiderhead logs-bots --help

# use it from an AI client: add to the client's MCP settings
#   { "mcpServers": { "spiderhead": { "command": "spiderhead", "args": ["mcp"] } } }
spiderhead mcp
```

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
- `project.json` carries a `schema_version`; manifests written before it existed load as version 1 and are migrated in memory.

## Build and test

Requires the Rust toolchain pinned in `rust-toolchain.toml`.

```sh
cargo build --release
cargo xtask ci        # fmt --check, clippy -D warnings, tests, doctests
cargo xtask layers    # crate layering check
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for the workspace layout and quality gates.

## License

MIT. See [LICENSE](LICENSE).
