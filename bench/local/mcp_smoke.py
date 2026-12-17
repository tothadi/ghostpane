#!/usr/bin/env python3
"""MCP smoke test: starts GhostPane, calls its tools against the local test page.

Usage (from the repo root, with the local server of bench/local running on 127.0.0.1:8765):
    python3 bench/local/mcp_smoke.py [--http] [path/to/ghostpane]

Default: `ghostpane mcp` over stdio. With --http: `ghostpane serve` on a free port with a token, over streamable
HTTP (and a request without the token must be refused).
"""

import base64
import json
import secrets
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request

args = [a for a in sys.argv[1:] if a != "--http"]
HTTP = "--http" in sys.argv
BINARY = args[0] if args else "target/bundle/GhostPane.app/Contents/MacOS/ghostpane"
PAGE = "http://127.0.0.1:8765/"

# Its own profiles root: one GhostPane process per root, and an MCP server of an agent session may
# be running on the repo's profiles/.
PROFILES = tempfile.mkdtemp(prefix="ghostpane-mcp-smoke-")
# $GHOSTPANE_TEST_LOGS: keep GhostPane's stderr (with GHOSTPANE_CEF_LOG=1 also Chromium's log) there.
LOGS = __import__("os").environ.get("GHOSTPANE_TEST_LOGS")


def log_file(name):
    if not LOGS:
        return subprocess.DEVNULL
    __import__("os").makedirs(LOGS, exist_ok=True)
    return open(__import__("os").path.join(LOGS, name), "w", buffering=1)


class Stdio:
    def __init__(self):
        self.proc = subprocess.Popen(
            [BINARY, "mcp", "--profile", "mcp-smoke", "--profiles", PROFILES],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=log_file("mcp-smoke-stdio.log"), text=True,
        )

    def send(self, message):
        self.proc.stdin.write(json.dumps(message) + "\n")
        self.proc.stdin.flush()

    def exchange(self, messages):
        """Sends requests together (like an agent's parallel tool use); returns their responses by id."""
        for m in messages:
            self.send(m)
        wanted = {m["id"] for m in messages}
        results = {}
        while wanted - results.keys():
            line = self.proc.stdout.readline()
            if not line:
                raise SystemExit("GhostPane closed stdout")
            message = json.loads(line)
            if message.get("id") in wanted:
                results[message["id"]] = message
        return results

    def close(self):
        self.proc.stdin.close()
        self.proc.wait(timeout=15)
        return self.proc.returncode


class Http:
    def __init__(self):
        self.token = secrets.token_hex(16)
        env = {"GHOSTPANE_TOKEN": self.token, **{k: v for k, v in __import__("os").environ.items()}}
        self.proc = subprocess.Popen(
            [BINARY, "serve", "--listen", "127.0.0.1:0", "--profile", "mcp-smoke", "--profiles", PROFILES],
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True, env=env,
        )
        log = log_file("mcp-smoke-http.log")
        write = log.write if log is not subprocess.DEVNULL else (lambda line: None)
        for line in self.proc.stderr:
            write(line)
            if "MCP server at " in line:
                self.url = line.split("MCP server at ")[1].split()[0]
                break
        else:
            raise SystemExit("ghostpane serve didn't start")
        threading.Thread(target=lambda: [write(l) for l in self.proc.stderr], daemon=True).start()
        self.session = None

    def post(self, message, token=True):
        headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream"}
        if token:
            headers["Authorization"] = f"Bearer {self.token}"
        if self.session:
            headers["Mcp-Session-Id"] = self.session
            headers["MCP-Protocol-Version"] = "2025-06-18"
        request = urllib.request.Request(self.url, json.dumps(message).encode(), headers)
        with urllib.request.urlopen(request, timeout=120) as response:
            self.session = self.session or response.headers.get("Mcp-Session-Id")
            body = response.read().decode()
        if "id" not in message:
            return None
        # A JSON body, or server-sent events whose data lines carry the response.
        for chunk in [body] + [line[5:].strip() for line in body.splitlines() if line.startswith("data:")]:
            try:
                parsed = json.loads(chunk)
            except ValueError:
                continue
            if isinstance(parsed, dict) and parsed.get("id") == message["id"]:
                return parsed
        raise SystemExit(f"no response to {message['method']}: {body[:300]}")

    def send(self, message):
        self.post(message)

    def exchange(self, messages):
        results = {}
        threads = [threading.Thread(target=lambda m=m: results.__setitem__(m["id"], self.post(m))) for m in messages]
        for t in threads:
            t.start()
            # Separate requests have no order on the wire: give each a head start, so they arrive in
            # order while the earlier ones are still running.
            time.sleep(0.05)
        for t in threads:
            t.join()
        return results

    def close(self):
        self.proc.terminate()
        self.proc.wait(timeout=15)
        return self.proc.returncode


transport = Http() if HTTP else Stdio()
next_id = 0


