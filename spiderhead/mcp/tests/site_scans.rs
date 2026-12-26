//! A site file through the tool handlers: put scans in, use them by number, delete them.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use spiderhead_mcp::handlers::dispatch;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../sf-import/tests/fixtures/native_checks")
        .join(name)
        .join("scan.sqlite")
}

fn run(args: Value) -> Result<Value, String> {
    dispatch("site_scans", &args).map_err(|error| error.to_string())
}

#[test]
fn a_scan_is_used_by_its_number_like_a_file() {
    let work = tempfile::tempdir().unwrap();
    let site = work.path().join("site").join("scans.sqlite");
    let site = site.to_str().unwrap();
    for name in ["markup_defective", "markup_healthy"] {
        let scan = work.path().join(format!("{name}.sqlite"));
        std::fs::copy(fixture(name), &scan).unwrap();
        run(json!({"file": site, "action": "add", "scan": scan, "name": name})).unwrap();
    }
    let listed = run(json!({"file": site})).unwrap();
    assert_eq!(listed["total"], 2, "{listed}");
    for (number, name) in [(1, "markup_defective"), (2, "markup_healthy")] {
        let args = |scan: String| json!({"scan": scan, "input_path": scan, "table": "pages"});
        let direct = dispatch(
            "scan_inspect",
            &args(fixture(name).to_str().unwrap().to_owned()),
        )
        .unwrap();
        assert!(direct["rows"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty()));
        for by in [format!("{site}#{number}"), format!("{site}#{name}")] {
            let numbered = dispatch("scan_inspect", &args(by)).unwrap();
            assert_eq!(numbered["rows"], direct["rows"], "{name}");
        }
    }
    let error = dispatch("scan_inspect", &json!({"input_path": format!("{site}#9")}))
        .unwrap_err()
        .to_string();
    assert!(error.contains("no scan #9"), "{error}");
}

#[test]
fn a_scan_moved_into_the_site_file_answers_to_its_old_path() {
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir(project.path().join("scans")).unwrap();
    let scan = project.path().join("scans").join("monday.sqlite");
    std::fs::copy(fixture("markup_healthy"), &scan).unwrap();
    let args = json!({"input_path": scan, "table": "pages"});
    let before = dispatch("scan_inspect", &args).unwrap();
    let site = project.path().join("site").join("scans.sqlite");
    run(json!({"file": site, "action": "add", "scan": scan})).unwrap();
    let history = || {
        dispatch(
            "scan_list",
            &json!({"directory": project.path().join("scans")}),
        )
        .unwrap()
    };
    let on_disk = history();
    assert_eq!(on_disk["total"], 1, "a scan in both places is one scan");
    std::fs::remove_file(&scan).unwrap();
    let stored = history();
    assert_eq!(stored["total"], 1, "{stored}");
    for field in ["uuid", "path", "lifecycle", "start_url"] {
        assert_eq!(
            stored["items"][0][field], on_disk["items"][0][field],
            "{field}"
        );
    }
    assert_eq!(stored["items"][0]["site_scan"], 1);
    let after = dispatch("scan_inspect", &args).unwrap();
    assert_eq!(after["rows"], before["rows"]);
}

#[test]
fn a_project_keeps_the_newest_scan_file_and_all_scans_in_the_site_file() {
    let project = tempfile::tempdir().unwrap();
    let scans = project.path().join("scans");
    std::fs::create_dir(&scans).unwrap();
    std::fs::write(project.path().join("project.json"), "{}").unwrap();
    let add = |name: &str| {
        let scan = scans.join(format!("{name}.sqlite"));
        std::fs::copy(fixture(name), &scan).unwrap();
        let con = rusqlite::Connection::open(&scan).unwrap();
        con.execute(
            "UPDATE scan SET lifecycle='finished', finish_reason='finished'",
            [],
        )
        .unwrap();
        scan
    };
    let unknown = scans.join("older.sqlite");
    std::fs::copy(fixture("markup_healthy"), &unknown).unwrap();
    let first = add("markup_defective");
    let kept = spiderhead_store::site_file::keep(&first).unwrap().unwrap();
    assert_eq!((kept.number, kept.files_deleted.len()), (1, 0));
    assert!(first.is_file() && unknown.is_file());
    std::fs::remove_file(&unknown).unwrap();
    let second = add("markup_healthy");
    let kept = spiderhead_store::site_file::keep(&second).unwrap().unwrap();
    assert_eq!((kept.number, kept.files_deleted.len()), (2, 1));
    assert!(second.is_file() && !first.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&kept.file).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "scans are private to the user");
    }
    let pages = |path: &Path| {
        dispatch(
            "scan_inspect",
            &json!({"input_path": path, "table": "pages"}),
        )
        .unwrap()
    };
    assert_eq!(
        pages(&first)["rows"],
        pages(&fixture("markup_defective"))["rows"]
    );
    // Each scan has one page; the first scan is read from the site file.
    for (url, newest, first) in [
        ("https://example.test/", "present", "absent"),
        ("https://example.test/amp", "absent", "present"),
    ] {
        let history = spiderhead_store::url_history::url_history(&scans, url, 50).unwrap();
        assert_eq!(history["state"], "available", "{}", history["errors"]);
        let states: Vec<_> = history["scans"].as_array().unwrap().iter().collect();
        assert_eq!(
            (&states[0]["state"], &states[1]["state"]),
            (&json!(newest), &json!(first))
        );
    }
}

