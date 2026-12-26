# Roadmap

Where SpiderHead goes from 0.10 to a stable 1.0. Every open issue belongs to one of the [milestones](https://github.com/PavloSEO/spiderhead/milestones); this page says what each version is for and when it counts as done. There are no dates: a version ships when its condition is met.

| Version | For | Done when |
|---|---|---|
| **0.10** | Ready binaries for Windows, Linux and macOS, 500,000 URLs and 20 competitors by default | published |
| **0.11** | Site file and reliability | 500,000 pages are crawled and audited to the end on a laptop; no known false finding of level "error" |
| **0.12** | Competitors and imported audits | a site and 20 competitors go from start to report in one command; an export of another audit tool becomes a list of tasks |
| **0.13** | Own browser and complete checks | every check has a page where it fires and one where it is silent |
| **0.14** | Device QA, accessibility and speed | one run checks pages of every type on a phone, a tablet and a desktop and gives tasks with screenshots |
| **0.15** | Data providers | every provider has tests on saved answers, a clear error without a key and an estimate before a paid request |
| **0.16** | Reports and handover | a report can go to a client without editing |
| **0.17** | Bug hunt, no new features | two weeks without a new crash, data loss or false error |
| **1.0** | Stable | everything below |

## 0.11 — Site file and reliability

All scans of a site in one SQLite file, with the history of every page. Audits of hundreds of thousands of pages without holding them in memory, a crawl speed that fits the server, a second try for refused pages. Wrong technology names, stale bot lists and other false findings fixed.

## 0.12 — Competitors and imported audits

Structure, page types, texts and keywords of a site next to its competitors. Problem lists of Semrush, Ahrefs, Sitebulb and Screaming Frog matched with our checks and merged with our own scan. One way to bring in data from any table.

## 0.13 — Own browser and complete checks

The browser is downloaded on first use; only the pages that need JavaScript are rendered. Every check runs in a normal crawl. Sign-in, cookies, limits per folder, a message when a crawl ends, and what changed between two crawls.

## 0.14 — Device QA, accessibility and speed

Broken layouts, menus and forms on real screen sizes, WCAG rules, field and lab speed data, turned into tasks per page template.

## 0.15 — Data providers

More search engines, free backlink sources, search volume from the engines themselves, direct access to the large SEO suites, deeper GA4, Cloudflare logs.

## 0.16 — Reports and handover

A client PDF with a logo and charts, named reports, tasks sent to Jira, Trello, Asana, Linear and GitHub, Parquet for Python and DuckDB.

## 0.17 — Bug hunt

Full runs on real sites of different sizes and engines, a comparison with another crawler on the same sites, lost networks, full disks and damaged files on purpose, fuzzing of the parsers, a day of twenty crawls in a row.

## 1.0 — Stable

- [ ] No open priority 1 bug and no known loss of data
- [ ] Every test passes on Windows, Linux and macOS
- [ ] Command names, MCP tools and file formats are frozen
- [ ] Files written by 0.10 and later open
- [ ] Signed installers
- [ ] The documentation matches the program

A crash, lost data or a false finding does not wait for its version: it is fixed first, in a patch release, with a test.

## After 1.0

Brand mentions and citations in AI answers; news and competitor watch.
