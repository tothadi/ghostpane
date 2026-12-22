<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/mark-dark.svg">
    <img src="assets/brand/mark-light.svg" alt="" width="96">
  </picture>
</p>

# GhostPane

**A web browser built for AI agents.** GhostPane is a standalone browser whose primary user is an agent, not a person.
It doesn't remote-control an installed Chrome. It's its own application, written in Rust on top of the Chromium engine
(via [CEF](https://bitbucket.org/chromiumembedded/cef)). By default it runs without a window. When you want to see
what the agent is doing, you open a pane and watch live: which pages it opens, where it clicks, what it types and why.
You can take over at any moment and hand control back.

> **Status: 0.4, early.** Runs on macOS (Apple Silicon) and Linux (x86_64, also without a display server) and
> installs through Homebrew, a `.deb` or a tarball. See [Features](#features) for what it does today and the
> [Roadmap](#roadmap) for what comes next. [examples/sofascore](examples/sofascore/) shows an agent run end to end,
> [examples/compare](examples/compare/) an agent comparing two builds after an upgrade.

## Why

Agents that browse today either fetch raw HTML or drive a regular browser through an automation protocol.

- **Plain fetching** fails on modern sites. Single-page apps render their content with JavaScript, and many sites
  sit behind bot protection that rejects anything but a real browser.
- **Driving a regular browser** works better, but the browser was built for humans. Automation is bolted on through a
  debugging port, leaves fingerprints that bot protection looks for, and needs a restart to switch between headless
  and visible mode.

GhostPane starts from the other end: a browser designed around an agent API, with live view and human takeover built
in.

## Features

- **An agent API over MCP.** Compact page snapshots with references to elements and visible text, actions that
  report what changed (URL, title, new network responses), the page's own JSON responses in a queryable store,
  fetches from inside the page, scripts in an isolated world, and waits on text or responses. Every action carries
  a short reason the user can read. MCP runs over stdio for local agents and over HTTP for remote ones.
- **A real browser that behaves like a person.** Chromium through CEF, trusted mouse and keyboard input with
  human-like paths and timing, persistent profiles, and a fingerprint measured against installed Chrome. JavaScript-heavy
  sites and most bot-protected sites in [the benchmark](bench/README.md) load like they do in Chrome. When a site
  insists on a human check, GhostPane hands over to the user instead of trying to defeat it.
- **Headless by default, visible on demand.** Pages always render off-screen. A window opens and closes on running
  sessions without restarting or resetting them.
- **Live view and takeover.** The native window, or a remote viewer in any browser for headless servers, shows the
  page with the agent's pointer, clicks, target and a timeline of its steps. The user can take over at any moment
  and hand back; `handoff` asks them for a step (a login, a CAPTCHA) and waits, with webhook notifications.
- **Recording and replay.** Runs can be recorded and replayed with the agent's marks, and exported as video.
- **Domain rules.** Allow and deny lists, approval for new domains, and a request log.
- **A shared local service.** One browser in the background (launchd or systemd) that all agents share, each with its
  own tabs and an idle timeout, and a memory guard for long runs.
- **Compare mode.** Two builds of a UI as a pair: the same actions in both at once, the differences after every step
  (pixels, outline, responses, console), a report, and both pages side by side in the window and the viewer.
- **Passkeys and screen sizes.** A virtual WebAuthn authenticator per profile for testing passkey flows, and a
  viewport size per tab, e.g. a phone's width.
- **A Claude Code plugin.** It connects Claude to the service and adds a usage skill and two agents: one that browses
  on a cheaper model, one that checks a UI against the project's design rules.

## Background: what gets through bot protection

A test on 2026-11-10 against six sites that answer plain fetches with 403 or 503 (TME, manuals.plus, Amazon, Allegro,
eBay, money.hu):

| Setup | Passed |
|---|---|
| `curl` | 0/6 |
| Obscura (a Rust headless browser, stealth build) | 1/6 |
| Installed Chrome over raw CDP, own profile, **visible window, macOS** | **6/6**, 6–9 s per page |
| The same in Chrome's headless mode (macOS and Linux, user agent fixed) | 2–3/6 depending on OS; Cloudflare Turnstile failed everywhere |

Two conclusions shaped GhostPane:

1. **A real Chromium engine is required.** Modern sites need the whole web platform (DOM, hundreds of Web APIs, CSS
   layout, rendering), and bot protection fingerprints exactly the details a new engine gets wrong: TLS and HTTP/2
   fingerprints, JavaScript engine quirks, canvas and WebGL output. That's why GhostPane doesn't write its own engine.
   Agent browsers on the market (Atlas, Comet, Browserbase) are Chromium-based too.
2. **Chrome's headless mode is what gets caught.** GhostPane uses CEF's off-screen rendering instead: a normal browser
   that paints into a buffer GhostPane controls, so most headless tells should disappear. The first milestone tests
   this.

## How it works

```mermaid
flowchart LR
    agent["Agent<br>MCP over stdio or HTTP"]
    user["User's browser"]

    subgraph gp["GhostPane: Rust, browser process"]
        api["Agent API"] --> sessions["Sessions and tabs"] --> host["CEF browser host<br>off-screen rendering"]
        sessions -- "agent actions" --> input["Input<br>host mouse and keyboard events"]
        input -- trusted events --> host
        host -- frames --> window["Window<br>winit + wgpu: page, overlay, panels"]
        host -- frames --> viewer["Remote viewer<br>axum, WebSocket"]
        host -- frames --> recording["Recording"]
        host -- "request and response handlers" --> netstore["Network store"]
        host -- "in-process DevTools calls,<br>isolated-world script" --> snapshot["Snapshot with references"]
        window -. takeover .-> input
        viewer -. takeover .-> input
    end

    agent --> api
    viewer <--> user
    host --- cef["CEF subprocesses<br>renderer, GPU, network, utility"]
```

**Rendering.** Every page renders off-screen, always. Headless means no window is created; *show* opens a native
window that presents the same frames, *hide* closes it. The overlay (agent cursor, click ripple, target box) is drawn
by GhostPane on top of the page, never injected into the page.

**Input.** Agent actions go through the same input pipeline as a real user's, so pages see trusted events. On
protected sites, input is human-like: mouse paths with timing, per-key typing delays. During takeover the user's input
travels the same way and the agent pauses.

**Getting data out**, in order of preference:

1. **Network store.** SPAs load their data as JSON. GhostPane records the page's own responses and lets the agent query
   them by URL pattern and JSON path.
2. **In-page fetch.** A `fetch()` from the page's origin, with the browser's cookies and network fingerprint, to call a
   site's JSON API directly once the page has loaded.
3. **Snapshot and DOM extraction.** A compact text outline of the rendered page, with references the agent can click
   or read.
4. **Screenshots** for vision models, as the last resort.

Helpers: wait for text, a selector, network idle or a matching response; scroll until no new content; dismiss common
consent dialogs; capture downloads.

**Looking like Chrome.** CEF is Chromium, but not branded Google Chrome, and the differences are fingerprinting
signals: client-hint brands, missing proprietary codecs in prebuilt CEF, the `window.chrome` object, a software WebGL
renderer on machines without a GPU. The benchmark measures which ones matter and GhostPane fixes those; the network
fingerprint already matches Chrome of the same version.

Two of these, the brands and the codecs, need a custom CEF build, and they go together: a browser that says
"Google Chrome" but can't play H.264 doesn't exist, so it stands out more than an honest Chromium. GhostPane therefore
comes in two variants:

- **Standard** (released binaries): prebuilt CEF, reports itself as Chromium, no H.264, AAC or HEVC.
- **Codecs build** (build it yourself): a CEF built with proprietary codecs plus GhostPane's patches, so it reports
  Google Chrome like the real thing. Not released as a binary because of codec patent licensing.

**Agent interface.** MCP tools, roughly: `open`, `snapshot`, `click`, `type`, `press`, `select`, `scroll`, `wait_for`,
`extract`, `network_list`, `network_get`, `page_fetch`, `screenshot`, `eval`, `tabs`, `show`, `hide`, `handoff`,
`close`. Every action takes an optional `reason`, shown in the live view's timeline.

## Usage

Install a release (see [Releases](#releases-m4)) or build from source (see [Building](#building)), start the
background service and connect your agent to it. In Claude Code, the GhostPane plugin does that and adds a skill
that teaches Claude to use the browser well (snapshots and references, the page's own JSON responses, handoff for
CAPTCHAs and logins). It also has two agents that browse in a context of their own and report only the result:
`browse` on Haiku (reading a site, getting data out, a simple form, a login or CAPTCHA handoff) and `ui-check` on
Sonnet (judging a screen against the project's design rules and UI skills such as unslop):

```sh
ghostpane service install
```

```text
/plugin install ghostpane --marketplace tothadi/ghostpane
```

Other MCP clients run `ghostpane mcp --shared` over stdio, e.g. `claude mcp add ghostpane -- ghostpane mcp --shared`.
A build from source can have a browser of its own for one project:

```sh
claude mcp add --scope local ghostpane -- \
  "$PWD/target/bundle/GhostPane.app/Contents/MacOS/ghostpane" mcp --profiles "$PWD/profiles"
```

The plugin (`plugins/ghostpane`, listed by `.claude-plugin/marketplace.json`) comes from the repository's default
branch, `development`, so it can be ahead of the latest release; it needs a GhostPane with `ghostpane mcp --shared`.

`ghostpane service install` runs `ghostpane serve` as your user in the background: a launchd agent on macOS, a
systemd user unit on Linux, started at login and restarted when it fails. Every agent (Claude Code sessions, other
MCP clients) then shares one browser with its logins: `ghostpane mcp --shared` connects an agent's stdio to the
service, without starting a browser of its own, and each agent still has its own tabs. The service listens on
`127.0.0.1:7777` (`--listen ADDR`; other `serve` options such as `--approve-new` are passed on) with a token in its
data directory: `~/Library/Application Support/GhostPane` on macOS, `~/.local/share/ghostpane` on Linux (or
`$GHOSTPANE_HOME`), next to the profiles. `ghostpane service status` shows whether it runs, `ghostpane view` opens
its viewer, `ghostpane service uninstall` removes it and keeps the data. When a package upgrade replaces the binary,
the service restarts on the new one; agents connected through `mcp --shared` get a new session (their open tabs are
gone). A memory guard keeps a leak from taking the machine down: above `--memory-limit` (by default 40% of the
machine's memory, between 2 and 8 GB) GhostPane's browser process exits and the service restarts it; above two thirds
of it the window closes and the webhook gets a `memory` event. Without the service, `mcp --shared` runs a browser of its own on the service's profiles. On a Linux server
without a desktop, `loginctl enable-linger` keeps the service running without a login session. The log is in
`~/Library/Logs/GhostPane/service.log` on macOS. On Linux it is in the journal:
`journalctl --user USER_UNIT=ghostpane.service + _SYSTEMD_USER_UNIT=ghostpane.service + SYSLOG_IDENTIFIER=ghostpane`.
`-u ghostpane` alone misses most of it, because Chromium moves the browser process into a systemd scope of its own.

`ghostpane mcp [--show] [--profile NAME] [--profiles DIR]` serves the tools over stdio: `open`, `goto`, `snapshot`,
`click`, `type`, `press`, `scroll`, `wait_for`, `network_list`, `network_get`, `page_fetch`, `eval`, `screenshot`,
`tabs`, `close`, `show`, `hide`, `handoff`, `compare_open`, `authenticator`, `passkeys`, `resize`. Profiles (cookies, storage) persist in the profiles directory; one GhostPane process
per directory. `snapshot` takes `find` to return only the matching lines of a large page (with their ancestors
and contents; `a|b` finds either), and references stay those of the whole outline.

**Compare mode** ([example](examples/compare/)) drives two versions of a UI side by side, e.g. the build before and after a
dependency upgrade, or a page before and after a migration to another framework. `compare_open(url_a, url_b)` opens
page A and page B as a pair: two tabs with the same viewport, the same random seed for the human-like input (the same
mouse paths and timing) and `prefers-reduced-motion: reduce` (`reduce_motion`, on by default), so animations don't
make them differ. `goto`, `snapshot`, `click`, `type`, `press`, `scroll`, `wait_for`, `screenshot`, `eval` and `close`
take `pair` instead of `tab` and run in both pages at once; `side: "a"` or `"b"` runs in one. A pair's `snapshot`
pairs the two outlines (a patience diff of their accessibility trees, so different markup for the same UI still
pairs up): a line both pages have is shown once, `~` marks an element whose name, value or state differs, and
`[A only]` and `[B only]` what one page lacks. One reference then means the element in each page; an element only
one page has needs `side`. A path given to `goto` on a pair stays on each page's origin (two dev servers on two
ports). After every step on a pair, GhostPane compares the pages and the result lists what differs:

- the URL's path and query, and the title;
- the pixels of the viewport, once neither page has painted for 300 ms: a colour difference counts above a
  threshold in YIQ space, anti-aliasing doesn't (the method of pixelmatch, in GhostPane's own code), changed pixels
  are grouped into regions, and `mask` selectors given to `compare_open` (a clock, an ad) and a focused field's
  blinking caret are left out;
- the outline, paired like a pair's snapshot (the agent's references stay as they are);
- the step's responses (requests only one page made, and statuses that differ) and the console errors and warnings
  only one page logged (read in the browser process, which the page can't see).

In the window (`show` on a tab of the pair) and in the remote viewer, page A and page B stand side by side, each scaled to fit, with the
agent's pointer on both. The regions where the last step's pixels differed are framed in red (the "Differences"
switch), the top bar says whether A and B differ, and the timeline marks each step that left them different. The
user can take over either page: the mouse acts on the page it is over, keys go to the page clicked last.
`compare_check` compares the pages without acting. `compare_report` writes the pair's report, also after `close`:
a `report.html` that opens from disk (no scripts, nothing from elsewhere) and a `report.json`, next to each step's
screenshots of page A and B (JPEG) and an image of the differing pixels with their regions framed (PNG). The images
are written as the steps happen. Reports go into the recording (`compare/` in the run's directory) with `--record`,
else into `compare-reports/` beside the profiles directory (the service's data directory), where GhostPane keeps the
newest 50. A report keeps a pair's first 500 steps. Both builds should read the same data (the same backend or
fixtures), or every difference is about the data. GhostPane can't freeze a page's clock or random values (that would
mean touching the page's main world): mask such elements.

**Tab sizes.** `open` and `compare_open` take a `size` (`"390x844"`, CSS pixels), and `resize` changes a tab's or a
pair's viewport, e.g. to check a responsive layout at a phone's width; without `size` it goes back to the server's
size (`--size`, 1280×800 by default). Only the size changes, like a person narrowing the browser window: the page
still sees desktop Chrome (its user agent, a mouse, no touch), and the virtual Chrome window around the viewport
follows it. Device emulation would be page-visible and wouldn't match the rest of the fingerprint. A tab whose size
the agent chose keeps it in the window, which shows the page scaled down under its size, like a pair's pages; other
tabs fit their viewport to the window. `resize` returns once the page reports the new size and a frame of that size
is painted, so a screenshot right after shows it. Sizes go from 200×200 to 3840×2160.

**Passkeys.** `authenticator` gives a profile a virtual WebAuthn authenticator, so an agent can test a site's passkey
sign-up, sign-in and confirmation steps without a person. It is Chromium's own virtual authenticator, driven through
in-process DevTools calls like the snapshots, and it stays off until an agent turns it on: the page can tell it is
there (`isUserVerifyingPlatformAuthenticatorAvailable()` answers true with the default internal transport). Chromium
gives each tab its own and forgets its passkeys with the tab; GhostPane keeps them per profile for as long as it runs
(in memory, never on disk): every open and new tab of the profile gets an authenticator with the profile's passkeys,
a passkey a page creates in one tab is added to the others, and a sign-in updates the sign count everywhere (servers
reject a count that doesn't go up). A new tab of such a profile loads its page once its authenticator is ready. The
settings make it fail on purpose: the user fails verification (`user_verified: false`), never confirms presence
(`presence: false`), or the authenticator signs wrongly or unsets the UV or UP flag (`fail`). Action results report
what it did ("passkey created", "passkey used"); `passkeys` lists the profile's passkeys without their private keys
and removes them. Without an authenticator a page's passkey request hangs: Chromium would ask in a dialog of its own,
and an off-screen browser has none.

Tabs belong to the agent (MCP client or HTTP session) that opened them: `tabs` lists only the agent's own, another
agent's tab can't be used, and `network_list` and `network_get` show only the responses of its own tabs. Tabs close
when their agent disconnects, and after 15 minutes without use (`--tab-idle-timeout MIN`, 0 for never), so a forgotten
tab doesn't hold memory. Nothing times out while the user has control or a domain waits for approval. Agents on the
same profile still share its cookies and storage (that is how they share logins), and the window and the viewer show
every tab. This keeps agents from mixing up each other's work; it is not a security boundary between agents running
as the same user.

Actions take an optional `reason` ("Decline cookies"). The window (`show`) has the open tabs on top and the agent's
timeline on the right: each step with its reason, the element it acted on and whether it failed. Over the page, the
agent's pointer, its clicks and the element it aims at are drawn by GhostPane, never into the page.

Clicking, scrolling or typing on the page in the window takes over: the agent's actions wait (up to a minute) until
you press "Hand back to agent" or close the window; reading tools keep working. When the window's last tab closes
(the agent is done, or its tabs timed out), the window closes too; the next `show` opens it again. With `handoff` the agent asks you for
a step only you can do, such as a CAPTCHA or a login code: the window opens with its message, and the call returns
when you hand back.

For remote agents, `ghostpane serve` serves the same tools over streamable HTTP at `http://ADDR/mcp` (default
`127.0.0.1:7777`) until Ctrl-C. Clients send `Authorization: Bearer TOKEN`, with the token from `--token-file` or
`$GHOSTPANE_TOKEN`; it is required unless the address is a loopback address:

```sh
GHOSTPANE_TOKEN=... ghostpane serve --listen 0.0.0.0:7777 --profiles /srv/ghostpane/profiles
claude mcp add --transport http ghostpane http://server:7777/mcp --header "Authorization: Bearer ..."
```

The same server has a **remote viewer** at `http://ADDR/view` (with `?token=TOKEN` when a token is set): the live
page, the open tabs, the agent's pointer, clicks and target, and its timeline, in any browser, also on a phone.
`ghostpane view [--profiles DIR]` opens it for the `serve` running on that profiles directory, and
`ghostpane mcp --viewer ADDR` adds it to the stdio server. In the viewer you can take over like in the window (click,
tap, scroll, type) and hand back; on a server without a display, `handoff` works through it. A link opened once
with `?token=` leaves a cookie, so later links without the token work on that device.

On `handoff`, GhostPane can notify you: it POSTs JSON to `--notify-webhook` (`event`, `message`, `url`, `tab`), or
the `--notify-template` body with `{message}`, `{url}` and `{tab}` filled in. `--public-url` is the viewer's address
as your devices reach it. A Telegram bot, for example:

```sh
ghostpane serve --listen 0.0.0.0:7777 --public-url http://ghostpane.lan:7777 \
  --notify-webhook "https://api.telegram.org/bot$BOT_TOKEN/sendMessage" \
  --notify-template '{"chat_id": 123456789, "text": "GhostPane: {message}\n{url}"}'
```

Without `mcp` or `serve`, GhostPane reads line commands from stdin, for development and scripts
(`ghostpane --help`).

`--record DIR` (for `serve` and `mcp`) records each run into a new directory under `DIR`:

- the agent's steps with their reasons and outcomes;
- each tab's page whenever it changes (JPEG, at most twice a second);
- the agent's pointer, clicks and targets;
- the captured responses (without bodies).

The viewer lists the recordings at `/recordings` and replays them with the agent's pointer drawn over the page. It
has a timeline to scrub with every step marked on it, and one click jumps to the page as it was after a step.
"Export video" downloads the replay as a video (MP4 or WebM, depending on the browser): the page, the agent's pointer
and clicks, and a caption with each step. Pauses longer than 1.5 seconds are cut. Recordings stay on the machine.

**Domain rules** decide which sites the pages may reach (for `serve` and `mcp`):

- `--deny DOMAIN` blocks a domain and its subdomains; `--allow DOMAIN` makes the allowed domains the only ones that
  load. Deny wins over allow.
- `--approve-new` asks you about any other domain: the window (it opens for the question) and the viewer show
  "Allow requests to example.com?" with Allow, Always and Deny, and the webhook gets an `approval` event. The page's
  requests wait up to 2 minutes for the answer, then count as denied. The agent sees blocked and waiting domains in
  its action results.
- `--domain-rules FILE` keeps the lists in a JSON file (`{"allow": [...], "deny": [...]}`) and records Always answers.
- `--request-log FILE` logs every request as a JSON line (time, tab, method, type, host, URL, verdict, status); with
  `--record` the log goes into the recording by default.

Workers' requests are checked too; only http(s) and ws(s) are, never `data:` or `blob:` URLs.

Planned: a one-shot `fetch` with extraction.

## Roadmap

| Milestone | Scope |
|---|---|
| **M0** Spike and benchmark ✅ | Minimal Rust and CEF app on macOS: load a page, show it in a window, click and type, capture a JSON response. Benchmark against JavaScript-heavy and bot-protected sites (the six above, sofascore, Cloudflare and DataDome pages), hidden and shown, compared with stock Chrome; fingerprint checks; Linux (headless and with a window). Decides whether a custom CEF build is needed. |
| **M1** Core and MCP (stdio) ✅ | Sessions, tabs, profiles, input, network store, snapshots with references, action results, in-page fetch. End-to-end example: sofascore player statistics as JSON. |
| **M2** Window UI ✅ | Show and hide on running sessions, overlay, action timeline, takeover and hand-back. |
| **M3** Remote viewer and MCP over HTTP ✅ | MCP over HTTP; live view in a browser for headless servers, with takeover and `handoff`; handoff notifications (webhook); recording and replay; domain allow and deny lists with approval for new domains, and a request log. |
| **M4** Packaging and CI ✅ | CI on every push (macOS and Linux). Release binaries of the standard variant on GitHub: macOS through a Homebrew tap (ad-hoc signed), Linux as a `.deb` (sets up Chromium's sandbox), an AUR package (`ghostpane-bin`), a Homebrew formula and a tarball (rpath, `.desktop` file and icon; one package for desktops and servers). Tabs owned by the agent that opened them, with an idle timeout; a local service (`ghostpane service`, launchd or systemd) that agents share, and a Claude Code plugin with a skill. CEF update workflow. |
| **Compare mode** ✅ (0.3) | Two builds of a UI as a pair (`compare_open`): the same actions in both pages at once with the same human-like input, paired outlines with one reference per element, the differences after every step (pixels, outline, responses, console), a report with the step images (`compare_report`), and both pages side by side in the window and the viewer. Everything is built into GhostPane, with no external tools. |
| **Passkeys and tab sizes** ✅ (0.4) | A virtual WebAuthn authenticator per profile (`authenticator`, `passkeys`) for testing passkey flows: passkeys kept for the profile while GhostPane runs and shared by its tabs, failures on purpose for error paths. A viewport size per tab (`size` on `open` and `compare_open`, `resize`), e.g. a phone's width, kept in the window. |
| **M5** Windows | The port (CEF start-up, the app folder, display information, the window and takeover), a package with `ghostpane.exe`, and CI on Windows x64. Waits for a Windows test machine. |
| **M6** Own apt repository | A signed apt repository, so `apt upgrade` brings new versions. |
| **M7** Codecs build | Patches for a custom CEF with proprietary codecs (Google Chrome client-hint brands, media permissions that prompt instead of deny), a `codecs` build switch in GhostPane, a local build and test against installed Chrome (fingerprint, H.264/AAC playback), and tested build instructions. Never released (codec patent licensing); a Linux build needs a machine with 16 GB or more of RAM. |
| **Later** | Secrets masked in the live view, the timeline and recordings; DOM changes in action results; a Rust API on the same core as the MCP server and the CLI. |

## Building

GhostPane builds on macOS (Apple Silicon) and Linux (x86_64); Windows comes with M5. Both platforms are built and
tested on every change. How each part works inside, for contributors, is in [docs/](docs/README.md).

You need:

- A stable Rust toolchain via [`rustup`](https://rustup.rs).
- `cmake` and `ninja` on the `PATH`, for CEF's C++ wrapper. To keep them inside the project:
  `python3 -m venv .tools && .tools/bin/pip install cmake ninja && export PATH="$PWD/.tools/bin:$PATH"`.
- The CEF 158 binary distribution. `.cargo/config.toml` points `CEF_PATH` at `vendor/cef` (gitignored); the first
  build downloads the distribution into `vendor/cef/<version>/<platform>/` (several hundred MB), and a CEF update
  downloads the new one next to it. Don't unpack a distribution directly into `vendor/cef`: the build would keep using
  it after an update.

### macOS

```sh
cargo run -p ghostpane-macos-bundle      # builds ghostpane and target/bundle/GhostPane.app
target/bundle/GhostPane.app/Contents/MacOS/ghostpane --help
cargo run -p ghostpane-macos-bundle -- --release   # target/package/GhostPane.app and its zip for the cask
```

The binary only runs from the bundle: it loads the CEF framework relative to itself, and the bundle carries the
helper apps CEF needs. A symlink to it works too (Homebrew puts one on the `PATH`): GhostPane then runs itself again
from the real path. The release app is stripped and signed ad hoc.

### Linux

```sh
packaging/linux/package.sh          # release build -> target/package/ghostpane-<version>-linux-x86_64.tar.gz
packaging/linux/package.sh --deb    # also ghostpane_<version>_amd64.deb (needs dpkg-deb)
```

The tarball unpacks to a directory with the `ghostpane` binary next to the CEF files; it runs from there
(`ghostpane-<version>/ghostpane --help`, the binary finds `libcef.so` beside itself). The `.deb` installs into
`/opt/ghostpane` with `/usr/bin/ghostpane`, the `.desktop` file and the icon (the window's `app_id` is `ghostpane`).
`packaging/aur/PKGBUILD` packages the tarball for Arch (`ghostpane-bin`). The same package serves servers: without a
display server (`DISPLAY`/`WAYLAND_DISPLAY` unset) GhostPane runs headless on its own (no Xvfb), the remote viewer
takes the window's place, and WebGL uses the GPU through Vulkan when there is one, SwiftShader otherwise.

It needs the usual Chromium runtime libraries (NSS, GBM, ALSA and the like; the `.deb` lists them). Chromium's
sandbox uses unprivileged user namespaces; where they are restricted (Ubuntu 23.10 and later), it uses the SUID helper
`chrome-sandbox` instead, which must be owned by root with mode 4755. The `.deb` and the AUR package set that up; for
the tarball run `sudo chown root:root chrome-sandbox && sudo chmod 4755 chrome-sandbox` in its directory, or allow
the namespaces (`sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0`). GhostPane never runs without the
sandbox: agents visit arbitrary sites.

### Releases (M4)

Releases carry the standard variant; each package is 250–350 MB, mostly CEF.

- **macOS (Apple Silicon):** `brew install --cask tothadi/tap/ghostpane` (`GhostPane.app` and the `ghostpane`
  command); no Intel build. The app is ad-hoc signed, not notarized; the cask clears the download quarantine, so
  macOS doesn't stop the first launch, also when an MCP client starts it.
- **Linux:** a `.deb` (`sudo apt install ./ghostpane_<version>_amd64.deb`, sets up Chromium's sandbox on Ubuntu),
  `brew install tothadi/tap/ghostpane` (a formula), and a tarball; `ghostpane-bin` on the AUR is prepared but not
  published yet. The same package runs on servers (headless without a display). An own apt repository is M6.
- **Updates with Homebrew:** `brew upgrade --cask ghostpane` on macOS, `brew upgrade ghostpane` on Linux. The tap has
  a cask and a formula of the same name, and without `--cask` Homebrew picks the formula, which doesn't install on
  macOS. Homebrew 7 loads recipes only from taps you trust: installing by the full name (`tothadi/tap/ghostpane`)
  trusts that recipe. If an upgrade stops with "Refusing to load ... from untrusted tap", run
  `brew trust tothadi/tap` once. The background service restarts on the new version by itself.
- **Windows:** a folder with `ghostpane.exe`, once Windows is tested.
- **CI** builds and tests every push on macOS arm64 and Linux x64, including the packages as users install them (the
  `.deb` on a stock Ubuntu, the cask from a local tap).
- **A release** is a new version merged into `main`: bump `version` in `Cargo.toml` on `development`, then merge
  `development` into `main`. The release workflow publishes the packages that CI built and tested for that code
  (usually on the merged pull request's branch; it builds them only when they're gone), with checksums on GitHub Releases, tags the commit
  `v<version>`, and updates the Homebrew tap and the AUR package. The Homebrew recipes' templates are in
  `packaging/homebrew/`.
- **CEF updates:** every Monday a workflow looks for a newer `cef` crate (CEF follows Chrome stable about every four
  weeks). When one is out, it pushes a `chore/cef-<version>` branch that pins it and opens an issue with a link to
  the pull request. CI tests it on macOS and Linux and compares its fingerprint with Chrome; the
  checklist covers the rest, on a desktop with Chrome (macOS or Linux): the fingerprint on a real machine, a look at
  the window, and CEF's changes.

### Codecs build (M7, not yet tested)

The released binaries use the prebuilt CEF distribution, which has no proprietary codecs (H.264, AAC, HEVC). Shipping
those decoders may need patent licenses, so GhostPane doesn't distribute them; you can build them for yourself:

1. Build CEF with CEF's `automate-git.py`, the CEF branch matching the pinned `cef` crate, the GN arguments
   `proprietary_codecs=true ffmpeg_branding=Chrome`, and the patches from `packaging/cef-patches/` (to be added):
   Google Chrome client-hint brands, and media permission checks that go through Chrome's permission logic.
2. Point `CEF_PATH` at the resulting binary distribution and build GhostPane as usual.

A Chromium build needs a lot of disk (about 100 GB) and memory, and a Mac to build for macOS. CEF follows Chrome stable
about every four weeks, so the build has to be repeated with each GhostPane update.

## Security and responsible use

- GhostPane is meant to browse the way a person does, on behalf of a person who can watch and step in. It doesn't
  solve CAPTCHAs or evade access controls. Respect the terms of service and rate limits of the sites you visit.
- Page content is untrusted input for an agent. Tool results mark it as page data, so agents can treat it as data, not
  instructions.
- Optional domain allow and deny lists, approval for new domains, and a request log (`--request-log`); every agent
  action is in the timeline and, with `--record`, on disk. No autofill of stored credentials. Downloads go into a
  per-session directory (planned).
- Profiles and recordings stay local.
- GhostPane tracks CEF releases (which follow Chrome stable roughly every four weeks), because agents visit arbitrary
  sites and security fixes matter.

## Prior art

[Playwright MCP](https://github.com/microsoft/playwright-mcp) (accessibility-snapshot tools for agents),
[browser-use](https://github.com/browser-use/browser-use) and [Stagehand](https://github.com/browserbase/stagehand)
(LLM automation on top of Playwright or CDP), Browserbase (hosted browsers with live view), Atlas and Comet
(Chromium-based AI browsers), Obscura and [Lightpanda](https://github.com/lightpanda-io/browser) (from-scratch headless
engines: fast, but they fail on protected sites). GhostPane's angle: a self-hosted, agent-first browser on a real
Chromium engine, with live view and takeover without restart, and network-first extraction.

## License

[MIT](LICENSE). Release bundles also contain CEF and Chromium, which come under their own licenses (BSD-style
and others); those notices ship with the bundles.
