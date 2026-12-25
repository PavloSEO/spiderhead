#!/usr/bin/env python3
"""Smoke test of one built `spiderhead` file on the system it was built for.

    python3 packaging/smoke.py <path to spiderhead> <version>

Checks the version, `doctor`, a crawl of a small local site, its brief
and report, and the MCP server.
"""
import http.server
import json
import os
import subprocess
import sys
import tempfile
import threading

PAGES = {
    "/": '<html><head><title>Home</title></head><body><a href="/a">a</a> <a href="/gone">g</a></body></html>',
    "/a": '<html><head><title>A</title></head><body><a href="/">home</a></body></html>',
    "/hidden": "<html><head><title>Hidden</title></head><body>only in the sitemap</body></html>",
}


class Site(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        base = f"http://127.0.0.1:{self.server.server_port}"
        kind, status = "text/html", 200
        if self.path == "/robots.txt":
            body, kind = f"User-agent: *\nAllow: /\nSitemap: {base}/sitemap.xml\n", "text/plain"
        elif self.path == "/sitemap.xml":
            kind = "application/xml"
            body = (
                '<?xml version="1.0" encoding="UTF-8"?>'
                '<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">'
                f"<url><loc>{base}/hidden</loc></url></urlset>"
            )
        elif self.path in PAGES:
            body = PAGES[self.path]
        else:
            body, status = "not found", 404
        data = body.encode()
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *args):
        pass


def main():
    program, version = os.path.abspath(sys.argv[1]), sys.argv[2]

    def run(*args, **options):
        done = subprocess.run(
            [program, *args], capture_output=True, encoding="utf-8", timeout=120, **options
        )
        if done.returncode != 0:
            sys.exit(f"{args[0]} exited with {done.returncode}\n{done.stdout}\n{done.stderr}")
        return done.stdout

    shown = run("--version")
    assert version in shown, f"expected {version}, got {shown!r}"
    print("ok  version", shown.strip())
    run("doctor")
    print("ok  doctor")

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Site)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as work:
        scan = os.path.join(work, "site.sqlite")
        url = f"http://127.0.0.1:{server.server_port}/"
        answer = json.loads(run("crawl-site", "--url", url, "--scan-out", scan, cwd=work))
        assert answer["finish_reason"] == "finished", answer["finish_reason"]
        # Home, /a, the broken /gone and /hidden, which only the sitemap names.
        assert answer["urls_collected"] == 4, answer["urls_collected"]
        assert os.path.getsize(scan) > 0
        print("ok  crawl", answer["urls_collected"], "addresses")
        brief = json.loads(run("audit-brief", "--scan", scan, cwd=work))
        assert "/gone" in json.dumps(brief), "the brief does not name the broken page"
        table = os.path.join(work, "findings.csv")
        run("report-build", "--audit", scan, "--format", "csv", "--out", table, cwd=work)
        assert os.path.getsize(table) > 0
        print("ok  brief and report")

        calls = [
            {
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": "smoke", "version": "1"},
                },
            },
            {"jsonrpc": "2.0", "method": "notifications/initialized"},
            {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
        ]
        out = run("mcp", "--profile", "router", input="".join(json.dumps(c) + "\n" for c in calls), cwd=work)
        answers = {m["id"]: m for m in map(json.loads, out.splitlines()) if "id" in m}
        tools = answers[2]["result"]["tools"]
        assert tools, "the MCP server lists no tools"
        print("ok  mcp", len(tools), "tools")
    server.shutdown()


if __name__ == "__main__":
    main()
