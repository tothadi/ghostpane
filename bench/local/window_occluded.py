#!/usr/bin/env python3
"""Window memory test (macOS): a window behind others must not hold on to the page's frames.

Usage (from the repo root, with the local server of bench/local running on 127.0.0.1:8765):
    python3 bench/local/window_occluded.py [path/to/ghostpane]

Opens bench/local/spinner.html (it repaints every frame) in a shown window, hides the app (System Events; the
terminal may ask for permission to control it), and samples the browser process's physical footprint. Before the
fix, every frame's upload stayed staged while the window got no surface (16 MB a frame on Retina, 60 frames a
second): 4 GB within seconds, 42 GB in twelve minutes in real use. It fails when the footprint grows by more than
300 MB, and kills GhostPane at 2 GB so the machine stays usable.
"""

import os
import re
import subprocess
import sys
import tempfile
import time

BINARY = sys.argv[1] if len(sys.argv) > 1 else "target/bundle/GhostPane.app/Contents/MacOS/ghostpane"
PAGE = "http://127.0.0.1:8765/spinner.html"
PROFILES = tempfile.mkdtemp(prefix="ghostpane-occluded-")


def footprint_mb(pid):
    out = subprocess.run(["vmmap", "-summary", str(pid)], capture_output=True, text=True).stdout
    m = re.search(r"Physical footprint:\s+([\d.]+)([KMG])", out)
    if not m:
        return None
    return float(m.group(1)) * {"K": 1 / 1024, "M": 1, "G": 1024}[m.group(2)]


def set_visible(pid, visible):
    script = f'tell application "System Events" to set visible of (first process whose unix id is {pid}) to {str(visible).lower()}'
    result = subprocess.run(["osascript", "-e", script], capture_output=True, text=True)
    if result.returncode != 0:
        raise SystemExit(f"cannot hide the app (allow the terminal to control System Events): {result.stderr.strip()}")


proc = subprocess.Popen([BINARY, "--show", "--profiles", PROFILES], stdin=subprocess.PIPE,
                        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, text=True)
proc.stdin.write(f"goto {PAGE}\nwait-load\n")
proc.stdin.flush()
try:
    time.sleep(4)
    before = footprint_mb(proc.pid)
    print(f"shown: {before:.0f} MB")
    set_visible(proc.pid, False)
    peak = before
    for second in range(2, 21, 2):
        time.sleep(2)
        mb = footprint_mb(proc.pid)
        peak = max(peak, mb)
        print(f"hidden {second:2d} s: {mb:.0f} MB")
        if mb > 2048:
            proc.kill()
            raise SystemExit("over 2 GB: the hidden window keeps the page's frames")
    set_visible(proc.pid, True)
    time.sleep(2)
    print(f"shown again: {footprint_mb(proc.pid):.0f} MB")
    if peak - before > 300:
        raise SystemExit(f"the footprint grew by {peak - before:.0f} MB while the window was hidden")
    proc.stdin.write("quit\n")
    proc.stdin.flush()
    proc.wait(timeout=20)
finally:
    if proc.poll() is None:
        proc.kill()
print("window occluded test passed")
