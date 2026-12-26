//! Large-site crawl behaviour over a loopback origin: sitemap size, request
//! concurrency and recovery from connections the server drops.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use spiderhead_mcp::handlers;

/// A loopback HTTP/1.1 origin that serves keep-alive connections on one thread
/// each, so requests really overlap. `route` maps a path to (type, body).
struct Site {
    base: String,
    hits: Arc<AtomicUsize>,
    dropped: Arc<AtomicUsize>,
    connections: Arc<AtomicUsize>,
    /// Requests being answered at the same moment: (now, peak).
    gauge: Arc<(AtomicUsize, AtomicUsize)>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

struct Behavior {
    /// Pause before every response, to model a server with real latency.
    latency: Duration,
    /// Serve this many requests per connection, then close the next one
    /// without answering it (a server recycling its keep-alive connections).
    recycle_after: Option<usize>,
}

type Route = dyn Fn(&str) -> Option<(&'static str, String)> + Send + Sync;

impl Site {
    fn start(
        behavior: Behavior,
        route: impl Fn(&str, &str) -> Option<(&'static str, String)> + Send + Sync + 'static,
    ) -> Site {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let base = format!(
            "http://127.0.0.1:{}",
            listener.local_addr().expect("addr").port()
        );
        let origin = base.clone();
        let route: Arc<Route> = Arc::new(move |path| route(&origin, path));
        let behavior = Arc::new(behavior);
        let hits = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicUsize::new(0));
        let connections = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let gauge = Arc::new((AtomicUsize::new(0), AtomicUsize::new(0)));
        let thread = {
            let (hits, dropped, connections, stop, gauge) = (
                hits.clone(),
                dropped.clone(),
                connections.clone(),
                stop.clone(),
                gauge.clone(),
            );
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            connections.fetch_add(1, Ordering::Relaxed);
                            let (route, behavior) = (route.clone(), behavior.clone());
                            let (hits, dropped, stop, gauge) =
                                (hits.clone(), dropped.clone(), stop.clone(), gauge.clone());
                            std::thread::spawn(move || {
                                serve(stream, &*route, &behavior, &hits, &dropped, &gauge, &stop)
                            });
                        }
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
            hits,
            dropped,
            connections,
            gauge,
            stop,
            thread: Some(thread),
        }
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

fn serve(
    stream: TcpStream,
    route: &Route,
    behavior: &Behavior,
    hits: &AtomicUsize,
    dropped: &AtomicUsize,
    gauge: &(AtomicUsize, AtomicUsize),
    stop: &AtomicBool,
) {
    stream.set_nonblocking(false).expect("blocking stream");
    stream
        .set_read_timeout(Some(Duration::from_millis(500)))
        .ok();
    let mut writer = stream.try_clone().expect("clone stream");
    let mut reader = BufReader::new(stream);
    let mut served = 0usize;
    while !stop.load(Ordering::Relaxed) {
        let mut request = String::new();
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) => return,
                Ok(_) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    if request.is_empty() && !stop.load(Ordering::Relaxed) {
                        continue;
                    }
                    return;
                }
                Err(_) => return,
            }
            let done = line == "\r\n" || line == "\n";
            request.push_str(&line);
            if done {
                break;
            }
        }
        if behavior.recycle_after == Some(served) {
            dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        served += 1;
        hits.fetch_add(1, Ordering::Relaxed);
        let path = request
            .split_whitespace()
            .nth(1)
            .unwrap_or("/")
            .split('?')
            .next()
            .unwrap_or("/")
            .to_owned();
        let now = gauge.0.fetch_add(1, Ordering::SeqCst) + 1;
        gauge.1.fetch_max(now, Ordering::SeqCst);
        std::thread::sleep(behavior.latency);
        gauge.0.fetch_sub(1, Ordering::SeqCst);
        let (status, kind, body) = match route(&path) {
            Some((kind, body)) => ("200 OK", kind, body),
            None => ("404 Not Found", "text/plain", "not found".to_owned()),
        };
        // A `+gzip` type is sent compressed, with the matching header.
        let (kind, body, encoding) = match kind.strip_suffix("+gzip") {
            Some(kind) => (kind, gzip(body.as_bytes()), "content-encoding: gzip\r\n"),
            None => (kind, body.into_bytes(), ""),
        };
        let head = format!(
            "HTTP/1.1 {status}\r\ncontent-type: {kind}\r\n{encoding}content-length: {}\r\nconnection: keep-alive\r\n\r\n",
            body.len()
        );
        if writer.write_all(head.as_bytes()).is_err() || writer.write_all(&body).is_err() {
            return;
        }
    }
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(bytes).expect("gzip write");
    encoder.finish().expect("gzip finish")
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sh-crawl-defects-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    // Resolved, because project membership of a scan path is a lexical check.
    dir.canonicalize().expect("scratch path")
}

