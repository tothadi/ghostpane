//! Remote viewer: a running session's live view in any browser, for headless servers and for
//! watching from another device. `/view` serves one embedded page; `/view/ws` streams the shown
//! tab's frames (its tab id in 4 bytes, then a JPEG in CSS pixels; both pages of a pair), the agent's
//! marks, the tabs, who has control, a pair's differences and the timeline.
//!
//! The browser runs on the main thread, the viewer on the HTTP server's thread. The main thread only
//! publishes: [`Publisher::publish`] copies the latest frame and state into watch channels, and only
//! when someone is watching. Encoding happens on the viewer's side. What the user does in the page
//! (mouse, touch, wheel, keys, hand-back) comes back as [`ViewerEvent`]s for the main thread to apply.

mod record;

pub use record::Recorder;

use axum::Router;
use axum::extract::{Path as UrlPath, State};
use axum::http::{StatusCode, header};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use ghostpane_core::{Control, Runtime, TabId};
use serde_json::{Value, json};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

const PAGE: &str = include_str!("view.html");
const REPLAY: &str = include_str!("replay.html");
/// At most this many frames per second go out.
const FRAME_INTERVAL: Duration = Duration::from_millis(90);
const JPEG_QUALITY: u8 = 72;

/// A frame as painted (BGRA, physical pixels), for the viewer to scale down and encode.
pub struct RawFrame {
    width: u32,
    height: u32,
    /// Device pixels per CSS pixel, rounded: the encoder scales down by this.
    factor: u32,
    bgra: Vec<u8>,
}

impl RawFrame {
    /// Copies a painted frame of a page rendered at `scale` device pixels per CSS pixel.
    fn copy(frame: &ghostpane_core::PaintFrame, scale: f32) -> Self {
        RawFrame {
            width: frame.width,
            height: frame.height,
            factor: scale.round().max(1.0) as u32,
            bgra: frame.bgra.clone(),
        }
    }
}

/// The user's input in the viewer, in CSS pixels of the tab's page.
#[derive(Debug, Clone, PartialEq)]
pub enum ViewerEvent {
    PointerMove { tab: TabId, x: i32, y: i32 },
    PointerDown { tab: TabId, x: i32, y: i32 },
    PointerUp { tab: TabId, x: i32, y: i32 },
    /// Wheel deltas as the browser reports them (positive `dy` scrolls down).
    Wheel { tab: TabId, x: i32, y: i32, dx: i32, dy: i32 },
    /// A named key: enter, tab, backspace, escape, left, right, up, down.
    Key { tab: TabId, key: String },
    Text { tab: TabId, text: String },
    HandBack,
    /// The user's answer about a domain.
    Approve { host: String, allow: bool, always: bool },
}

/// A tab's frame on its way to the viewer's clients.
type TabFrame = (TabId, Arc<RawFrame>);

/// What the main thread publishes and the viewer's clients read.
pub struct Hub {
    state: watch::Sender<Arc<String>>,
    timeline: watch::Sender<Arc<String>>,
    /// The shown page's latest frame, and page B's when a pair is shown, with their tabs.
    frames: [watch::Sender<Option<TabFrame>>; 2],
    /// The tab the viewer shows, chosen in the page (all viewers share it).
    selected: Mutex<Option<TabId>>,
    events_tx: Mutex<mpsc::Sender<ViewerEvent>>,
    events_rx: Mutex<mpsc::Receiver<ViewerEvent>>,
}

impl Hub {
    pub fn new() -> Arc<Self> {
        let (events_tx, events_rx) = mpsc::channel();
        Arc::new(Hub {
            state: watch::channel(Arc::new(String::new())).0,
            timeline: watch::channel(Arc::new(String::new())).0,
            frames: [watch::channel(None).0, watch::channel(None).0],
            selected: Mutex::new(None),
            events_tx: Mutex::new(events_tx),
            events_rx: Mutex::new(events_rx),
        })
    }

    fn watching(&self) -> bool {
        self.state.receiver_count() > 0
    }
}

/// The main thread's side: call [`Publisher::publish`] after every round of work.
pub struct Publisher {
    hub: Arc<Hub>,
    timeline_seq: Option<u64>,
    state_sig: Option<u64>,
    /// What each frame channel last carried (tab, paint count), and when.
    frames: [Option<(TabId, u64)>; 2],
    frames_at: [Instant; 2],
    watched: bool,
}

