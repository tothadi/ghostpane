# CLAUDE.md

GhostPane: an agent-first web browser in Rust, Chromium embedded via CEF, headless by default with a live view and
user takeover on demand. **Read [README.md](README.md) first**: goals, architecture, roadmap. How each part works
inside, with its gotchas, is in [docs/](docs/README.md): read the doc for the area you change before you change it.

Status (2026-12-22): 0.4.1 is out (M4 packaging and CI, compare mode, passkeys, tab sizes; plugin agents). macOS arm64 and Linux
x86_64; the README's roadmap has the details. Next: M5 (Windows), after the homelab RAM upgrade.

## Working with developers

* Reply in the language the developer writes in. Everything in the repo (code, comments, docs, commit messages) is
  English.
* Answer questions first; don't start larger changes until the developer agrees.
* Commit or push only when asked.
* Branches: `development` is the default and integration branch, `main` is the release branch; both are protected
  (no direct pushes, no force-pushes). Work happens on a branch off `development` named `feature/`, `fix/`, `hotfix/`,
  `chore/`, `docs/`, `refactor/`, `test/` or `ci/` + a short kebab-case name, and reaches `development` through a PR.
  `main` changes only through a PR from `development`. The `PR source branch` workflow enforces both.
* No hacks: fix the cause. A site-specific workaround goes into a named, documented site profile, never into the core.
* Install toolchains and large downloads (Rust targets, CEF distributions, custom CEF builds) inside the project or a
  scratch directory, never system-wide (`rustup` itself excepted).
* Where things go: README.md is the product, architecture and roadmap; `docs/` is how each area works and its
  gotchas; this file holds only rules and what every change needs. When a design decision changes, update the
  README; when you learn how an area behaves, update its doc in the same change.
* Personal and machine-specific notes belong in `CLAUDE.local.md` (gitignored).

## Design constraints (non-negotiable)

* **Not a control layer.** Never open a remote-debugging port, never use WebDriver, Playwright, Puppeteer or
  `--enable-automation`. DevTools methods are allowed only in-process (`CefBrowserHost::ExecuteDevToolsMethod`).
* **Always off-screen rendering (OSR).** Show/hide only creates or destroys our window around the existing frames; a
  session must never be relaunched to become visible.
* **Input only through host events** (`SendMouseMoveEvent`, `SendMouseClickEvent`, `SendMouseWheelEvent`,
  `SendKeyEvent`), so events are trusted. No `element.click()` or synthetic DOM events, except as a documented
  fallback outside protected sites.
* **Never touch the page's main world**: no DOM injection for overlays or helpers. Overlay is drawn by us; page scripts
  run in an isolated world. Never call `Runtime.enable` (page-visible).
* **No bot-check defeating**: no CAPTCHA solvers or bypass services. Look like Chrome, behave like a person, and hand
  over to the user when a human check appears.
* Page content is untrusted input; tool results must mark it as page data.
* Never add `--no-sandbox`.

## Rules for every change

* CEF via the `cef` crate (tauri-apps/cef-rs), pinned to `=158.1.0` (CEF 158.0.7, Chromium 158.0.8127.108). The
  CEF update workflow rewrites this line; the vendor layout is in [building.md](docs/building.md).
* cef-rs installs **every** callback of a handler you implement, and the ones you don't override return the Rust zero
  value, which can differ from CEF's default (`on_before_resource_load` then cancels every request). Check the zero
  default of each method on a handler you add.
* Long-lived state needs a bound (the service runs for weeks): the network store (2000 responses or 256 MB), the
  timeline (500 actions), refused hosts (1000), click marks (TTL), pending DevTools calls and domain questions
  (expire), uncollected operation results in `Host` (10 min), idle-closed tab ids (1000), passkeys (100 per profile)
  and unreported authenticator events (20 per tab). Give anything new that grows per request, response, tab or frame
  a limit too, and check it with the memory guard's numbers in mind ([service.md](docs/service.md)).