fn context_count(scan: &Path, kind: &str) -> i64 {
    let con = rusqlite::Connection::open(scan).expect("scan open");
    con.query_row(
        "SELECT COUNT(*) FROM context_items WHERE kind=?",
        [kind],
        |r| r.get(0),
    )
    .expect("context count")
}

const ROBOTS: &str = "User-agent: *\nAllow: /\n";

fn urlset(origin: &str, from: usize, to: usize) -> String {
    let urls: String = (from..to)
        .map(|n| format!("<url><loc>{origin}/u/{n}</loc></url>\n"))
        .collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n{urls}</urlset>\n"
    )
}

fn page(n: usize) -> String {
    format!("<html><head><title>page {n}</title></head><body><h1>page {n}</h1></body></html>")
}

fn crawl(args: Value) -> Value {
    handlers::dispatch("crawl_site", &args).expect("crawl_site")
}

/// A sitemap index of several children totalling more than 3000 URLs: the
/// declared membership is persisted in bounded chunks and never fails the run.
#[test]
fn a_large_sitemap_index_never_fails_the_crawl() {
    const CHILDREN: usize = 4;
    const PER_CHILD: usize = 800;
    let site = Site::start(
        Behavior {
            latency: Duration::ZERO,
            recycle_after: None,
        },
        |origin, path| {
            if path == "/robots.txt" {
                return Some(("text/plain", ROBOTS.to_owned()));
            }
            if path == "/sitemap_index.xml" {
                let children: String = (0..CHILDREN)
                    .map(|c| format!("<sitemap><loc>{origin}/sitemap-{c}.xml</loc></sitemap>\n"))
                    .collect();
                return Some((
                "application/xml",
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                     <sitemapindex xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n{children}</sitemapindex>\n"
                ),
            ));
            }
            if let Some(c) = path
                .strip_prefix("/sitemap-")
                .and_then(|p| p.strip_suffix(".xml"))
            {
                let c: usize = c.parse().ok()?;
                return Some((
                    "application/xml",
                    urlset(origin, c * PER_CHILD, (c + 1) * PER_CHILD),
                ));
            }
            if path == "/" {
                return Some(("text/html", page(0)));
            }
            let n = path.strip_prefix("/u/")?.parse().ok()?;
            Some(("text/html", page(n)))
        },
    );
    let work = scratch("sitemap-index");
    let scan = work.join("scan.sqlite");
    let result = crawl(json!({
        "url": format!("{}/", site.base),
        "sitemap": format!("{}/sitemap_index.xml", site.base),
        "max_urls": 5,
        "min_delay": 0,
        "scan_out": scan.to_string_lossy(),
    }));
    assert_eq!(result["finish_reason"], "url_limit", "{result:?}");
    assert_eq!(
        context_count(&scan, "sitemap_declared_url"),
        (CHILDREN * PER_CHILD) as i64,
        "every declared member is retained"
    );
    let _ = std::fs::remove_dir_all(&work);
}

/// A site with more sitemaps than a small crawl has requests for its pages.
fn many_sitemaps() -> Site {
    Site::start(
        Behavior {
            latency: Duration::ZERO,
            recycle_after: None,
        },
        |origin, path| {
            if path == "/robots.txt" {
                return Some((
                    "text/plain",
                    format!("{ROBOTS}Sitemap: {origin}/sitemap_index.xml\n"),
                ));
            }
            if path == "/sitemap_index.xml" {
                let children: String = (0..40)
                    .map(|c| format!("<sitemap><loc>{origin}/sitemap-{c}.xml</loc></sitemap>"))
                    .collect();
                return Some((
                    "application/xml",
                    format!(
                        "<sitemapindex xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">{children}</sitemapindex>"
                    ),
                ));
            }
            if let Some(c) = path
                .strip_prefix("/sitemap-")
                .and_then(|p| p.strip_suffix(".xml"))
            {
                let c: usize = c.parse().ok()?;
                return Some(("application/xml", urlset(origin, c * 5, (c + 1) * 5)));
            }
            if path == "/" {
                return Some(("text/html", page(0)));
            }
            let n = path.strip_prefix("/u/")?.parse().ok()?;
            Some(("text/html", page(n)))
        },
    )
}

/// `--max-urls 5` reads five pages, however many sitemaps the site has.
#[test]
fn a_small_crawl_reads_its_pages_on_a_site_with_many_sitemaps() {
    let (site, work) = (many_sitemaps(), scratch("many-sitemaps"));
    let scan = work.join("scan.sqlite");
    let result = crawl(json!({
        "url": format!("{}/", site.base), "max_urls": 5, "min_delay": 0,
        "scan_out": scan.to_string_lossy(),
    }));
    assert_eq!(result["finish_reason"], "url_limit", "{result:?}");
    assert_eq!(result["summary"]["totals"]["urls_crawled"], 5, "{result:?}");
    let _ = std::fs::remove_dir_all(&work);
}

