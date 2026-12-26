//! Sites on localhost for tests and load runs.
//!
//! Pages are made on request, so a site of a million pages costs no memory. Every
//! site has a home page, categories, products and articles; `/defects/` leads to one
//! page per planted defect ([`DEFECTS`]), `/js/` to pages that change after their
//! script has run. A server may answer slowly or refuse requests above a rate.

mod defects;

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub use defects::{Defect, DEFECTS};

/// Links to the next level on every ordinary page.
const CHILDREN: usize = 10;

/// What a site holds and how its server behaves.
#[derive(Debug, Clone)]
pub struct Options {
    /// Ordinary pages: categories, products and articles, without the home page.
    pub pages: usize,
    /// Percent of products whose text and links appear only after a script.
    pub js_percent: usize,
    /// Pages with planted defects and pages changed by scripts.
    pub defects: bool,
    /// Time the server takes for each page.
    pub latency: Duration,
    /// Requests per second the server accepts; above that it answers 429 or drops
    /// the connection, in turn. 0 accepts everything.
    pub max_per_second: u32,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            pages: 100,
            js_percent: 0,
            defects: true,
            latency: Duration::ZERO,
            max_per_second: 0,
        }
    }
}

/// A running site; it serves until the process ends.
pub struct Site {
    /// Port on 127.0.0.1.
    pub port: u16,
    served: Arc<AtomicU64>,
    refused: Arc<AtomicU64>,
}

impl Site {
    /// Start a site on `port`; 0 takes a free one.
    pub fn start(port: u16, options: Options) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", port))?;
        let site = Self {
            port: listener.local_addr()?.port(),
            served: Arc::default(),
            refused: Arc::default(),
        };
        let server = Arc::new(Server {
            options,
            origin: site.url().trim_end_matches('/').to_owned(),
            served: site.served.clone(),
            refused: site.refused.clone(),
            second: Mutex::new((Instant::now(), 0)),
        });
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let server = server.clone();
                std::thread::spawn(move || server.converse(stream));
            }
        });
        Ok(site)
    }

    /// Address of the home page.
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/", self.port)
    }

    /// Requests answered so far, refusals not counted.
    pub fn served(&self) -> u64 {
        self.served.load(Ordering::Relaxed)
    }

    /// Requests refused so far.
    pub fn refused(&self) -> u64 {
        self.refused.load(Ordering::Relaxed)
    }
}

struct Server {
    options: Options,
    origin: String,
    served: Arc<AtomicU64>,
    refused: Arc<AtomicU64>,
    second: Mutex<(Instant, u32)>,
}

struct Answer {
    status: &'static str,
    kind: &'static str,
    location: Option<String>,
    body: String,
}

impl Answer {
    fn html(body: String) -> Self {
        Self {
            status: "200 OK",
            kind: "text/html; charset=utf-8",
            location: None,
            body,
        }
    }
}

impl Server {
    /// Answer the requests of one connection until the client leaves.
    fn converse(&self, stream: TcpStream) {
        let Ok(reading) = stream.try_clone() else {
            return;
        };
        let _ = stream.set_nodelay(true);
        let (mut reader, mut writer) = (BufReader::new(reading), stream);
        while let Some(path) = request_path(&mut reader) {
            if self.over_the_limit() {
                let count = self.refused.fetch_add(1, Ordering::Relaxed);
                if !count.is_multiple_of(2) {
                    return;
                }
                let refusal = "HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\n\r\n";
                if writer.write_all(refusal.as_bytes()).is_err() {
                    return;
                }
                continue;
            }
            std::thread::sleep(self.options.latency);
            let answer = self.answer(&path);
            self.served.fetch_add(1, Ordering::Relaxed);
            let location = answer
                .location
                .map(|to| format!("Location: {to}\r\n"))
                .unwrap_or_default();
            let message = format!(
                "HTTP/1.1 {}\r\nContent-Type: {}\r\n{location}Content-Length: {}\r\n\r\n{}",
                answer.status,
                answer.kind,
                answer.body.len(),
                answer.body
            );
            if writer.write_all(message.as_bytes()).is_err() {
                return;
            }
        }
    }

    fn over_the_limit(&self) -> bool {
        if self.options.max_per_second == 0 {
            return false;
        }
        let Ok(mut second) = self.second.lock() else {
            return false;
        };
        if second.0.elapsed() >= Duration::from_secs(1) {
            *second = (Instant::now(), 0);
        }
        second.1 += 1;
        second.1 > self.options.max_per_second
    }

    fn answer(&self, path: &str) -> Answer {
        let number = |prefix: &str| {
            path.strip_prefix(prefix)?
                .parse::<usize>()
                .ok()
                .filter(|n| (1..=self.options.pages).contains(n) && kind_of(*n) == prefix)
        };
        match path {
            "/" => Answer::html(self.home()),
            "/robots.txt" => Answer {
                kind: "text/plain",
                ..Answer::html("User-agent: *\nAllow: /\n".to_owned())
            },
            "/redirect" => Answer {
                status: "301 Moved Permanently",
                location: Some("/category/1".to_owned()),
                ..Answer::html(String::new())
            },
            "/image.png" => Answer {
                kind: "image/png",
                ..Answer::html(String::new())
            },
            "/defects/" if self.options.defects => {
                let links = DEFECTS.iter().map(|defect| (defect.path, defect.check));
                Answer::html(self.page("/defects/", "Planted defects", "", links))
            }
            _ => {
                if let Some(n) = ["/category/", "/product/", "/article/"]
                    .iter()
                    .find_map(|prefix| number(prefix))
                {
                    return Answer::html(self.ordinary(n));
                }
                let planted = DEFECTS.iter().find(|defect| defect.path == path);
                match planted.filter(|_| self.options.defects) {
                    Some(defect) => Answer::html(defect.html(&self.origin)),
                    None => Answer {
                        status: "404 Not Found",
                        ..Answer::html("<!doctype html><title>Not found</title>".to_owned())
                    },
                }
            }
        }
    }

