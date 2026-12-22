# Remote viewer and recording

The browser-based live view (`crates/viewer`), its input, and recording and replay.

## The remote viewer

Remote viewer (`crates/viewer`): `/view` is one embedded page (`view.html`, no build step), `/view/ws` streams
JSON state, the timeline and JPEG frames. The main thread only publishes (`Publisher::publish`, copies into
`tokio::watch` channels, nothing while nobody watches, frames at most every 90 ms); scaling and JPEG encoding run on
the server thread. Overlay and timeline are drawn by the page from the same data as the native window. A binary
message is the frame's tab id (4 bytes, big-endian) and the JPEG; a pair sends both pages (two frame channels),
and the state has `pages` (tab, side, URL, marks, viewport) and `pair` (the last step's differences). Each viewer's
input is read in a task of its own (`socket.split()`): in one `select!` loop the user's clicks waited behind frame
encoding and sending, and a click or `hand_back` arrived hundreds of milliseconds late (seen with a pair in a
debug build).

## Viewer input

Viewer input: the page sends pointer, wheel, key and text events (CSS pixels of the tab) over the WebSocket; the
main thread takes them from `Publisher::events` and applies them like the window's input (`send_user_step`,
`user_takes_control`). Touch: a tap clicks, a drag scrolls. Wheel `dy` arrives in browser terms (down positive) and
is negated for CEF. Without a display, `handoff` needs the viewer (`serve` or `mcp --viewer`).

## Recording and replay

Recording (`crates/viewer/src/record.rs`): one directory per run (`meta.json`, `actions.jsonl`, `network.jsonl`,
`marks.jsonl`, `frames/<ms>-t<tab>.jpg`). Frames don't carry the overlay; `marks.jsonl` has the agent's marks per
tab (each pointer position, clicks, target boxes; CSS pixels like the frames), and the replay page draws them like
the live viewer. Frames and lines have separate queues and writers: frames a bounded queue (8, a frame is skipped
when it's full), lines (steps, responses, marks) their own (10 000; marks are dropped rather than wait). With one
shared queue, sending a mark while JPEG encoding filled it blocked the main thread, which stalled the agent's
mouse path and recorded it as jumps. The replay page's "Export video" plays the recording onto a canvas (frame,
marks, a caption with the step and time; pauses over 1.5 s cut) and records it with the browser's MediaRecorder
(MP4 where supported, else WebM). The replay routes accept only names and frame files the recorder makes
(`valid_name`, `valid_frame`), so paths can't leave the recordings directory. `bench/local/recording.py` tests it.