impl Publisher {
    pub fn new(hub: Arc<Hub>) -> Self {
        Publisher {
            hub,
            timeline_seq: None,
            state_sig: None,
            frames: [None, None],
            frames_at: [Instant::now(); 2],
            watched: false,
        }
    }

    /// What the user did in the viewer since the last call.
    pub fn events(&self) -> Vec<ViewerEvent> {
        self.hub.events_rx.lock().unwrap().try_iter().collect()
    }

    /// Shows `tab` in the viewer (e.g. the tab of a handoff).
    pub fn select(&self, tab: TabId) {
        *self.hub.selected.lock().unwrap() = Some(tab);
    }

    /// Publishes what changed: the timeline, the state (tabs, control, marks) and, at most every
    /// [`FRAME_INTERVAL`], the shown tab's frame. `fallback` is the tab to show when the viewer hasn't
    /// chosen one (the window's tab).
    pub fn publish(&mut self, rt: &Runtime, fallback: Option<TabId>) {
        let watching = self.hub.watching();
        if !watching {
            self.watched = false;
            return;
        }
        if !self.watched {
            // A new watcher: send everything again.
            self.watched = true;
            self.timeline_seq = None;
            self.state_sig = None;
            self.frames = [None, None];
        }
        // The viewer's choice, else the window's tab, else the tab the agent acted on last.
        let selected = *self.hub.selected.lock().unwrap();
        let open = |t: &TabId| rt.tab(*t).is_ok();
        let shown = selected
            .filter(open)
            .or(fallback.filter(open))
            .or_else(|| rt.timeline().iter().rev().filter_map(|a| a.tab).find(open))
            .or_else(|| rt.tabs().last().map(|t| t.id));

        if self.timeline_seq != Some(rt.timeline_seq()) {
            self.timeline_seq = Some(rt.timeline_seq());
            self.hub.timeline.send_replace(Arc::new(timeline_json(rt).to_string()));
        }

        let sig = state_signature(rt, shown);
        if self.state_sig != Some(sig) {
            self.state_sig = Some(sig);
            self.hub.state.send_replace(Arc::new(state_json(rt, shown).to_string()));
        }

        for (slot, tab) in shown_pages(rt, shown).into_iter().enumerate().take(2) {
            let Ok(t) = rt.tab(tab) else { continue };
            let frame = t.page().frame.borrow();
            let key = (t.id, frame.seq);
            if frame.width == 0 || self.frames[slot] == Some(key) || self.frames_at[slot].elapsed() < FRAME_INTERVAL {
                continue;
            }
            let scale = t.page().viewport.get().map_or(1.0, |vp| vp.scale);
            let raw = RawFrame::copy(&frame, scale);
            self.frames[slot] = Some(key);
            self.frames_at[slot] = Instant::now();
            self.hub.frames[slot].send_replace(Some((t.id, Arc::new(raw))));
        }
    }
}

/// The pages the viewer shows for `shown`: the tab, or both tabs of its pair (A first).
fn shown_pages(rt: &Runtime, shown: Option<TabId>) -> Vec<TabId> {
    let Some(tab) = shown else { return Vec::new() };
    match rt.pair_of(tab).and_then(|p| rt.pair(p).ok()) {
        Some(p) => vec![p.a, p.b],
        None => vec![tab],
    }
}

/// Changes whenever the state message would (ages of marks aside).
fn state_signature(rt: &Runtime, shown: Option<TabId>) -> u64 {
    let mut h = DefaultHasher::new();
    shown.hash(&mut h);
    for t in rt.tabs() {
        (t.id, t.title(), t.url()).hash(&mut h);
    }
    for t in shown_pages(rt, shown).into_iter().filter_map(|t| rt.tab(t).ok()) {
        t.marks().seq.hash(&mut h);
        t.page().viewport.get().map(|vp| (vp.width, vp.height)).hash(&mut h);
    }
    if let Some(p) = shown.and_then(|t| rt.pair_of(t)).and_then(|p| rt.pair(p).ok()) {
        p.diff.as_ref().map(|d| d.seq).hash(&mut h);
    }
    match rt.control() {
        Control::Agent => 0u8.hash(&mut h),
        Control::User { request, .. } => (1u8, request).hash(&mut h),
    }
    rt.policy().map(|p| p.seq()).hash(&mut h);
    h.finish()
}