def request(method, params=None):
    global next_id
    next_id += 1
    message = transport.exchange([{"jsonrpc": "2.0", "id": next_id, "method": method, "params": params or {}}])[next_id]
    if "error" in message:
        raise SystemExit(f"{method}: {message['error']}")
    return message["result"]


def tools_in_parallel(*calls):
    """Sends several tool calls without waiting, like an agent's parallel tool use; returns their texts."""
    global next_id
    messages = []
    for name, arguments in calls:
        next_id += 1
        messages.append({"jsonrpc": "2.0", "id": next_id, "method": "tools/call", "params": {"name": name, "arguments": arguments}})
    results = transport.exchange(messages)
    texts = []
    for m, (name, arguments) in zip(messages, calls):
        result = results[m["id"]]["result"]
        text = "\n".join(c.get("text", "") for c in result["content"])
        print(f"--- {name} {arguments} (parallel) -> {'ERROR' if result.get('isError') else 'ok'}\n{text[:600]}")
        texts.append(text)
    return texts


def tool(name, **arguments):
    result = request("tools/call", {"name": name, "arguments": arguments})
    text = "\n".join(c.get("text", f"<{c['type']}>") for c in result["content"])
    status = "ERROR" if result.get("isError") else "ok"
    print(f"--- {name} {arguments} -> {status}\n{text[:1200]}")
    return result, text


if HTTP:
    try:
        transport.post({"jsonrpc": "2.0", "id": 0, "method": "ping"}, token=False)
        raise SystemExit("a request without the token was accepted")
    except urllib.error.HTTPError as e:
        assert e.code == 401, e.code
        print("without the token: 401")

init = request(
    "initialize",
    {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "mcp-smoke", "version": "0"}},
)
print("server:", init["serverInfo"], "protocol:", init["protocolVersion"])
transport.send({"jsonrpc": "2.0", "method": "notifications/initialized"})
tools = request("tools/list")["tools"]
print("tools:", ", ".join(t["name"] for t in tools))

_, text = tool("open", url=PAGE)
tab = int(text.split()[1])
_, snap = tool("snapshot", tab=tab)
assert "[ref=e1]" in snap and "<page-data" in snap
# find keeps the matching lines with the full outline's references.
_, found = tool("snapshot", tab=tab, find="LOAD DATA")
assert "1 of " in found and 'button "Load data" [ref=e2]' in found and "textbox" not in found, found
# Sent together, the click must wait for the typing: actions on one tab take turns.
_, clicked = tools_in_parallel(("type", {"tab": tab, "ref": "e1", "text": "Messi 10"}), ("click", {"tab": tab, "ref": "e2"}))
assert "data.json?q=Messi%2010" in clicked, "the click should run after the typing and load data.json"
# The response above arrived before this call: wait_for must not count it.
result, _ = tool("wait_for", tab=tab, response_url_contains="data.json", timeout_ms=1500)
assert result.get("isError"), "wait_for should only count responses that arrive after the call"
_, listing = tool("network_list", tab=tab, url_contains="data.json")
response_id = int(listing.splitlines()[1].split()[0].lstrip("#"))
_, body = tool("network_get", tab=tab, id=response_id)
assert '"rating":7.4' in body
_, picked = tool("network_get", tab=tab, id=response_id, transform="d => d.items.map(i => i.player)")
assert '["A","B"]' in picked
_, value = tool("eval", tab=tab, expression="document.querySelector('#q').value")
assert '"Messi 10"' in value
_, fetched = tool("page_fetch", tab=tab, url="/data.json")
assert '"player":"A"' in fetched
result, _ = tool("screenshot", tab=tab)
png = base64.b64decode(result["content"][0]["data"])
assert png[:8] == b"\x89PNG\r\n\x1a\n"
_, found = tool("wait_for", tab=tab, text="fetched 2 items", timeout_ms=5000)
assert found == "found"
# The virtual authenticator (bench/local/authenticator.py tests passkeys on a page): on for the tab's profile, then off.
_, on = tool("authenticator", tab=tab, user_verified=False)
assert "on (internal, discoverable passkeys, user verification fails)" in on and f"tab {tab} ready" in on, on
_, listed = tool("passkeys", tab=tab)
assert "no passkeys" in listed, listed
_, off = tool("authenticator", tab=tab, enabled=False)
assert ": off" in off, off
# Tab sizes (bench/local/viewport.py tests them): a phone's width, then back to the default.
_, resized = tool("resize", tab=tab, size="390x844")
assert "the page reports innerWidth × innerHeight = [390,844]" in resized, resized
_, resized = tool("resize", tab=tab)
assert "viewport 1280×800" in resized, resized
tool("tabs")
tool("close", tab=tab)

code = transport.close()
shutil.rmtree(PROFILES, ignore_errors=True)
print("MCP smoke test passed, exit code", code)
