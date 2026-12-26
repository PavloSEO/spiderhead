//! Competitor scans through the tool handler, against small sites on localhost.

use std::io::{Read, Write};
use std::net::{TcpListener, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};
use spiderhead_mcp::handlers;
use spiderhead_projects::coverage;
use spiderhead_projects::runtime::{add_competitors, list_competitors};
use spiderhead_projects::workspace::create_project;

const PAGES: usize = 300;

/// A project takes named sites only. Not every resolver knows names under `localhost`.
fn localhost_names_resolve() -> bool {
    let known = ("rival-1.localhost", 80).to_socket_addrs().is_ok();
    if !known {
        eprintln!("skipped: this system does not resolve names under localhost");
    }
    known
}

/// A site of `PAGES` pages, each answered after `latency`.
fn site(latency: Duration) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("address").port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut stream = stream;
                let mut request = [0u8; 4096];
                let read = stream.read(&mut request).unwrap_or(0);
                let head = String::from_utf8_lossy(&request[..read]).into_owned();
                let robots = head.starts_with("GET /robots.txt");
                let (kind, body) = if robots {
                    ("text/plain", "User-agent: *\nAllow: /\n".to_owned())
                } else {
                    std::thread::sleep(latency);
                    let links: String = (0..PAGES)
                        .map(|n| format!("<a href=\"/p{n}\">p{n}</a>"))
                        .collect();
                    ("text/html", format!("<title>Page</title>{links}"))
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    format!("http://rival-{port}.localhost:{port}/")
}

/// A project whose task asks to scan `rivals`, `max_urls` pages each.
fn project(name: &str, rivals: &[String], max_urls: i64) -> (PathBuf, i64) {
    let work = std::env::temp_dir().join(format!("sh-rivals-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("scratch");
    let root = work.join("owner");
    create_project(&root, "https://owner.example.test/", None, None, None, None).expect("project");
    coverage::initialize_coverage(&root, None).expect("coverage");
    add_competitors(&root, &json!(rivals)).expect("competitors");
    let revision = |root: &Path| {
        coverage::coverage_status(root, false).expect("status")["revision"]
            .as_i64()
            .expect("revision")
    };
    let task = json!({
        "id": "custom:rivals",
        "title": "Scan the rivals",
        "competitors": rivals
            .iter()
            .map(|url| json!({"url": url, "max_urls": max_urls}))
            .collect::<Vec<_>>(),
    });
    coverage::update_item(&root, &task, revision(&root)).expect("task");
    let revision = revision(&root);
    (root, revision)
}

fn scan(root: &Path, revision: i64, run_id: &str) -> Result<Value, String> {
    handlers::dispatch(
        "project_competitors_scan",
        &json!({"directory": root.to_string_lossy(), "task_id": "custom:rivals",
                "expected_revision": revision, "confirm": true, "concurrency": 20,
                "run_id": run_id}),
    )
    .map_err(|error| error.to_string())
}

fn status(root: &Path, run_id: &str) -> Option<Value> {
    handlers::dispatch(
        "project_competitors_scan_status",
        &json!({"directory": root.to_string_lossy(), "run_id": run_id}),
    )
    .ok()
}

#[test]
fn finished_scans_report_their_pages_and_the_list_shows_them() {
    if !localhost_names_resolve() {
        return;
    }
    let rivals: Vec<String> = (0..6).map(|_| site(Duration::ZERO)).collect();
    let (root, revision) = project("done", &rivals, 5);
    let run = scan(&root, revision, "0b7a1c86-54f5-4a53-9f6e-2b8a4b1f7a01").expect("scan");
    let sites = run["results"].as_array().expect("results");
    assert_eq!(sites.len(), 6, "{run}");
    for site in sites {
        assert_eq!(site["fetched"], json!(5), "{site}");
    }
    let listed = list_competitors(&root).expect("list");
    for row in listed["competitors"].as_array().expect("competitors") {
        assert_eq!(row["state"], json!("scanned"), "{row}");
        let scan = root.join(row["last_scan"].as_str().expect("last scan"));
        assert!(scan.is_file(), "{row}");
    }
    let _ = std::fs::remove_dir_all(root.parent().expect("scratch"));
}

#[test]
fn a_cancelled_run_stops_inside_a_site() {
    if !localhost_names_resolve() {
        return;
    }
    let rivals = [site(Duration::from_millis(100))];
    let (root, revision) = project("cancel", &rivals, PAGES as i64);
    let run_id = "0b7a1c86-54f5-4a53-9f6e-2b8a4b1f7a02";
    let outcome = std::thread::scope(|scope| {
        let running = scope.spawn(|| scan(&root, revision, run_id));
        // Cancel once the site is being read, however long this machine needs for it.
        let reading = || {
            status(&root, run_id)
                .is_some_and(|run| run["results"][0]["fetched"].as_i64().is_some_and(|n| n > 0))
        };
        while !reading() && !running.is_finished() {
            std::thread::sleep(Duration::from_millis(200));
        }
        handlers::dispatch(
            "project_competitors_scan_cancel",
            &json!({"directory": root.to_string_lossy(), "run_id": run_id}),
        )
        .expect("cancel");
        running.join().expect("scan thread")
    });
    assert_eq!(outcome, Err("competitor scan cancelled".to_owned()));
    let run = status(&root, run_id).expect("status");
    let site = &run["results"][0];
    assert_eq!(site["state"], json!("interrupted"), "{run}");
    assert!(
        site["fetched"]
            .as_i64()
            // The whole site takes over 100 seconds at three pages per second.
            .is_some_and(|n| (1..PAGES as i64).contains(&n)),
        "{run}"
    );
    let _ = std::fs::remove_dir_all(root.parent().expect("scratch"));
}