/// Sitemaps stop at a budget set by hand, and the scan stays readable.
#[test]
fn sitemaps_that_use_up_the_request_budget_leave_a_good_scan() {
    let (site, work) = (many_sitemaps(), scratch("spent-on-sitemaps"));
    let scan = work.join("scan.sqlite");
    let result = crawl(json!({
        "url": format!("{}/", site.base), "max_urls": 5, "min_delay": 0,
        "overrides": {"limits.max_requests": 12},
        "scan_out": scan.to_string_lossy(),
    }));
    assert_eq!(result["finish_reason"], "request_limit", "{result:?}");
    assert_eq!(context_count(&scan, "sitemap_declared_url") % 5, 0);
    assert!(result["summary"].is_object(), "audited: {result:?}");
    let _ = std::fs::remove_dir_all(&work);
}

/// With a fixed rate of 10 requests per second and ten requests in flight, a
/// server that needs 300 ms per answer is crawled in parallel, not one by one.
#[test]
fn a_fixed_rate_crawl_runs_requests_in_parallel() {
    const PAGES: usize = 100;
    let site = Site::start(
        Behavior {
            latency: Duration::from_millis(300),
            recycle_after: None,
        },
        |_origin, path| {
            if path == "/robots.txt" {
                return Some(("text/plain", ROBOTS.to_owned()));
            }
            if path == "/" {
                let links: String = (0..PAGES)
                    .map(|n| format!("<a href=\"/p/{n}\">p{n}</a>"))
                    .collect();
                return Some((
                    "text/html",
                    format!("<html><head><title>home</title></head><body>{links}</body></html>"),
                ));
            }
            let n = path.strip_prefix("/p/")?.parse().ok()?;
            Some(("text/html", page(n)))
        },
    );
    let work = scratch("parallel");
    let scan = work.join("scan.sqlite");
    let started = std::time::Instant::now();
    let result = crawl(json!({
        "url": format!("{}/", site.base),
        "max_urls": 500,
        "min_delay": 0.1,
        "overrides": {"speed.adaptive": false, "speed.concurrency": 10},
        "scan_out": scan.to_string_lossy(),
    }));
    let elapsed = started.elapsed().as_secs_f64();
    assert_eq!(result["finish_reason"], "finished", "{result:?}");
    assert_eq!(result["urls_collected"], json!(PAGES + 1));
    assert!(
        elapsed <= 22.0,
        "{} pages took {elapsed:.1}s; requests were sequential",
        PAGES + 1
    );
    assert!(
        site.gauge.1.load(Ordering::SeqCst) >= 2,
        "requests never overlapped (elapsed {elapsed:.1}s)"
    );
    let _ = std::fs::remove_dir_all(&work);
}

/// A server that recycles its keep-alive connections by closing one without
/// answering: the affected URLs are fetched again on a new connection and are
/// neither page errors nor a reason to stop the crawl.
#[test]
fn dropped_connections_are_reopened_and_not_counted_as_errors() {
    const PAGES: usize = 60;
    let site = Site::start(
        Behavior {
            latency: Duration::ZERO,
            recycle_after: Some(5),
        },
        |_origin, path| {
            if path == "/robots.txt" {
                return Some(("text/plain", ROBOTS.to_owned()));
            }
            if path == "/" {
                let links: String = (0..PAGES)
                    .map(|n| format!("<a href=\"/p/{n}\">p{n}</a>"))
                    .collect();
                return Some((
                    "text/html",
                    format!("<html><head><title>home</title></head><body>{links}</body></html>"),
                ));
            }
            let n = path.strip_prefix("/p/")?.parse().ok()?;
            Some(("text/html", page(n)))
        },
    );
    let work = scratch("recycle");
    let scan = work.join("scan.sqlite");
    let result = crawl(json!({
        "url": format!("{}/", site.base),
        "max_urls": 500,
        "min_delay": 0,
        "overrides": {"speed.adaptive": false, "speed.concurrency": 4},
        "scan_out": scan.to_string_lossy(),
    }));
    assert_eq!(result["finish_reason"], "finished", "{result:?}");
    assert_eq!(result["urls_collected"], json!(PAGES + 1));
    assert!(
        site.dropped.load(Ordering::Relaxed) > 0,
        "the server never dropped a connection"
    );
    assert!(site.connections.load(Ordering::Relaxed) > 1);
    assert!(
        site.hits.load(Ordering::Relaxed) > PAGES,
        "every page was answered"
    );
    let con = rusqlite::Connection::open(&scan).expect("scan open");
    let failed: i64 = con
        .query_row(
            "SELECT COUNT(*) FROM pages WHERE error_kind!='' OR status_code IS NULL OR status_code!=200",
            [],
            |r| r.get(0),
        )
        .expect("failed pages");
    assert_eq!(failed, 0, "dropped connections leaked into page records");
    let _ = std::fs::remove_dir_all(&work);
}

