#!/usr/bin/env python3
"""Compare mode test: a pair of tabs on two versions of a page, driven with the same actions.

Usage (from the repo root):
    python3 bench/local/compare.py [path/to/ghostpane]

Serves two versions of a small page on two local ports (A and B differ in a link's name, a text only A has and a
button only B has), starts `ghostpane serve` and checks over MCP:
  - `compare_open` opens both pages as a pair, with reduced motion;
  - the pair's `snapshot` pairs the outlines: shared lines once, `~` for the renamed link, `[A only]`, `[B only]`;
  - `type` and `click` on a pair reference act in both pages, along the same mouse path (shared input seed);
  - an element only one page has needs `side`; a snapshot of one tab alone makes the pair's references stale;
  - each step reports how the pages differ: outline, pixels (masks left out), responses and console errors;
  - the remote viewer shows both pages (a frame of each, the differences) and sends the user's click to page B;
  - `goto` with a path stays on each page's origin and reports the titles that differ; `close` closes both;
  - `compare_report` writes report.html and report.json with every compared step and its images.
"""

import base64
import json
import os
import re
import socket
import struct
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "perf"))
from soak import Server, Session  # noqa: E402

BINARY = sys.argv[1] if len(sys.argv) > 1 else "target/bundle/GhostPane.app/Contents/MacOS/ghostpane"

# The page records the mouse's moves in the DOM, where an isolated-world `eval` can read them.
PAGE = """<!doctype html><title>Orders</title>
<script>
document.addEventListener('mousemove', e => {
  document.body.dataset.moves = (document.body.dataset.moves || '') + e.clientX + ',' + e.clientY + ';';
});
</script>
<nav><a href="/">Home</a> <a href="/docs">{docs}</a></nav>
<main>
<h1>Orders</h1>
<input id="q" aria-label="Search" style="display:block;margin:20px 0">
<button id="load" onclick="fetch('/data.json?q=' + encodeURIComponent(q.value)).then(r => r.json())
  .then(d => out.textContent = 'Loaded ' + d.n); window.extra && extra()">Load data</button>
<div id="out"></div>
{extra}
<p><a href="/other">Other</a></p>
</main>"""

VERSIONS = {
    "A": {"docs": "Docs", "extra": "<p>Beta</p>"},
    # B also asks for a response that fails, and logs an error.
    "B": {"docs": "Documentation", "extra": "<button onclick=\"document.body.dataset.exported = 'yes'\">Export</button>"
          "<script>function extra() { fetch('/missing.json'); console.error('boom'); }</script>"},
}

# The other page differs only in its title and in a canvas of a random colour (masked, like a clock or an ad).
OTHER = """<!doctype html><title>Other {version}</title><p>Other page</p>
<canvas class="clock" width="120" height="30"></canvas>
<script>
const c = document.querySelector('canvas').getContext('2d');
c.fillStyle = '#' + Math.floor(Math.random() * 0xffffff).toString(16).padStart(6, '0');
c.fillRect(0, 0, 120, 30);
</script>"""


def serve(version: str) -> int:
    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            status = 200
            if self.path.startswith("/data.json"):
                body, kind = json.dumps({"n": 3}).encode(), "application/json"
            elif self.path == "/missing.json":
                status, body, kind = 500, json.dumps({"error": "missing"}).encode(), "application/json"
            elif self.path == "/other":
                body, kind = OTHER.replace("{version}", version).encode(), "text/html"
            else:
                body, kind = PAGE.replace("{docs}", VERSIONS[version]["docs"]).replace(
                    "{extra}", VERSIONS[version]["extra"]).encode(), "text/html"
            self.send_response(status)
            self.send_header("Content-Type", kind)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *args):
            pass

    httpd = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=httpd.serve_forever, daemon=True).start()
    return httpd.server_address[1]


class Viewer:
    """The remote viewer's WebSocket: the state messages and frames it sends, and the user's input."""

    def __init__(self, server):
        self.s = socket.create_connection(("127.0.0.1", server.port), timeout=120)
        key = base64.b64encode(os.urandom(16)).decode()
        self.s.sendall(f"GET /view/ws?token={server.token} HTTP/1.1\r\nHost: 127.0.0.1:{server.port}\r\n"
                    f"Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\n"
                    f"Sec-WebSocket-Version: 13\r\n\r\n".encode())
        head = b""
        while b"\r\n\r\n" not in head:
            head += self.s.recv(1)
        assert b" 101 " in head, head

    def read(self, n):
        data = b""
        while len(data) < n:
            chunk = self.s.recv(n - len(data))
            if not chunk:
                raise SystemExit("viewer closed")
            data += chunk
        return data

    def message(self):
        """The next message: ("text", dict) or ("binary", bytes)."""
        b0, b1 = self.read(2)
        n = b1 & 0x7F
        if n == 126:
            n = struct.unpack(">H", self.read(2))[0]
        elif n == 127:
            n = struct.unpack(">Q", self.read(8))[0]
        payload = self.read(n)
        if b0 & 0x0F == 1:
            return "text", json.loads(payload)
        return "binary", payload

    def send(self, m):
        data, mask = json.dumps(m).encode(), os.urandom(4)
        head = bytes([0x81, 0x80 | len(data)]) if len(data) < 126 else bytes([0x81, 0x80 | 126]) + struct.pack(">H", len(data))
        self.s.sendall(head + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(data)))
        time.sleep(0.05)


