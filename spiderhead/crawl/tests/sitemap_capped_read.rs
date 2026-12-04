//! An over-cap sitemap answer stops at the cap instead of being downloaded
//! whole first (issue #107).

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use spiderhead_crawl::sitemap::{fetch_document, MAX_XML_BYTES, TOO_LARGE_MSG};

/// Streams up to 64 MiB of filler without a Content-Length; counts what the client accepted.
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
            for _ in 0..1024 {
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
        sent < 4 * MAX_XML_BYTES,
        "server pushed {sent} bytes; the read should stop near {MAX_XML_BYTES}"
    );
}