/// Crawl `PAGES` pages from a project folder at 10 requests per second and
/// report the elapsed seconds with the response.
fn project_crawl() -> (f64, Value) {
    const PAGES: usize = 12;
    let site = Site::start(
        Behavior {
            latency: Duration::ZERO,
            recycle_after: None,
        },
        |_origin, path| {
            if path == "/robots.txt" {
                return Some(("text/plain", ROBOTS.to_owned()));
            }
            if path == "/" {
                let links: String = (0..PAGES)
                    .map(|n| format!("<a href=\"/p/{n}\">p{n}</a>"))
                    .collect();
                return Some((
                    "text/html",
                    format!("<html><head><title>home</title></head><body>{links}</body></html>"),
                ));
            }
            let n = path.strip_prefix("/p/")?.parse().ok()?;
            Some(("text/html", page(n)))
        },
    );
    let work = scratch("project-rate");
    let project = work.join("project");
    // Project targets must be public names; the crawl itself is pointed at the
    // loopback origin, which is what the pacer keys its ceiling on.
    handlers::dispatch(
        "project_new",
        &json!({"directory": project.to_string_lossy(), "target": "https://example.com/"}),
    )
    .expect("project_new");
    let scan = project.join("scans").join("rate.sqlite");
    std::fs::create_dir_all(scan.parent().expect("scans dir")).expect("scans dir");
    let started = std::time::Instant::now();
    let result = crawl(json!({
        "project": project.to_string_lossy(),
        "url": format!("{}/", site.base),
        "max_urls": 100,
        "min_delay": 0.1,
        "overrides": {"speed.adaptive": false, "speed.concurrency": 10},
        "scan_out": scan.to_string_lossy(),
    }));
    let elapsed = started.elapsed().as_secs_f64();
    assert_eq!(result["finish_reason"], "finished", "{result:?}");
    assert_eq!(result["urls_collected"], json!(PAGES + 1));
    let _ = std::fs::remove_dir_all(&work);
    (elapsed, result)
}

/// A project crawl runs at the configured 10 requests per second for any
/// host; nothing holds it back to a lower built-in rate.
#[test]
fn a_project_crawl_reaches_the_configured_rate() {
    let (elapsed, result) = project_crawl();
    // 13 pages at 2 req/s need 6.5 s; at 10 req/s about 1.3 s.
    assert!(elapsed < 4.0, "project crawl was held back: {elapsed:.1}s");
    assert!(!result["warnings"].to_string().contains("held at"));
}

