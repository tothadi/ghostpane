#!/usr/bin/env python3
"""Soak test: GhostPane under steady load must not keep growing.

Usage (from the repo root):
    python3 bench/perf/soak.py [--binary PATH] [--duration SECONDS] [--only a,b] [--skip a,b] [--report FILE]

Each scenario starts `ghostpane serve` with a fresh profiles directory, drives a load for --duration seconds (default
90) and samples, every 3 seconds, the browser process's memory (macOS: physical footprint; Linux: RssAnon + RssShmem + VmSwap) and
the whole process tree's resident memory (browser, renderers, GPU and utility helpers). After a warm-up (the first
third, at least 30 s) it measures the browser process's growth two ways: the slope of a line through the samples,
and the median of the last third of them against the median of the first third. Memory that steps up once and
stays (a cache, the allocator) moves one of them, a leak moves both; a scenario fails when both are above
--max-slope MB/min (default 10), or when the browser process goes over --max-peak MB (default 1500). The process
tree's numbers swing with renderers starting and stopping: they are reported, and checked only in runs of 5 minutes
or more (five times the slope). Above 2 GB GhostPane is killed, so a leak can't take the machine down.

Scenarios (the ones that need a display are skipped without one):
  idle      the server without tabs
  animate   a page that repaints every frame, no window
  window    the same page in a shown window (display)
  occluded  the same, with the app hidden behind other windows (macOS: System Events)
  tabs      tabs opened, snapshotted and closed in a loop
  tools     snapshot, screenshot, click, type, eval and network_list in a loop on one page
  polling   a page that fetches a 100 KB JSON every 20 ms (the network store has to stay bounded)
  viewer    the remote viewer connects, takes frames for 10 s and disconnects, in a loop
  record    the animated page with --record on
  sessions  MCP sessions that open a tab and end, in a loop

Short runs (CI: 60–90 s) catch fast leaks like the window's (gigabytes a minute); long runs (--duration 1200 and
more, locally or scheduled) catch slow ones.
"""

from __future__ import annotations

import argparse
import base64
import json
import os
import platform
import re
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

MACOS = platform.system() == "Darwin"
KILL_MB = 2048
SAMPLE_EVERY = 3.0

# --- pages -------------------------------------------------------------------------------------------------------

SPINNER = b"""<!doctype html><html><head><title>spinner</title><style>
.s{width:120px;height:120px;margin:80px;border:12px solid #ddd;border-top-color:#36c;border-radius:50%;
animation:t 1s linear infinite}@keyframes t{to{transform:rotate(360deg)}}</style></head>
<body><div class="s"></div><p>repaints every frame</p></body></html>"""

POLL = b"""<!doctype html><html><head><title>polling</title></head><body><p id="n">0</p><script>
const q = new URLSearchParams(location.search), every = +q.get('every') || 20, size = +q.get('size') || 100000;
let n = 0;
setInterval(() => fetch(`/data.json?n=${n++}&size=${size}`).then(r => r.json())
  .then(d => document.getElementById('n').textContent = d.n), every);
</script></body></html>"""

FORM = b"""<!doctype html><html><head><title>form</title></head><body>
<input id="q" aria-label="Query"><button id="go" onclick="fetch('/data.json?size=2000&n=' + Date.now())
  .then(r => r.json()).then(d => document.getElementById('out').textContent = 'got ' + d.n)">Go</button>
<p id="out">nothing yet</p><ul>""" + b"".join(b"<li>row %d</li>" % i for i in range(50)) + b"</ul></body></html>"


class Pages(BaseHTTPRequestHandler):
    def do_GET(self):
        url = urlparse(self.path)
        if url.path == "/data.json":
            q = parse_qs(url.query)
            size = int(q.get("size", ["1000"])[0])
            body = json.dumps({"n": q.get("n", ["0"])[0], "pad": "x" * size}).encode()
            ctype = "application/json"
        else:
            body = {"/spinner.html": SPINNER, "/poll.html": POLL, "/form.html": FORM}.get(url.path)
            if body is None:
                self.send_error(404)
                return
            ctype = "text/html"
        self.send_response(200)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


# --- memory ------------------------------------------------------------------------------------------------------


