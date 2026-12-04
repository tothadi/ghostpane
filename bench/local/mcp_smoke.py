#!/usr/bin/env python3
"""MCP smoke test: starts `ghostpane mcp`, calls its tools over stdio against the local test page.

Usage (from the repo root, with the local server of bench/local running on 127.0.0.1:8765):
    python3 bench/local/mcp_smoke.py [path/to/ghostpane]
"""

import base64
import json
import shutil
import subprocess
import sys
import tempfile

BINARY = sys.argv[1] if len(sys.argv) > 1 else "target/bundle/ghostpane.app/Contents/MacOS/ghostpane"
PAGE = "http://127.0.0.1:8765/"

# Its own profiles root: one ghostpane process per root, and an MCP server of an agent session may
# be running on the repo's profiles/.
PROFILES = tempfile.mkdtemp(prefix="ghostpane-mcp-smoke-")
proc = subprocess.Popen(
    [BINARY, "mcp", "--profile", "mcp-smoke", "--profiles", PROFILES],
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    stderr=subprocess.DEVNULL,
    text=True,
)
next_id = 0


def send(message):
    proc.stdin.write(json.dumps(message) + "\n")
    proc.stdin.flush()


def request(method, params=None):
    global next_id
    next_id += 1
    send({"jsonrpc": "2.0", "id": next_id, "method": method, "params": params or {}})
    while True:
        line = proc.stdout.readline()
        if not line:
            raise SystemExit("ghostpane closed stdout")
        message = json.loads(line)
        if message.get("id") == next_id:
            if "error" in message:
                raise SystemExit(f"{method}: {message['error']}")
            return message["result"]


def tools_in_parallel(*calls):
    """Sends several tool calls without waiting, like an agent's parallel tool use; returns their texts."""
    global next_id
    ids = []
    for name, arguments in calls:
        next_id += 1
        ids.append(next_id)
        send({"jsonrpc": "2.0", "id": next_id, "method": "tools/call", "params": {"name": name, "arguments": arguments}})
    results = {}
    while len(results) < len(ids):
        message = json.loads(proc.stdout.readline())
        if message.get("id") in ids:
            results[message["id"]] = message["result"]
    texts = []
    for i, (name, arguments) in zip(ids, calls):
        text = "\n".join(c.get("text", "") for c in results[i]["content"])
        print(f"--- {name} {arguments} (parallel) -> {'ERROR' if results[i].get('isError') else 'ok'}\n{text[:600]}")
        texts.append(text)
    return texts


def tool(name, **arguments):
    result = request("tools/call", {"name": name, "arguments": arguments})
    text = "\n".join(c.get("text", f"<{c['type']}>") for c in result["content"])
    status = "ERROR" if result.get("isError") else "ok"
    print(f"--- {name} {arguments} -> {status}\n{text[:1200]}")
    return result, text


init = request(
    "initialize",
    {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "mcp-smoke", "version": "0"}},
)
print("server:", init["serverInfo"], "protocol:", init["protocolVersion"])
send({"jsonrpc": "2.0", "method": "notifications/initialized"})
tools = request("tools/list")["tools"]
print("tools:", ", ".join(t["name"] for t in tools))

_, text = tool("open", url=PAGE)
tab = int(text.split()[1])
_, snap = tool("snapshot", tab=tab)
assert "[ref=e1]" in snap and "<page-data" in snap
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
tool("tabs")
tool("close", tab=tab)

proc.stdin.close()
proc.wait(timeout=15)
shutil.rmtree(PROFILES, ignore_errors=True)
print("MCP smoke test passed, exit code", proc.returncode)
