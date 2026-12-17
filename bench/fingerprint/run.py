#!/usr/bin/env python3
"""Fingerprint of GhostPane against the installed Google Chrome, on macOS or a Linux desktop.

Serves fp.html on 127.0.0.1, opens it in GhostPane (hidden, and with --show also in its window) and in Chrome, each
with a fresh profile (a first visit: high-entropy client hints are remembered per origin), and prints the signals
that differ. With --check it fails when a signal differs that expected.json doesn't list for this OS. A user agent that
differs only because Chrome is one major version ahead passes, with a note: Chrome stable updates every four weeks
and CEF follows it some weeks later (people run the previous version for weeks too); two versions behind fails.

Usage: python3 bench/fingerprint/run.py [--ghostpane PATH] [--chrome PATH] [--show] [--check] [--out DIR]

The reports contain machine details: they go to a temporary directory unless --out names one (keep them out of the
repo).
"""

from __future__ import annotations

import argparse
import json
import platform
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from compare import differences, show  # noqa: E402

SYSTEM = {"Darwin": "macos", "Linux": "linux"}.get(platform.system())

# Signals that carry Chrome's major version ("Chrome/159.0.0.0").
VERSIONED = ("header.user-agent", "nav.appVersion", "nav.userAgent")
MAJOR = re.compile(r"Chrome/(\d+)\.")


def one_version_behind(values: list[str]) -> tuple[int, int] | None:
    """(Chrome's major, GhostPane's) when every GhostPane value equals Chrome's but for a major version one lower."""
    chrome, *ours = values
    m = MAJOR.search(chrome)
    if not m:
        return None
    major = int(m.group(1))
    for value in ours:
        n = MAJOR.search(value)
        if not n or int(n.group(1)) != major - 1 or MAJOR.sub(f"Chrome/{major}.", value) != chrome:
            return None
    return major, major - 1


def default_ghostpane() -> str:
    bundle = Path("target/bundle/GhostPane.app/Contents/MacOS/ghostpane")
    if SYSTEM == "macos" and bundle.exists():
        return str(bundle)
    return shutil.which("ghostpane") or str(bundle)


def default_chrome() -> str | None:
    if SYSTEM == "macos":
        app = Path("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome")
        return str(app) if app.exists() else None
    for name in ("google-chrome-stable", "google-chrome"):
        if path := shutil.which(name):
            return path
    return None


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def wait_for(path: Path, seconds: float) -> bool:
    deadline = time.time() + seconds
    while time.time() < deadline:
        if path.exists():
            return True
        time.sleep(0.5)
    return False


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--ghostpane", default=default_ghostpane())
    parser.add_argument("--chrome", default=default_chrome())
    parser.add_argument("--show", action="store_true", help="also measure GhostPane with its window open")
    parser.add_argument("--check", action="store_true", help="fail on differences expected.json doesn't list")
    parser.add_argument("--out", help="directory for the reports (default: a temporary one)")
    args = parser.parse_args()
    if not SYSTEM:
        print(f"unsupported system {platform.system()}")
        return 2
    if not args.chrome:
        print("Google Chrome not found; pass --chrome PATH")
        return 2

    scratch = Path(tempfile.mkdtemp(prefix="ghostpane-fp-"))
    out = Path(args.out).resolve() if args.out else scratch / "reports"
    port = free_port()
    server = subprocess.Popen([sys.executable, str(HERE / "serve.py"), str(out), str(port)])
    time.sleep(1)
    url = f"http://127.0.0.1:{port}/fp.html?label="
    labels = []
    try:
        # GhostPane: development commands on stdin, a fresh profiles directory per run.
        runs = [("ghostpane-hidden", [])] + ([("ghostpane-shown", ["--show"])] if args.show else [])
        for label, extra in runs:
            commands = f"goto {url}{label}\nwait-load\nwait 5000\nquit\n"
            profiles = scratch / label
            subprocess.run([args.ghostpane, *extra, "--profiles", str(profiles), "--profile", "fp"],
                           input=commands, text=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                           timeout=120)
            if not wait_for(out / f"{label}.json", 10):
                print(f"no report from {label}")
                return 1
            labels.append(label)
        # Chrome: its own fresh profile, quit once the report is in. A mock keychain and a basic password store keep
        # it from asking for the system keychain; neither is visible to pages.
        chrome = subprocess.Popen(
            [args.chrome, f"--user-data-dir={scratch / 'chrome'}", "--no-first-run", "--no-default-browser-check",
             "--use-mock-keychain", "--password-store=basic", f"{url}chrome"],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        got = wait_for(out / "chrome.json", 60)
        chrome.terminate()
        try:
            chrome.wait(timeout=15)
        except subprocess.TimeoutExpired:
            chrome.kill()
        if not got:
            print("no report from Chrome")
            return 1
    finally:
        server.terminate()

    names = ["chrome", *labels]
    reports = [json.loads((out / f"{n}.json").read_text()) for n in names]
    print(f"Chrome: {args.chrome}\nGhostPane: {args.ghostpane}\n")
    diff, same = differences(reports)
    show(names, diff, same)
    shutil.rmtree(scratch, ignore_errors=True)
    if args.out:
        print(f"reports in {out}")
    if not args.check:
        return 0

    expected = json.loads((HERE / "expected.json").read_text())
    allowed = {**expected["common"], **expected.get(SYSTEM, {})}
    lag = {k: one_version_behind(diff[k]) for k in VERSIONED if k in diff}
    behind = {k: v for k, v in lag.items() if v}
    if behind:
        chrome_major, ours = next(iter(behind.values()))
        print(f"\nChrome {chrome_major} is one major version ahead of GhostPane's Chromium {ours}, until CEF follows: "
              f"{', '.join(behind)} differ only in that")
    unexpected = [k for k in diff if k not in allowed and k not in behind]
    matching = [k for k in allowed if k not in diff]
    if matching:
        print(f"\nsame as Chrome now (remove from expected.json?): {', '.join(matching)}")
    if unexpected:
        print(f"\nunexpected differences from Chrome: {', '.join(unexpected)}")
        return 1
    print("\nonly the expected differences from Chrome")
    return 0


if __name__ == "__main__":
    sys.exit(main())
