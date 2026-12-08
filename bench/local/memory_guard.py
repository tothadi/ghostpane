#!/usr/bin/env python3
"""Memory guard test: above --memory-limit the browser process exits (code 70) and says why, the webhook gets a
`memory` event, and no helper process outlives it.

Usage (from the repo root):
    python3 bench/local/memory_guard.py [path/to/ghostpane]

Starts `ghostpane serve` with a limit below what the browser process uses at start (40 MB), so it exits at the
first check. The warning level (two thirds of the limit) and when it fires again are covered by the unit tests in
crates/cli/src/memguard.rs.
"""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, HTTPServer

BINARY = sys.argv[1] if len(sys.argv) > 1 else "target/bundle/GhostPane.app/Contents/MacOS/ghostpane"
PROFILES = tempfile.mkdtemp(prefix="ghostpane-memory-")
LOGS = os.environ.get("GHOSTPANE_TEST_LOGS")
EVENTS = []


class Webhook(BaseHTTPRequestHandler):
    def do_POST(self):
        EVENTS.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
        self.send_response(204)
        self.end_headers()

    def log_message(self, *args):
        pass


hook = HTTPServer(("127.0.0.1", 0), Webhook)
threading.Thread(target=hook.serve_forever, daemon=True).start()

proc = subprocess.Popen(
    [BINARY, "serve", "--listen", "127.0.0.1:0", "--profiles", PROFILES, "--memory-limit", "40",
     "--notify-webhook", f"http://127.0.0.1:{hook.server_port}/"],
    stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
)
try:
    _, stderr = proc.communicate(timeout=60)
except subprocess.TimeoutExpired:
    proc.kill()
    raise SystemExit("ghostpane serve didn't exit above its memory limit")
if LOGS:
    os.makedirs(LOGS, exist_ok=True)
    with open(os.path.join(LOGS, "memory-guard.log"), "w") as f:
        f.write(stderr)

print(f"exit code {proc.returncode}")
assert proc.returncode == 70, f"expected exit code 70, got {proc.returncode}:\n{stderr[-2000:]}"
assert "memory limit: 40 MB" in stderr, stderr[-2000:]
line = next((l for l in stderr.splitlines() if "(limit 40 MB)" in l), None)
assert line, stderr[-2000:]
print(line)

time.sleep(1)  # the webhook is sent from a thread of its own
assert any(e.get("event") == "memory" and "limit 40 MB" in e.get("message", "") for e in EVENTS), EVENTS
print("webhook: memory event received")

helpers = subprocess.run(["pgrep", "-f", PROFILES], capture_output=True, text=True).stdout.split()
assert not helpers, f"helper processes still run: {helpers}"
print("no helper process left")

hook.shutdown()
shutil.rmtree(PROFILES, ignore_errors=True)
print("memory guard test passed")