def browser_mb(pid: int) -> float | None:
    if MACOS:
        out = subprocess.run(["vmmap", "-summary", str(pid)], capture_output=True, text=True).stdout
        m = re.search(r"Physical footprint:\s+([\d.]+)([KMG])", out)
        return float(m.group(1)) * {"K": 1 / 1024, "M": 1, "G": 1024}[m.group(2)] if m else None
    try:
        status = open(f"/proc/{pid}/status").read()
    except OSError:
        return None
    kb = lambda f: int(re.search(rf"^{f}:\s+(\d+)", status, re.M).group(1)) if re.search(rf"^{f}:", status, re.M) else 0
    # Anonymous and shared memory plus swap, like macOS's footprint: not the pages of libcef.so (1.3 GB) and the other
    # libraries, which RSS counts as more of their code runs, and which the kernel can drop and read back any time.
    return (kb("RssAnon") + kb("RssShmem") + kb("VmSwap")) / 1024


def tree_mb(pid: int) -> float:
    """Resident memory of the process and all its descendants."""
    out = subprocess.run(["ps", "-A", "-o", "pid=,ppid=,rss="], capture_output=True, text=True).stdout
    children, rss = {}, {}
    for line in out.splitlines():
        p, pp, r = (int(x) for x in line.split())
        children.setdefault(pp, []).append(p)
        rss[p] = r
    total, todo = 0, [pid]
    while todo:
        p = todo.pop()
        total += rss.get(p, 0)
        todo.extend(children.get(p, []))
    return total / 1024