def ok(result):
    failed, text = result
    assert not failed, text
    return text


port_a, port_b = serve("A"), serve("B")
server = Server(BINARY, [], tempfile.mkdtemp(prefix="ghostpane-compare-"))
try:
    s = Session(server)
    opened = ok(s.tool("compare_open", url_a=f"http://127.0.0.1:{port_a}/", url_b=f"http://127.0.0.1:{port_b}/",
                       mask=[".clock"], reason="Open both builds"))
    pair = int(re.search(r"pair (\d+): page A is tab (\d+), page B is tab (\d+)", opened).group(1))
    tab_a, tab_b = map(int, re.search(r"page A is tab (\d+), page B is tab (\d+)", opened).groups())
    assert "== page A" in opened and "== page B" in opened, opened
    # The pages differ in a link's name and in what only one of them has: in the outline and in the pixels.
    assert "== A and B differ ==" in opened, opened
    differ = opened.split("== A and B differ ==")[1]
    assert "url:" not in differ and "title:" not in differ, differ
    assert "outline: 1 changed, 2 only in A, 1 only in B" in differ, differ
    assert re.search(r"pixels: [0-9.]+% of the viewport differs, in \d+ regions?", differ), differ
    print(f"pair {pair}: tabs {tab_a} and {tab_b}")

    motion = ok(s.tool("eval", pair=pair, expression="matchMedia('(prefers-reduced-motion: reduce)').matches"))
    assert motion.count("true") == 2, motion

    snap = ok(s.tool("snapshot", pair=pair, reason="Pair the pages"))
    print(snap.splitlines()[0])
    assert re.search(r'~ link "Docs" → link "Documentation" \[ref=e\d+\]', snap), snap
    assert re.search(r"\[A only\] text: Beta \[ref=e\d+\]", snap), snap
    assert re.search(r'\[B only\] button "Export" \[ref=e\d+\]', snap), snap
    # Only A has the paragraph with "Beta" in it: two lines.
    assert "1 changed (~), 2 only in A, 1 only in B" in snap, snap.splitlines()[0]
    field = re.search(r'textbox "Search" \[ref=(e\d+)\]', snap).group(1)
    load = re.search(r'button "Load data" \[ref=(e\d+)\]', snap).group(1)
    beta = re.search(r"\[A only\] text: Beta \[ref=(e\d+)\]", snap).group(1)

    ok(s.tool("type", pair=pair, ref=field, text="Messi 10", reason="Search in both"))
    clicked = ok(s.tool("click", pair=pair, ref=load, reason="Load in both"))
    assert clicked.count("data.json?q=Messi%2010") == 2, clicked
    # B's extra request failed and it logged an error: the step's differences say so.
    assert "only in B: GET /missing.json 500" in clicked, clicked
    assert "B error: boom" in clicked, clicked
    loaded = ok(s.tool("wait_for", pair=pair, text="Loaded 3"))
    assert loaded.count("found") == 2, loaded

    # The same seed and the same layout: the same mouse path in both pages. Chromium coalesces mouse moves per
    # frame, so each page sees most of the points, not always the same ones; separate seeds would share almost none.
    # How many points arrive depends on the machine's frame rate: a busy CI runner delivered 7 of a path that gives
    # dozens locally. Three are enough: the last one is the target, and two more points equal in both pages don't
    # happen by chance.
    moves = ok(s.tool("eval", pair=pair, expression="document.body.dataset.moves"))
    paths = [p.rstrip(";").split(";") for p in re.findall(r'"([0-9,;]+)"', moves)]
    assert len(paths) == 2 and min(map(len, paths)) >= 3, moves
    shared = len(set(paths[0]) & set(paths[1])) / min(map(len, paths))
    assert paths[0][-1] == paths[1][-1] and shared >= 0.8, moves
    print(f"same mouse path in both pages: {len(paths[0])} and {len(paths[1])} moves, {shared:.0%} shared")

    # The remote viewer shows the pair: both pages with the last step's differences, a frame of each, and the
    # user's input goes to the page it was meant for.
    viewer = Viewer(server)
    viewer.send({"type": "show_tab", "tab": tab_a})
    state, frames = None, set()
    deadline = time.time() + 20
    while time.time() < deadline and not (state and frames == {tab_a, tab_b}):
        kind, m = viewer.message()
        if kind == "text" and m.get("type") == "state" and len(m.get("pages") or []) == 2:
            state = m
        elif kind == "binary":
            frames.add(struct.unpack(">I", m[:4])[0])
    assert state and frames == {tab_a, tab_b}, (state, frames)
    assert [p["side"] for p in state["pages"]] == ["A", "B"] and state["pair"]["differs"], state
    assert state["pair"]["regions"] and state["pair"]["lines"], state["pair"]
    # Keep reading, like a browser: a viewer that stops reading backs up the frames and delays the user's input.
    threading.Thread(target=lambda: [viewer.message() for _ in iter(int, 1)], daemon=True).start()
    box = json.loads(re.search(r"<page-data[^>]*>\n(.*)\n</page-data>", ok(s.tool("eval", tab=tab_b, expression=(
        "(() => { const r = [...document.querySelectorAll('button')].find(b => b.textContent === 'Export')"
        ".getBoundingClientRect(); return [r.x + r.width / 2, r.y + r.height / 2]; })()"))), re.S).group(1))
    for kind in ("move", "down", "up"):
        viewer.send({"type": "pointer", "kind": kind, "tab": tab_b, "x": box[0], "y": box[1]})
    viewer.send({"type": "hand_back"})
    time.sleep(0.5)
    exported = ok(s.tool("eval", pair=pair, expression="document.body.dataset.exported || 'no'"))
    assert re.findall(r'"(yes|no)"', exported) == ["no", "yes"], exported
    viewer.s.close()
    print("viewer: both pages and the differences; the click on B went to B")

    failed, text = s.tool("click", pair=pair, ref=beta)
    assert failed and "only in page A" in text and 'side "a"' in text, text
    ok(s.tool("click", pair=pair, side="a", ref=beta, reason="Click the text only A has"))

    ok(s.tool("snapshot", tab=tab_a))
    failed, text = s.tool("click", pair=pair, ref=load)
    assert failed and "take a snapshot of the pair" in text, text

    went = ok(s.tool("goto", pair=pair, url="/other", reason="Go to the other page"))
    assert f"127.0.0.1:{port_a}/other" in went and f"127.0.0.1:{port_b}/other" in went, went
    assert 'title: A "Other A" | B "Other B"' in went, went
    # The canvas of a random colour is masked; nothing else differs on the other page.
    checked = ok(s.tool("compare_check", pair=pair))
    assert 'title: A "Other A" | B "Other B"' in checked and "pixels:" not in checked, checked
    assert "outline:" not in checked and "responses:" not in checked and "console:" not in checked, checked
    motion = ok(s.tool("eval", pair=pair, expression="matchMedia('(prefers-reduced-motion: reduce)').matches"))
    assert motion.count("true") == 2, f"reduced motion after a navigation: {motion}"

    shots = s.request("tools/call", {"name": "screenshot", "arguments": {"pair": pair}})
    assert [c["type"] for c in shots["content"]] == ["text", "image", "text", "image"], shots["content"]

    closed = ok(s.tool("close", pair=pair))
    assert f"closed tab {tab_a}" in closed and f"closed tab {tab_b}" in closed, closed
    failed, text = s.tool("snapshot", pair=pair)
    assert failed and f"pair {pair}" in text, text

    # The report, also after the pair's tabs closed: every compared step, with its images.
    reported = ok(s.tool("compare_report", pair=pair))
    print(reported.splitlines()[1])
    html_path = re.search(r"report: (\S+report\.html)", reported).group(1)
    report_dir = os.path.dirname(html_path)
    with open(os.path.join(report_dir, "report.json")) as f:
        data = json.load(f)
    tools = [step["tool"] for step in data["steps"]]
    assert tools == ["compare_open", "type", "click", "wait_for", "goto", "compare_check"], tools
    first = data["steps"][0]
    for image in (first["image_a"], first["image_b"], first["image_diff"]):
        assert image and os.path.getsize(os.path.join(report_dir, image)) > 0, first
    clicked_step = data["steps"][2]
    assert "only in B: GET /missing.json 500" in "\n".join(clicked_step["differences"]), clicked_step
    with open(html_path) as f:
        page = f.read()
    assert "<b>6</b>steps" in page and 'src="step-001-diff.png"' in page and "<script" not in page, page[:500]
    s.end()
finally:
    server.stop()
print("compare test passed")