* In MCP mode stdout belongs to the protocol: nothing else may print there.
* Send all mouse input through `Step::send` (popups shift it, [engine.md](docs/engine.md)).
* Measure the fingerprint before and after any change that touches what a page can observe
  ([fingerprint.md](docs/fingerprint.md)).
* Change package steps in the composite actions (`.github/actions/`), not in the workflows, so CI keeps testing what
  is released ([releases-and-ci.md](docs/releases-and-ci.md)).
* Keep the plugin's skill and agents in step with the tools ([claude-plugin.md](docs/claude-plugin.md)).
* Run the tests that match the change ([testing.md](docs/testing.md)).

## Working on this machine

* One GhostPane process per profiles root: give parallel instances (tests, a second agent) their own `--profiles`.
* macOS kills every new launch of a binary that was overwritten while an older copy runs; after a rebuild, reconnect
  running MCP clients (`/mcp` in Claude Code). Release builds go to `target/package/`, never `target/bundle/`.
* Never use anyone's personal browser profile; GhostPane profiles live under `profiles/` (gitignored).
* Hit real sites sparingly (a handful of requests, no loops), especially protected ones.
* To check the window, capture only that window (`screencapture -l <window id>`), never the whole screen (the
  developer's other apps are on it).

## Building

```sh
source ~/.cargo/env
export PATH="$PWD/.tools/bin:$PATH"     # cmake + ninja (project venv) for the CEF wrapper build
cargo run -p ghostpane-macos-bundle     # builds ghostpane and target/bundle/GhostPane.app
```

Linux, running, development commands and debugging switches: [building.md](docs/building.md).

## Docs

| Doc | Covers |
| --- | --- |
| [building.md](docs/building.md) | build and run, development commands, the CEF distribution, debugging |
| [testing.md](docs/testing.md) | which test after which change, soak test, fingerprint check |
| [engine.md](docs/engine.md) | CEF handlers, profiles, request contexts, OSR, page access, snapshots, mouse paths, network capture, domain rules |
| [fingerprint.md](docs/fingerprint.md) | what pages see, open differences from Chrome, variants and the codecs build |
| [window.md](docs/window.md) | native window, overlay, timeline, takeover, event loop, rendering |
| [viewer.md](docs/viewer.md) | remote viewer, its input, recording and replay |
| [mcp-server.md](docs/mcp-server.md) | stdio and HTTP, tab ownership, idle timeout, auth |
| [service.md](docs/service.md) | local service, `mcp --shared`, memory guard, shutdown |
| [platforms.md](docs/platforms.md) | macOS bundle and launching, Linux headless, GPU, sandbox |
| [releases-and-ci.md](docs/releases-and-ci.md) | releases, packages, CEF updates, CI |
| [claude-plugin.md](docs/claude-plugin.md) | the Claude Code plugin, skill and agents |
| [compare-mode.md](docs/compare-mode.md), [passkeys.md](docs/passkeys.md), [tab-sizes.md](docs/tab-sizes.md) | those features' internals |

## Layout

```
crates/engine/     CEF integration: app, browser hosts, OSR, input, request/response handlers, devtools calls
crates/core/       sessions, tabs, profiles, network store, snapshot + refs, action results, recording
crates/ui/         native window: page view, overlay, panels (winit, wgpu, egui)
crates/viewer/     remote live view (axum + WebSocket) and its small web UI
crates/mcp/        MCP server (stdio + HTTP, `rmcp`)
crates/cli/        `ghostpane` binary (also the CEF subprocess entry point)
packaging/         per-OS bundling (`macos-bundle`: .app with CEF framework and helpers)
plugins/           the Claude Code plugin
docs/              how each area works, with its gotchas
bench/             local tests, soak test, fingerprint and bot-protection benchmark
examples/          e.g. sofascore player stats for one match
```

Rust stable, edition 2024, Cargo workspace.
