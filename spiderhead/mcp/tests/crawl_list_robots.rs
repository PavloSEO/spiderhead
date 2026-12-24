//! A robots-blocked URL inside a concurrent batch must not abort the crawl.

use std::io::{Read, Write};
use std::net::TcpListener;

use serde_json::json;

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            std::thread::spawn(move || {
                let mut request = [0u8; 4096];
                let read = stream.read(&mut request).unwrap_or(0);
                let robots = request[..read].starts_with(b"GET /robots.txt");
                let (kind, body) = if robots {
                    ("text/plain", "User-agent: *\nDisallow: /no\n")
                } else {
                    (
                        "text/html",
                        "<html><head><title>t</title></head><body>x</body></html>",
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
    base
}

#[test]
fn blocked_urls_inside_a_batch_are_excluded_in_queue_order() {
    let base = serve();
    let dir = tempfile::tempdir().unwrap();
    let scan = dir.path().join("list.sqlite");
    let urls: Vec<String> = ["a", "b", "no1", "c", "no2", "no3", "d", "no4"]
        .iter()
        .map(|path| format!("{base}/{path}"))
        .collect();
    spiderhead_mcp::handlers::crawl::crawl_site(&json!({
        "urls": urls,
        "scan_out": scan,
        "min_delay": 0.01,
        "overrides": {"speed.concurrency": 4, "speed.adaptive": false},
    }))
    .unwrap();

    let con = rusqlite::Connection::open(&scan).unwrap();
    let count = |sql: &str| con.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(count("SELECT COUNT(*) FROM pages"), 4);
    assert_eq!(
        count("SELECT COUNT(*) FROM frontier WHERE state='excluded'"),
        4
    );
    assert_eq!(
        count("SELECT COUNT(*) FROM scan WHERE lifecycle='finished'"),
        1
    );
}
