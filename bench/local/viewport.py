#!/usr/bin/env python3
"""Tab size test: a viewport per tab, e.g. a phone's width for a responsive layout.

Usage (from the repo root):
    python3 bench/local/viewport.py [--window] [path/to/ghostpane]

Serves a page that says "narrow" below 600 CSS pixels (a media query) and starts `ghostpane serve`. Checks over MCP:
  - `open` with `size` gives the tab that viewport: innerWidth, the media query and the screenshot agree, and the
    virtual Chrome window around it follows (outerWidth);
  - `resize` changes it and reports what the page says; without `size` it goes back to the server's size;
  - sizes out of range or malformed are refused;
  - `compare_open` with `size` sizes both pages, `resize` on the pair resizes both, and not one side alone.
With `--window` (macOS or a Linux desktop) it also shows the window: a tab with a chosen size keeps it (the window
shows it scaled), and after `resize` without `size` the viewport follows the window again.
"""

import base64
import os
import re
import struct
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "perf"))
from soak import Server, Session  # noqa: E402

args = [a for a in sys.argv[1:] if a != "--window"]
WINDOW = "--window" in sys.argv
BINARY = args[0] if args else "target/bundle/GhostPane.app/Contents/MacOS/ghostpane"

PAGE = """<!doctype html><title>Layout</title>
<style>.narrow { display: none } @media (max-width: 600px) { .narrow { display: block } .wide { display: none } }</style>
<p class="narrow">narrow layout</p><p class="wide">wide layout</p>"""


def serve() -> int:
    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            body = PAGE.encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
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


def fails(result, why):
    failed, text = result
    assert failed and why in text, text
    return text


url = f"http://127.0.0.1:{serve()}/"
server = Server(BINARY, [], tempfile.mkdtemp(prefix="ghostpane-viewport-"))
try:
    s = Session(server)

    def page(tab):
        return ok(s.tool("eval", tab=tab, expression="[innerWidth, innerHeight, outerWidth, document.body.innerText.trim()]"))

    tab = int(ok(s.tool("open", url=url, size="390x844", reason="Phone width")).split()[1])
    seen = page(tab)
    assert '[390,844,390,"narrow layout"]' in seen, seen
    def screenshot(tab):
        # Right after a page loads, its first frame may still be on the way.
        for _ in range(20):
            result = s.request("tools/call", {"name": "screenshot", "arguments": {"tab": tab}})
            images = [c["data"] for c in result["content"] if c.get("type") == "image"]
            if images:
                return base64.b64decode(images[0])
            assert "no frame painted yet" in str(result), result
            time.sleep(0.2)
        raise AssertionError("no frame")

    png = screenshot(tab)
    assert struct.unpack(">II", png[16:24]) == (390, 844), struct.unpack(">II", png[16:24])
    print("open at 390x844: narrow layout, screenshot 390x844")

    resized = ok(s.tool("resize", tab=tab, size="1024x768", reason="Tablet landscape"))
    assert "viewport 1024×768; the page reports innerWidth × innerHeight = [1024,768]" in resized, resized
    assert '"wide layout"' in page(tab)
    # `resize` returns once a frame of the new size is there: a screenshot right after shows it.
    png = screenshot(tab)
    assert struct.unpack(">II", png[16:24]) == (1024, 768), struct.unpack(">II", png[16:24])
    back = ok(s.tool("resize", tab=tab))
    assert "viewport 1280×800" in back and "[1280,800]" in back, back
    print("resize: 1024x768, then back to the server's 1280x800")

    fails(s.tool("resize", tab=tab, size="100x100"), "out of range")
    fails(s.tool("resize", tab=tab, size="wide"), "WIDTHxHEIGHT")
    fails(s.tool("open", url=url, size="5000x800"), "out of range")

    if WINDOW:
        ok(s.tool("resize", tab=tab, size="390x844"))
        ok(s.tool("show", tab=tab))
        time.sleep(1.5)
        # The window doesn't fit a chosen size to itself.
        assert "[390,844," in page(tab), page(tab)
        ok(s.tool("resize", tab=tab))
        time.sleep(1.5)
        fitted = page(tab)
        assert "[1280,800," not in fitted and "[390,844," not in fitted, fitted
        print("window: kept 390x844, then fitted the viewport to itself:", fitted.split("\n")[1] if "\n" in fitted else fitted)
        ok(s.tool("hide"))
    ok(s.tool("close", tab=tab))

    opened = ok(s.tool("compare_open", url_a=url, url_b=url, size="390x844"))
    pair = int(re.search(r"pair (\d+)", opened).group(1))
    both = ok(s.tool("eval", pair=pair, expression="[innerWidth, innerHeight]"))
    assert both.count("[390,844]") == 2, both
    resized = ok(s.tool("resize", pair=pair, size="768x1024"))
    assert resized.count("= [768,1024]") == 2, resized
    fails(s.tool("resize", pair=pair, side="a", size="390x844"), "keep one size")
    ok(s.tool("close", pair=pair))
    print("pair: both pages at 390x844, then 768x1024")
    s.end()
    print("viewport: ok")
finally:
    server.stop()