fn state_json(rt: &Runtime, shown: Option<TabId>) -> Value {
    let now = Instant::now();
    let tabs: Vec<Value> = rt.tabs().map(|t| json!({ "id": t.id, "title": t.title(), "url": t.url() })).collect();
    let marks_of = |t: &ghostpane_core::Tab| {
        let m = t.marks();
        let age = |at: Instant| now.duration_since(at).as_millis() as u64;
        json!({
            "pointer": m.pointer,
            "clicks": m.clicks.iter().map(|(at, x, y)| json!([age(*at), x, y])).collect::<Vec<_>>(),
            "target": m.target.map(|(at, r)| json!([age(at), r[0], r[1], r[2], r[3]])),
        })
    };
    let viewport_of = |t: &ghostpane_core::Tab| t.page().viewport.get().map(|vp| json!([vp.width, vp.height]));
    let (marks, viewport) = match shown.and_then(|t| rt.tab(t).ok()) {
        Some(t) => (marks_of(t), viewport_of(t)),
        None => (Value::Null, None),
    };
    // The pages shown: one, or a pair's A and B side by side.
    let pair = shown.and_then(|t| rt.pair_of(t)).and_then(|p| rt.pair(p).ok());
    let pages: Vec<Value> = shown_pages(rt, shown)
        .into_iter()
        .filter_map(|t| rt.tab(t).ok())
        .zip(["A", "B"])
        .map(|(t, side)| {
            json!({
                "tab": t.id, "side": pair.map(|_| side), "url": t.url(),
                "marks": marks_of(t), "viewport": viewport_of(t),
            })
        })
        .collect();
    let pair = pair.map(|p| {
        let diff = p.diff.as_ref();
        json!({
            "id": p.id, "a": p.a, "b": p.b,
            "compared": diff.is_some(),
            "differs": diff.is_some_and(|d| d.differs),
            "regions": diff.map(|d| d.regions.clone()).unwrap_or_default(),
            "lines": diff.map(|d| d.lines.clone()).unwrap_or_default(),
        })
    });
    let control = match rt.control() {
        Control::Agent => json!({ "user": false }),
        Control::User { request, .. } => json!({ "user": true, "request": request }),
    };
    let questions: Vec<Value> = rt
        .policy()
        .map(|p| p.questions())
        .unwrap_or_default()
        .into_iter()
        .map(|q| json!({ "host": q.host, "url": q.url, "tab": q.tab, "requests": q.requests }))
        .collect();
    json!({
        "type": "state", "tabs": tabs, "shown": shown, "marks": marks, "viewport": viewport, "control": control,
        "questions": questions, "pages": pages, "pair": pair,
    })
}

fn timeline_json(rt: &Runtime) -> Value {
    let now = (Instant::now(), SystemTime::now());
    let actions: Vec<Value> = rt
        .timeline()
        .iter()
        .map(|a| {
            let when = now.1 - now.0.duration_since(a.at);
            let at_ms = when.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
            let (status, error) = match &a.outcome {
                None => ("running", None),
                Some(Ok(())) => ("ok", None),
                Some(Err(e)) => ("error", Some(e.as_str())),
            };
            json!({
                "id": a.id, "tab": a.tab, "at": at_ms, "tool": a.tool, "detail": a.detail,
                "reason": a.reason, "status": status, "error": error, "differs": a.differs,
            })
        })
        .collect();
    json!({ "type": "timeline", "actions": actions })
}

#[derive(Clone)]
struct AppState {
    hub: Arc<Hub>,
    /// Where recordings are written (`--record DIR`), if recording is on.
    recordings: Option<Arc<PathBuf>>,
}

/// The viewer's routes: `/view`, `/view/ws` and the recordings (`/recordings/...`). Put them behind the
/// server's token.
pub fn router(hub: Arc<Hub>, recordings: Option<PathBuf>) -> Router {
    Router::new()
        .route("/view", get(|| async { Html(PAGE) }))
        .route("/view/ws", get(socket))
        .route("/recordings", get(recording_list))
        .route("/recordings/{name}", get(replay_page))
        .route("/recordings/{name}/index.json", get(recording_index))
        .route("/recordings/{name}/frames/{file}", get(recording_frame))
        .with_state(AppState { hub, recordings: recordings.map(Arc::new) })
}

