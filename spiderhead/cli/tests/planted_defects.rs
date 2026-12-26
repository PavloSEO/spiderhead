//! The MCP server of the built program crawls the test site and must find every
//! planted defect on the page that has it.

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{json, Value};
use spiderhead_testsite::{Options, Site, DEFECTS};

/// A running `spiderhead mcp`, as an agent starts it.
struct Server {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    next: i64,
}

impl Server {
    fn start() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_spiderhead"))
            .args(["mcp", "--profile", "full"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("server");
        let input = child.stdin.take().expect("stdin");
        let output = BufReader::new(child.stdout.take().expect("stdout"));
        let mut server = Self {
            child,
            input,
            output,
            next: 0,
        };
        server.request(
            "initialize",
            json!({"protocolVersion": "2025-06-18", "capabilities": {},
                   "clientInfo": {"name": "test", "version": "1"}}),
        );
        writeln!(
            server.input,
            "{}",
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
        )
        .expect("initialized");
        server
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        writeln!(
            self.input,
            "{}",
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
        )
        .expect("request");
        loop {
            let mut line = String::new();
            assert!(
                self.output.read_line(&mut line).expect("answer") > 0,
                "the server has ended"
            );
            let answer: Value = serde_json::from_str(&line).expect("JSON answer");
            if answer["id"] == json!(id) {
                return answer["result"].clone();
            }
        }
    }

    fn call(&mut self, tool: &str, arguments: Value) -> Value {
        let result = self.request("tools/call", json!({"name": tool, "arguments": arguments}));
        let text = result["content"][0]["text"].as_str().unwrap_or_default();
        assert_ne!(result["isError"], json!(true), "{tool}: {text}");
        serde_json::from_str(text).unwrap_or_else(|_| result.clone())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn the_server_finds_every_planted_defect_on_its_page() {
    let site = Site::start(
        0,
        Options {
            pages: 30,
            ..Options::default()
        },
    )
    .expect("site");
    let work = tempfile::tempdir().expect("scratch");
    let scan = work
        .path()
        .join("scan.sqlite")
        .to_string_lossy()
        .into_owned();
    let mut server = Server::start();
    server.call(
        "seo_crawl_site",
        json!({"url": site.url(), "scan_out": scan, "min_delay": 0.0}),
    );
    let mut found = BTreeSet::new();
    let mut offset = 0;
    loop {
        let page = server.call(
            "seo_scan_findings_page",
            json!({"scan": scan, "limit": 100, "offset": offset}),
        );
        let rows = page["items"].as_array().cloned().unwrap_or_default();
        for row in &rows {
            found.insert((
                row["check"].as_str().unwrap_or_default().to_owned(),
                row["target_url"].as_str().unwrap_or_default().to_owned(),
            ));
        }
        offset += rows.len();
        if rows.is_empty() || page["has_more"] == json!(false) {
            break;
        }
    }
    assert!(!found.is_empty(), "no findings at all");
    let origin = site.url();
    let missed: Vec<_> = DEFECTS
        .iter()
        .filter(|defect| {
            let url = format!("{}{}", origin.trim_end_matches('/'), defect.reported_at);
            !found.contains(&(defect.check.to_owned(), url))
        })
        .map(|defect| format!("{} on {}", defect.check, defect.path))
        .collect();
    assert!(
        missed.is_empty(),
        "not found: {missed:#?}\nchecks that fired: {:?}",
        found
            .iter()
            .map(|(check, _)| check)
            .collect::<BTreeSet<_>>()
    );
}
