# Components and install profiles

Binaries are built from the `spiderhead/*` crates. `cargo xtask dist`, the installers and the documentation take their names from here.

## Binaries

| Binary | Crate | What it is |
|---|---|---|
| `spiderhead` | `spiderhead-cli` | CLI: crawl, audit, projects, semantics, log analysis. `spiderhead mcp` runs the MCP server; `spiderhead init` creates a project |
| `spiderhead-mcp` | `spiderhead-mcp` | Alias for `spiderhead mcp`, for clients that want a single command |

## Profiles

| Profile | Installed | On PATH |
|---|---|---|
| **CLI** (`cli`) | `spiderhead`, `spiderhead-mcp` | yes |
| **All** (`all`) | all four plus documentation | yes |

## `profile.toml`

`cargo xtask dist` (`xtask/src/dist.rs`) places `profile.toml` next to the binaries (`share/spiderhead/profile.toml` for `install.sh`, `/Library/Application Support/SpiderHead/profile.toml` for the .pkg; Lite has none):

```toml
path_cli = true
```

The installers write `default_mode`; the window does not read it yet.

## Artifact names

`cargo xtask dist` writes `target/dist/<version>/<profile>/{bin/, profile.toml, MANIFEST.json, SHA256SUMS, install.sh}`.
`cargo xtask package <os>` writes `target/dist/<version>/installers/`.
