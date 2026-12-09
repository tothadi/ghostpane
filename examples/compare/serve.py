#!/usr/bin/env python3
"""Serves the example app twice: the build before an upgrade on port 8601 and the build after it on 8602.

Both builds read the same API (the same data), so every difference between them is the upgrade's. Standard library
only:

    python3 examples/compare/serve.py
"""

import json
import os
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

APP = os.path.join(os.path.dirname(os.path.abspath(__file__)), "app")

ORDERS = [
    {"id": 1042, "customer": "Acme Corp", "date": "2026-12-01", "status": "shipped", "total": 1280.00,
     "items": [{"qty": 4, "name": "Pallet jack"}, {"qty": 10, "name": "Shrink wrap roll"}]},
    {"id": 1043, "customer": "Globex", "date": "2026-12-02", "status": "open", "total": 342.50,
     "items": [{"qty": 2, "name": "Label printer"}]},
    {"id": 1044, "customer": "Acme Corp", "date": "2026-12-03", "status": "open", "total": 89.90,
     "items": [{"qty": 3, "name": "Tape dispenser"}]},
    {"id": 1045, "customer": "Initech", "date": "2026-12-04", "status": "shipped", "total": 2150.00,
     "items": [{"qty": 1, "name": "Forklift battery"}]},
    {"id": 1046, "customer": "Umbrella", "date": "2026-12-05", "status": "open", "total": 415.20,
     "items": [{"qty": 6, "name": "Safety vest"}, {"qty": 6, "name": "Hard hat"}]},
]


def handler(build: str):
    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            url = urlparse(self.path)
            query = parse_qs(url.query)
            if url.path == "/api/orders.json":
                q = query.get("q", [""])[0].lower()
                status = query.get("status", [""])[0]
                orders = [o for o in ORDERS if q in o["customer"].lower() and (not status or o["status"] == status)]
                return self.send(200, "application/json", json.dumps(orders).encode())
            if url.path.startswith("/api/orders/") and url.path.endswith(".json"):
                order = next((o for o in ORDERS if f"/{o['id']}.json" in url.path), None)
                if order:
                    return self.send(200, "application/json", json.dumps(order).encode())
                return self.send(404, "application/json", b'{"error": "no such order"}')
            if url.path.startswith("/api/"):
                return self.send(404, "application/json", b'{"error": "not found"}')
            if url.path in ("/", "/index.html"):
                with open(os.path.join(APP, "index.html"), "rb") as f:
                    page = f.read().replace(b"<script src", f'<script>window.BUILD = "{build}";</script><script src'.encode(), 1)
                return self.send(200, "text/html", page)
            if url.path == "/app.js":
                with open(os.path.join(APP, "app.js"), "rb") as f:
                    return self.send(200, "text/javascript", f.read())
            self.send(404, "text/plain", b"not found")

        def send(self, status, kind, body):
            self.send_response(status)
            self.send_header("Content-Type", kind)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *args):
            pass

    return Handler


if __name__ == "__main__":
    servers = [ThreadingHTTPServer(("127.0.0.1", port), handler(build)) for port, build in ((8601, "before"), (8602, "after"))]
    for s in servers[1:]:
        threading.Thread(target=s.serve_forever, daemon=True).start()
    print("before the upgrade: http://127.0.0.1:8601/\nafter the upgrade:  http://127.0.0.1:8602/")
    servers[0].serve_forever()