#[test]
fn old_scans_of_a_project_move_in_after_a_plan() {
    let work = tempfile::tempdir().unwrap();
    let project = work.path().join("p");
    dispatch(
        "project_new",
        &json!({"directory": project, "target": "https://example.com/"}),
    )
    .unwrap();
    let scans = project.join("scans");
    std::fs::create_dir_all(&scans).unwrap();
    for (name, day, state) in [
        ("markup_defective", "2026-11-01", "finished"),
        ("markup_healthy", "2026-11-02", "finished"),
        ("h1_healthy", "2026-11-03", "running"),
    ] {
        let from = if name == "h1_healthy" {
            "markup_healthy"
        } else {
            name
        };
        let scan = scans.join(format!("{name}.sqlite"));
        std::fs::copy(fixture(from), &scan).unwrap();
        rusqlite::Connection::open(&scan)
            .unwrap()
            .execute(
                "UPDATE scan SET lifecycle=?1, created_at=?2, scan_uuid=?3",
                [state, &format!("{day}T10:00:00Z"), name],
            )
            .unwrap();
    }
    let before = dispatch(
        "scan_inspect",
        &json!({"input_path": scans.join("markup_defective.sqlite"), "table": "pages"}),
    )
    .unwrap();
    let plan = run(json!({"project": project, "action": "move"})).unwrap();
    assert_eq!(
        (&plan["applied"], &plan["files_moved"]),
        (&json!(false), &json!(1)),
        "{plan}"
    );
    assert!(
        !project.join("site").join("scans.sqlite").exists(),
        "a plan writes nothing"
    );
    let done = run(json!({"project": project, "action": "move", "apply": true})).unwrap();
    assert_eq!(done["files_moved"], 1, "{done}");
    let left = |name: &str| scans.join(format!("{name}.sqlite")).exists();
    assert!(!left("markup_defective") && left("markup_healthy") && left("h1_healthy"));
    assert_eq!(run(json!({"project": project})).unwrap()["total"], 2);
    let after = dispatch(
        "scan_inspect",
        &json!({"input_path": scans.join("markup_defective.sqlite"), "table": "pages"}),
    )
    .unwrap();
    assert_eq!(after["rows"], before["rows"]);
}

#[test]
fn removing_shows_the_list_first() {
    let work = tempfile::tempdir().unwrap();
    let site = work.path().join("scans.sqlite");
    let site = site.to_str().unwrap();
    assert!(
        run(json!({"file": site})).is_err(),
        "nothing is created by a list"
    );
    assert!(!Path::new(site).exists());
    let scan = work.path().join("scan.sqlite");
    std::fs::copy(fixture("markup_healthy"), &scan).unwrap();
    run(json!({"file": site, "action": "add", "scan": scan})).unwrap();
    let shown = run(json!({"file": site, "action": "remove", "number": "1"})).unwrap();
    assert_eq!(
        (&shown["applied"], &shown["would_remove"][0]["number"]),
        (&json!(false), &json!(1))
    );
    assert_eq!(run(json!({"file": site})).unwrap()["total"], 1);
    let gone =
        run(json!({"file": site, "action": "remove", "number": "1", "apply": true})).unwrap();
    assert_eq!(gone["applied"], true);
    assert_eq!(run(json!({"file": site})).unwrap()["total"], 0);
}
