//! JavaScript crawls through the tool handler, against small sites on localhost.

use std::io::{Read, Write};
use std::net::TcpListener;

use serde_json::{json, Value};
use spiderhead_mcp::handlers;

/// A site whose title and links exist only after its script has run.
fn site(pages: usize) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("address").port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut stream = stream;
                let mut request = [0u8; 4096];
                let read = stream.read(&mut request).unwrap_or(0);
                let head = String::from_utf8_lossy(&request[..read]).into_owned();
                let (kind, body) = if head.starts_with("GET /robots.txt") {
                    ("text/plain", "User-agent: *\nAllow: /\n".to_owned())
                } else {
                    let script = format!(
                        "document.title='Rendered '+location.pathname;\
                         for(let n=0;n<{pages};n++){{const a=document.createElement('a');\
                         a.href='/p'+n;a.textContent='page '+n;document.body.append(a)}}"
                    );
                    (
                        "text/html",
                        format!("<!doctype html><html><head><title>Raw</title></head><body><script>{script}</script></body></html>"),
                    )
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    format!("http://127.0.0.1:{port}/")
}

fn crawl(name: &str, pages: usize) -> Value {
    let work = std::env::temp_dir().join(format!("sh-render-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("scratch");
    let scan = work.join("scan.sqlite");
    let answer = handlers::dispatch(
        "crawl_site",
        &json!({"url": site(pages), "scan_out": scan.to_string_lossy(), "min_delay": 0.0,
                "overrides": {"rendering.mode": "js"}}),
    )
    .expect("crawl");
    let titles: i64 = rusqlite::Connection::open(&scan)
        .expect("scan")
        .query_row(
            "SELECT count(*) FROM pages WHERE title LIKE 'Rendered /%'",
            [],
            |row| row.get(0),
        )
        .expect("titles");
    let _ = std::fs::remove_dir_all(&work);
    json!({"rendering": answer["rendering"], "rendered_titles": titles})
}

#[test]
fn crawls_side_by_side_render_every_page() {
    if spiderhead_render::chrome_executable().is_none() {
        eprintln!("skipped: no Chrome on this system");
        return;
    }
    let results: Vec<Value> = std::thread::scope(|scope| {
        let runs: Vec<_> = (0..3)
            .map(|n| scope.spawn(move || crawl(&n.to_string(), 6)))
            .collect();
        runs.into_iter()
            .map(|run| run.join().expect("run"))
            .collect()
    });
    for result in results {
        // The start page and the six pages only its script links to.
        assert_eq!(result["rendering"]["pages_rendered"], json!(7), "{result}");
        assert_eq!(result["rendering"]["pages_failed"], json!(0), "{result}");
        assert_eq!(result["rendered_titles"], json!(7), "{result}");
    }
}
