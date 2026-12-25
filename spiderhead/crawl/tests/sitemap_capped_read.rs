//! An over-cap sitemap answer stops at the cap instead of being downloaded
//! whole first (issue #107).

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use spiderhead_crawl::sitemap::{crawl, fetch_document, MAX_XML_BYTES, TOO_LARGE_MSG};

/// Streams twice the cap in filler without a Content-Length; counts what the client accepted.
fn serve_endless(written: Arc<AtomicUsize>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n",
            );
            let chunk = vec![b'a'; 64 * 1024];
            for _ in 0..2 * MAX_XML_BYTES / chunk.len() {
                if stream.write_all(&chunk).is_err() {
                    break;
                }
                written.fetch_add(chunk.len(), Ordering::SeqCst);
            }
        }
    });
    format!("http://{addr}/sitemap.txt")
}

#[tokio::test]
async fn over_cap_body_is_refused_before_the_whole_download() {
    let written = Arc::new(AtomicUsize::new(0));
    let url = serve_endless(written.clone());
    let client = reqwest::Client::new();
    let result = fetch_document(&client, "test", &url).await;
    assert_eq!(result.err().as_deref(), Some(TOO_LARGE_MSG));
    // Give the server a moment to notice the closed socket.
    std::thread::sleep(std::time::Duration::from_millis(200));
    let sent = written.load(Ordering::SeqCst);
    assert!(
        sent < 3 * MAX_XML_BYTES / 2,
        "server pushed {sent} bytes; the read should stop near {MAX_XML_BYTES}"
    );
}

/// An index of four children; the server records how many requests were open at once.
fn serve_index(peak: Arc<AtomicUsize>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    let root = base.clone();
    let open = Arc::new(AtomicUsize::new(0));
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (open, peak, root) = (open.clone(), peak.clone(), root.clone());
            std::thread::spawn(move || {
                let mut buf = [0u8; 2048];
                let read = stream.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..read]).into_owned();
                peak.fetch_max(open.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(100));
                let body = if request.starts_with("GET /index.xml ") {
                    let children: String = (1..=4)
                        .map(|n| format!("<sitemap><loc>{root}/{n}.txt</loc></sitemap>"))
                        .collect();
                    format!("<sitemapindex>{children}</sitemapindex>")
                } else {
                    format!("{root}/page\n")
                };
                open.fetch_sub(1, Ordering::SeqCst);
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    format!("{base}/index.xml")
}

#[tokio::test]
async fn child_sitemaps_are_fetched_up_to_the_concurrency() {
    let peak = Arc::new(AtomicUsize::new(0));
    let url = serve_index(peak.clone());
    let client = reqwest::Client::new();
    let result = crawl(&url, 2, &client, "test", None).await;
    assert_eq!(result["sitemaps"].as_array().map(Vec::len), Some(5));
    assert_eq!(peak.load(Ordering::SeqCst), 2);
}
