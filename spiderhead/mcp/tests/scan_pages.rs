//! Page table (`scan_pages`), comma-separated `columns` and extraction presets
//! over a scan crawled from a loopback site.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use spiderhead_mcp::handlers;

/// One response: status line text, extra header lines, body.
type Reply = (&'static str, Vec<String>, String);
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
    let _ = writer.write_all(body.as_bytes());
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sh-pages-{name}-{}", std::process::id()));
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

const HOME: &str = "<html lang=\"en\"><head><title>Home page</title>\
<meta name=\"description\" content=\"Home description\">\
<link rel=\"canonical\" href=\"/\"></head><body>\
<h1>Main heading</h1><h2>First section</h2><h3>Detail</h3><h2>Second section</h2>\
<span class=\"price\">10 EUR</span><a href=\"/about\">about</a></body></html>";
const ABOUT: &str =
    "<html><head><title>About</title></head><body><p>No headings here</p></body></html>";

fn site() -> Site {
    Site::start(|_origin, path| match path {
        "/robots.txt" => ("404 Not Found", vec![], String::new()),
        "/" => (
            "200 OK",
            vec!["content-type: text/html".into()],
            HOME.to_owned(),
        ),
        "/about" => (
            "200 OK",
            vec!["content-type: text/html".into()],
            ABOUT.to_owned(),
        ),
        _ => ("404 Not Found", vec![], String::new()),
    })
}

fn scanned(name: &str) -> (Site, PathBuf, PathBuf) {
    let site = site();
    let work = scratch(name);
    let scan = work.join("scan.sqlite");
    let result = crawl(&format!("{}/", site.base), &scan);
    assert_eq!(result["finish_reason"], "finished", "{result:?}");
    (site, work, scan)
}

fn row<'a>(rows: &'a Value, url: &str) -> &'a Value {
    rows.as_array()
        .expect("rows")
        .iter()
        .find(|r| r["url"] == url)
        .unwrap_or_else(|| panic!("no row for {url}: {rows:?}"))
}

#[test]
fn scan_pages_reports_on_page_fields_per_url() {
    let (site, work, scan) = scanned("fields");
    let before = site.requested().len();
    let result = handlers::dispatch("scan_pages", &json!({"input_path": scan.to_string_lossy()}))
        .expect("scan_pages");
    assert_eq!(site.requested().len(), before, "scan_pages must not fetch");
    assert_eq!(result["ok"], true, "{result:?}");
    assert_eq!(result["total"], 2);
    let home = row(&result["rows"], &format!("{}/", site.base));
    assert_eq!(home["status_code"], 200);
    assert_eq!(home["title"], "Home page");
    assert_eq!(home["title_length"], 9);
    assert_eq!(home["description"], "Home description");
    assert_eq!(home["h1"], "Main heading");
    assert_eq!(home["h1_count"], 1);
    assert_eq!(home["h2"], "First section | Second section");
    assert_eq!(home["h3"], "Detail");
    assert_eq!(
        home["headings_outline"],
        "H1 Main heading\n  H2 First section\n    H3 Detail\n  H2 Second section"
    );
    assert_eq!(home["canonical"], format!("{}/", site.base));
    let about = row(&result["rows"], &format!("{}/about", site.base));
    assert_eq!(about["h1_count"], 0);
    assert_eq!(about["h1"], Value::Null);
    assert_eq!(about["description"], Value::Null);
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn scan_pages_selects_fields_adds_rule_columns_and_writes_csv() {
    let (site, work, scan) = scanned("csv");
    let out = work.join("pages.csv");
    let args = json!({
        "input_path": scan.to_string_lossy(),
        "fields": "url,title,h2",
        "rules": [{"id": "price", "kind": "text", "selector": ".price",
                   "operator": "exists", "value": "", "max_matches": 5}],
        "out": out.to_string_lossy(),
    });
    let result = handlers::dispatch("scan_pages", &args).expect("scan_pages");
    assert_eq!(result["rows"], 2, "{result:?}");
    assert_eq!(
        result["columns"],
        json!(["url", "title", "h2", "rule:price"])
    );
    let text = std::fs::read_to_string(&out).expect("csv");
    let text = text.trim_start_matches('\u{feff}');
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("url;title;h2;rule:price"));
    let home = format!(
        "{}/;Home page;First section | Second section;10 EUR",
        site.base
    );
    assert!(text.lines().any(|l| l == home), "{text}");
    let about = format!("{}/about;About;;", site.base);
    assert!(text.lines().any(|l| l == about), "{text}");
    let again = handlers::dispatch("scan_pages", &args);
    assert!(
        format!("{again:?}").contains("refusing to overwrite"),
        "{again:?}"
    );
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn scan_pages_rejects_an_unknown_field_naming_the_choices() {
    let (_site, work, scan) = scanned("unknown");
    let error = handlers::dispatch(
        "scan_pages",
        &json!({"input_path": scan.to_string_lossy(), "fields": ["url", "bogus"]}),
    )
    .expect_err("unknown field");
    let text = format!("{error:?}");
    assert!(
        text.contains("unknown field bogus") && text.contains("headings_outline"),
        "{text}"
    );
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn scan_url_query_accepts_comma_separated_columns() {
    let (_site, work, scan) = scanned("columns");
    let result = handlers::dispatch(
        "scan_url_query",
        &json!({"input_path": scan.to_string_lossy(), "columns": "url, title,h1"}),
    )
    .expect("scan_url_query");
    assert_eq!(result["ok"], true, "{result:?}");
    assert_eq!(result["columns"], json!(["url", "title", "h1"]));
    let bad = handlers::dispatch(
        "scan_url_query",
        &json!({"input_path": scan.to_string_lossy(), "columns": ["url", "bogus"]}),
    )
    .expect("scan_url_query");
    let error = bad["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("bogus") && error.contains("available: "),
        "{bad:?}"
    );
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn scan_extract_runs_a_shipped_preset() {
    let (site, work, scan) = scanned("preset");
    let result = handlers::dispatch(
        "scan_extract",
        &json!({"input_path": scan.to_string_lossy(), "preset": "meta",
                "url": format!("{}/", site.base)}),
    )
    .expect("scan_extract");
    assert_eq!(result["ok"], true, "{result:?}");
    let rules = &result["items"][0]["result"]["rules"];
    let description = rules
        .as_array()
        .expect("rules")
        .iter()
        .find(|r| r["id"] == "description")
        .expect("description rule");
    assert_eq!(
        description["value"],
        json!(["Home description"]),
        "{rules:?}"
    );
    let unknown = handlers::dispatch(
        "scan_extract",
        &json!({"input_path": scan.to_string_lossy(), "preset": "nope"}),
    )
    .expect_err("unknown preset");
    assert!(
        format!("{unknown:?}").contains("available: "),
        "{unknown:?}"
    );
    let listed =
        handlers::dispatch("scan_extract", &json!({"list_presets": true})).expect("list presets");
    assert!(
        listed["presets"].as_array().is_some_and(|p| p.len() > 5),
        "{listed:?}"
    );
    let _ = std::fs::remove_dir_all(&work);
}
