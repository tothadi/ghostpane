#!/usr/bin/env python3
"""Shared service test: agents connect to one running `ghostpane serve` through `ghostpane mcp --shared`.

Usage (from the repo root, with the local server of bench/local running on 127.0.0.1:8765):
    python3 bench/local/shared_service.py [path/to/ghostpane]

Runs everything in a temporary $GHOSTPANE_HOME (the service's data directory) and starts `ghostpane serve` on it
by hand, as the service would (installing a launchd or systemd service is left to a manual check):
  1. two `mcp --shared` clients bridge to the server: each opens a tab and sees only its own;
  2. the server restarts: the next call opens a new session on its own and works;
  3. a client exits (stdin closes): its tab closes, the other client's stays;
  4. without the server, `mcp --shared` runs a browser of its own on $GHOSTPANE_HOME/profiles.
"""

import json
import os
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time

BINARY = sys.argv[1] if len(sys.argv) > 1 else "target/bundle/GhostPane.app/Contents/MacOS/ghostpane"
PAGE = "http://127.0.0.1:8765/"
HOME = tempfile.mkdtemp(prefix="ghostpane-home-")
PROFILES = os.path.join(HOME, "profiles")
TOKEN_FILE = os.path.join(HOME, "token")
LOGS = os.environ.get("GHOSTPANE_TEST_LOGS")
ENV = {**os.environ, "GHOSTPANE_HOME": HOME}
ENV.pop("GHOSTPANE_TOKEN", None)

os.makedirs(PROFILES)
with open(TOKEN_FILE, "w") as f:
    f.write(secrets.token_hex(16) + "\n")
os.chmod(TOKEN_FILE, 0o600)

with socket.socket() as s:
    s.bind(("127.0.0.1", 0))
    PORT = s.getsockname()[1]

if LOGS:
    os.makedirs(LOGS, exist_ok=True)


def log_stderr(proc, name, lines):
    log = open(os.path.join(LOGS, f"shared-{name}.log"), "a", buffering=1) if LOGS else None

    def pump():
        for line in proc.stderr:
            lines.append(line)
            if log:
                log.write(line)

    threading.Thread(target=pump, daemon=True).start()


def start_server():
    proc = subprocess.Popen(
        [BINARY, "serve", "--listen", f"127.0.0.1:{PORT}", "--profiles", PROFILES, "--token-file", TOKEN_FILE],
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True, env=ENV,
    )
    lines = []
    log_stderr(proc, "server", lines)
    deadline = time.time() + 60
    while not any("MCP server at" in l for l in lines):
        if time.time() > deadline or proc.poll() is not None:
            raise SystemExit("ghostpane serve didn't start:\n" + "".join(lines[-20:]))
        time.sleep(0.2)
    return proc


def stop(proc):
    proc.terminate()
    try:
        proc.wait(timeout=20)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait()


class Client:
    """An agent: `ghostpane mcp --shared` on stdio."""

    def __init__(self, name):
        self.name = name
        self.next = 0
        self.stderr = []
        self.proc = subprocess.Popen(
            [BINARY, "mcp", "--shared"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, env=ENV, bufsize=1,
        )
        log_stderr(self.proc, name, self.stderr)
        init = self.request("initialize", {
            "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": name, "version": "0"},
        }, timeout=90)
        assert init["serverInfo"], init
        self.send({"jsonrpc": "2.0", "method": "notifications/initialized"})

    def send(self, message):
        self.proc.stdin.write(json.dumps(message) + "\n")
        self.proc.stdin.flush()

    def request(self, method, params, timeout=60):
        self.next += 1
        self.send({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params})
        deadline = time.time() + timeout
        while time.time() < deadline:
            line = self.proc.stdout.readline()
            if not line:
                raise SystemExit(f"{self.name}: stdout closed:\n" + "".join(self.stderr[-20:]))
            message = json.loads(line)
            if message.get("id") == self.next:
                if "error" in message:
                    raise SystemExit(f"{self.name} {method}: {message['error']}")
                return message["result"]
        raise SystemExit(f"{self.name}: no answer to {method}")

    def call(self, name, **arguments):
        result = self.request("tools/call", {"name": name, "arguments": arguments})
        text = "\n".join(c.get("text", "") for c in result["content"])
        print(f"--- {self.name} {name} {arguments} -> {'ERROR' if result.get('isError') else 'ok'}\n{text[:200]}")
        return bool(result.get("isError")), text

    def tool(self, name, **arguments):
        failed, text = self.call(name, **arguments)
        assert not failed, text
        return text

    def foreign(self, tab):
        """Is `tab` another agent's (open, not usable), rather than closed?"""
        failed, text = self.call("snapshot", tab=tab)
        return failed and "belongs to another agent" in text

    def tabs(self):
        return {int(l.split()[1]) for l in self.tool("tabs").splitlines() if l.startswith("tab ")}

    def close(self):
        self.proc.stdin.close()
        self.proc.wait(timeout=30)


def wait_until(check, seconds, what):
    deadline = time.time() + seconds
    while time.time() < deadline:
        if check():
            return
        time.sleep(0.5)
    raise SystemExit(f"timed out: {what}")


# 1. Two agents share the server.
server = start_server()
a = Client("A")
b = Client("B")
assert any("connected to the service" in l for l in a.stderr), "A should bridge to the server"
tab_a = int(a.tool("open", url=PAGE).split()[1])
tab_b = int(b.tool("open", url=PAGE).split()[1])
assert a.tabs() == {tab_a} and b.tabs() == {tab_b}, "each agent should list only its own tab"
assert b.foreign(tab_a), "B shouldn't use A's tab"
print(f"two agents share one browser, each with its own tab: {tab_a} and {tab_b}")

# 2. The server restarts: A's next call opens a new session.
stop(server)
server = start_server()
a.tool("tabs")
assert any("opening a new one" in l for l in a.stderr), "A should have opened a new session"
print("after a restart, the bridge opened a new session")

# 3. An agent exits: its tab closes, the other's stays.
tab_a = int(a.tool("open", url=PAGE).split()[1])
tab_b = int(b.tool("open", url=PAGE).split()[1])
assert b.foreign(tab_a), "A's tab should be open, and not B's"
a.close()
wait_until(lambda: not b.foreign(tab_a), 10, "A's tab should close when A exits")
assert tab_b in b.tabs(), "B's tab should stay"
print(f"A exited: tab {tab_a} closed, tab {tab_b} open")
b.close()
stop(server)

# 4. No server: a browser of its own on the service's profiles.
c = Client("C")
assert any("starting a browser of its own" in l for l in c.stderr), "C should run its own browser"
c.tool("open", url=PAGE)
c.close()
assert os.path.isdir(os.path.join(PROFILES, "mcp")), "C should use $GHOSTPANE_HOME/profiles"
print("without the server, mcp --shared runs its own browser")

shutil.rmtree(HOME, ignore_errors=True)
print("shared service test passed")