    fn home(&self) -> String {
        let mut links = self.children(0);
        if self.options.defects {
            links.push(("/defects/".to_owned(), "Planted defects".to_owned()));
        }
        self.page("/", "Test shop for a crawl", "", links)
    }

    fn ordinary(&self, n: usize) -> String {
        let path = format!("{}{n}", kind_of(n));
        let title = format!("{} number {n} of the test shop", name_of(n));
        let links = self.children(n);
        // A scripted page hides its links from a plain crawl; on a mixed site only pages
        // without links are scripted, so that every crawl reaches every page.
        let hides = links.is_empty() || self.options.js_percent >= 100;
        if hides && kind_of(n) == "/product/" && n / CHILDREN % 100 < self.options.js_percent {
            return self.scripted(&path, &title, &links);
        }
        let markup = format!(
            "<script type=\"application/ld+json\">{{\"@context\":\"https://schema.org\",\"@type\":\"{}\",\"name\":\"{title}\"}}</script>",
            if kind_of(n) == "/article/" { "Article" } else { "Product" }
        );
        self.page(&path, &title, &markup, links)
    }

    /// A page whose title, text and links are added by its script.
    fn scripted(&self, path: &str, title: &str, links: &[(String, String)]) -> String {
        let anchors: String = links
            .iter()
            .map(|(to, name)| format!("<a href='{to}'>{name}</a> "))
            .collect();
        format!(
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Loading</title>\
             <link rel=\"canonical\" href=\"{}{path}\"></head><body><div id=\"app\"></div><script>\
             document.title={title:?};document.getElementById('app').innerHTML={:?};</script></body></html>",
            self.origin,
            format!("<h1>{title}</h1>{}{anchors}", text(path.len()))
        )
    }

    /// Pages `10n+1` to `10n+10`: the site is a tree, ten links wide.
    fn children(&self, n: usize) -> Vec<(String, String)> {
        (n * CHILDREN + 1..=n * CHILDREN + CHILDREN)
            .take_while(|child| *child <= self.options.pages)
            .map(|child| {
                (
                    format!("{}{child}", kind_of(child)),
                    format!("{} number {child}", name_of(child)),
                )
            })
            .collect()
    }

    fn page<P: AsRef<str>, N: AsRef<str>>(
        &self,
        path: &str,
        title: &str,
        markup: &str,
        links: impl IntoIterator<Item = (P, N)>,
    ) -> String {
        let links: String = links
            .into_iter()
            .map(|(to, name)| format!("<li><a href=\"{}\">{}</a></li>", to.as_ref(), name.as_ref()))
            .collect();
        format!(
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>{title}</title>\
             <meta name=\"viewport\" content=\"width=device-width\">\
             <meta name=\"description\" content=\"{title}: size, price, delivery and answers to common questions.\">\
             <link rel=\"canonical\" href=\"{}{path}\">{markup}</head><body><nav><a href=\"/\">Test shop</a></nav>\
             <main><h1>{title}</h1>{}<ul>{links}</ul></main></body></html>",
            self.origin,
            text(path.len() + links.len())
        )
    }
}

/// Paths of page `n`: the first ten are categories, then articles and products mixed.
fn kind_of(n: usize) -> &'static str {
    match n {
        0..=CHILDREN => "/category/",
        _ if n.is_multiple_of(7) => "/article/",
        _ => "/product/",
    }
}

fn name_of(n: usize) -> &'static str {
    match kind_of(n) {
        "/category/" => "Category",
        "/article/" => "Article",
        _ => "Product",
    }
}

/// About two kilobytes of plain text that differs by `seed`.
pub(crate) fn text(seed: usize) -> String {
    const LINES: [&str; 5] = [
        "The table stands firmly on an uneven floor and folds flat for the winter.",
        "Oiled oak keeps its colour for years if it is wiped with a dry cloth.",
        "Delivery takes three days in the city and a week outside of it.",
        "Every chair is tested with a load of two hundred kilograms.",
        "The lamp gives a warm light that does not tire the eyes in the evening.",
    ];
    (0..8)
        .map(|n| {
            let line = |k: usize| LINES[(seed + n * 3 + k) % LINES.len()];
            format!("<p>{} {} {} {}</p>", line(0), line(1), line(3), line(4))
        })
        .collect()
}

/// Path of the next request on a connection; `None` when the client has left.
fn request_path(reader: &mut impl BufRead) -> Option<String> {
    let mut first = String::new();
    if reader.read_line(&mut first).ok()? == 0 {
        return None;
    }
    let path = first.split(' ').nth(1)?.to_owned();
    let mut line = String::new();
    while reader.read_line(&mut line).ok()? > 0 && line.trim() != "" {
        line.clear();
    }
    Some(path)
}
