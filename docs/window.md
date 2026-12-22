# Native window

The window (`crates/ui`, `crates/cli/src/driver.rs`): layout, overlay, timeline, event loop, rendering and the
user taking control.

## Layout

Window layout: tab strip on top (`TOP_BAR`), timeline on the right (`TIMELINE_WIDTH`), the page in the rest
(`View::page_rect`, CSS pixels). The tab's viewport follows the page rectangle, not the window, and the user's
mouse is mapped into it; events go to egui first and reach the page only when they are over it. A tab of a pair
shows the pair: `View::slots` puts page A and B side by side under their labels, each scaled down to fit; their
viewports are never fitted to the window (both must stay alike), so the user's mouse is mapped through the slot's
scale (`WindowHost::page_point`), and keys go to the page last clicked. The last step's `PairDiff` regions are
framed over both pages (the "Differences" switch), and timeline entries carry `Action::differs`.

## The overlay

The overlay (`crates/ui/src/overlay.rs`) is drawn with egui into the window only, never into the page or the
screenshots. Its data is `AgentMarks` per tab in core: the runtime records the agent's scheduled mouse steps and
the target box of reference clicks; the user's own input is not marked. egui asserts that every
`TexturesDelta` is applied: clear it after uploading, or the process panics.

## The timeline

The timeline lives in core (`Runtime::begin_action` / `end_action`); the MCP server opens one entry per tool call
(`Ghostpane::begin` / `end`), and references are named from the last snapshot (`Runtime::ref_label`).

## Control: takeover and hand-back

Control (`Runtime::control`): the user's click, wheel or key on the page in the window takes over
(`user_takes_control`); the agent's queued input is cancelled (pressed buttons and keys are released) and core
refuses agent input and navigation (`USER_IN_CONTROL`) until `hand_back` (the button, closing the window, `hide`,
a handoff timing out, or the window's last tab closing: `WindowHost::follow(None)` closes the window, since an
empty one has nothing to show). The MCP action tools wait for control up to a minute (`agent_turn`); `handoff` hands
over with a message and waits. Mouse moves alone don't take over.

## Event loop

Event loop (`crates/cli/src/driver.rs`): with a display, winit runs the loop (`run_app_on_demand`) and wakes the
app every 8 ms. On macOS CEF's work runs from an `NSTimer` in the common run-loop modes, never between winit pumps:
`CefDoMessageLoopWork` dequeues native events and dispatches them to our window, and winit drops events that
arrive while its handler isn't installed (with `pump_app_events` that lost mouse presses and releases). The event
loop must outlive `Engine::shutdown`, which still dispatches native events (without winit's delegate: abort).

## Redraws

egui-winit answers `RedrawRequested` with `repaint: true`; don't pass it to egui, or the window redraws forever.

## Hidden windows and frame uploads

`View::render` takes the surface texture before it uploads the page: `queue.write_texture` stages the frame until
the next `queue.submit`, and a window behind others or minimized gets no surface texture (`Occluded`, `Timeout`), so
an upload before that check stays in memory for good. With an animated page (60 frames a second, 16 MB each on
Retina) the service grew to 42 GB in twelve minutes and the Mac hung (watchdog panic, 2026-12-08). Skip such a
frame without uploading or reconfiguring; `WindowEvent::Occluded` stops redraws until the window shows again.
`bench/local/window_occluded.py` checks it (macOS, needs a display).

## macOS: bringing the window to the front

macOS ignores `activateIgnoringOtherApps` since macOS 14: on `show` the window calls `NSApp.activate()` and
`orderFrontRegardless`, which brings it in front of the app the user works in.

## macOS: activation policy

macOS activation policy: GhostPane starts as an accessory app (`driver::new_event_loop`, winit's
`with_activation_policy`): no Dock icon or menu bar while it runs in the background, which the service does all day.
`window::platform::set_window_shown` makes it a regular app while its window is shown and an accessory again when
the window closes or hides.
