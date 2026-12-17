# Local smoke test

A page that exercises the M0 spike without touching real sites: typing and Enter in an input, a click that
fetches `data.json`, and a few fingerprint values printed on the page (UA, client-hint brands, `webdriver`,
visibility, focus, screen, WebGL renderer, `window.chrome`, plugins).

```sh
python3 -m http.server 8765 --bind 127.0.0.1 --directory bench/local &
target/bundle/GhostPane.app/Contents/MacOS/ghostpane http://127.0.0.1:8765/ < bench/local/smoke.txt
```

Expected: `event html id=0` for the page, `event json id=1 ... url=http://127.0.0.1:8765/data.json?q=Messi%2010`, and `target/smoke.png` shows
`Messi 10-x` in the input plus `enter trusted=true`, `click trusted=true` and `fetched 2 items`.

Selects: `bench/local/select.txt` opens two native `<select>` dropdowns and picks an option in each with the mouse.
Chromium paints them as popup widgets that GhostPane draws over the page; the second one sticks out past the right
edge of the view and is moved inside it, so the click must be mapped back. Expected: `target/select-open.png` shows
the open list under the first select, and the last line is
`page-data "select s=Chelsea trusted=true | select v=A much longer option label trusted=true"`.

MCP: with the same server running, `python3 bench/local/mcp_smoke.py` starts `ghostpane mcp` and calls every tool
(open, snapshot, type, click, network list and get, eval, page fetch, screenshot, wait, tabs, close). It ends with
`MCP smoke test passed`. With `--http` it starts `ghostpane serve` on a free port with a random token instead, checks
that a request without the token gets 401, and runs the same calls over streamable HTTP.

Passkeys: `python3 bench/local/authenticator.py` serves a page with WebAuthn buttons on `localhost`, turns the
virtual authenticator on for a profile and clicks through registration and sign-in in two tabs (the page checks each
signature with WebCrypto), failed verification, a bad signature, off and on, and removal. It ends with
`authenticator: ok`.

Tab sizes: `python3 bench/local/viewport.py [--window]` opens a page with a media query at 390x844, resizes it and
back to the default, checks the screenshot's size, refused sizes, and a pair at a chosen size. With `--window` it also
shows the window (a chosen size is kept, the default fits the window again). It ends with `viewport: ok`.

Remote viewer: `python3 bench/local/viewer_handoff.py` runs `ghostpane serve` with a webhook, lets an agent call
`handoff`, and plays the user through the viewer's WebSocket (click into the field, type, hand back). It checks the
handoff's result, the typed text and the notification body, and ends with `viewer handoff test passed`. Run it on a
machine without a display (Linux, `DISPLAY` unset) for the viewer-only path; with a display the window opens too.

Domain rules: `python3 bench/local/domain_rules.py` uses `localhost` as a second domain next to `127.0.0.1`. It checks
a denied domain (blocked, the agent told why), approval of a new domain through the viewer (the agent told it waits,
the webhook notified, "Always" written to the rules file, the page loading afterwards) and the request log's verdicts.
It ends with `domain rules test passed`; run it headless.

Window and last tab (macOS, with a display): `python3 bench/local/window_last_tab.py` shows a tab, closes it (the
window follows the other tab) and the last one (the window closes), then opens it again and presses its close button
through System Events. Windows are counted through System Events, not on the screen. It ends with
`window last tab: ok`.

Window memory (macOS, with a display): `python3 bench/local/window_occluded.py` opens `spinner.html` (it repaints
every frame) in a shown window, hides the app through System Events (the terminal may ask for permission to control
it) and samples GhostPane's physical footprint for 20 seconds. A window behind others gets no surface to draw into;
frames uploaded for it anyway stayed in memory (4 GB within seconds). It ends with `window occluded test passed`, and
kills GhostPane at 2 GB.
