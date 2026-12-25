//! `sf run` end to end on an invented export set: the findings, the errors, a
//! stand-in crawler, and the same answer from the command line and the handler.

use std::path::Path;
use std::process::{Command, Output};

use serde_json::{json, Value};

const EXPORTS: [(&str, &str); 3] = [
    (
        "internal_all.csv",
        "Address,Content Type,Status Code,Status,Indexability,Title 1,Title 1 Length,H1-1,Word Count\n\
         https://example.test/,text/html,200,OK,Indexable,Garden tools for small city balconies,37,Garden tools,500\n\
         https://example.test/about,text/html,200,OK,Indexable,,0,About us,400\n\
         https://example.test/spades,text/html,200,OK,Indexable,Hand tools for planting in containers,37,Spades,450\n\
         https://example.test/forks,text/html,200,OK,Indexable,Hand tools for planting in containers,37,Forks,450\n\
         https://example.test/gone,text/html,404,Not Found,Non-Indexable,,0,,0\n\
         https://example.test/old,text/html,301,Moved Permanently,Non-Indexable,,0,,0\n",
    ),
    (
        "client_error_(4xx)_inlinks.csv",
        "Type,Source,Destination,Status Code,Status\n\
         Hyperlink,https://example.test/,https://example.test/gone,404,Not Found\n",
    ),
    (
        "images_missing_alt_text.csv",
        "Address\nhttps://example.test/img/spade.png\n",
    ),
];

fn sf_run(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_spiderhead"))
        .current_dir(cwd)
        .args(["sf", "run"])
        .args(args)
        .output()
        .expect("spiderhead runs")
}

fn answer(output: &Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("JSON on stdout")
}

fn refusal(output: &Output) -> String {
    assert!(!output.status.success());
    String::from_utf8_lossy(&output.stderr).into_owned()
}

// One test: writing a script while another thread forks can leave it "busy".
#[test]
fn sf_run_audits_exports_and_drives_a_stand_in_crawler() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let exports = root.join("exports");
    std::fs::create_dir(&exports).unwrap();
    for (name, text) in EXPORTS {
        std::fs::write(exports.join(name), text).unwrap();
    }
    let exports = exports.display().to_string();
    let out = root.join("report").display().to_string();

    let cli = answer(&sf_run(root, &["--exports-dir", &exports, "--out", &out]));
    let audit: Value =
        serde_json::from_slice(&std::fs::read(root.join("report/audit.json")).unwrap()).unwrap();
    let found = |check: &str, url: &str| {
        audit["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["check"] == check && i["target_url"] == url)
    };
    assert!(found("TITLE_MISSING", "https://example.test/about"));
    assert!(found("BROKEN_INTERNAL_LINK", "https://example.test/gone"));
    assert!(found(
        "IMG_MISSING_ALT",
        "https://example.test/img/spade.png"
    ));
    assert_eq!(cli["project"], "example.test");
    assert!(cli["coverage"]["checks_skipped"].is_object());
    // Checks on provider data cannot run on exports and must not count as clean.
    let skipped: Vec<&str> = cli["coverage"]["checks_skipped"]
        .as_object()
        .expect("skipped by reason")
        .values()
        .flat_map(|ids| ids.as_array().into_iter().flatten())
        .filter_map(|id| id.as_str())
        .collect();
    for check in ["NO_SEARCH_DATA", "GA_ORPHAN_URL", "METRIKA_ORPHAN_URL"] {
        assert!(skipped.contains(&check), "{check}: {skipped:?}");
    }
    assert!(root.join("report/audit.md").is_file());

    // The handler the MCP tool calls answers with the same document.
    let handler = spiderhead_mcp::handlers::dispatch(
        "sf_audit_run",
        &json!({"mode": "parse-exports", "input": exports, "out": out}),
    )
    .unwrap_or_else(|_| panic!("handler failed"));
    assert_eq!(handler, cli);

    let missing = root.join("nowhere").display().to_string();
    let error = refusal(&sf_run(root, &["--exports-dir", &missing]));
    assert!(error.contains("internal_all"), "{error}");

    let saved = root.join("site.seospider");
    std::fs::write(&saved, "stand-in").unwrap();
    let saved = saved.display().to_string();
    let absent = root.join("no-such-cli").display().to_string();
    let error = refusal(&sf_run(
        root,
        &["--load-crawl", &saved, "--sf-cli", &absent],
    ));
    assert!(error.contains("--exports-dir"), "{error}");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let script = root.join("fake-sf");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nwhile [ $# -gt 0 ]; do\n  [ \"$1\" = --output-folder ] && folder=\"$2\"\n  \
                 shift\ndone\nmkdir \"$folder/stamp\" && cp '{exports}'/*.csv \"$folder/stamp/\"\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let script = script.display().to_string();
        let crawled = answer(&sf_run(
            root,
            &[
                "--load-crawl",
                &saved,
                "--sf-cli",
                &script,
                "--out",
                &out,
                "--no-live-recheck",
            ],
        ));
        assert_eq!(crawled["mode"], "load-crawl");
        assert_eq!(crawled["by_severity"], cli["by_severity"]);
    }
}
