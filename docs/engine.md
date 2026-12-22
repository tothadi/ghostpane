# Engine (CEF)

How GhostPane drives Chromium through CEF (`crates/engine`): handlers, contexts, page access, rendering, network
capture and domain rules.

## cef-rs handlers

cef-rs installs **every** callback of a handler you implement; methods you don't override return the Rust zero
value, which can differ from CEF's C++ default. Example: `on_before_resource_load` defaults to `RV_CANCEL`, so a
`ResourceRequestHandler` without that override aborts every request (`ERR_ABORTED`). Check the zero default of each
method on a handler you add.

## One process per profiles root

One GhostPane process per profiles root: Chromium's singleton lock (`SingletonLock` -> `host-pid`) makes a second
process hand over and exit, printing "Opening in existing browser session" on stdout. `Engine::start` checks the
lock and fails with a clear message; give parallel instances (tests, a second agent) their own `--profiles`.

## The profiles directory

`profiles/` is CEF's root cache directory, like Chrome's "User Data": each session's profile is a request context in
`profiles/<name>`, the global context uses `profiles/default`. Profiles created before 2026-12-04 kept their data in
`profiles/<name>/Default/` and start empty under the new layout (sites ask for consent again).

## Request contexts

Request contexts (one per profile) initialize asynchronously; `Runtime::open_tab` returns `NOT_READY` until
`on_request_context_initialized`, and callers retry. Creating a browser on an uninitialized context fails.

## Software OSR

Software OSR (`on_paint`, BGRA buffer) is used for now: frames don't depend on a window or GPU device. Page WebGL
still runs on the real GPU (ANGLE Metal on the Mac). OSR's default background is transparent (alpha 0), so
`BrowserSettings.background_color` is set to opaque white like Chrome; PNG viewers hide this bug, the window doesn't.

## Popup widgets

Popup widgets (native `<select>` dropdowns, date pickers) paint separately (`PaintElementType::POPUP`, placed by
`on_popup_size`). The engine draws them into the tab's frame, so the window and screenshots show them. A popup
that sticks out of the view is moved inside it, like cefclient does; mouse events over it are shifted back to where
Chromium placed it (`PageState::to_widget`, applied in `Step::send`). Send all mouse input through `Step::send`.

## Page access through in-process DevTools

Page access goes through in-process DevTools calls (`engine::devtools`, `SendDevToolsMessage`, results via a
message observer): snapshot from `Accessibility.getFullAXTree`, clicks on references via
`DOM.scrollIntoViewIfNeeded` + `DOM.getContentQuads` (works for text nodes too) and host mouse events, scripts via
`Page.createIsolatedWorld` + `Runtime.evaluate` with that context. Never call `Runtime.enable` (page-visible).

## Snapshot references

Snapshot references also cover visible text: sites make plain `div`s clickable, which the accessibility tree doesn't
mark. References are valid until the tab's next snapshot.

## Mouse paths

Mouse paths cross whatever lies between start and target and trigger hover menus on the way (sofascore's top nav
opened over the target and swallowed the click). New tabs start the pointer at the viewport centre; an occlusion
check before the click (`DOM.getNodeForLocation`) is a possible next step.

## Network capture and the network store

Network capture: CEF resource request handler + response filter, not the DevTools Network domain.
HEAD requests are not captured (no body): sofascore probes every data endpoint with HEAD before the GET, which
looked like empty copies of responses in the store.
`ResponseFilter::filter` returns `DONE` when no output is pending and `NEED_MORE_DATA` when it is; CEF also calls it
with empty input between chunks, so an empty call does not mean end of body. Finalize a capture only in
`on_resource_load_complete`, otherwise bodies come out truncated (0 bytes or 64 KB).
The store is a `NetLog` per session (`engine::browser`): ids count up and stay valid while kept, the oldest go above
2000 responses or 256 MB of bodies. Use `next_id()` as the "new since" cursor and `since(id)` / `get(id)`, never
positions; `network_get` on a dropped id says so.

## Domain rules

Domain rules (`engine::policy`): `on_before_resource_load` asks `Policy::check` on the IO thread (browser requests
in `GpResourceRequestHandler`, browserless ones such as service workers through the request context's handler).
Asked requests return `RV_CONTINUE_ASYNC` and keep their `Callback` until `Policy::decide` or `expire` (2 min) on
the main thread. Deny wins over allow, then this run's answers; only http(s)/ws(s) hosts are checked. The policy
must be set on the runtime (`set_policy`) before the first session: contexts and browsers take it at creation.
Requests are logged at completion (refused ones when refused).
