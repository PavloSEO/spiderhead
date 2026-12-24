//! robots.txt over loopback origins: redirects are followed (RFC 9309 §2.3.1.2)
//! and every origin in scope is judged by its own robots.txt.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use spiderhead_mcp::handlers;

/// One response: status line text, extra header lines, body.
type Reply = (&'static str, Vec<String>, Vec<u8>);
type Route = dyn Fn(&str) -> Reply + Send + Sync;

/// A loopback HTTP/1.1 origin answering one request per connection.
struct Site {
    base: String,
    paths: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Site {
    fn start(route: impl Fn(&str, &str) -> Reply + Send + Sync + 'static) -> Site {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).expect("nonblocking");
        let base = format!(
            "http://127.0.0.1:{}",
            listener.local_addr().expect("addr").port()
        );
        let origin = base.clone();
        let route: Arc<Route> = Arc::new(move |path| route(&origin, path));
        let paths = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (paths, stop) = (paths.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => answer(stream, &*route, &paths),
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        Err(_) => break,
                    }
                }
            })
        };
        Site {
            base,
            paths,
            stop,
            thread: Some(thread),
        }
    }

    fn requested(&self) -> Vec<String> {
        self.paths.lock().expect("paths").clone()
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn answer(stream: TcpStream, route: &Route, paths: &Mutex<Vec<String>>) {
    stream.set_nonblocking(false).expect("blocking stream");
    stream
        .set_read_timeout(Some(Duration::from_millis(500)))
        .ok();
    let mut writer = stream.try_clone().expect("clone stream");
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    if reader.read_line(&mut first).is_err() {
        return;
    }
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) if line == "\r\n" || line == "\n" => break,
            Ok(_) => {}
        }
    }
    let path = first.split_whitespace().nth(1).unwrap_or("/").to_owned();
    paths.lock().expect("paths").push(path.clone());
    let (status, headers, body) = route(&path);
    let mut head = format!("HTTP/1.1 {status}\r\n");
    for header in headers {
        head.push_str(&header);
        head.push_str("\r\n");
    }
    head.push_str(&format!(
        "content-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    ));
    let _ = writer.write_all(head.as_bytes());
    let _ = writer.write_all(&body);
}

fn html(body: &str) -> Reply {
    (
        "200 OK",
        vec!["content-type: text/html".into()],
        format!("<html><body>{body}</body></html>").into_bytes(),
    )
}

fn text(body: &str) -> Reply {
    (
        "200 OK",
        vec!["content-type: text/plain".into()],
        body.into(),
    )
}

fn redirect(to: &str) -> Reply {
    (
        "301 Moved Permanently",
        vec![format!("location: {to}")],
        Vec::new(),
    )
}

fn missing() -> Reply {
    (
        "404 Not Found",
        vec!["content-type: text/plain".into()],
        "not found".into(),
    )
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sh-robots-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir.canonicalize().expect("scratch path")
}

fn crawl(start: &str, scan: &Path) -> Value {
    handlers::dispatch(
        "crawl_site",
        &json!({
            "url": start,
            "max_urls": 20,
            "min_delay": 0,
            "scan_out": scan.to_string_lossy(),
        }),
    )
    .expect("crawl_site")
}

fn robots_blocked(scan: &Path) -> Vec<String> {
    let con = rusqlite::Connection::open(scan).expect("scan open");
    let mut rows: Vec<String> = con
        .prepare("SELECT url FROM decisions WHERE reason='blocked_by_robots'")
        .expect("prepare")
        .query_map([], |r| r.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows");
    rows.sort();
    rows
}

const HOME: &str = "<a href=\"/private/page\">private</a> <a href=\"/open\">open</a>";

/// A robots.txt that redirects (here twice, as http→https plus www would) is
/// followed to the real file, and its Disallow applies.
#[test]
fn redirected_robots_txt_is_followed_and_enforced() {
    let site = Site::start(|_origin, path| match path {
        "/robots.txt" => redirect("/hop"),
        "/hop" => redirect("/real-robots.txt"),
        "/real-robots.txt" => text("User-agent: *\nDisallow: /private/\n"),
        "/" => html(HOME),
        "/open" => html("open"),
        _ => missing(),
    });
    let work = scratch("redirect");
    let scan = work.join("scan.sqlite");
    let result = crawl(&format!("{}/", site.base), &scan);
    assert_eq!(result["finish_reason"], "finished", "{result:?}");
    assert_eq!(
        robots_blocked(&scan),
        [format!("{}/private/page", site.base)]
    );
    assert!(!site.requested().contains(&"/private/page".to_owned()));
    let _ = std::fs::remove_dir_all(&work);
}

/// Most servers compress robots.txt; its rules apply all the same.
#[test]
fn compressed_robots_txt_is_enforced() {
    let site = Site::start(|_origin, path| match path {
        "/robots.txt" => {
            let mut gzip =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            gzip.write_all(b"User-agent: *\nDisallow: /private/\n")
                .expect("compress");
            (
                "200 OK",
                vec![
                    "content-type: text/plain".into(),
                    "content-encoding: gzip".into(),
                ],
                gzip.finish().expect("compress"),
            )
        }
        "/" => html(HOME),
        "/open" | "/private/page" => html("page"),
        _ => missing(),
    });
    let work = scratch("gzip");
    let scan = work.join("scan.sqlite");
    let result = crawl(&format!("{}/", site.base), &scan);
    assert_eq!(result["finish_reason"], "finished", "{result:?}");
    assert_eq!(
        robots_blocked(&scan),
        [format!("{}/private/page", site.base)]
    );
    assert!(!site.requested().contains(&"/private/page".to_owned()));
    let _ = std::fs::remove_dir_all(&work);
}

/// A redirect that lands on an HTML page is not a robots.txt: unrestricted.
#[test]
fn robots_redirect_to_html_means_no_robots_txt() {
    let site = Site::start(|_origin, path| match path {
        "/robots.txt" => redirect("/"),
        "/" => html(HOME),
        "/open" | "/private/page" => html("page"),
        _ => missing(),
    });
    let work = scratch("redirect-html");
    let scan = work.join("scan.sqlite");
    let result = crawl(&format!("{}/", site.base), &scan);
    assert_eq!(result["finish_reason"], "finished", "{result:?}");
    assert!(robots_blocked(&scan).is_empty());
    assert!(site.requested().contains(&"/private/page".to_owned()));
    let _ = std::fs::remove_dir_all(&work);
}

/// More than five redirects: robots.txt counts as absent, the crawl proceeds.
#[test]
fn endless_robots_redirects_stop_after_five_hops() {
    let site = Site::start(|_origin, path| match path {
        "/" => html(HOME),
        "/open" | "/private/page" => html("page"),
        other if other.starts_with("/robots") => redirect(&format!("{other}x")),
        _ => missing(),
    });
    let work = scratch("redirect-loop");
    let scan = work.join("scan.sqlite");
    let result = crawl(&format!("{}/", site.base), &scan);
    assert_eq!(result["finish_reason"], "finished", "{result:?}");
    let robots_hits = site
        .requested()
        .iter()
        .filter(|path| path.starts_with("/robots"))
        .count();
    assert_eq!(robots_hits, 6, "the first request plus five redirect hops");
    assert!(robots_blocked(&scan).is_empty());
    let _ = std::fs::remove_dir_all(&work);
}

/// Another origin in scope (same host, other port) is judged by its own
/// robots.txt, not the start origin's.
#[test]
fn each_origin_obeys_its_own_robots_txt() {
    let other = Site::start(|_origin, path| match path {
        "/robots.txt" => text("User-agent: *\nDisallow: /secret\n"),
        "/public" => html("public"),
        "/secret" => html("secret"),
        _ => missing(),
    });
    let links = format!(
        "<a href=\"{0}/secret\">secret</a> <a href=\"{0}/public\">public</a>",
        other.base
    );
    let start = Site::start(move |_origin, path| match path {
        "/robots.txt" => text("User-agent: *\nAllow: /\n"),
        "/" => html(&links),
        _ => missing(),
    });
    let work = scratch("origins");
    let scan = work.join("scan.sqlite");
    let result = crawl(&format!("{}/", start.base), &scan);
    assert_eq!(result["finish_reason"], "finished", "{result:?}");
    assert_eq!(robots_blocked(&scan), [format!("{}/secret", other.base)]);
    let requested = other.requested();
    assert!(
        requested.contains(&"/robots.txt".to_owned()),
        "{requested:?}"
    );
    assert!(requested.contains(&"/public".to_owned()), "{requested:?}");
    assert!(!requested.contains(&"/secret".to_owned()), "{requested:?}");
    let _ = std::fs::remove_dir_all(&work);
}
