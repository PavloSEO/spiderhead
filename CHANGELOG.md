# Changelog

## Unreleased

- Screaming Frog: `sf run` (MCP `sf_audit_run`) works. `--exports-dir` audits existing CSV/XLSX exports without Screaming Frog installed and writes `audit.json` and `audit.md` with severity counts and the checks it had to skip, with reasons; `--crawl`, `--crawl-list` and `--load-crawl` run the installed licensed Screaming Frog CLI first. `sf save-config` copies the latest crawl configuration.
- Reports: `report-deck` (MCP `seo_report_deck`) writes a finished report as slides: PDF, HTML or JSON, English or Russian. The `site-audit` template takes a scan, a project or the `audit.json` of `sf run`; an agent can also pass its own slides in the `spiderhead.deck/1` format.
- Reports: `report-build --format pdf` prints a crawl audit with that template: about 15 pages instead of 80. The browserless PDF writer, which left findings out and still answered "complete", is removed; a PDF needs a local Chrome, Edge or Chromium.
- Scan: `audit-brief` also reads the `audit.json` of `sf run`, names the date of the crawl, the problems most pages share (`site_wide`) and an example page for each section. `sections` is now a list.
- Packages: one package holds `spiderhead` and `spiderhead-mcp`: `.pkg` for macOS, `.tar.gz` with `install.sh` and `.deb` for Linux.
- Playbooks: swarm audit. `workflow/swarm-audit` collects evidence once (native crawl, plus Screaming Frog for deep analysis) and fans out parallel specialists, each loaded as a brief `workflow/swarm-<role>` (technical, crawl-reconcile, content, schema, performance, ai-search, links, international, local, ecommerce, sxo, analytics, drift), then merges their findings files into a scored report, a fix kit with `TO CONFIRM` markers and an action plan with a verification command per item. New method skills `local-seo`, `ecommerce-seo`, `sxo`, `programmatic-seo` and `comparison-pages`; MCP prompt `swarm-audit`. Adapted from claude-seo by AgriciDaniel (MIT), see `docs/THIRD-PARTY-NOTICES.md`.
- Agent readiness: `agent-readiness-check` (MCP `seo_agent_readiness_check`) scores a site for AI agents across discoverability, content, bot access control and capabilities, with a server-basics family beside them; each check is pass, fail or na with evidence and a registry fix hint (`AGENT_*` ids). It honours the crawl config's host-bound basic auth for staging and probes a declared MCP endpoint live.
- Agent readiness: the check now answers what is there and what is not. `inventory` lists every item with yes, no, broken or not measured; `level` is 0 to 5 by the public rule of isitagentready.com and names the next step. New: agent DNS records, AI catalog, MCP server card at its current address, A2A agent card, auth.md, `Content-Usage`, product data in JSON-LD, UCP, ACP and MPP with required fields, and a sample of sitemap pages (`--pages`, 5 by default).
- AI bots: `ai-bots-check` also knows Claude-User, Claude-SearchBot, DuckAssistBot and MistralAI-User.
- MCP: `prompts/list` and `prompts/get` serve reusable prompts with arguments (agent readiness, GEO/AEO, citability, llms.txt, AI bot policy, measurement, full audit).
- MCP: 16 new prompts that end in finished work: data exports from Search Console, Metrica and Webmaster, keyword core, competitors, traffic drop, fixes in the code and their live check, impact of a fix, developer task, content brief, monthly and yearly reports, query plan per URL, server log review, proposal from an audit.
- MCP: `spiderhead mcp --profile NAME` works, and `spiderhead mcp config --client NAME` prints the settings for Claude Code, Claude Desktop, Codex or Cursor. The HTTP transport and the `install` family, which only refused, are gone from the options.
- CLI, MCP: what has no code behind it is no longer offered: `gsc-archive`, `images-optimize`, `scan-structured-blocks`, `sf import` stay out of `--help`, their tools out of `tools/list`. The unwired terminal shell (`tui`, `watch`) is removed.
- CLI: options that `--help` promised now work. A bare output name (`--out broken.csv`) writes to the current folder; `sf tasks --json`, `sf snippet-edits --csv` and `crawl-import --manifest` reach their handlers; `workflow-checkpoint` and `workflow-resume` accept `--run-id`; `scan-findings-page --scan` reads a scan outside a project; `schema-build` takes HTML without a URL when the page declares its address; `scan-graph --compare-to` no longer runs out of time on small sites; `backlinks-check` and `sitemap-crawl` honour `--concurrency`; `sitemap-crawl` reads sitemaps up to 50 MB.
- Playbooks: new skills `agent-readiness` and `geo-aeo-content`, new scenarios `agent-readiness`, `geo-aeo-audit` and `pre-launch-agent-gate`; existing skills and scenarios use the `spiderhead` command name and drop Python-era instructions.
- Storage: importing legacy directory runs is removed; scan artifacts of already imported runs (`source_kind = legacy_import`) stay fully supported for reading, filtering, export and reports.
- Crawl: `crawl-site` takes URL lists through `--urls` and `--urls-file`; `resources.fetch` runs on the native crawl (scan.v2); the external checks phase runs on the native crawl.
- Crawl: the audit after a large crawl is much faster: repeated links are looked up through an index and the link graph is built once instead of six times. On a 12,000-page site with 4.9 million links it used to run for over an hour.
- Scan: `scan-findings-page` reads projects whose `project.json` still carries the older `seohead.project.v1` tag.
- Crawl: a URL blocked by robots.txt no longer aborts a run that fetches several pages at once, and a blocked seed no longer makes the finished scan unreadable.
- Crawl: a compressed robots.txt is obeyed. Its rules used to be read without decompression, found empty and treated as "everything is allowed", so blocked sections were crawled and `SITEMAP_NOT_IN_ROBOTS` was reported for sites that do list their sitemap. Crawls of live sites made before this fix ignored robots.txt.
- Crawl: words are counted in Japanese and Chinese, which have no spaces, as one word per two letters. `THIN_CONTENT` and `HTML_BLOAT` no longer flag every page in these languages.
- Checks: fewer false findings. H1 and H2 duplicates are compared within one language; full-width characters count twice against title and description limits; `HEADING_SKIP` reports only a skipped level on the way down; several H2 headings are no longer a finding; a breadcrumb item named by `@id` needs no `@type`; a bare host and its root path are one page for the sitemap comparison; `/about-site` and similar pages count as an about page.
- Checks: more findings you can trust. `security-check` no longer calls `security.txt` a leak; `TITLE_TEMPLATED` ignores a brand suffix; `LARGE_HTML` needs 100 KiB before a page counts as an outlier; `CANONICAL_RELATIVE` works on native crawls; `schema-check` applies the LocalBusiness rule to subtypes and wants a price, review or rating for a product snippet; `social-meta-check` requires only the four Open Graph basics; `compare-findings` lists findings of pages missing from the second crawl as `not_measured`, not as fixed; `llms-txt-check` without `--brand` loses no points; `hreflang-check` reports regions such as `es-419` as unsupported by Google. Skipped checks say which data is missing and where to get it.
- Checks: `render-check` stops with an error when the raw page is refused instead of reporting the whole page as JavaScript-only, and it identifies itself like the other commands. `cdn-check` and `asset-weight-check` offer compression before judging it. `domain-profile` reads the certificate again.
- Checks: `META_LANGUAGE_MISMATCH` finds a title or description written in another language than the page declares, such as a Japanese title on a Portuguese page. It judges by script, so it does not tell English from Spanish. `UNREACHABLE_FROM_START` finds pages that are linked but cannot be reached from the start page by followed links, such as translations that link only to each other, and names the linking pages.
- Scan: `scan-findings-page` returns the `details` of each finding, with long texts and lists cut, and `--group-by check|section` replaces repeated findings with one row holding their number, example URLs and one example. Severity order now places `opportunity` after `notice` instead of last. Structured data findings of new crawls name the property and the error, not only their number.
- Scan: `audit-brief` (MCP `seo_audit_brief`) turns a finished crawl into a short working document: the problems in order, each with its evidence, fix, commands that confirm it, what to look at by hand and the playbook to open; pages to review by hand; settings that let skipped checks run; and the next commands for rendering, traffic, logs, AI search and competitors. All 300 checks have guidance. `crawl-site` and `audit-workflow` name this command in `next`.
- Projects: a crawl is recorded in the checklist in one pass instead of one pass per check, which took minutes after a crawl of seconds. `audit-workflow --action status` leaves the checklist rows out (over a megabyte) unless `--full` is given, and `--action start` accepts `--max-urls`.
- Checks: `MISSING_ABOUT_PAGE`, `MISSING_CONTACT_PAGE`, `MISSING_PRIVACY_POLICY` and `MISSING_TERMS_PAGE` are skipped with a reason when the crawl saw a link to the page but did not fetch it, or stopped before the whole site was read.
- Crawl: the default URL limit is 50,000 instead of 200, with room for 200,000 requests, and a project crawl asks for approval only above that. Speed stays adjustable and `--robots ignore` turns robots.txt off.
- Logs: a bot seen at a Cloudflare address is reported as not verified instead of fake: such a log records the CDN and not the visitor.
- Reports: `boilerplate-report` groups a retained corpus by chrome hashes; reports can be pinned.
- Sources: Microsoft Clarity is available as a provider; `google-keywords` refreshes the price snapshot when a spend ceiling needs it.
- Semantics: `cluster-google` tools drop Google tracking (goto) tokens from SERP overlap.
- Semantics: `mark-google` / `marks-google` (CLI and MCP `seo_mark_google`, `seo_marks_google`) keep a working status for Google phrases (`new`, `kept`, `review`, `dropped`, `dead`) with label, target page, priority and volume state (`hidden` for an Ads zero, `no_data` for a missing volume). Dropped phrases leave `cluster-google` and the workbook; `v_g_work` is the working core.
- CLI: `version` command.
- Logs: `log-analyze` takes `--date-from`/`--date-to` (inclusive UTC days); requests outside the window are counted under `date_filter.excluded`.
- CLI: `update` is now a resumable, rollback-capable self-update engine — atomic replace of the running binary with a backup and a probe, automatic rollback and crash recovery; `--feed` accepts a local release feed and `--rollback` returns to the previous binary.
- Update: prefix installs (`<prefix>/lib/spiderhead/bin`) update in place — the archive listing is checked before extraction, the inner `SHA256SUMS` is verified and a kept `.prev` generation enables recovery; read-only installs (`.deb`, `.pkg`) are downloaded, verified and reported as manual with the command to run.
- Release workflow: `SHA256SUMS` covers every release asset, not only the `spiderhead-*` binaries.
- CI: fixtures are host-independent; the Linux CI leg gates the build.

