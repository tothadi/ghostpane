#!/usr/bin/env python3
"""Window test (macOS): the window closes with its last tab, and its close button closes it.

Usage (from the repo root, on a Mac with a display):
    python3 bench/local/window_last_tab.py [path/to/ghostpane]

Starts `ghostpane serve`, opens two tabs and shows the first. Closing it, the window follows the other tab; closing
that one too, the window closes (before the fix an empty window without tabs stayed). `show` opens it again, and its
close button (pressed through System Events; the terminal may ask for permission to control it) closes it and leaves
the agent in control. Windows are counted through System Events, never by looking at the screen.
"""

import os
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "perf"))
from soak import Server, Session  # noqa: E402

BINARY = sys.argv[1] if len(sys.argv) > 1 else "target/bundle/GhostPane.app/Contents/MacOS/ghostpane"


def ok(result):
    failed, text = result
    assert not failed, text
    return text


server = Server(BINARY, [], tempfile.mkdtemp(prefix="ghostpane-last-tab-"))


def system_events(command):
    script = f'tell application "System Events" to tell (first process whose unix id is {server.proc.pid}) to {command}'
    result = subprocess.run(["osascript", "-e", script], capture_output=True, text=True)
    if result.returncode != 0:
        raise SystemExit(f"System Events: {result.stderr.strip()} (allow the terminal to control System Events)")
    return result.stdout.strip()


def windows(expected, timeout=3.0):
    """The window titles, once there are `expected` of them (or the timeout passed)."""
    deadline = time.time() + timeout
    while True:
        titles = [t for t in system_events("get title of every window").split(", ") if t]
        if len(titles) == expected or time.time() > deadline:
            return titles
        time.sleep(0.2)


try:
    s = Session(server)
    first = int(ok(s.tool("open", url="data:text/html,<title>First</title>")).split()[1])
    second = int(ok(s.tool("open", url="data:text/html,<title>Second</title>")).split()[1])
    ok(s.tool("show", tab=first))
    assert windows(1) == ["First – GhostPane"], windows(1)

    ok(s.tool("close", tab=first))
    time.sleep(0.5)
    assert windows(1) == ["Second – GhostPane"], windows(1)
    ok(s.tool("close", tab=second))
    assert windows(0) == [], "the window stayed after its last tab closed"
    print("the window followed the other tab, then closed with the last one")

    third = int(ok(s.tool("open", url="data:text/html,<title>Third</title><button>Go</button>")).split()[1])
    ok(s.tool("show", tab=third))
    assert windows(1) == ["Third – GhostPane"], windows(1)
    system_events('click (first button of window 1 whose subrole is "AXCloseButton")')
    assert windows(0) == [], "the close button didn't close the window"
    # The agent keeps control: an action runs at once.
    ok(s.tool("press", tab=third, key="tab"))
    print("the close button closed it, and the agent kept control")
    s.end()
    print("window last tab: ok")
finally:
    server.stop()
