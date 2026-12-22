# CLAUDE.md

GhostPane: an agent-first web browser in Rust, Chromium embedded via CEF, headless by default with a live view and
user takeover on demand. **Read [README.md](README.md) first**: goals, architecture, roadmap.

Status (2026-12-17): M4 done, compare mode (0.3) and passkeys and tab sizes (0.4) done. `ghostpane mcp` serves the browser tools to agents over stdio on macOS arm64 and Linux
x86_64 (also without a display): sessions per profile, tabs, snapshots with references, human-like host input,
network store, isolated-world eval; end-to-end run in `examples/sofascore/`. M0 benchmark and fingerprint results are
in `bench/`; Windows is moved to M5. M2 (window UI): native `<select>` popups, an overlay with the agent's pointer,
clicks and target, a tab strip, the agent's timeline (MCP tools take an optional `reason`), takeover and hand-back,
and the `handoff` tool. M3: MCP over HTTP (`ghostpane serve`), the remote viewer with takeover, `handoff` without a
display, webhook notifications, recording and replay (`--record DIR`), domain rules with approval and a request log.
M4: CI on macOS and Linux, releases on merge to main (Homebrew cask and formula, `.deb`, tarball; AUR prepared),
tabs per agent with an idle timeout, the local service (`ghostpane service`, `mcp --shared`), the Claude Code plugin
and the CEF update workflow. Compare mode (#42): pairs of tabs, paired snapshots, differences per step, the report,
the side-by-side window and viewer; example in `examples/compare/`. 0.4: a virtual passkey authenticator per
profile (`authenticator`, `passkeys`), tab sizes (`size` on `open`, `resize`), and the window closes with its last
tab. Next: M5 (Windows), after the homelab RAM upgrade.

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

* CEF via the `cef` crate (tauri-apps/cef-rs), pinned to `=158.1.0` (CEF 158.0.7, Chromium 158.0.8127.108).
  `.cargo/config.toml` points `CEF_PATH` at `vendor/cef` (gitignored). The build uses `vendor/cef/<CEF version>/`
  when it exists and downloads the distribution there otherwise. A distribution directly in `vendor/cef`
  (`archive.json` at its top) is used for any crate version it is not newer than: after a crate bump the build then
  silently keeps the old CEF (`download-cef`'s `check_archive_json` accepts `archive <= expected`). Keep only the
  versioned layout, and check the framework's version after a bump (`strings` on the bundle's `Chromium Embedded
  Framework` binary). CEF follows Chrome stable about every four weeks.
* cef-rs installs **every** callback of a handler you implement; methods you don't override return the Rust zero
  value, which can differ from CEF's C++ default. Example: `on_before_resource_load` defaults to `RV_CANCEL`, so a
  `ResourceRequestHandler` without that override aborts every request (`ERR_ABORTED`). Check the zero default of each
  method on a handler you add.
* One GhostPane process per profiles root: Chromium's singleton lock (`SingletonLock` -> `host-pid`) makes a second
  process hand over and exit, printing "Opening in existing browser session" on stdout. `Engine::start` checks the
  lock and fails with a clear message; give parallel instances (tests, a second agent) their own `--profiles`.
* MCP mode keeps a duplicate of stdout for the protocol and points fd 1 at stderr before CEF starts, so nothing else
  (Chromium, subprocesses) can write into the protocol stream.
* macOS, started through a symlink (Homebrew's `bin/ghostpane`): Chromium takes the app bundle from the path the
  browser process was started with, and the helpers' sandbox may only read that bundle, so they couldn't load the
  CEF framework ("file system sandbox blocked open()"). `main` re-execs from the canonical path first
  (`run_from_bundle`); `load_framework` canonicalizes too.
* macOS release: `cargo run -p ghostpane-macos-bundle -- --release` builds `target/package/GhostPane.app` (never
  `target/bundle`, where a development MCP server may run), strips our binaries (the CEF framework comes stripped),
  signs the app ad hoc (`codesign --deep -s -`, no Developer ID) and zips it with `ditto` (keeps the framework's
  symlinks). The Homebrew cask and Linux formula are templates in `packaging/homebrew/`. Apple Silicon only (decided
  2026-12-07): no Intel build, the cask says `depends_on arch: :arm64`.
* Claude Code plugin: `.claude-plugin/marketplace.json` (marketplace `ghostpane`) lists `plugins/ghostpane`: its
  `.mcp.json` runs `ghostpane mcp --shared` (tools `mcp__plugin_ghostpane_ghostpane__*`), `skills/browser/SKILL.md`
  is the usage skill (`ghostpane:browser`), `agents/` has `browse` (Haiku) and `ui-check` (Sonnet), which preload
  that skill (plugin agents ignore `hooks`, `mcpServers` and `permissionMode` in their frontmatter). Users get it from
  the default branch (development), ahead of releases.
  Check with `claude plugin validate ./plugins/ghostpane --strict` and `claude plugin validate ./`; try it with
  `claude -p ... --plugin-dir ./plugins/ghostpane` and the dev app first on the PATH. Keep the skill and agents in step
  with the tools (names, parameters, behaviour).
* Releases (`.github/workflows/release.yml`): bump `version` in `Cargo.toml` and in
  `plugins/ghostpane/.claude-plugin/plugin.json` (CI checks they match) on a work branch, merge it to
  development and then development to main (a merge commit, never squash: the branches' histories must stay
  shared). Nobody tags by hand: on a push to main whose version has no tag yet, the workflow finds the newest
  successful CI run (any branch, usually the merged pull request's) whose code differs only in docs
  (`.github/scripts/touches-app.sh`) and publishes its packages (CI keeps them for 30 days), or builds them through
  the same composite actions as CI
  (`.github/actions/{linux,macos}-package`) when they're gone. It uploads a draft GitHub release with `SHA256SUMS`,
  pushes the tag over SSH with a deploy key (secret `RELEASE_DEPLOY_KEY`: only admins and deploy keys may create
  `v*` tags, and a personal repository's rulesets can't let GitHub Actions bypass them; nobody moves or deletes
  them), publishes the release, and pushes the filled recipes to
  `tothadi/homebrew-tap` (secret `HOMEBREW_TAP_TOKEN`) and `ghostpane-bin` to the AUR (secret `AUR_SSH_PRIVATE_KEY`;
  skipped while unset). A push to main without a new version releases nothing. Running it by hand is a dry run that
  publishes nothing. Change the package steps in the composite actions, not in the workflows, so CI keeps testing
  what is released.
* CEF updates (`.github/workflows/cef-update.yml`, Mondays and by hand): a newer `cef` crate on crates.io (its build
  metadata is the CEF version; the Chromium version comes from CEF's build index) is pinned on a new branch
  `chore/cef-<version>` (Cargo.toml, Cargo.lock, the version line above, the README's CEF major), pushed with the
  deploy key `CEF_UPDATE_DEPLOY_KEY` (a push with `GITHUB_TOKEN` wouldn't start CI), and announced in an issue with
  the compare link. A person opens the PR: one opened with `GITHUB_TOKEN` wouldn't start the required `PR source
  branch` check. An existing branch means nothing to do. Every deploy key may create `v*` tags (the tag ruleset's
  bypass is per actor type).
* CI (`.github/workflows/ci.yml`) runs on branch pushes only. macOS runners are scarce (jobs waited 15+ minutes and
  were cancelled "not acquired by Runner"), so macOS is one job (`macOS arm64`: debug app, clippy, tests, then the
  release app and cask); rerun such a job (`gh run rerun ID --failed`). A merge into main or development is
  compared with the head it merges (`HEAD^2`), which CI tested already (a pull request's checks are required): when
  the code matches, nothing builds, except the Linux jobs on development when the merge changes the Rust cache's
  key: `Swatinem/rust-cache` keys on `Cargo.lock` and the `Cargo.toml` files (and rustc) without the workspace's own
  crate versions, and doesn't save a key that exists, so only then do development's caches, which new branches start
  from, need a new build. `.github/scripts/deps-changed.py` compares them the same way: a dependency or CEF update
  rebuilds, a release's version bump doesn't (0.3.0 and 0.4.0 restored the same key). When development moved on meanwhile, the
  code differs and CI builds all.
* macOS kills (SIGKILL, exit 137, no output) every new launch of a binary that was overwritten in place while an
  older copy still runs, e.g. an agent's MCP server. The bundler therefore deletes the old `.app` first; after a
  rebuild, reconnect running MCP clients (`/mcp` in Claude Code).
* Compare mode (`compare_open`, `crates/core/src/compare.rs`, `Runtime::open_pair`): a pair is two tabs with one
  input seed (`Scheduler::set_seed`) and reduced motion (`Emulation.setEmulatedMedia`, pair tabs only; it survives
  navigations). Tools take `On` (`tab`, or `pair` with an optional `side`); `Ghostpane::run` acts in both tabs with
  `tokio::join!`. A pair snapshot pairs the outlines with a patience diff (unique lines anchor, LCS below 4 M cells,
  same roles in a stretch pair up as changed); pair references are checked against the tabs' snapshot counts, so a
  snapshot of one tab alone makes them stale. Both tabs share one profile by default, and the network store is per
  profile: an action's result lists only its own tab's responses (`NetList { own: true }`). Pages see coalesced
  mouse moves (one per frame), so the same path shows as slightly different event lists in two tabs.
  After each pair step `Ghostpane::pair_differences` compares the pages: pixels (`core::pixeldiff`, pixelmatch's
  method in our code, CSS-pixel RGBA over the bridge as base64, diffed in `spawn_blocking`, after both frames stood
  still 300 ms, at most 3 s), the outline (`Runtime::outline`: a snapshot that keeps the tab's references), the
  step's own responses and the console. Console errors and warnings come from `DisplayHandler::on_console_message`
  (browser side, `PageState::console`, the newest 200), never `Runtime.enable`. A blinking caret is a thin region
  in a focused field: dropped. Each compared step goes into the client's `PairState` (`report::StepRecord`, the first
  500) and its images into the report directory right away (A and B JPEG, the diff PNG with framed regions);
  `compare_report` writes `report.html` (`crates/mcp/src/report.rs`: escaped page text, links only to its own file
  names) and `report.json`. The directory comes from the host (`Request::CompareRoot`): the recording's `compare/`,
  else `compare-reports/` beside the profiles directory, pruned to the newest 50.
* Virtual authenticator (`authenticator`, `passkeys`; `crates/core/src/authenticator.rs`): Chromium's DevTools
  `WebAuthn` domain, in-process, `enableUI: false`. Its authenticators belong to a tab; GhostPane keeps the
  credentials per profile in `Runtime::authenticators` (in memory, at most 100 per profile, private keys never in a
  tool result) and gives every tab of the profile one, also new ones: `open_tab` then creates the browser with an
  empty URL and loads the page when the setup's last call returned (`TabAuthenticator::pending_url`). A WebAuthn
  request without an authenticator hangs past its timeout (seen 50+ s with `timeout: 2000`, CEF 158) and blocks the
  tab's later requests ("A request is already pending"): Chrome's request dialog has no window in OSR. The engine
  passes on only `WebAuthn.*` DevTools events (`EngineEvent::DevToolsEvent`); `credentialAdded`, `credentialAsserted`
  and `credentialUpdated` update the profile's copy and the other tabs'. A sign count only goes up through
  `removeCredential` + `addCredential` (`addCredential` refuses an id it has); the removal's own `credentialDeleted`
  is ignored (`TabAuthenticator::replacing`), and an unchanged credential ends the echo of `addCredential`. DevTools
  gives credential ids in standard base64, pages in base64url. Setup chains run as internal operations
  (`Runtime::start_internal`: their results are dropped, not reported) and carry a generation, so a newer setup
  wins. The registration counts too: the first sign-in's sign count is 2. The relying party must be a domain:
  `localhost` works, `127.0.0.1` doesn't. Events wait in the tab (at most 20) for the next tool result
  (`PasskeyEvents`): the passkey is made a moment after the click that asked for it.
* Tab sizes (`size` on `open` and `compare_open`, `resize`; `Runtime::resize`): only the viewport changes
  (`set_viewport`, `was_resized`), never device emulation (user agent, touch, `mobile`), which pages could see and
  which wouldn't match the fingerprint. A size the agent chose sets `Tab::fixed_size`: the window then doesn't fit the
  viewport to itself (`WindowHost::fit`, `fixed_layout`) and shows the page in a slot under its size like a pair's
  pages (`View::slots(sizes, fixed)`, the user's mouse mapped through the slot's scale). `fit` compares the tab's
  viewport with the page area instead of remembering what it fitted last, so a tab that goes back to the default
  size fits again. `resize` waits until the page reports the size and a frame of that size is painted (`Status`'s
  `frame_size`). Sizes are checked in core (`check_size`: 200×200 to 3840×2160; frames grow with the size). The
  replay's video export letterboxes frames of different sizes.
* MCP actions on one tab take turns (a per-tab lock in the server): agents send tool calls in parallel, and a click
  measured while an earlier click is still closing a dialog lands on the dialog.
* Tab ownership (`crates/mcp/src/host.rs`): every MCP client (the stdio connection, each HTTP session) has its own
  `ClientId` on the bridge; `Host` records who opened each tab and when an agent last used it. Only the owner lists
  and uses a tab (`tabs`, every tool with a tab, `PollOp` of its operations, its responses in `network_list` and
  `network_get`); tabs without an owner (a page's popup) are open to all. The window and the viewer show all. The
  server's
  `ClientGuard` sends `ClientGone` when the last copy of a client's server drops (rmcp ends a session on `DELETE` or
  after its `keep_alive`), and the client's tabs close. `--tab-idle-timeout` (15 min) closes unused tabs, except while
  the user has control or a domain is asked; a late call on such a tab says why. rmcp's `keep_alive` is set 5 min
  above the timeout, so the tab timeout decides, not the session's (rmcp's default of 5 min would close tabs of an
  agent that thinks for a while).
* Local service (`crates/cli/src/service.rs`, `shared.rs`): `ghostpane service install` writes a launchd agent
  (`~/Library/LaunchAgents/io.github.tothadi.ghostpane.plist`, log in `~/Library/Logs/GhostPane/`) or a systemd user
  unit (`ghostpane.service`; tied to `graphical-session.target` when installed with a display, else
  `default.target`) running `ghostpane serve --service` on the data directory (`$GHOSTPANE_HOME`, else
  `~/Library/Application Support/GhostPane` or `~/.local/share/ghostpane`: `profiles/`, `token`). `mcp --shared`
  reads `profiles/ghostpane-serve.json` and bridges stdio to `/mcp` with `ureq` (no CEF): parallel requests in
  threads, `initialize` and notifications in order, a 404 opens a new session with the agent's stored
  `initialize`, stdin EOF sends `DELETE`. `serve --service` watches its binary (device and inode, every 10 s): a
  replaced one first runs the new binary once (`--version`, up to 4 tries 5 s apart, `service::first_run`), then
  exits with 75 (launchd `KeepAlive.SuccessfulExit=false`, systemd `Restart=on-failure` start the new one); a
  removed one exits with 0. `bench/local/service_check.sh` replaces the binary with a copy to test it. Homebrew runs `uninstall launchctl:` on upgrades too (it deletes the plist), so
  the cask only has it under `zap`. On Linux the unit runs the binary by the path it was started with (Homebrew's
  Cellar path changes with each version, `bin/ghostpane` doesn't). Chromium moves the browser process out of the
  unit's cgroup into a scope of its own (`app-org.chromium.Chromium-PID.scope`, `components/dbus/xdg/systemd.cc`,
  for the XDG desktop portal; every D-Bus portal user triggers it), so journald files GhostPane's lines after the
  start under that scope: read the log with `service::JOURNAL_MATCH` (unit or identifier), not `-u ghostpane`.
  systemd still tracks the main PID, so stop and restart work.
* Request contexts (one per profile) initialize asynchronously; `Runtime::open_tab` returns `NOT_READY` until
  `on_request_context_initialized`, and callers retry. Creating a browser on an uninitialized context fails.
* Page access goes through in-process DevTools calls (`engine::devtools`, `SendDevToolsMessage`, results via a
  message observer): snapshot from `Accessibility.getFullAXTree`, clicks on references via
  `DOM.scrollIntoViewIfNeeded` + `DOM.getContentQuads` (works for text nodes too) and host mouse events, scripts via
  `Page.createIsolatedWorld` + `Runtime.evaluate` with that context. Never call `Runtime.enable` (page-visible).
* Snapshot references also cover visible text: sites make plain `div`s clickable, which the accessibility tree doesn't
  mark. References are valid until the tab's next snapshot.
* Mouse paths cross whatever lies between start and target and trigger hover menus on the way (sofascore's top nav
  opened over the target and swallowed the click). New tabs start the pointer at the viewport centre; an occlusion
  check before the click (`DOM.getNodeForLocation`) is a possible next step.
* Network capture: CEF resource request handler + response filter, not the DevTools Network domain.
  HEAD requests are not captured (no body): sofascore probes every data endpoint with HEAD before the GET, which
  looked like empty copies of responses in the store.
  `ResponseFilter::filter` returns `DONE` when no output is pending and `NEED_MORE_DATA` when it is; CEF also calls it
  with empty input between chunks, so an empty call does not mean end of body. Finalize a capture only in
  `on_resource_load_complete`, otherwise bodies come out truncated (0 bytes or 64 KB).
  The store is a `NetLog` per session (`engine::browser`): ids count up and stay valid while kept, the oldest go above
  2000 responses or 256 MB of bodies. Use `next_id()` as the "new since" cursor and `since(id)` / `get(id)`, never
  positions; `network_get` on a dropped id says so.
* Long-lived state needs a bound (the service runs for weeks): the network store above, the timeline (500 actions),
  refused hosts (1000), click marks (TTL), pending DevTools calls and domain questions (expire), uncollected operation
  results in `Host` (10 min), idle-closed tab ids (1000), passkeys (100 per profile) and unreported authenticator
  events (20 per tab). Give anything new that grows per request, response, tab or
  frame a limit too, and check it with the memory guard's numbers in mind.
* macOS needs an `.app` bundle with `Chromium Embedded Framework.framework` and helper apps (`ghostpane Helper.app`,
  `… Helper (GPU)`, `(Renderer)`, `(Plugin)`, `(Alerts)`); the same binary is the subprocess entry point on every OS.
* Fingerprint: measure against installed Chrome with `bench/fingerprint/run.py` before and after any change. Fixed: window
  geometry, screen, languages, frame rate. Still open (2026-12-03): client-hint brands say only "Chromium" (Chrome
  adds "Google Chrome"); no H.264/AAC/HEVC and no Widevine (prebuilt CEF); no HDR/P3 media queries; speech synthesis
  lists every macOS voice (180) where Chrome lists 19 (seen 2026-12-08, same on CEF 158.0.6 and 158.0.7).
* Variants (decided 2026-12-03): CI builds and releases the standard variant on prebuilt CEF (Chromium brand, no
  proprietary codecs). The codecs build (custom CEF with proprietary codecs plus our patches: Chrome brands, media
  permission check) is documented in the README for users to build themselves, never distributed (codec patent
  licensing). Claim the Google Chrome brand only in the codecs build: a "Chrome" without H.264 is worse than an honest
  Chromium. Keep everything that works on prebuilt CEF working there; patches only add to it.
* WebGL runs on the real GPU (ANGLE Metal on the Mac); SwiftShader without a GPU would be a strong bot signal.
* Media permissions: CEF's `CheckMediaAccessPermission` always answers "allowed" (libcef `media_access_query.cc`),
  so `enumerateDevices` would expose every camera, microphone and speaker. The `use-fake-ui-for-media-stream=deny`
  switch makes Chromium answer "not allowed": devices are hidden like in Chrome, but camera and microphone then read
  `denied` and `getUserMedia` fails at once (a user who blocked capture). Only a CEF patch gives `prompt` plus hidden
  devices; that patch belongs to the codecs build.
* OSR geometry: without `root_screen_rect` CEF reports `outerWidth/Height` equal to the viewport at (0,0), a classic
  headless signal. `display.rs` reports the real main screen and a virtual Chrome window around the viewport (87 px
  toolbar). `CefScreenInfo` has no color space, so report depth 24: Chrome pairs depth 30 only with HDR.
* Locale: CEF defaults to en-US; `Settings.locale` and `accept_language_list` come from the macOS language list,
  expanded like Chrome (`hu-HU, en-US` → `hu-HU,hu,en-US,en`). `windowless_frame_rate` is 60 (CEF's software OSR
  maximum; the default 30 shows up in `requestAnimationFrame` timing).
* Popup widgets (native `<select>` dropdowns, date pickers) paint separately (`PaintElementType::POPUP`, placed by
  `on_popup_size`). The engine draws them into the tab's frame, so the window and screenshots show them. A popup
  that sticks out of the view is moved inside it, like cefclient does; mouse events over it are shifted back to where
  Chromium placed it (`PageState::to_widget`, applied in `Step::send`). Send all mouse input through `Step::send`.
* The overlay (`crates/ui/src/overlay.rs`) is drawn with egui into the window only, never into the page or the
  screenshots. Its data is `AgentMarks` per tab in core: the runtime records the agent's scheduled mouse steps and
  the target box of reference clicks; the user's own input is not marked. egui asserts that every
  `TexturesDelta` is applied: clear it after uploading, or the process panics.
* Window layout: tab strip on top (`TOP_BAR`), timeline on the right (`TIMELINE_WIDTH`), the page in the rest
  (`View::page_rect`, CSS pixels). The tab's viewport follows the page rectangle, not the window, and the user's
  mouse is mapped into it; events go to egui first and reach the page only when they are over it. A tab of a pair
  shows the pair: `View::slots` puts page A and B side by side under their labels, each scaled down to fit; their
  viewports are never fitted to the window (both must stay alike), so the user's mouse is mapped through the slot's
  scale (`WindowHost::page_point`), and keys go to the page last clicked. The last step's `PairDiff` regions are
  framed over both pages (the "Differences" switch), and timeline entries carry `Action::differs`.
* The timeline lives in core (`Runtime::begin_action` / `end_action`); the MCP server opens one entry per tool call
  (`Ghostpane::begin` / `end`), and references are named from the last snapshot (`Runtime::ref_label`).
* Event loop (`crates/cli/src/driver.rs`): with a display, winit runs the loop (`run_app_on_demand`) and wakes the
  app every 8 ms. On macOS CEF's work runs from an `NSTimer` in the common run-loop modes, never between winit pumps:
  `CefDoMessageLoopWork` dequeues native events and dispatches them to our window, and winit drops events that
  arrive while its handler isn't installed (with `pump_app_events` that lost mouse presses and releases). The event
  loop must outlive `Engine::shutdown`, which still dispatches native events (without winit's delegate: abort).
* egui-winit answers `RedrawRequested` with `repaint: true`; don't pass it to egui, or the window redraws forever.
* `View::render` takes the surface texture before it uploads the page: `queue.write_texture` stages the frame until
  the next `queue.submit`, and a window behind others or minimized gets no surface texture (`Occluded`, `Timeout`), so
  an upload before that check stays in memory for good. With an animated page (60 frames a second, 16 MB each on
  Retina) the service grew to 42 GB in twelve minutes and the Mac hung (watchdog panic, 2026-12-08). Skip such a
  frame without uploading or reconfiguring; `WindowEvent::Occluded` stops redraws until the window shows again.
  `bench/local/window_occluded.py` checks it (macOS, needs a display).
* Memory guard (`crates/cli/src/memguard.rs`, MCP modes): every 2 s the browser process's own footprint
  (`proc_pid_rusage` phys_footprint on macOS, VmRSS + VmSwap on Linux; renderers are Chromium's business) is compared
  with `--memory-limit` (default 40% of the machine's memory, 2–8 GB; 0 turns it off). Above two thirds of it the
  window closes and the webhook gets a `memory` event (once, until it drops to three quarters of that); above the limit
  the process exits with 70, which the service's launchd agent (`KeepAlive.SuccessfulExit=false`,
  `ThrottleInterval` 10 s) or systemd unit (`Restart=on-failure`) restarts. Exiting to be restarted (70, or 75 after
  an upgrade) waits up to 10 s for Chromium's helpers first (`wait_for_children`). After an upgrade on 2026-12-08 the
  new binary's first launch by launchd was killed by macOS ("Code Signature Invalid", "Launch Constraint Violation",
  syspolicyd "cache miss") and the second one, 30 s later, ran; the 0.2.3 upgrade wasn't. The likely cause is the
  first background launch of a newly downloaded ad-hoc signed binary, so the service runs the new binary itself
  before it exits (above).
* Control (`Runtime::control`): the user's click, wheel or key on the page in the window takes over
  (`user_takes_control`); the agent's queued input is cancelled (pressed buttons and keys are released) and core
  refuses agent input and navigation (`USER_IN_CONTROL`) until `hand_back` (the button, closing the window, `hide`,
  a handoff timing out, or the window's last tab closing: `WindowHost::follow(None)` closes the window, since an
  empty one has nothing to show). The MCP action tools wait for control up to a minute (`agent_turn`); `handoff` hands
  over with a message and waits. Mouse moves alone don't take over.
* Remote viewer (`crates/viewer`): `/view` is one embedded page (`view.html`, no build step), `/view/ws` streams
  JSON state, the timeline and JPEG frames. The main thread only publishes (`Publisher::publish`, copies into
  `tokio::watch` channels, nothing while nobody watches, frames at most every 90 ms); scaling and JPEG encoding run on
  the server thread. Overlay and timeline are drawn by the page from the same data as the native window. A binary
  message is the frame's tab id (4 bytes, big-endian) and the JPEG; a pair sends both pages (two frame channels),
  and the state has `pages` (tab, side, URL, marks, viewport) and `pair` (the last step's differences). Each viewer's
  input is read in a task of its own (`socket.split()`): in one `select!` loop the user's clicks waited behind frame
  encoding and sending, and a click or `hand_back` arrived hundreds of milliseconds late (seen with a pair in a
  debug build).
* Viewer input: the page sends pointer, wheel, key and text events (CSS pixels of the tab) over the WebSocket; the
  main thread takes them from `Publisher::events` and applies them like the window's input (`send_user_step`,
  `user_takes_control`). Touch: a tap clicks, a drag scrolls. Wheel `dy` arrives in browser terms (down positive) and
  is negated for CEF. Without a display, `handoff` needs the viewer (`serve` or `mcp --viewer`).
* Recording (`crates/viewer/src/record.rs`): one directory per run (`meta.json`, `actions.jsonl`, `network.jsonl`,
  `marks.jsonl`, `frames/<ms>-t<tab>.jpg`). Frames don't carry the overlay; `marks.jsonl` has the agent's marks per
  tab (each pointer position, clicks, target boxes; CSS pixels like the frames), and the replay page draws them like
  the live viewer. Frames and lines have separate queues and writers: frames a bounded queue (8, a frame is skipped
  when it's full), lines (steps, responses, marks) their own (10 000; marks are dropped rather than wait). With one
  shared queue, sending a mark while JPEG encoding filled it blocked the main thread, which stalled the agent's
  mouse path and recorded it as jumps. The replay page's "Export video" plays the recording onto a canvas (frame,
  marks, a caption with the step and time; pauses over 1.5 s cut) and records it with the browser's MediaRecorder
  (MP4 where supported, else WebM). The replay routes accept only names and frame files the recorder makes
  (`valid_name`, `valid_frame`), so paths can't leave the recordings directory. `bench/local/recording.py` tests it.
* Domain rules (`engine::policy`): `on_before_resource_load` asks `Policy::check` on the IO thread (browser requests
  in `GpResourceRequestHandler`, browserless ones such as service workers through the request context's handler).
  Asked requests return `RV_CONTINUE_ASYNC` and keep their `Callback` until `Policy::decide` or `expire` (2 min) on
  the main thread. Deny wins over allow, then this run's answers; only http(s)/ws(s) hosts are checked. The policy
  must be set on the runtime (`set_policy`) before the first session: contexts and browsers take it at creation.
  Requests are logged at completion (refused ones when refused).
* HTTP auth: bearer header, `ghostpane_token` cookie or `?token=`; a query token gets the cookie set (HttpOnly,
  SameSite=Strict, 30 days) when the token is cookie-safe, so notification links can leave the token out.
* SIGTERM and Ctrl-C reach Chromium's own handler too (tokio chains to it), which ends the process after a clean
  shutdown: code after `driver::run` doesn't run then. `ghostpane-serve.json` (for `ghostpane view`) can therefore be
  stale; `view` checks that the address answers.
* macOS ignores `activateIgnoringOtherApps` since macOS 14: on `show` the window calls `NSApp.activate()` and
  `orderFrontRegardless`, which brings it in front of the app the user works in.
* macOS activation policy: GhostPane starts as an accessory app (`driver::new_event_loop`, winit's
  `with_activation_policy`): no Dock icon or menu bar while it runs in the background, which the service does all day.
  `window::platform::set_window_shown` makes it a regular app while its window is shown and an accessory again when
  the window closes or hides.
* Software OSR (`on_paint`, BGRA buffer) is used for now: frames don't depend on a window or GPU device. Page WebGL
  still runs on the real GPU (ANGLE Metal on the Mac). OSR's default background is transparent (alpha 0), so
  `BrowserSettings.background_color` is set to opaque white like Chrome; PNG viewers hide this bug, the window doesn't.
* Linux (verified 2026-12-04 on CachyOS x86_64, NVIDIA A4000): without `DISPLAY`/`WAYLAND_DISPLAY` CEF fails to
  start ("Missing X server"), and so does winit's event loop. GhostPane then switches to `ozone-platform=headless`. With a GPU
  (a `/dev/dri/renderD*` node) ANGLE runs on Vulkan (`use-angle=vulkan`, `enable-features=Vulkan`) and WebGL reports
  the real GPU; without one (servers, CI) on SwiftShader (`use-angle=swiftshader`; WebGL reports SwiftShader, a strong
  bot signal). ANGLE-on-Vulkan without a GPU made the GPU process fail to start in a loop (missing `VK_KHR_surface`
  in SwiftShader's Vulkan), which starved the browser and lost DevTools results. `--enable-unsafe-swiftshader` stays
  off: Chromium may later drop WebGL on SwiftShader without it. No Xvfb needed; `show` answers `err show: no
  display`. With a display (KDE Wayland) the window works. The window's `app_id` / `WM_CLASS` is `ghostpane`
  and X11 gets the icon from the window. Wayland shows the icon only from an installed `ghostpane.desktop` (the `.deb` and the
  AUR package install it; KDE shows a generic "W" otherwise). The release build's frame rate on Linux is still to be measured
  (47 fps in a debug build in the VM).
* Linux sandbox: Ubuntu 23.10+ restricts unprivileged user namespaces (AppArmor), so Chromium falls back to the SUID
  helper `chrome-sandbox`, which must be root-owned with mode 4755, else it aborts at start. CI lifts the restriction
  (`kernel.apparmor_restrict_unprivileged_userns=0`); packages must handle it (SUID helper or an AppArmor profile).
  Never add `--no-sandbox`.
* `GHOSTPANE_CHROMIUM_SWITCHES` passes extra Chromium switches for experiments (development only; remote debugging
  and `enable-automation` are refused).

## Building and running

macOS:

```sh
source ~/.cargo/env
export PATH="$PWD/.tools/bin:$PATH"     # cmake + ninja (project venv) for the CEF wrapper build
cargo run -p ghostpane-macos-bundle     # builds ghostpane and target/bundle/GhostPane.app
target/bundle/GhostPane.app/Contents/MacOS/ghostpane [--show] URL < commands.txt
```

Linux (details in README "Building"): `packaging/linux/package.sh [--deb]` builds the release tarball (and `.deb`)
into `target/package/`: the binary next to the CEF files, found through `rpath $ORIGIN` (`crates/cli/build.rs`);
`libcef.so` is stripped (1.5 GB with debug info). For quick debug runs, copy `target/debug/ghostpane` into such a
directory. Without `DISPLAY`/`WAYLAND_DISPLAY` it runs headless.

`ghostpane mcp [--profiles DIR]` serves the browser tools over MCP on stdin/stdout (`crates/mcp`; stdout belongs to
the protocol, so nothing else may print there). Register it in Claude Code with an absolute profiles directory, e.g.
`claude mcp add ghostpane -- $PWD/target/bundle/GhostPane.app/Contents/MacOS/ghostpane mcp --profiles $PWD/profiles`.
`ghostpane serve [--listen ADDR] [--token-file PATH]` serves the same tools over streamable HTTP
(`crates/mcp/src/http.rs`, axum + rmcp); a token is required off loopback, and on loopback rmcp's `Host` check stays
on (DNS rebinding). `bench/local/mcp_smoke.py --http` tests it. Without arguments, GhostPane reads development
commands from stdin instead.

The binary only runs from the bundle (it loads the framework relative to itself). Commands come one per line on stdin
(`ghostpane --help`) and act on the active tab (`tab-new`, `tab ID`, `tabs`, `tab-close`; `snapshot [PATH]`,
`click-ref eN`, `type-ref eN TEXT`, `eval EXPR` in an isolated world); results and events go to
stdout as `ok …`, `err …`, `event …` lines (load events carry `tab=N`, captures `id=N` in the session's store).
`GHOSTPANE_CEF_LOG=1`
enables Chromium logging to stderr, `GHOSTPANE_DEBUG=1` traces DevTools calls (sent, answered, expired). The
`bench/local` scripts write GhostPane's stderr into `$GHOSTPANE_TEST_LOGS` when set; CI uploads them when a job fails. Verify page rendering with `shot PATH`; to check the window itself, capture only
that window (`screencapture -l <window id>`), never the whole screen (the developer's other apps are on it).

## Testing

* `bench/local/` is a local smoke test (no network beyond 127.0.0.1); run it after engine changes, and
  `bench/local/mcp_smoke.py` (and `--http`) after changes to the MCP tools (it calls every tool over stdio or HTTP).
  `bench/local/viewer_handoff.py` tests a handoff through the remote viewer and the webhook, and
  `bench/local/domain_rules.py` the domain rules, approval and request log, `bench/local/tab_ownership.py` that
  tabs close with their HTTP session and after the idle timeout, `bench/local/shared_service.py` the `mcp --shared`
  bridge, `bench/local/compare.py` compare mode (a pair on two local servers with different pages; run them
  headless), `bench/local/authenticator.py` the virtual authenticator (passkeys on a `localhost` page),
  `bench/local/viewport.py` tab sizes (`--window` also checks the window; macOS or a Linux desktop),
  `bench/local/window_last_tab.py` that the window closes with its last tab and with its close button (macOS with
  a display, System Events). `bench/local/window_occluded.py` checks that a hidden window doesn't keep the page's
  frames (macOS with a display; run it after changes to the window). `bench/local/memory_guard.py` checks the
  memory limit's exit, message, webhook and that no helper outlives it.
* `bench/perf/soak.py` runs GhostPane under steady load per scenario (idle, animated page, shown and covered window,
  tab churn, tool loop, polling page, viewer, recording, sessions) and fails on sustained growth of the browser
  process (slope and late-vs-early median both over `--max-slope`). Memory steps up for the first 2–3 minutes and
  then levels off, so short runs need a loose limit: CI runs 60 s per scenario at 60 MB/min (Linux without a window,
  macOS the window ones), the nightly `Soak` workflow 15 minutes at 5 MB/min (only when `development`'s code changed
  since its last success). Run it after changes to rendering, the
  window, the viewer or long-lived state (`bench/perf/README.md`). `bench/local/service_check.sh` installs the real launchd or systemd service, uses it
  and removes it (CI runs it against the packages; locally set `$GHOSTPANE_HOME` to a scratch directory).
* `bench/fingerprint/run.py [--show] [--check]` compares GhostPane's fingerprint with the installed Chrome (macOS
  or a Linux desktop), fresh profiles each; run it after changes that touch what the page can observe. `--check`
  fails on a difference `bench/fingerprint/expected.json` doesn't list (with a reason per entry); CI runs it on the
  macOS runner's preinstalled Chrome. Keep `expected.json` in step with the "Still open" list above. A user agent
  one Chrome major version behind passes with a note (the runner's Chrome updates before CEF follows; seen with
  Chrome 159 against CEF 158 on 2026-12-17); two behind fails.
* Hit real sites sparingly (a handful of requests, no loops), especially protected ones: getting rate limited or
  flagged spoils the benchmark.
* Benchmark baseline is the installed Google Chrome; results go into `bench/README.md` as a table.
* Never use anyone's personal browser profile; GhostPane profiles live under `profiles/` (gitignored).
* `profiles/` is CEF's root cache directory, like Chrome's "User Data": each session's profile is a request context in
  `profiles/<name>`, the global context uses `profiles/default`. Profiles created before 2026-12-04 kept their data in
  `profiles/<name>/Default/` and start empty under the new layout (sites ask for consent again).

## Layout (`engine`, `core`, `mcp`, `ui`, `viewer` and `cli` exist)

```
crates/engine/     CEF integration: app, browser hosts, OSR, input, request/response handlers, devtools calls
crates/core/       sessions, tabs, profiles, network store, snapshot + refs, action results, recording
crates/ui/         native window: page view, overlay, panels (winit, wgpu, egui)
crates/viewer/     remote live view (axum + WebSocket) and its small web UI
crates/mcp/        MCP server (stdio + HTTP, `rmcp`)
crates/cli/        `ghostpane` binary (also the CEF subprocess entry point)
packaging/         per-OS bundling (`macos-bundle`: .app with CEF framework and helpers)
bench/             bot-protection / SPA benchmark: site list, runner, results
examples/          e.g. sofascore player stats for one match
```

Rust stable, edition 2024, Cargo workspace.