/// Pages the server sends gzip-compressed are decoded before parsing: titles,
/// headings and links are found, and the discovery continues through them.
#[test]
fn compressed_pages_are_parsed() {
    let site = Site::start(
        Behavior {
            latency: Duration::ZERO,
            recycle_after: None,
        },
        |_origin, path| {
            if path == "/robots.txt" {
                return Some(("text/plain", ROBOTS.to_owned()));
            }
            if path == "/" {
                return Some((
                    "text/html+gzip",
                    "<html><head><title>home</title></head><body><h1>home</h1>\
                     <a href=\"/inner\">inner</a></body></html>"
                        .to_owned(),
                ));
            }
            if path == "/inner" {
                return Some(("text/html+gzip", page(1)));
            }
            None
        },
    );
    let work = scratch("gzip");
    let scan = work.join("scan.sqlite");
    let result = crawl(json!({
        "url": format!("{}/", site.base),
        "max_urls": 10,
        "min_delay": 0,
        "scan_out": scan.to_string_lossy(),
    }));
    assert_eq!(result["urls_collected"], json!(2), "{result:?}");
    let con = rusqlite::Connection::open(&scan).expect("scan open");
    let titles: Vec<String> = con
        .prepare("SELECT title FROM pages ORDER BY page_ordinal")
        .expect("prepare")
        .query_map([], |r| r.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("titles");
    assert_eq!(titles, ["home", "page 1"]);
    let _ = std::fs::remove_dir_all(&work);
}

/// Relative and fragment links keep the crawl alive: the href resolves against
/// the page before it is gated and keyed, so the frontier stays absolute and
/// the candidate identity check never disagrees (the crawl used to abort with
/// `invalid artifact: candidate query/request identity disagrees`).
#[test]
fn relative_and_fragment_links_do_not_abort_the_crawl() {
    let site = Site::start(
        Behavior {
            latency: Duration::ZERO,
            recycle_after: None,
        },
        |_origin, path| {
            if path == "/robots.txt" {
                return Some(("text/plain", ROBOTS.to_owned()));
            }
            if path == "/" {
                return Some((
                    "text/html",
                    "<html><head><title>home</title></head><body>\
                     <a href=\"inner\">inner</a>\
                     <a href=\"/inner#section\">fragment</a>\
                     <a href=\"#top\">self</a>\
                     </body></html>"
                        .to_owned(),
                ));
            }
            if path == "/inner" {
                return Some(("text/html", page(1)));
            }
            None
        },
    );
    let work = scratch("relative-links");
    let scan = work.join("scan.sqlite");
    let result = crawl(json!({
        "url": format!("{}/", site.base),
        "max_urls": 10,
        "min_delay": 0,
        "scan_out": scan.to_string_lossy(),
    }));
    assert_eq!(result["finish_reason"], json!("finished"), "{result:?}");
    assert_eq!(result["urls_collected"], json!(2), "{result:?}");
    let con = rusqlite::Connection::open(&scan).expect("scan open");
    let urls: Vec<String> = con
        .prepare("SELECT url FROM urls ORDER BY url_id")
        .expect("prepare")
        .query_map([], |r| r.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("urls");
    assert!(
        urls.iter().all(|url| url.starts_with(site.base.as_str())),
        "frontier URLs must be absolute: {urls:?}"
    );
    let _ = std::fs::remove_dir_all(&work);
}

/// In `rendering.mode=js` the crawler renders each fetched page and discovery
/// follows links that only exist after script execution: the JS-injected link
/// below is absent from the static HTML, so reaching it proves the whole
/// crawl→render→reparse chain ran (issue #28). Ignored like the render test —
/// it needs an installed Chrome.
#[test]
#[ignore = "requires an installed Chrome"]
fn js_mode_discovers_script_injected_links() {
    if spiderhead_render::chrome_executable().is_none() {
        panic!("this test requires Chrome; run with --run-ignored on a machine with Chrome");
    }
    let site = Site::start(
        Behavior {
            latency: Duration::ZERO,
            recycle_after: None,
        },
        |_origin, path| {
            if path == "/robots.txt" {
                return Some(("text/plain", ROBOTS.to_owned()));
            }
            if path == "/" {
                return Some((
                    "text/html",
                    "<html><head><title>home</title></head><body><h1>home</h1>\
                     <script>document.body.insertAdjacentHTML('beforeend',\
                     '<a href=\"/js-only\">js</a>')</script>\
                     </body></html>"
                        .to_owned(),
                ));
            }
            if path == "/js-only" {
                return Some(("text/html", page(1)));
            }
            None
        },
    );
    let work = scratch("js-render");
    let scan = work.join("scan.sqlite");
    let result = crawl(json!({
        "url": format!("{}/", site.base),
        "max_urls": 10,
        "min_delay": 0,
        "overrides": {"rendering.mode": "js"},
        "scan_out": scan.to_string_lossy(),
    }));
    assert_eq!(result["finish_reason"], "finished", "{result:?}");
    assert_eq!(result["urls_collected"], json!(2), "{result:?}");
    let con = rusqlite::Connection::open(&scan).expect("scan open");
    let titles: Vec<String> = con
        .prepare("SELECT title FROM pages ORDER BY page_ordinal")
        .expect("prepare")
        .query_map([], |r| r.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("titles");
    assert_eq!(titles, ["home", "page 1"]);
    let _ = std::fs::remove_dir_all(&work);
}

/// A page of the findings test: its language, description, body and JSON-LD.
fn described(lang: &str, description: &str, body: &str) -> Option<(&'static str, String)> {
    Some((
        "text/html",
        format!(
            "<html lang=\"{lang}\"><head><title>{body} page of the site</title>\
             <meta name=\"description\" content=\"{description}\">\
             <script type=\"application/ld+json\">{{\"@context\":\"https://schema.org\",\
             \"@type\":\"Organization\",\"nosuchproperty\":\"x\"}}</script></head>\
             <body><h1>{body}</h1></body></html>"
        ),
    ))
}

/// Pages known only from the sitemap that link to each other are reported with
/// their linking pages, a description in a foreign script is found, and the
/// findings list says what is wrong and groups it.
#[test]
fn findings_name_the_defect_and_group_by_section() {
    let site = Site::start(
        Behavior {
            latency: Duration::ZERO,
            recycle_after: None,
        },
        |origin, path| match path {
            "/robots.txt" => Some(("text/plain", ROBOTS.to_owned())),
            "/sitemap.xml" => Some((
                "application/xml",
                format!(
                    "<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\
                     <url><loc>{origin}/</loc></url><url><loc>{origin}/news/a</loc></url>\
                     <url><loc>{origin}/es/news/a</loc></url></urlset>"
                ),
            )),
            "/" => described("en", "Start of the site", "<a href=\"/about\">About</a>"),
            "/about" => described("en", "About the site", "<a href=\"/\">Home</a>"),
            "/news/a" => described("en", "News", "<a href=\"/es/news/a\">Español</a>"),
            "/es/news/a" => described(
                "es",
                "公開された変更をすべて掲載しています。",
                "<a href=\"/news/a\">English</a>",
            ),
            _ => None,
        },
    );
    let work = scratch("findings");
    let project = work.join("project");
    handlers::dispatch(
        "project_new",
        &json!({"directory": project.to_string_lossy(), "target": "https://example.com/"}),
    )
    .expect("project_new");
    let result = crawl(json!({
        "project": project.to_string_lossy(),
        "url": format!("{}/", site.base),
        "sitemap": format!("{}/sitemap.xml", site.base),
        "max_urls": 20,
        "min_delay": 0,
        "scan_out": project.join("scans").join("site.sqlite").to_string_lossy(),
    }));
    assert_eq!(result["finish_reason"], "finished", "{result:?}");
    let page = |args: Value| {
        let mut request = json!({"project": project.to_string_lossy(), "limit": 100});
        for (key, value) in args.as_object().expect("arguments") {
            request[key] = value.clone();
        }
        handlers::dispatch("scan_findings_page", &request).expect("scan_findings_page")
    };
    let of = |check: &str| page(json!({ "query": check }))["items"].clone();

    let cut_off = of("UNREACHABLE_FROM_START");
    let urls: Vec<&str> = cut_off
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|item| item["target_url"].as_str())
        .collect();
    let (english, spanish) = (
        format!("{}/news/a", site.base),
        format!("{}/es/news/a", site.base),
    );
    assert_eq!(urls.len(), 2, "{cut_off}");
    assert!(urls.contains(&english.as_str()) && urls.contains(&spanish.as_str()));
    let first = &cut_off[0];
    let other = if first["target_url"] == json!(english) {
        &spanish
    } else {
        &english
    };
    assert_eq!(first["details"]["linked_from"], json!([other]));

    let language = of("META_LANGUAGE_MISMATCH");
    assert_eq!(language.as_array().map(Vec::len), Some(1), "{language}");
    assert_eq!(language[0]["target_url"], json!(spanish));
    assert_eq!(language[0]["details"]["field"], "meta_description");
    assert_eq!(language[0]["details"]["page_language"], "es");

    let markup = of("STRUCTURED_DATA_SCHEMA_ERROR");
    let problem = &markup[0]["details"]["validation"]["problems"][0];
    assert_eq!(problem["severity"], "error", "{markup}");
    assert!(problem["message"]
        .as_str()
        .is_some_and(|text| text.contains("nosuchproperty")));

    let sections = page(json!({"query": "STRUCTURED_DATA_SCHEMA_ERROR", "group_by": "section"}));
    assert_eq!(sections["counts"]["matched"], 4, "{sections}");
    assert_eq!(sections["counts"]["groups"], 3);
    assert_eq!(sections["items"][0]["section"], "/news/*");
    assert_eq!(sections["items"][0]["findings"], 2);
    let checks = page(json!({"query": "STRUCTURED_DATA_SCHEMA_ERROR", "group_by": "check"}));
    assert_eq!(checks["counts"]["groups"], 1);
    assert_eq!(checks["items"][0]["findings"], 4);

    let next = result["next"].as_str().expect("next command");
    assert!(next.starts_with("spiderhead audit-brief --scan "), "{next}");
    let brief = |args: Value| {
        let mut request = json!({"project": project.to_string_lossy()});
        for (key, value) in args.as_object().expect("arguments") {
            request[key] = value.clone();
        }
        handlers::dispatch("audit_brief", &request)
    };
    let whole = brief(json!({"limit": 2})).expect("audit_brief");
    assert_eq!(whole["scan"]["pages"], 4, "{whole}");
    assert_eq!(whole["problems"].as_array().map(Vec::len), Some(2));
    assert!(whole["scan"]["date"]
        .as_str()
        .is_some_and(|date| date.len() == 10));
    let kinds: i64 = whole["findings"]["checks_by_severity"]
        .as_object()
        .expect("kinds by severity")
        .values()
        .filter_map(Value::as_i64)
        .sum();
    assert_eq!(whole["findings"]["checks"], kinds, "{whole}");
    let place = &whole["problems"][0]["sections"][0];
    assert!(
        place["section"].is_string() && place["example"].is_string(),
        "{whole}"
    );
    assert!(whole["more_problems"]
        .as_object()
        .is_some_and(|m| !m.is_empty()));
    assert_eq!(
        whole["review_by_hand"]["open_one_page_per_section"][0]["section"],
        "/news/*"
    );
    assert!(whole["next_steps"]
        .as_array()
        .is_some_and(|s| !s.is_empty()));
    let one = brief(json!({"check": "META_LANGUAGE_MISMATCH"})).expect("audit_brief");
    let problem = &one["problems"][0];
    assert_eq!(one["problems"].as_array().map(Vec::len), Some(1), "{one}");
    assert_eq!(problem["evidence"]["page_language"], "es");
    assert_eq!(
        problem["verify"][0],
        json!(format!("spiderhead parse --url {spanish}"))
    );
    assert!(problem["look"]
        .as_str()
        .is_some_and(|text| !text.is_empty()));
    assert!(one.get("next_steps").is_none());
    assert!(brief(json!({"limit": 0})).is_err());
    let _ = std::fs::remove_dir_all(&work);
}

/// The path a newcomer takes: the crawl reads the sitemap robots.txt declares,
/// answers briefly, and the brief says where a broken link sits.
#[test]
fn a_first_crawl_reads_the_sitemap_and_says_where_to_fix() {
    let site = Site::start(
        Behavior {
            latency: Duration::ZERO,
            recycle_after: None,
        },
        |origin, path| match path {
            "/robots.txt" => Some((
                "text/plain",
                format!("User-agent: *\nSitemap: {origin}/map.xml\n"),
            )),
            "/map.xml" => Some((
                "application/xml",
                format!(
                    "<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\
                     <url><loc>{origin}/</loc></url><url><loc>{origin}/hidden</loc></url></urlset>"
                ),
            )),
            "/" => Some((
                "text/html",
                "<title>Home</title><a href=\"/gone\">gone</a>".to_owned(),
            )),
            "/hidden" => Some(("text/html", "<title>Hidden</title>".to_owned())),
            _ => None,
        },
    );
    let dir = std::env::temp_dir().join(format!("sh-first-crawl-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch");
    let scan = dir.join("site.sqlite").to_string_lossy().into_owned();
    let answer = handlers::dispatch(
        "crawl_site",
        &json!({"url": format!("{}/", site.base), "scan_out": scan, "min_delay": 0}),
    )
    .expect("crawl");
    let contract = &answer["summary"]["evidence_contract"];
    assert!(contract.get("capability_rows").is_none());
    assert!(contract["capability_rows_total"].as_u64() > Some(100));

    let brief = handlers::dispatch("audit_brief", &json!({"input_path": scan, "limit": 50}))
        .expect("brief");
    let problems = brief["problems"].as_array().expect("problems");
    let of = |check: &str| {
        problems
            .iter()
            .find(|p| p["check"] == check)
            .unwrap_or_else(|| panic!("{check} is missing"))
    };
    assert_eq!(
        of("SITEMAP_ORPHAN")["example_urls"][0],
        json!(format!("{}/hidden", site.base))
    );
    let broken = of("BROKEN_INTERNAL_LINK");
    assert_eq!(broken["linked_from"][0]["pages"], json!(1));
    assert_eq!(
        broken["linked_from"][0]["examples"][0],
        json!(format!("{}/", site.base))
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A sitemap that robots.txt names but the server does not have must not cost
/// the crawl: it goes on by links.
#[test]
fn a_missing_declared_sitemap_does_not_stop_the_crawl() {
    let site = Site::start(
        Behavior {
            latency: Duration::ZERO,
            recycle_after: None,
        },
        |origin, path| match path {
            "/robots.txt" => Some((
                "text/plain",
                format!("User-agent: *\nSitemap: {origin}/absent.xml\n"),
            )),
            "/" => Some(("text/html", "<a href=\"/next\">next</a>".to_owned())),
            "/next" => Some(("text/html", "<title>Next</title>".to_owned())),
            _ => None,
        },
    );
    let dir = std::env::temp_dir().join(format!("sh-absent-sitemap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch");
    let answer = handlers::dispatch(
        "crawl_site",
        &json!({"url": format!("{}/", site.base), "min_delay": 0,
                "scan_out": dir.join("site.sqlite").to_string_lossy()}),
    )
    .expect("crawl");
    assert_eq!(answer["finish_reason"], json!("finished"), "{answer}");
    assert_eq!(answer["urls_collected"], json!(2));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Untranslated paragraphs are found in the text of a page, and versions of one language for
/// two regions are not duplicates of each other.
#[test]
fn texts_are_compared_with_the_language_and_region_of_a_page() {
    const ENGLISH: &str = "The crawler reads every page of the site and keeps it in one file, \
        so that a check you run later does not have to ask the server again.";
    const GERMAN: &str = "Der Crawler liest die Seiten der Website und speichert sie in einer \
        Datei, damit die Prüfung nicht noch einmal auf den Server zugreifen muss.";
    let story = |topic: &str| {
        (0..12)
            .map(|n| format!("<p>Part {n} is about {topic} and how it was made in year {n}.</p>"))
            .collect::<String>()
    };
    let (bread, cheese) = (story("bread"), story("cheese"));
    let site = Site::start(
        Behavior {
            latency: Duration::ZERO,
            recycle_after: None,
        },
        move |base, path| {
            let regions = format!(
                "<link rel=\"alternate\" hreflang=\"en-GB\" href=\"{base}/gb\">\
             <link rel=\"alternate\" hreflang=\"en-US\" href=\"{base}/us\">"
            );
            let versions = ["fr", "es", "it"]
                .map(|l| {
                    format!("<link rel=\"alternate\" hreflang=\"{l}\" href=\"{base}/{l}/guide\">")
                })
                .concat();
            let parts = |word: &str, count: usize| {
                (0..count)
                    .map(|n| format!("<h2>{word}{n}</h2><p>{word}a{n} {word}b{n} {word}c{n}</p>"))
                    .collect::<String>()
            };
            let (lang, head, body) = match path {
            "/fr/guide" => ("fr", versions.as_str(), parts("fr", 8)),
            "/es/guide" => ("es", versions.as_str(), parts("es", 7)),
            "/it/guide" => ("it", versions.as_str(), parts("it", 3)),
                "/" => (
                    "en",
                    "",
                    ["gb", "us", "one", "two", "de", "fr/guide", "es/guide", "it/guide"]
                        .map(|p| format!("<a href=\"/{p}\">{p}</a>"))
                        .concat(),
                ),
                "/gb" => ("en-GB", regions.as_str(), bread.clone()),
                "/us" => ("en-US", regions.as_str(), bread.clone()),
                "/one" | "/two" => ("en", "", cheese.clone()),
                "/de" => (
                "de",
                "<meta name=\"description\" content=\"このページにはサイトの説明があります。\">",
                format!("<p>{GERMAN}</p><p>{ENGLISH}</p>"),
            ),
                _ => return None,
            };
            Some((
                "text/html; charset=utf-8",
                format!(
                    "<!doctype html><html lang=\"{lang}\"><head><title>Page {path}</title>{head}\
                 </head><body><main><h1>Page</h1>{body}</main></body></html>"
                ),
            ))
        },
    );
    let work = tempfile::tempdir().expect("work folder");
    let project = work.path().join("project");
    handlers::dispatch(
        "project_new",
        &json!({"directory": project.to_string_lossy(), "target": "https://example.com/"}),
    )
    .expect("project_new");
    let result = crawl(json!({
        "url": format!("{}/", site.base), "max_urls": 20, "min_delay": 0,
        "project": project.to_string_lossy(),
        "scan_out": project.join("scans").join("site.sqlite").to_string_lossy(),
    }));
    assert_eq!(result["finish_reason"], "finished", "{result:?}");
    let of = |check: &str| {
        let page = handlers::dispatch(
            "scan_findings_page",
            &json!({"project": project.to_string_lossy(), "query": check, "limit": 100}),
        )
        .expect("scan_findings_page");
        page["items"].as_array().cloned().unwrap_or_default()
    };
    let language = of("META_LANGUAGE_MISMATCH");
    assert_eq!(language.len(), 1, "{language:?}");
    assert_eq!(
        language[0]["target_url"],
        json!(format!("{}/de", site.base))
    );
    let details = &language[0]["details"];
    assert_eq!(details["field"], "meta_description", "{details}");
    assert_eq!(details["also"][0]["field"], "text", "{details}");
    assert_eq!(details["also"][0]["text_language"], "en");
    let shorter = of("HREFLANG_SHORTER_VERSION");
    assert_eq!(shorter.len(), 1, "{shorter:?}");
    let details = &shorter[0]["details"];
    assert_eq!(
        shorter[0]["target_url"],
        json!(format!("{}/it/guide", site.base))
    );
    assert_eq!(
        (&details["sections"], &details["sections_usual"]),
        (&json!(3), &json!(7.0))
    );
    assert_eq!(
        details["fullest_version"],
        json!(format!("{}/fr/guide", site.base))
    );
    let same: std::collections::BTreeSet<String> = ["NEAR_DUPLICATE", "DUPLICATE_BY_HASH"]
        .into_iter()
        .flat_map(of)
        .filter_map(|item| item["target_url"].as_str().map(str::to_owned))
        .collect();
    let copies = ["one", "two"].map(|p| format!("{}/{p}", site.base));
    assert_eq!(same, copies.into_iter().collect());
}
