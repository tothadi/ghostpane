#!/usr/bin/env python3
"""Handoff through the remote viewer, as on a server without a display.

An agent calls `handoff` over HTTP MCP; a user, through the viewer's WebSocket, clicks into the search field, types
and hands back. Checks that the handoff returns, what the field holds, and the webhook notification (a Telegram-style
template).

Usage (from the repo root, with the local server of bench/local running on 127.0.0.1:8765):
    python3 bench/local/viewer_handoff.py [path/to/ghostpane]

On a machine with a display the handoff also opens the window; run it headless (Linux without DISPLAY) to test the
viewer-only path.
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
PROFILES = tempfile.mkdtemp(prefix="ghostpane-viewer-handoff-")
hooks = []
class Hook(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        hooks.append(self.rfile.read(int(self.headers["Content-Length"])).decode())
        self.send_response(200); self.end_headers()
    def log_message(self, *a): pass
hook_server = http.server.HTTPServer(("127.0.0.1", 0), Hook)
threading.Thread(target=hook_server.serve_forever, daemon=True).start()
serve = subprocess.Popen([BIN, "serve", "--listen", "127.0.0.1:0", "--profiles", PROFILES,
    "--notify-webhook", f"http://127.0.0.1:{hook_server.server_port}/hook", "--public-url", "http://ghost.local:7791",
    "--notify-template", '{"chat_id": 42, "text": "GhostPane: {message}\\n{url}"}'],
    stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
serve_log = []
LOGS = os.environ.get("GHOSTPANE_TEST_LOGS")


def keep(line):
    serve_log.append(line)
    if LOGS:
        os.makedirs(LOGS, exist_ok=True)
        with open(os.path.join(LOGS, "viewer-handoff.log"), "a") as f:
            f.write(line)


for line in serve.stderr:
    keep(line)
    if "MCP server at" in line:
        PORT = int(line.split("http://127.0.0.1:")[1].split("/")[0])
        break
threading.Thread(target=lambda: [keep(l) for l in serve.stderr], daemon=True).start()
session, n = None, 0
def post(method, params=None, notify=False):
    global session, n
    msg = {"jsonrpc": "2.0", "method": method, "params": params or {}}
    if not notify: n += 1; msg["id"] = n
    h = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream"}
    if session: h.update({"Mcp-Session-Id": session, "MCP-Protocol-Version": "2025-06-18"})
    with urllib.request.urlopen(urllib.request.Request(f"http://127.0.0.1:{PORT}/mcp", json.dumps(msg).encode(), h), timeout=120) as r:
        session = session or r.headers.get("Mcp-Session-Id"); body = r.read().decode()
    for line in [body] + [l[5:] for l in body.splitlines() if l.startswith("data:")]:
        try:
            j = json.loads(line)
            if j.get("id") == msg.get("id"): return "\n".join(c.get("text", "") for c in j["result"]["content"])
        except Exception: pass
def tool(name, **a): return post("tools/call", {"name": name, "arguments": a})
post("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "e2e", "version": "0"}})
post("notifications/initialized", notify=True)
tool("open", url="http://127.0.0.1:8765/", reason="Open the test page")
result = {}
t0 = time.time()
th = threading.Thread(target=lambda: result.update(handoff=tool("handoff", tab=1, message="Type your name, then hand back", timeout_s=60, reason="Needs the user")))
th.start()
time.sleep(2)
# The user, in the viewer.
s = socket.create_connection(("127.0.0.1", PORT))
key = base64.b64encode(os.urandom(16)).decode()
s.send(f"GET /view/ws HTTP/1.1\r\nHost: 127.0.0.1:{PORT}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n".encode())
head = b""
while b"\r\n\r\n" not in head: head += s.recv(1)
assert b" 101 " in head, head
threading.Thread(target=lambda: [s.recv(65536) for _ in iter(int, 1)], daemon=True).start()
def send(m):
    data = json.dumps(m).encode(); mask = os.urandom(4)
    hdr = bytes([0x81, 0x80 | len(data)]) if len(data) < 126 else bytes([0x81, 0x80 | 126]) + struct.pack(">H", len(data))
    s.send(hdr + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(data))); time.sleep(0.03)
for kind in ("move", "down", "up"):
    send({"type": "pointer", "kind": kind, "tab": 1, "x": 220, "y": 60})
for ch in "from the viewer":
    send({"type": "text", "tab": 1, "text": ch})
time.sleep(0.5)
send({"type": "hand_back"})
th.join()
print(f"handoff returned after {time.time() - t0:.1f}s: {result['handoff'].splitlines()[0]!r}")
evaluated = tool("eval", tab=1, expression="document.querySelector('#q').value") or ""
lines = evaluated.splitlines()
if len(lines) < 3:
    print("unexpected eval result:", repr(evaluated))
    print("handoff result:", repr(result["handoff"]))
    print("".join(l for l in serve_log[-30:] if "Fontconfig" not in l))
field = lines[2] if len(lines) > 2 else evaluated
print("field:", field)
print("webhook:", hooks)
serve.terminate(); serve.wait(timeout=15)
shutil.rmtree(PROFILES, ignore_errors=True)
assert result["handoff"].startswith("The user handed back control"), result["handoff"]
assert field == '"from the viewer"', field
assert hooks and json.loads(hooks[0])["text"] == "GhostPane: Type your name, then hand back\nhttp://ghost.local:7791/view", hooks
print("viewer handoff test passed")
