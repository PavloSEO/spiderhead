# Contributing

Thanks for helping. SpiderHead is a Rust workspace; the CLI is the primary surface. By taking part you
agree to the [Code of Conduct](CODE_OF_CONDUCT.md). Report vulnerabilities privately as described
in [SECURITY.md](SECURITY.md).

## Workflow

1. Open an issue (bug report or feature request) or pick an existing one.
2. Branch from `main`: `git switch -c <short-topic>`.
3. Make the change with tests; run `cargo xtask ci` and `cargo xtask layers`.
4. Open a pull request against `main` using the template. Keep it focused; one concern per PR.

## Workspace layout

```
spiderhead/            product crates (crate = spiderhead-<dir>)
  core formats store parse checks render fetch crawl log-analyzer
  reports sf-import catalog projects sources semantics recon
  mcp cli
testdata/golden/       frozen baselines, synthetic sites, structural differ
xtask/                 repo automation
packaging/ docs/       installers, documentation
```

Crates are layered; a crate may depend only on crates of the same or a lower layer. The table lives in `LAYERS` in `xtask/src/main.rs` and is enforced by `cargo xtask layers`. Modules are named after the domain (`checks::hreflang`, `crawl::frontier`), never `utils` or `helpers`.

## Gates

| Command | What it checks |
|---|---|
| `cargo xtask ci [--quick]` | version check, `fmt --all --check`, `clippy --workspace --all-targets -- -D warnings`, tests (cargo-nextest when installed, otherwise `cargo test`), doctests, then the windows check; `--quick` keeps the unit tests only (no integration tests, doctests or windows check); ends with `==> ci OK` |
| `cargo xtask windows-check` | `cargo check --workspace --all-targets` for `x86_64-pc-windows-msvc`; installs the rustup target first and stages a stub C compiler on non-Windows hosts |
| `cargo xtask layers` | dependency layering |
| `cargo xtask slices` | slice counts by status from `slices.toml` |
| `cargo xtask rebaseline` | regenerates the frozen fixtures and baselines (`SPIDERHEAD_BLESS=1`), compresses large JSON fixtures, refreshes the raw-scan checksums |
| `cargo xtask version <show\|set X.Y.Z\|check [--tag T]>` | every spelling of the product version (workspace `Cargo.toml`, README badge, `CITATION.cff`, user-agent presets); `check` fails on a mismatch and runs first in `ci` |
| `cargo xtask golden --slice <id> [--site S]` | structural diff of output against the frozen baselines (`--self-test` checks the differ) |
| `cargo xtask test-site [--sites N] [--pages N] [--port P] [--js PERCENT] [--latency MS] [--limit N]` | sites on localhost with a page per known defect (`/defects/`), any number of pages, pages filled by a script, a slow server or one that refuses requests above `--limit` per second |
| `cargo xtask load [--sites N] [--pages N] [--render 1] [--rate N] [--binary PATH]` | crawls all of these sites at once and prints requests per second, peak memory and disk; `--render 1` runs them with JavaScript |
| `cargo xtask dist [--target T]` | release build into `target/dist/<version>/cli/` with `MANIFEST.json` and `SHA256SUMS` |
| `cargo xtask package macos\|linux\|windows` | installers from the dist folder (`windows` only on a Windows host) |

`.cargo/config.toml` defines the `xtask` alias and turns incremental builds off (they roughly double `target/`). Run `ci` and `layers` before every commit.

## Fixtures and baselines

- **Synthetic sites** under `testdata/golden/sites/` (only `example.com` and `*.test` hosts) are served by a fixture server (`spiderhead-testkit`, at `testdata/golden/testkit`).
- **Baselines** in `testdata/golden/baselines/<site>/` are normalised expected outputs with a sha256 manifest. They change only through a reviewed commit, never by hand.
- **Structural diff** — `spiderhead-golden` (at `testdata/golden/diff`) compares JSON after the normalisation described in `testdata/golden/NORMALISATION.md`.
- **Known divergences** — `testdata/golden/known-divergences.toml` lists approved differences. Anything else is a bug.

After merging parallel branches, `cargo build` rejects duplicated dependency lines in `Cargo.toml`; merge those lists by hand (union, alphabetical).

## Code rules

- No network in unit tests; mock the transport.
- Commits and PR text in English, imperative mood ("Add bot verdict filter", not "Added ...").
- Use only synthetic data and reserved domains (`example.com`, `*.test`) in tests and examples; never commit credentials, access logs or client data.
- Only add dependencies you need; shared ones go to `[workspace.dependencies]`, alphabetically.
- No `unwrap`/`expect` outside tests; `thiserror` in libraries, `anyhow` only in binaries.

## Comments

- Comments say **why** and **what the code promises**, never what the code literally does or where it came from.
- `//!` per module: 1–3 lines on responsibility. `///` on every public item: one line, then only the contract (errors, units, invariants) when it is not obvious.
- Surprising behaviour kept for format compatibility is stated as the rule itself ("keys keep insertion order: saved scans compare byte-for-byte").
- No commented-out code; `TODO` only with an issue reference.
