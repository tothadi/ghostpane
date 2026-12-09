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
  - `goto` with a path stays on each page's origin and reports the titles that differ; `close` closes both.
"""

import json
import os
import re
import sys
import tempfile
import threading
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
  .then(d => out.textContent = 'Loaded ' + d.n)">Load data</button>
<div id="out"></div>
{extra}
<p><a href="/other">Other</a></p>
</main>"""

VERSIONS = {
    "A": {"docs": "Docs", "extra": "<p>Beta</p>"},
    "B": {"docs": "Documentation", "extra": "<button>Export</button>"},
}


def serve(version: str) -> int:
    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            if self.path.startswith("/data.json"):
                body, kind = json.dumps({"n": 3}).encode(), "application/json"
            elif self.path == "/other":
                body, kind = f"<!doctype html><title>Other {version}</title><p>Other page".encode(), "text/html"
            else:
                body, kind = PAGE.replace("{docs}", VERSIONS[version]["docs"]).replace(
                    "{extra}", VERSIONS[version]["extra"]).encode(), "text/html"
            self.send_response(200)
            self.send_header("Content-Type", kind)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *args):
            pass

    httpd = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=httpd.serve_forever, daemon=True).start()
    return httpd.server_address[1]


def ok(result):
    failed, text = result
    assert not failed, text
    return text


port_a, port_b = serve("A"), serve("B")
server = Server(BINARY, [], tempfile.mkdtemp(prefix="ghostpane-compare-"))
try:
    s = Session(server)
    opened = ok(s.tool("compare_open", url_a=f"http://127.0.0.1:{port_a}/", url_b=f"http://127.0.0.1:{port_b}/",
                       reason="Open both builds"))
    pair = int(re.search(r"pair (\d+): page A is tab (\d+), page B is tab (\d+)", opened).group(1))
    tab_a, tab_b = map(int, re.search(r"page A is tab (\d+), page B is tab (\d+)", opened).groups())
    assert "== page A" in opened and "== page B" in opened and "same URL path and title" in opened, opened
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
    loaded = ok(s.tool("wait_for", pair=pair, text="Loaded 3"))
    assert loaded.count("found") == 2, loaded

    # The same seed and the same layout: the same mouse path in both pages. Chromium coalesces mouse moves per
    # frame, so each page sees most of the points, not always the same ones; separate seeds would share almost none.
    moves = ok(s.tool("eval", pair=pair, expression="document.body.dataset.moves"))
    paths = [p.rstrip(";").split(";") for p in re.findall(r'"([0-9,;]+)"', moves)]
    assert len(paths) == 2 and min(map(len, paths)) > 10, moves
    shared = len(set(paths[0]) & set(paths[1])) / min(map(len, paths))
    assert paths[0][-1] == paths[1][-1] and shared >= 0.8, moves
    print(f"same mouse path in both pages: {len(paths[0])} and {len(paths[1])} moves, {shared:.0%} shared")

    failed, text = s.tool("click", pair=pair, ref=beta)
    assert failed and "only in page A" in text and 'side "a"' in text, text
    ok(s.tool("click", pair=pair, side="a", ref=beta, reason="Click the text only A has"))

    ok(s.tool("snapshot", tab=tab_a))
    failed, text = s.tool("click", pair=pair, ref=load)
    assert failed and "take a snapshot of the pair" in text, text

    went = ok(s.tool("goto", pair=pair, url="/other", reason="Go to the other page"))
    assert f"127.0.0.1:{port_a}/other" in went and f"127.0.0.1:{port_b}/other" in went, went
    assert 'title: A "Other A" | B "Other B"' in went, went
    motion = ok(s.tool("eval", pair=pair, expression="matchMedia('(prefers-reduced-motion: reduce)').matches"))
    assert motion.count("true") == 2, f"reduced motion after a navigation: {motion}"

    shots = s.request("tools/call", {"name": "screenshot", "arguments": {"pair": pair}})
    assert [c["type"] for c in shots["content"]] == ["text", "image", "text", "image"], shots["content"]

    closed = ok(s.tool("close", pair=pair))
    assert f"closed tab {tab_a}" in closed and f"closed tab {tab_b}" in closed, closed
    failed, text = s.tool("snapshot", pair=pair)
    assert failed and f"pair {pair}" in text, text
    s.end()
finally:
    server.stop()
print("compare test passed")
