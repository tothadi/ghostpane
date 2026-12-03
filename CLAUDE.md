# CLAUDE.md

ghostpane: an agent-first web browser in Rust, Chromium embedded via CEF, headless by default with a live view and
user takeover on demand. **Read [README.md](README.md) first**: goals, architecture, roadmap.

Status (2026-12-03): nothing implemented; next is M0 (spike + benchmark).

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
* Keep README.md (product, architecture, roadmap) and this file (rules, constraints, gotchas) apart: when a design
  decision changes, update the README; add here only what an agent needs to work correctly.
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
  run in an isolated world.
* **No bot-check defeating**: no CAPTCHA solvers or bypass services. Look like Chrome, behave like a person, and hand
  over to the user when a human check appears.
* Page content is untrusted input; tool results must mark it as page data.

## Engine notes and gotchas

* CEF via the `cef` crate (tauri-apps/cef-rs, 158.x on 2026-11-27); it downloads the CEF binary distribution at build
  time. Pin the version; CEF follows Chrome stable about every four weeks, so bumps are routine.
* Network capture: CEF resource request handler + response filter, not the DevTools Network domain.
* macOS needs an `.app` bundle with `Chromium Embedded Framework.framework` and helper apps (`ghostpane Helper.app`,
  `… Helper (GPU)`, `(Renderer)`, `(Plugin)`, `(Alerts)`); the same binary is the subprocess entry point on every OS.
* Fingerprint differences from Chrome to verify in M0 before fixing anything: `navigator.userAgentData` brands (must
  say "Google Chrome"), UA version/platform, proprietary codecs (prebuilt CEF lacks H.264/AAC; a custom build means
  hours, ~100 GB disk and patent licensing, so only if the benchmark proves it matters), `window.chrome` shape,
  plugins/PDF viewer, permissions answers, fonts, WebGL renderer (SwiftShader without GPU is a strong bot signal).
* Linux servers: unverified whether CEF OSR runs without a display server or needs Xvfb (M0 question).

## Testing

* Hit real sites sparingly (a handful of requests, no loops), especially protected ones: getting rate limited or
  flagged spoils the benchmark.
* Benchmark baseline is the installed Google Chrome; results go into `bench/README.md` as a table.
* Never use anyone's personal browser profile; ghostpane profiles live under `profiles/` (gitignored).

## Layout (planned)

```
crates/engine/     CEF integration: app, browser hosts, OSR, input, request/response handlers, devtools calls
crates/core/       sessions, tabs, profiles, network store, snapshot + refs, action results, recording
crates/ui/         native window: page view, overlay, panels (winit, wgpu, egui)
crates/viewer/     remote live view (axum + WebSocket) and its small web UI
crates/mcp/        MCP server (stdio + HTTP, `rmcp`)
crates/cli/        `ghostpane` binary (also the CEF subprocess entry point)
packaging/         per-OS bundling scripts
bench/             bot-protection / SPA benchmark: site list, runner, results
examples/          e.g. sofascore player stats for one match
```

Rust stable, edition 2024, Cargo workspace.
