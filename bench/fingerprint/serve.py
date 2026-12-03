#!/usr/bin/env python3
"""Local fingerprint collector: serves fp.html on 127.0.0.1 and stores each browser's report.

GET  /fp.html?label=NAME   records the navigation request headers for NAME
POST /report?label=NAME    writes OUT_DIR/NAME.json (page signals plus the recorded headers)

Usage: python3 bench/fingerprint/serve.py OUT_DIR [PORT]
"""

import json
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlparse

HERE = Path(__file__).resolve().parent
OUT = Path(sys.argv[1]).resolve()
PORT = int(sys.argv[2]) if len(sys.argv) > 2 else 8770
HEADERS: dict[str, dict[str, str]] = {}


class Handler(BaseHTTPRequestHandler):
    def _label(self, url):
        return parse_qs(url.query).get("label", ["unlabelled"])[0].replace("/", "_")

    def do_GET(self):
        url = urlparse(self.path)
        if url.path not in ("/", "/fp.html"):
            self.send_error(404)
            return
        HEADERS[self._label(url)] = {k.lower(): v for k, v in self.headers.items()}
        body = (HERE / "fp.html").read_bytes()
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        # Ask for the high-entropy client hints too, as many protected sites do.
        self.send_header("Accept-CH", "Sec-CH-UA-Full-Version-List, Sec-CH-UA-Platform-Version, "
                                      "Sec-CH-UA-Arch, Sec-CH-UA-Bitness, Sec-CH-UA-Model")
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        url = urlparse(self.path)
        if url.path != "/report":
            self.send_error(404)
            return
        label = self._label(url)
        signals = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        for k, v in sorted(HEADERS.get(label, {}).items()):
            signals["header." + k] = v
        OUT.mkdir(parents=True, exist_ok=True)
        (OUT / f"{label}.json").write_text(json.dumps(signals, indent=1, ensure_ascii=False))
        self.send_response(204)
        self.end_headers()
        print(f"report: {label}", flush=True)

    def log_message(self, *args):
        pass


ThreadingHTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
