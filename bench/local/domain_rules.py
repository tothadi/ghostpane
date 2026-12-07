#!/usr/bin/env python3
"""Domain rules, approval and the request log, end to end.

The test page is served on 127.0.0.1; `localhost` (same server) plays a second domain.
1. `--deny localhost`: opening http://localhost:8765/ is blocked and the agent is told why; 127.0.0.1 loads.
2. `--allow 127.0.0.1 --approve-new --domain-rules FILE`: localhost waits for approval (the agent is told, the
   webhook gets an `approval` event); the user answers "Always" through the viewer's WebSocket; the page loads
   and the rules file gets localhost.
3. The request log lists the requests with their verdicts.

Usage (from the repo root, with the local server of bench/local running on 127.0.0.1:8765):
    python3 bench/local/domain_rules.py [path/to/ghostpane]

Run it on a machine without a display (Linux, `DISPLAY` unset); with a display the window opens for the question.
"""

import base64
import http.server
import json
import os
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request

BIN = sys.argv[1] if len(sys.argv) > 1 else "target/bundle/GhostPane.app/Contents/MacOS/ghostpane"
WORK = tempfile.mkdtemp(prefix="ghostpane-domain-rules-")
hooks = []


class Hook(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        hooks.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
        self.send_response(200)
        self.end_headers()

    def log_message(self, *a):
        pass


hook_server = http.server.HTTPServer(("127.0.0.1", 0), Hook)
threading.Thread(target=hook_server.serve_forever, daemon=True).start()


class Ghostpane:
    def __init__(self, name, *flags):
        self.log = os.path.join(WORK, f"{name}-requests.jsonl")
        self.proc = subprocess.Popen(
            [BIN, "serve", "--listen", "127.0.0.1:0", "--profiles", os.path.join(WORK, name), "--request-log", self.log,
             "--notify-webhook", f"http://127.0.0.1:{hook_server.server_port}/hook", *flags],
            stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
        logs = os.environ.get("GHOSTPANE_TEST_LOGS")

        def keep(line):
            if logs:
                os.makedirs(logs, exist_ok=True)
                with open(os.path.join(logs, f"domain-rules-{name}.log"), "a") as f:
                    f.write(line)

        for line in self.proc.stderr:
            keep(line)
            if "MCP server at" in line:
                self.port = int(line.split("http://127.0.0.1:")[1].split("/")[0])
                break
        threading.Thread(target=lambda: [keep(l) for l in self.proc.stderr], daemon=True).start()
        self.session, self.n = None, 0
        self.post("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}})
        self.post("notifications/initialized", notify=True)

    def post(self, method, params=None, notify=False):
        msg = {"jsonrpc": "2.0", "method": method, "params": params or {}}
        if not notify:
            self.n += 1
            msg["id"] = self.n
        h = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream"}
        if self.session:
            h.update({"Mcp-Session-Id": self.session, "MCP-Protocol-Version": "2025-06-18"})
        req = urllib.request.Request(f"http://127.0.0.1:{self.port}/mcp", json.dumps(msg).encode(), h)
        with urllib.request.urlopen(req, timeout=120) as r:
            self.session = self.session or r.headers.get("Mcp-Session-Id")
            body = r.read().decode()
        for line in [body] + [l[5:] for l in body.splitlines() if l.startswith("data:")]:
            try:
                j = json.loads(line)
                if j.get("id") == msg.get("id"):
                    result = j.get("result", {})
                    return "\n".join(c.get("text", "") for c in result.get("content", []))
            except ValueError:
                pass

    def tool(self, name, **a):
        return self.post("tools/call", {"name": name, "arguments": a})

    def viewer_send(self, message):
        s = socket.create_connection(("127.0.0.1", self.port))
        key = base64.b64encode(os.urandom(16)).decode()
        s.send(f"GET /view/ws HTTP/1.1\r\nHost: 127.0.0.1:{self.port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
               f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n".encode())
        head = b""
        while b"\r\n\r\n" not in head:
            head += s.recv(1)
        assert b" 101 " in head, head
        threading.Thread(target=lambda: [s.recv(65536) for _ in iter(int, 1)], daemon=True).start()
        data, mask = json.dumps(message).encode(), os.urandom(4)
        s.send(bytes([0x81, 0x80 | len(data)]) + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(data)))
        time.sleep(0.5)

    def requests(self):
        time.sleep(0.5)
        return [json.loads(l) for l in open(self.log)] if os.path.exists(self.log) else []

    def stop(self):
        self.proc.terminate()
        self.proc.wait(timeout=15)


print("1. deny")
g = Ghostpane("deny", "--deny", "localhost")
blocked = g.tool("open", url="http://localhost:8765/", reason="A denied domain")
print("  ", blocked.splitlines()[:2])
assert "blocked by the domain rules: localhost" in blocked, blocked
loaded = g.tool("open", url="http://127.0.0.1:8765/", reason="An allowed domain")
assert "#0 html 200" in loaded, loaded
verdicts = {(r["host"], r["verdict"]) for r in g.requests()}
assert ("localhost", "blocked") in verdicts and ("127.0.0.1", "allowed") in verdicts, verdicts
g.stop()

print("2. approval")
rules = os.path.join(WORK, "rules.json")
g = Ghostpane("approve", "--allow", "127.0.0.1", "--approve-new", "--domain-rules", rules)
waiting = g.tool("open", url="http://localhost:8765/", reason="A new domain")
print("  ", [l for l in waiting.splitlines() if "waiting" in l])
assert "waiting for the user to allow: localhost" in waiting, waiting
assert any(h["event"] == "approval" and "localhost" in h["message"] for h in hooks), hooks
g.viewer_send({"type": "approve", "host": "localhost", "allow": True, "always": True})
for _ in range(50):
    status = g.tool("tabs")
    if "GhostPane spike" in status:
        break
    time.sleep(0.2)
print("   tabs after approval:", status.splitlines()[0])
assert "GhostPane spike" in status, status
saved = json.load(open(rules))
print("   rules file:", saved)
assert "localhost" in saved["allow"], saved
log = g.requests()
assert any(r["host"] == "localhost" and r["verdict"] == "approved" and r.get("status") == 200 for r in log), log
g.stop()

shutil.rmtree(WORK, ignore_errors=True)
print("domain rules test passed")