def late_growth_per_min(samples: list[tuple[float, float]]) -> float:
    """The median of the last third against the median of the first third, per minute between them."""
    n = len(samples)
    if n < 6:
        return 0.0
    first, last = samples[: n // 3], samples[-(n // 3):]
    med = lambda xs: sorted(v for _, v in xs)[len(xs) // 2]
    minutes = (sum(t for t, _ in last) / len(last) - sum(t for t, _ in first) / len(first)) / 60
    return 0.0 if minutes <= 0 else (med(last) - med(first)) / minutes


def slope_per_min(samples: list[tuple[float, float]]) -> float:
    n = len(samples)
    if n < 3:
        return 0.0
    mt = sum(t for t, _ in samples) / n
    mv = sum(v for _, v in samples) / n
    var = sum((t - mt) ** 2 for t, _ in samples)
    return 0.0 if var == 0 else sum((t - mt) * (v - mv) for t, v in samples) / var * 60


# --- GhostPane ---------------------------------------------------------------------------------------------------


class Server:
    """`ghostpane serve` on a free port with a token and its own profiles."""

    def __init__(self, binary: str, extra: list[str], home: str):
        self.token = secrets.token_hex(16)
        self.profiles = os.path.join(home, "profiles")
        self.proc = subprocess.Popen(
            [binary, "serve", "--listen", "127.0.0.1:0", "--profiles", self.profiles, "--memory-limit", "0", *extra],
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
            env={**os.environ, "GHOSTPANE_TOKEN": self.token},
        )
        self.log: list[str] = []
        for line in self.proc.stderr:
            self.log.append(line)
            if "MCP server at " in line:
                self.url = line.split("MCP server at ")[1].split()[0]
                break
        else:
            raise SystemExit("ghostpane serve didn't start:\n" + "".join(self.log[-20:]))
        self.port = int(self.url.split(":")[2].split("/")[0])
        threading.Thread(target=lambda: [self.log.append(l) for l in self.proc.stderr], daemon=True).start()

    def stop(self):
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=20)
            except subprocess.TimeoutExpired:
                self.proc.kill()


class Session:
    """One MCP client over streamable HTTP."""

    def __init__(self, server: Server):
        self.server, self.id, self.next = server, None, 0
        self.request("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                    "clientInfo": {"name": "soak", "version": "0"}})
        self.post({"jsonrpc": "2.0", "method": "notifications/initialized"})

    def post(self, message, method="POST"):
        headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream",
                   "Authorization": f"Bearer {self.server.token}"}
        if self.id:
            headers.update({"Mcp-Session-Id": self.id, "MCP-Protocol-Version": "2025-06-18"})
        data = json.dumps(message).encode() if message is not None else None
        req = urllib.request.Request(self.server.url, data, headers, method=method)
        with urllib.request.urlopen(req, timeout=120) as resp:
            self.id = self.id or resp.headers.get("Mcp-Session-Id")
            body = resp.read().decode()
        if not message or "id" not in message:
            return None
        for chunk in [body] + [l[5:].strip() for l in body.splitlines() if l.startswith("data:")]:
            try:
                parsed = json.loads(chunk)
            except ValueError:
                continue
            if isinstance(parsed, dict) and parsed.get("id") == message["id"]:
                return parsed
        raise RuntimeError(f"no answer to {message['method']}")

    def request(self, method, params):
        self.next += 1
        answer = self.post({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params})
        if "error" in answer:
            raise RuntimeError(f"{method}: {answer['error']}")
        return answer["result"]

    def tool(self, name, **arguments) -> tuple[bool, str]:
        result = self.request("tools/call", {"name": name, "arguments": arguments})
        return bool(result.get("isError")), "\n".join(c.get("text", "") for c in result["content"])

    def open(self, url) -> int:
        failed, text = self.tool("open", url=url)
        if failed:
            raise RuntimeError(text)
        return int(text.split()[1])

    def end(self):
        try:
            self.post(None, method="DELETE")
        except Exception:
            pass


def viewer_frames(server: Server, seconds: float) -> int:
    """Connects to the viewer's WebSocket, reads for `seconds`, disconnects; returns the bytes received."""
    s = socket.create_connection(("127.0.0.1", server.port), timeout=5)
    key = base64.b64encode(os.urandom(16)).decode()
    s.send(f"GET /view/ws?token={server.token} HTTP/1.1\r\nHost: 127.0.0.1:{server.port}\r\nUpgrade: websocket\r\n"
           f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n".encode())
    got, end = 0, time.time() + seconds
    s.settimeout(1)
    while time.time() < end:
        try:
            chunk = s.recv(65536)
        except socket.timeout:
            continue
        if not chunk:
            break
        got += len(chunk)
    s.close()
    return got


def display_available() -> bool:
    return MACOS or bool(os.environ.get("DISPLAY") or os.environ.get("WAYLAND_DISPLAY"))


def set_app_visible(pid: int, visible: bool) -> bool:
    script = (f'tell application "System Events" to set visible of (first process whose unix id is {pid}) '
              f'to {str(visible).lower()}')
    return subprocess.run(["osascript", "-e", script], capture_output=True).returncode == 0


# --- scenarios ---------------------------------------------------------------------------------------------------


def run_until(deadline, step):
    while time.time() < deadline:
        step()


def sc_idle(ctx, deadline):
    run_until(deadline, lambda: time.sleep(1))


def sc_animate(ctx, deadline):
    ctx.session.open(f"{ctx.pages}/spinner.html")
    run_until(deadline, lambda: time.sleep(1))


def sc_window(ctx, deadline):
    tab = ctx.session.open(f"{ctx.pages}/spinner.html")
    failed, text = ctx.session.tool("show", tab=tab)
    if failed:
        raise Skip(f"show: {text}")
    run_until(deadline, lambda: time.sleep(1))


def sc_occluded(ctx, deadline):
    if not MACOS:
        raise Skip("hiding the app needs macOS")
    tab = ctx.session.open(f"{ctx.pages}/spinner.html")
    ctx.session.tool("show", tab=tab)
    time.sleep(2)
    if not set_app_visible(ctx.server.proc.pid, False):
        raise Skip("System Events may not hide the app (permission)")
    try:
        run_until(deadline, lambda: time.sleep(1))
    finally:
        set_app_visible(ctx.server.proc.pid, True)


def sc_tabs(ctx, deadline):
    window = display_available()

    def step():
        tab = ctx.session.open(f"{ctx.pages}/form.html")
        if window:
            ctx.session.tool("show", tab=tab)
        ctx.session.tool("snapshot", tab=tab)
        ctx.session.tool("close", tab=tab)
        ctx.count += 1
    run_until(deadline, step)


def sc_tools(ctx, deadline):
    tab = ctx.session.open(f"{ctx.pages}/form.html")

    def step():
        _, snap = ctx.session.tool("snapshot", tab=tab)
        refs = dict(re.findall(r'(?:textbox|button) "(\w+)" \[ref=(e\d+)\]', snap))
        if "Query" in refs:
            ctx.session.tool("type", tab=tab, ref=refs["Query"], text="soak")
        if "Go" in refs:
            ctx.session.tool("click", tab=tab, ref=refs["Go"])
        ctx.session.tool("screenshot", tab=tab)
        ctx.session.tool("eval", tab=tab, expression="document.getElementById('out').textContent")
        ctx.session.tool("network_list", tab=tab, limit=5)
        ctx.count += 1
    run_until(deadline, step)


def sc_polling(ctx, deadline):
    ctx.session.open(f"{ctx.pages}/poll.html?every=20&size=100000")
    run_until(deadline, lambda: time.sleep(1))


def sc_viewer(ctx, deadline):
    ctx.session.open(f"{ctx.pages}/spinner.html")

    def step():
        ctx.count += viewer_frames(ctx.server, min(10, max(1, deadline - time.time())))
    run_until(deadline, step)


def sc_record(ctx, deadline):
    ctx.session.open(f"{ctx.pages}/spinner.html")
    run_until(deadline, lambda: time.sleep(1))


def sc_sessions(ctx, deadline):
    def step():
        s = Session(ctx.server)
        s.open(f"{ctx.pages}/form.html")
        s.end()
        ctx.count += 1
    run_until(deadline, step)


class Skip(Exception):
    pass


SCENARIOS = {
    "idle": (sc_idle, []),
    "animate": (sc_animate, []),
    "window": (sc_window, []),
    "occluded": (sc_occluded, []),
    "tabs": (sc_tabs, []),
    "tools": (sc_tools, []),
    "polling": (sc_polling, []),
    "viewer": (sc_viewer, []),
    "record": (sc_record, ["--record", "{home}/recordings"]),
    "sessions": (sc_sessions, []),
}
NEEDS_DISPLAY = {"window", "occluded"}
# Warm-up in seconds where the default (a third of the run, at least 30 s) is too short: the network store fills up
# to its limit first (256 MB of bodies at 5 MB/s).
WARM_UP = {"polling": 110}
NET_MAX_MB = 256


class Context:
    pass


def run_scenario(name, args, pages_url) -> dict:
    fn, extra = SCENARIOS[name]
    home = tempfile.mkdtemp(prefix=f"ghostpane-soak-{name}-")
    extra = [a.replace("{home}", home) for a in extra]
    ctx = Context()
    ctx.pages, ctx.count = pages_url, 0
    result = {"scenario": name, "status": "passed", "samples": []}
    ctx.server = Server(args.binary, extra, home)
    pid = ctx.server.proc.pid
    stop = threading.Event()
    killed = threading.Event()

    def sample():
        start = time.time()
        while not stop.is_set():
            mb = browser_mb(pid)
            if mb is not None:
                result["samples"].append((round(time.time() - start, 1), round(mb, 1), round(tree_mb(pid), 1)))
                if mb > KILL_MB:
                    killed.set()
                    ctx.server.proc.kill()
                    return
            stop.wait(SAMPLE_EVERY)

    sampler = threading.Thread(target=sample, daemon=True)
    try:
        ctx.session = Session(ctx.server)
        sampler.start()
        try:
            fn(ctx, time.time() + args.duration)
        except Skip as e:
            result.update(status="skipped", reason=str(e))
        except Exception as e:
            if not killed.is_set():
                result.update(status="error", reason=f"{type(e).__name__}: {e}")
    finally:
        stop.set()
        sampler.join(timeout=10)
        ctx.server.stop()
        shutil.rmtree(home, ignore_errors=True)

    samples = result["samples"]
    if killed.is_set():
        result.update(status="failed", reason=f"over {KILL_MB} MB: killed")
    if result["status"] in ("skipped", "error") or not samples:
        return result
    warm = max(30.0, args.duration / 3, WARM_UP.get(name, 0))
    steady = [s for s in samples if s[0] >= warm]
    browser = [(t, b) for t, b, _ in steady]
    tree = [(t, tr) for t, _, tr in steady]
    result.update(
        browser_start=samples[0][1], browser_end=samples[-1][1], browser_peak=max(s[1] for s in samples),
        tree_end=samples[-1][2], tree_peak=max(s[2] for s in samples),
        browser_slope=round(slope_per_min(browser), 1), browser_late=round(late_growth_per_min(browser), 1),
        tree_slope=round(slope_per_min(tree), 1), tree_late=round(late_growth_per_min(tree), 1),
        count=ctx.count, steady_from=warm,
    )
    problems = []
    if len(steady) < 6:
        # A run shorter than the warm-up (polling in CI): the peak checks below still apply.
        result["note"] = f"growth not judged: the run ends before the {warm:.0f} s warm-up does"
    elif min(result["browser_slope"], result["browser_late"]) > args.max_slope:
        problems.append(f"browser grows {result['browser_slope']} MB/min (late {result['browser_late']}; "
                        f"max {args.max_slope})")
    if args.duration >= 300 and min(result["tree_slope"], result["tree_late"]) > 5 * args.max_slope:
        problems.append(f"process tree grows {result['tree_slope']} MB/min (late {result['tree_late']}; "
                        f"max {5 * args.max_slope})")
    if result["browser_peak"] > args.max_peak:
        problems.append(f"browser peaked at {result['browser_peak']} MB (max {args.max_peak})")
    if name == "polling" and result["browser_peak"] - result["browser_start"] > NET_MAX_MB + 150:
        problems.append(f"the network store isn't bounded: +{result['browser_peak'] - result['browser_start']:.0f} MB")
    if problems and result["status"] == "passed":
        result.update(status="failed", reason="; ".join(problems))
    return result


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--binary", default="target/bundle/GhostPane.app/Contents/MacOS/ghostpane" if MACOS
                        else shutil.which("ghostpane") or "ghostpane")
    parser.add_argument("--duration", type=float, default=90)
    parser.add_argument("--only", default="")
    parser.add_argument("--skip", default="")
    parser.add_argument("--max-slope", type=float, default=10.0, help="MB/min of the browser process")
    parser.add_argument("--max-peak", type=float, default=1500.0, help="MB of the browser process")
    parser.add_argument("--report", help="write the results (with every sample) as JSON")
    args = parser.parse_args()

    names = [n for n in (args.only.split(",") if args.only else SCENARIOS) if n]
    names = [n for n in names if n not in args.skip.split(",")]
    unknown = [n for n in names if n not in SCENARIOS]
    if unknown:
        parser.error(f"unknown scenarios: {', '.join(unknown)}")

    pages = ThreadingHTTPServer(("127.0.0.1", 0), Pages)
    threading.Thread(target=pages.serve_forever, daemon=True).start()
    pages_url = f"http://127.0.0.1:{pages.server_port}"

    results = []
    for name in names:
        if name in NEEDS_DISPLAY and not display_available():
            results.append({"scenario": name, "status": "skipped", "reason": "no display"})
        else:
            print(f"== {name} ({args.duration:.0f} s)", flush=True)
            results.append(run_scenario(name, args, pages_url))
        r = results[-1]
        if "browser_slope" in r:
            print(f"   {r['status']}: browser {r['browser_start']:.0f} → {r['browser_end']:.0f} MB "
                  f"(peak {r['browser_peak']:.0f}; {r['browser_slope']:+.1f} MB/min, late {r['browser_late']:+.1f}), "
                  f"tree {r['tree_end']:.0f} MB ({r['tree_slope']:+.1f} MB/min), {r['count']} rounds"
                  + (f" — {r['reason']}" if r.get("reason") else "") + (f" ({r['note']})" if r.get("note") else ""),
                  flush=True)
        else:
            print(f"   {r['status']}: {r.get('reason', '')}", flush=True)
    pages.shutdown()

    if args.report:
        with open(args.report, "w") as f:
            json.dump({"duration": args.duration, "system": platform.platform(), "results": results}, f, indent=1)

    print("\n| scenario | status | browser MB (end / peak) | browser MB/min (slope / late) | tree MB/min |")
    print("|---|---|---|---|---|")
    for r in results:
        if "browser_slope" in r:
            print(f"| {r['scenario']} | {r['status']} | {r['browser_end']:.0f} / {r['browser_peak']:.0f} | "
                  f"{r['browser_slope']:+.1f} / {r['browser_late']:+.1f} | {r['tree_slope']:+.1f} |")
        else:
            print(f"| {r['scenario']} | {r['status']} | | | |")
    failed = [r["scenario"] for r in results if r["status"] in ("failed", "error")]
    if failed:
        print(f"\nsoak test failed: {', '.join(failed)}")
        return 1
    print("\nsoak test passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