## 0.9.1

- Semantics: Google and DataForSEO data are stored per language and location and linked to topics across engines; `import-google-csv` loads per-language keyword tables; `cluster-google` and `clusters-google` cluster Google phrases by SERP; non-Latin queries are kept during normalisation.
- Crawl: content-encoded response bodies are decoded before parsing; `--set`, JavaScript rendering and browser lookup on `PATH` are wired; `--config-help` prints the crawl settings reference.
- Reports and checks: `scan-broken-links` writes a CSV/XLSX broken links and resources report; `scan-extract` pages by offset with total and next offset; `INTERNAL_LINK_NO_ANCHOR` skips links with an image alt, `aria-label` or `title`.
- Logs: format detection for nginx tails, custom `log_format`, tabular and cloud log layouts.
- MCP: a bare `mcp` invocation starts the stdio server.
- Release workflow: pushing a `vX.Y.Z` tag builds the macOS arm64 CLI and creates a draft GitHub Release with `SHA256SUMS`.
- `spiderhead update`: verified in-place update of the installed binary (atomic replace, no change when current); `update-check` accepts `SHA256SUMS` as the checksum file.
- Large frozen test fixtures are stored compressed.

## 0.9.0

First public snapshot. Earlier history was a raw prototype and is not published; history starts at 0.9.

- CLI with 250+ commands: log analysis, crawl, parse, projects, data sources, semantics, reports.
- Log analysis: import, summary and bot reports with IP-range, reverse-DNS and ASN verification.
- `spiderhead mcp` runs the stdio MCP server from the same binary; `spiderhead-mcp` stays as an alias.
- Project model: `seo/` folder, `spiderhead init [--site URL]`, autodiscovery from the current directory, `schema_version` in `project.json`.
