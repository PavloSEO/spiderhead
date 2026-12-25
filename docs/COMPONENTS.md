# Components and packages

Binaries are built from the `spiderhead/*` crates. `cargo xtask dist`, the installers and the documentation take their names from here.

## Binaries

| Binary | Crate | What it is |
|---|---|---|
| `spiderhead` | `spiderhead-cli` | CLI: crawl, audit, projects, semantics, log analysis. `spiderhead mcp` runs the MCP server; `spiderhead init` creates a project |
| `spiderhead-mcp` | `spiderhead-mcp` | Alias for `spiderhead mcp`, for clients that want a single command |

## Packages

| Platform | Command | Result |
|---|---|---|
| macOS | `cargo xtask package macos` | `SpiderHead-<version>-macos-<arch>.pkg`: both binaries in `/usr/local/bin` |
| Linux | `cargo xtask package linux` | `spiderhead-<version>-cli-linux-<arch>.tar.gz` with `install.sh`, and `spiderhead_<version>_<arch>.deb` |
| Windows | `cargo xtask package windows` | `SpiderHead-<version>.msi`; not tested yet |

`cargo xtask dist` writes `target/dist/<version>/cli/{bin/, docs/, profile.toml, MANIFEST.json, SHA256SUMS, install.sh}`; `cargo xtask package <os>` builds it when it is missing and writes to `target/dist/<version>/installers/`.

`profile.toml` tells `spiderhead update` that the program came from the archive, so it replaces the whole folder and not a single file.
