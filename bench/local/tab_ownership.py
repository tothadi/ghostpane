#!/usr/bin/env python3
"""Tab ownership test: tabs belong to the MCP session that opened them: only it sees and uses them, and they close
when it ends, or after the idle timeout; another session's tabs stay.

Usage (from the repo root, with the local server of bench/local running on 127.0.0.1:8765):
    python3 bench/local/tab_ownership.py [path/to/ghostpane]

Starts `ghostpane serve` with a token and a 6-second idle timeout, opens two MCP sessions over HTTP:
  1. each opens a tab and lists only its own; B can't use A's tab or read its responses;
  2. session A ends (HTTP DELETE): its tab closes, B's stays;
  3. B leaves its tab alone: it closes after the idle timeout, and a late call says why.
"""

import json
import os
import secrets
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request

BINARY = sys.argv[1] if len(sys.argv) > 1 else "target/bundle/GhostPane.app/Contents/MacOS/ghostpane"
PAGE = "http://127.0.0.1:8765/"
IDLE = 6  # seconds
PROFILES = tempfile.mkdtemp(prefix="ghostpane-tabs-")
LOGS = os.environ.get("GHOSTPANE_TEST_LOGS")
TOKEN = secrets.token_hex(16)

log = None
if LOGS:
    os.makedirs(LOGS, exist_ok=True)
    log = open(os.path.join(LOGS, "tab-ownership.log"), "w", buffering=1)

proc = subprocess.Popen(
    [BINARY, "serve", "--listen", "127.0.0.1:0", "--profiles", PROFILES, "--tab-idle-timeout", f"{IDLE}s"],
    stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
    env={**os.environ, "GHOSTPANE_TOKEN": TOKEN},
)
stderr_lines = []
for line in proc.stderr:
    if log:
        log.write(line)
    if "MCP server at " in line:
        URL = line.split("MCP server at ")[1].split()[0]
        break
else:
    raise SystemExit("ghostpane serve didn't start")


def drain():
    for line in proc.stderr:
        stderr_lines.append(line)
        if log:
            log.write(line)


threading.Thread(target=drain, daemon=True).start()


class Session:
    def __init__(self, name):
        self.name = name
        self.id = None
        self.next = 0
        init = self.request("initialize", {
            "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": name, "version": "0"},
        })
        assert init["serverInfo"], init
        self.post({"jsonrpc": "2.0", "method": "notifications/initialized"})

    def post(self, message, method="POST"):
        headers = {
            "Content-Type": "application/json", "Accept": "application/json, text/event-stream",
            "Authorization": f"Bearer {TOKEN}",
        }
        if self.id:
            headers["Mcp-Session-Id"] = self.id
            headers["MCP-Protocol-Version"] = "2025-06-18"
        data = json.dumps(message).encode() if message is not None else None
        request = urllib.request.Request(URL, data, headers, method=method)
        with urllib.request.urlopen(request, timeout=60) as response:
            self.id = self.id or response.headers.get("Mcp-Session-Id")
            body = response.read().decode()
        if not message or "id" not in message:
            return None
        for chunk in [body] + [l[5:].strip() for l in body.splitlines() if l.startswith("data:")]:
            try:
                parsed = json.loads(chunk)
            except ValueError:
                continue
            if isinstance(parsed, dict) and parsed.get("id") == message["id"]:
                return parsed
        raise SystemExit(f"{self.name}: no response to {message['method']}: {body[:300]}")

    def request(self, method, params):
        self.next += 1
        answer = self.post({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params})
        if "error" in answer:
            raise SystemExit(f"{self.name} {method}: {answer['error']}")
        return answer["result"]

    def tool(self, name, **arguments):
        failed, text = self.call(name, **arguments)
        assert not failed, text
        return failed, text

    def call(self, name, **arguments):
        result = self.request("tools/call", {"name": name, "arguments": arguments})
        text = "\n".join(c.get("text", "") for c in result["content"])
        print(f"--- {self.name} {name} {arguments} -> {'ERROR' if result.get('isError') else 'ok'}\n{text[:300]}")
        return bool(result.get("isError")), text

    def end(self):
        self.post(None, method="DELETE")


def open_tabs(session):
    _, text = session.tool("tabs")
    return {int(line.split()[1]) for line in text.splitlines() if line.startswith("tab ")}


def wait_until(check, seconds, what):
    deadline = time.time() + seconds
    while time.time() < deadline:
        if check():
            return
        time.sleep(0.5)
    raise SystemExit(f"timed out: {what}")


a = Session("A")
b = Session("B")
_, text = a.tool("open", url=PAGE)
tab_a = int(text.split()[1])
_, text = b.tool("open", url=PAGE)
tab_b = int(text.split()[1])
assert open_tabs(a) == {tab_a} and open_tabs(b) == {tab_b}, "each session should list only its own tab"
for name, args in [("snapshot", {}), ("screenshot", {}), ("close", {}), ("network_list", {})]:
    failed, text = b.call(name, tab=tab_a, **args)
    assert failed and "belongs to another agent" in text, f"B {name} on A's tab: {text}"
# A's responses through B's own tab (the profile's store is shared): not listed, not readable.
_, text = a.tool("network_list", tab=tab_a)
ids_a = [int(l.split()[0][1:]) for l in text.splitlines() if l.startswith("#")]
assert ids_a, text
_, text = b.tool("network_list", tab=tab_b)
assert not any(l.startswith(f"#{i} ") for i in ids_a for l in text.splitlines()), text
failed, text = b.call("network_get", tab=tab_b, id=ids_a[0])
assert failed and "belongs to another agent" in text, text
print("each session sees and uses only its own tab and responses")


def gone_for_b(tab):
    failed, text = b.call("snapshot", tab=tab)
    return failed and "belongs to another agent" not in text


a.end()
wait_until(lambda: gone_for_b(tab_a), 10, "A's tab should close with its session")
assert open_tabs(b) == {tab_b}, "B's tab should stay"
print(f"session A ended: tab {tab_a} closed, tab {tab_b} open")

# B's tab: used now, then left alone (listing tabs doesn't count as using one).
b.tool("snapshot", tab=tab_b)
time.sleep(IDLE - 2)
assert tab_b in open_tabs(b), "the tab closed before the idle timeout"
wait_until(lambda: tab_b not in open_tabs(b), 8, "B's tab should close after the idle timeout")
failed, text = b.call("snapshot", tab=tab_b)
assert failed and f"closed after {IDLE} seconds without use" in text, text
print(f"tab {tab_b} closed after {IDLE} s without use")

b.end()
proc.terminate()
proc.wait(timeout=15)
shutil.rmtree(PROFILES, ignore_errors=True)
print("tab ownership test passed")