async fn socket(State(app): State<AppState>, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |socket| client(app.hub, socket)).into_response()
}

/// The recordings, newest first, as a small HTML page.
async fn recording_list(State(app): State<AppState>) -> Response {
    let Some(dir) = app.recordings else {
        return Html(list_page("Recording is off. Start GhostPane with <code>--record DIR</code>.", &[])).into_response();
    };
    let entries = tokio::task::spawn_blocking(move || {
        let mut names: Vec<String> = fs_names(&dir).into_iter().filter(|n| record::valid_name(n)).collect();
        names.sort_unstable_by(|a, b| b.cmp(a));
        names
            .into_iter()
            .map(|name| {
                let d = dir.join(&name);
                let actions = std::fs::read_to_string(d.join("actions.jsonl")).map_or(0, |t| t.lines().count());
                let frames = fs_names(&d.join("frames")).len();
                (name, actions, frames)
            })
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    let note = if entries.is_empty() { "No recordings yet." } else { "" };
    Html(list_page(note, &entries)).into_response()
}

fn list_page(note: &str, entries: &[(String, usize, usize)]) -> String {
    let rows: String = entries
        .iter()
        .map(|(name, actions, frames)| {
            format!(
                "<a class=\"rec\" href=\"/recordings/{name}\"><span>{}</span><span class=\"meta\">{actions} actions · {frames} frames</span></a>",
                name.replacen('T', " ", 1).replace('Z', " UTC")
            )
        })
        .collect();
    format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>Recordings – GhostPane</title><style>
body {{ margin: 0; background: #16191d; color: #e6e8eb; font: 13px/1.4 system-ui, -apple-system, sans-serif; }}
header {{ height: 36px; display: flex; align-items: center; gap: 12px; padding: 0 16px; border-bottom: 1px solid rgba(255,255,255,.07); }}
a {{ color: inherit; text-decoration: none; }} header a {{ color: #a3aab3; }} header a:hover {{ color: #e6e8eb; }}
main {{ max-width: 720px; margin: 24px auto; padding: 0 16px; }}
.rec {{ display: flex; justify-content: space-between; padding: 10px 12px; border-radius: 8px; }}
.rec:hover {{ background: #22262b; }} .meta, p {{ color: #6f7781; font-family: ui-monospace, Menlo, monospace; font-size: 12px; }}
code {{ color: #a3aab3; }}
</style></head><body><header><a href="/view">Live view</a><span>Recordings</span></header>
<main>{rows}<p>{note}</p></main></body></html>"#
    )
}

fn fs_names(dir: &std::path::Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .map(|it| it.filter_map(|e| e.ok()?.file_name().into_string().ok()).collect())
        .unwrap_or_default()
}

/// The recording's directory, if `name` is a valid recording name and exists.
fn recording_dir(app: &AppState, name: &str) -> Option<PathBuf> {
    let dir = app.recordings.as_ref()?.join(name);
    (record::valid_name(name) && dir.is_dir()).then_some(dir)
}

async fn replay_page(State(app): State<AppState>, UrlPath(name): UrlPath<String>) -> Response {
    match recording_dir(&app, &name) {
        Some(_) => Html(REPLAY).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Everything the player needs but the images: frames (time, tab, file), actions, responses.
async fn recording_index(State(app): State<AppState>, UrlPath(name): UrlPath<String>) -> Response {
    let Some(dir) = recording_dir(&app, &name) else { return StatusCode::NOT_FOUND.into_response() };
    let index = tokio::task::spawn_blocking(move || {
        let mut frames: Vec<(u64, TabId, String)> = fs_names(&dir.join("frames"))
            .into_iter()
            .filter(|f| record::valid_frame(f))
            .filter_map(|f| {
                let (t, tab) = f.trim_end_matches(".jpg").split_once("-t")?;
                Some((t.parse().ok()?, tab.parse().ok()?, f))
            })
            .collect();
        frames.sort();
        let lines = |file: &str| -> Vec<Value> {
            std::fs::read_to_string(dir.join(file))
                .unwrap_or_default()
                .lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect()
        };
        let meta: Value = std::fs::read_to_string(dir.join("meta.json"))
            .ok()
            .and_then(|m| serde_json::from_str(&m).ok())
            .unwrap_or_default();
        json!({
            "meta": meta,
            "frames": frames.iter().map(|(t, tab, f)| json!([t, tab, f])).collect::<Vec<_>>(),
            "actions": lines("actions.jsonl"),
            "network": lines("network.jsonl"),
            "marks": lines("marks.jsonl"),
        })
    })
    .await
    .unwrap_or_default();
    ([(header::CONTENT_TYPE, "application/json")], index.to_string()).into_response()
}

async fn recording_frame(State(app): State<AppState>, UrlPath((name, file)): UrlPath<(String, String)>) -> Response {
    let Some(dir) = recording_dir(&app, &name) else { return StatusCode::NOT_FOUND.into_response() };
    if !record::valid_frame(&file) {
        return StatusCode::NOT_FOUND.into_response();
    }
    match tokio::task::spawn_blocking(move || std::fs::read(dir.join("frames").join(file))).await {
        Ok(Ok(bytes)) => ([(header::CONTENT_TYPE, "image/jpeg")], bytes).into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// One viewer: its input is read in a task of its own, so the user's clicks and keys never wait behind a frame
/// being encoded or sent (a pair's two pages send twice the frames).
async fn client(hub: Arc<Hub>, socket: WebSocket) {
    use futures_util::StreamExt;
    let (tx, mut rx) = socket.split();
    let input_hub = hub.clone();
    let mut input = tokio::spawn(async move {
        while let Some(Ok(message)) = rx.next().await {
            match message {
                Message::Text(text) => on_message(&input_hub, &text),
                Message::Close(_) => break,
                _ => {}
            }
        }
    });
    tokio::select! {
        _ = send_updates(hub, tx) => input.abort(),
        _ = &mut input => {}
    }
}

/// Sends the state, the timeline and the frames as they change, until the viewer goes away.
async fn send_updates(hub: Arc<Hub>, mut socket: futures_util::stream::SplitSink<WebSocket, Message>) {
    use futures_util::SinkExt;
    let mut state = hub.state.subscribe();
    let mut timeline = hub.timeline.subscribe();
    let mut frame_a = hub.frames[0].subscribe();
    let mut frame_b = hub.frames[1].subscribe();
    // The publisher sees the new watcher on its next round and sends everything; until then send what
    // is there.
    state.mark_changed();
    timeline.mark_changed();
    frame_a.mark_changed();
    frame_b.mark_changed();
    loop {
        tokio::select! {
            changed = state.changed() => {
                if changed.is_err() { break; }
                let text = state.borrow_and_update().clone();
                if !text.is_empty() && socket.send(Message::Text(text.as_str().into())).await.is_err() { break; }
            }
            changed = timeline.changed() => {
                if changed.is_err() { break; }
                let text = timeline.borrow_and_update().clone();
                if !text.is_empty() && socket.send(Message::Text(text.as_str().into())).await.is_err() { break; }
            }
            changed = frame_a.changed() => {
                if changed.is_err() { break; }
                let Some(frame) = frame_a.borrow_and_update().clone() else { continue };
                if send_frame(&mut socket, frame).await.is_err() { break; }
            }
            changed = frame_b.changed() => {
                if changed.is_err() { break; }
                let Some(frame) = frame_b.borrow_and_update().clone() else { continue };
                if send_frame(&mut socket, frame).await.is_err() { break; }
            }
        }
    }
}

/// A frame for the page: its tab (4 bytes, big-endian), then the JPEG. A frame that doesn't encode is skipped.
async fn send_frame(
    socket: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    (tab, raw): TabFrame,
) -> Result<(), axum::Error> {
    use futures_util::SinkExt;
    let Ok(Some(jpeg)) = tokio::task::spawn_blocking(move || encode(&raw)).await else { return Ok(()) };
    let mut message = Vec::with_capacity(4 + jpeg.len());
    message.extend_from_slice(&tab.to_be_bytes());
    message.extend_from_slice(&jpeg);
    socket.send(Message::Binary(message.into())).await
}

/// What the page asks for.
fn on_message(hub: &Hub, text: &str) {
    let Ok(m) = serde_json::from_str::<Value>(text) else { return };
    if m["type"] == "show_tab"
        && let Some(tab) = m["tab"].as_u64()
    {
        *hub.selected.lock().unwrap() = Some(tab as TabId);
        return;
    }
    if let Some(event) = parse_event(&m) {
        let _ = hub.events_tx.lock().unwrap().send(event);
    }
}

fn parse_event(m: &Value) -> Option<ViewerEvent> {
    let int = |k: &str| m[k].as_f64().map(|v| v.round() as i32);
    let tab = || m["tab"].as_u64().map(|t| t as TabId);
    Some(match m["type"].as_str()? {
        "pointer" => {
            let (tab, x, y) = (tab()?, int("x")?, int("y")?);
            match m["kind"].as_str()? {
                "move" => ViewerEvent::PointerMove { tab, x, y },
                "down" => ViewerEvent::PointerDown { tab, x, y },
                "up" => ViewerEvent::PointerUp { tab, x, y },
                _ => return None,
            }
        }
        "wheel" => ViewerEvent::Wheel { tab: tab()?, x: int("x")?, y: int("y")?, dx: int("dx")?, dy: int("dy")? },
        "key" => ViewerEvent::Key { tab: tab()?, key: m["key"].as_str()?.to_string() },
        "text" => ViewerEvent::Text { tab: tab()?, text: m["text"].as_str()?.to_string() },
        "hand_back" => ViewerEvent::HandBack,
        "approve" => ViewerEvent::Approve {
            host: m["host"].as_str()?.to_string(),
            allow: m["allow"].as_bool()?,
            always: m["always"].as_bool().unwrap_or(false),
        },
        _ => return None,
    })
}

/// Scales the frame down to CSS pixels (box filter) and encodes it as JPEG.
fn encode(raw: &RawFrame) -> Option<Vec<u8>> {
    let f = raw.factor.max(1);
    let (w, h) = (raw.width / f, raw.height / f);
    if w == 0 || h == 0 || w > u16::MAX as u32 || h > u16::MAX as u32 {
        return None;
    }
    let pixels = if f == 1 {
        raw.bgra.clone()
    } else {
        let mut out = vec![0u8; (w * h * 4) as usize];
        let n = f * f;
        for y in 0..h {
            for x in 0..w {
                let mut acc = [0u32; 4];
                for dy in 0..f {
                    let row = ((y * f + dy) * raw.width + x * f) as usize * 4;
                    for dx in 0..f as usize {
                        for (c, a) in acc.iter_mut().enumerate() {
                            *a += raw.bgra[row + dx * 4 + c] as u32;
                        }
                    }
                }
                let o = ((y * w + x) * 4) as usize;
                for c in 0..4 {
                    out[o + c] = (acc[c] / n) as u8;
                }
            }
        }
        out
    };
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, JPEG_QUALITY)
        .encode(&pixels, w as u16, h as u16, jpeg_encoder::ColorType::Bgra)
        .ok()?;
    Some(jpeg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_page_events() {
        let e = |s: &str| parse_event(&serde_json::from_str(s).unwrap());
        assert_eq!(e(r#"{"type":"pointer","kind":"down","tab":1,"x":10.4,"y":20}"#), Some(ViewerEvent::PointerDown { tab: 1, x: 10, y: 20 }));
        assert_eq!(e(r#"{"type":"wheel","tab":1,"x":1,"y":2,"dx":0,"dy":120}"#), Some(ViewerEvent::Wheel { tab: 1, x: 1, y: 2, dx: 0, dy: 120 }));
        assert_eq!(e(r#"{"type":"text","tab":2,"text":"é"}"#), Some(ViewerEvent::Text { tab: 2, text: "é".into() }));
        assert_eq!(e(r#"{"type":"hand_back"}"#), Some(ViewerEvent::HandBack));
        assert_eq!(
            e(r#"{"type":"approve","host":"a.com","allow":true}"#),
            Some(ViewerEvent::Approve { host: "a.com".into(), allow: true, always: false })
        );
        assert_eq!(e(r#"{"type":"pointer","kind":"down","x":1,"y":1}"#), None);
    }

    #[test]
    fn encodes_a_scaled_jpeg() {
        let raw = RawFrame { width: 4, height: 2, factor: 2, bgra: vec![200; 4 * 2 * 4] };
        let jpeg = encode(&raw).unwrap();
        assert_eq!(&jpeg[..2], &[0xff, 0xd8]);
    }
}
