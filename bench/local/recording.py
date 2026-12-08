#!/usr/bin/env python3
"""Recording test: `--record` writes the agent's steps, the frames and the agent's marks, and the viewer serves them.

Usage (from the repo root, with the local server of bench/local running on 127.0.0.1:8765):
    python3 bench/local/recording.py [path/to/ghostpane]

Starts `ghostpane serve --record DIR`, lets an MCP session type into the page's field and click its button, then
checks the recording:
  - actions.jsonl has the steps, frames/ the page;
  - marks.jsonl has the pointer's path (samples close together, not a jump), the click where the button is and the
    target box around it;
  - the viewer's index.json has the marks, and the replay page has its overlay and the video export.
"""

import json
import os
import re
import shutil
import sys
import tempfile
import time
import urllib.request

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "perf"))
from soak import Server, Session  # noqa: E402

BINARY = sys.argv[1] if len(sys.argv) > 1 else "target/bundle/GhostPane.app/Contents/MacOS/ghostpane"
HOME = tempfile.mkdtemp(prefix="ghostpane-recording-")
RECORD = os.path.join(HOME, "recordings")

server = Server(BINARY, ["--record", RECORD], HOME)
try:
    s = Session(server)
    tab = s.open("http://127.0.0.1:8765/")
    _, snap = s.tool("snapshot", tab=tab, reason="Read the page")
    field = re.search(r'textbox[^\n\[]*\[ref=(e\d+)\]', snap).group(1)
    button = re.search(r'button "Load data" \[ref=(e\d+)\]', snap).group(1)
    s.tool("type", tab=tab, ref=field, text="Messi 10", reason="Type a query")
    failed, text = s.tool("click", tab=tab, ref=button, reason="Load the data")
    assert not failed, text
    time.sleep(1.5)  # the recorder writes the last steps and frames
    name = os.listdir(RECORD)[0]
    with urllib.request.urlopen(f"http://127.0.0.1:{server.port}/recordings/{name}/index.json?token={server.token}") as r:
        index = json.load(r)
    with urllib.request.urlopen(f"http://127.0.0.1:{server.port}/recordings/{name}?token={server.token}") as r:
        replay = r.read().decode()
    s.end()
finally:
    server.stop()

rec = os.path.join(RECORD, name)
actions = [json.loads(l) for l in open(os.path.join(rec, "actions.jsonl"))]
marks = [json.loads(l) for l in open(os.path.join(rec, "marks.jsonl"))]
frames = os.listdir(os.path.join(rec, "frames"))
print(f"{len(actions)} steps, {len(frames)} frames, {len(marks)} marks")
assert [a["tool"] for a in actions][-2:] == ["type", "click"], actions
assert frames, "no frames"

pointer = [m for m in marks if m.get("pointer")]
clicks = [m["click"] for m in marks if "click" in m]
targets = [m["target"] for m in marks if "target" in m]
assert len(pointer) >= 10, f"the pointer's path has {len(pointer)} samples"
# The path before the click: samples a frame or two apart, not one jump (the recorder doesn't wait for frames).
click_t = next(m["t"] for m in marks if "click" in m and m["click"] == clicks[-1])
path = [m for m in pointer if click_t - 1000 <= m["t"] <= click_t]
gaps = [b["t"] - a["t"] for a, b in zip(path, path[1:])]
assert path and max(gaps, default=0) < 100, f"pointer samples before the click: {[m['t'] for m in path]}"
x, y, w, h = targets[-1]
cx, cy = clicks[-1]
assert x <= cx <= x + w and y <= cy <= y + h, f"click {clicks[-1]} outside the target {targets[-1]}"
print(f"pointer path of {len(path)} samples (max gap {max(gaps, default=0)} ms), click {clicks[-1]} in {targets[-1]}")

assert index.get("marks") and len(index["marks"]) == len(marks), "index.json without the marks"
assert 'id="overlay"' in replay and 'id="export"' in replay, "the replay page has no overlay or export"
shutil.rmtree(HOME, ignore_errors=True)
print("recording test passed")
