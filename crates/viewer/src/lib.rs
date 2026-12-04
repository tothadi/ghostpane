//! Remote viewer: a running session's live view in any browser, for headless servers and for
//! watching from another device. `/view` serves one embedded page; `/view/ws` streams the shown
//! tab's frames (JPEG, CSS pixels), the agent's marks, the tabs, who has control and the timeline.
//!
//! The browser runs on the main thread, the viewer on the HTTP server's thread. The main thread only
//! publishes: [`Publisher::publish`] copies the latest frame and state into watch channels, and only
//! when someone is watching. Encoding happens on the viewer's side. What the user does in the page
//! (mouse, touch, wheel, keys, hand-back) comes back as [`ViewerEvent`]s for the main thread to apply.

use axum::Router;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use ghostpane_core::{Control, Runtime, TabId};
use serde_json::{Value, json};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

const PAGE: &str = include_str!("view.html");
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
}

/// What the main thread publishes and the viewer's clients read.
pub struct Hub {
    state: watch::Sender<Arc<String>>,
    timeline: watch::Sender<Arc<String>>,
    frame: watch::Sender<Option<Arc<RawFrame>>>,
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
            frame: watch::channel(None).0,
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
    frame: Option<(TabId, u64)>,
    frame_at: Instant,
    watched: bool,
}

impl Publisher {
    pub fn new(hub: Arc<Hub>) -> Self {
        Publisher { hub, timeline_seq: None, state_sig: None, frame: None, frame_at: Instant::now(), watched: false }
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
            self.frame = None;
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

        let Some(t) = shown.and_then(|t| rt.tab(t).ok()) else { return };
        let frame = t.page().frame.borrow();
        let key = (t.id, frame.seq);
        if frame.width == 0 || self.frame == Some(key) || self.frame_at.elapsed() < FRAME_INTERVAL {
            return;
        }
        let scale = t.page().viewport.get().map_or(1.0, |vp| vp.scale);
        let raw = RawFrame {
            width: frame.width,
            height: frame.height,
            factor: scale.round().max(1.0) as u32,
            bgra: frame.bgra.clone(),
        };
        self.frame = Some(key);
        self.frame_at = Instant::now();
        self.hub.frame.send_replace(Some(Arc::new(raw)));
    }
}

/// Changes whenever the state message would (ages of marks aside).
fn state_signature(rt: &Runtime, shown: Option<TabId>) -> u64 {
    let mut h = DefaultHasher::new();
    shown.hash(&mut h);
    for t in rt.tabs() {
        (t.id, t.title(), t.url()).hash(&mut h);
    }
    if let Some(t) = shown.and_then(|t| rt.tab(t).ok()) {
        t.marks().seq.hash(&mut h);
        t.page().viewport.get().map(|vp| (vp.width, vp.height)).hash(&mut h);
    }
    match rt.control() {
        Control::Agent => 0u8.hash(&mut h),
        Control::User { request, .. } => (1u8, request).hash(&mut h),
    }
    h.finish()
}

fn state_json(rt: &Runtime, shown: Option<TabId>) -> Value {
    let now = Instant::now();
    let tabs: Vec<Value> = rt.tabs().map(|t| json!({ "id": t.id, "title": t.title(), "url": t.url() })).collect();
    let (marks, viewport) = match shown.and_then(|t| rt.tab(t).ok()) {
        Some(t) => {
            let m = t.marks();
            let age = |at: Instant| now.duration_since(at).as_millis() as u64;
            let marks = json!({
                "pointer": m.pointer,
                "clicks": m.clicks.iter().map(|(at, x, y)| json!([age(*at), x, y])).collect::<Vec<_>>(),
                "target": m.target.map(|(at, r)| json!([age(at), r[0], r[1], r[2], r[3]])),
            });
            (marks, t.page().viewport.get().map(|vp| json!([vp.width, vp.height])))
        }
        None => (Value::Null, None),
    };
    let control = match rt.control() {
        Control::Agent => json!({ "user": false }),
        Control::User { request, .. } => json!({ "user": true, "request": request }),
    };
    json!({ "type": "state", "tabs": tabs, "shown": shown, "marks": marks, "viewport": viewport, "control": control })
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
                "reason": a.reason, "status": status, "error": error,
            })
        })
        .collect();
    json!({ "type": "timeline", "actions": actions })
}

/// The viewer's routes: `/view` and `/view/ws`. Put them behind the server's token.
pub fn router(hub: Arc<Hub>) -> Router {
    Router::new()
        .route("/view", get(|| async { Html(PAGE) }))
        .route("/view/ws", get(socket))
        .with_state(hub)
}

async fn socket(State(hub): State<Arc<Hub>>, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |socket| client(hub, socket)).into_response()
}

async fn client(hub: Arc<Hub>, mut socket: WebSocket) {
    let mut state = hub.state.subscribe();
    let mut timeline = hub.timeline.subscribe();
    let mut frame = hub.frame.subscribe();
    // The publisher sees the new watcher on its next round and sends everything; until then send what
    // is there.
    state.mark_changed();
    timeline.mark_changed();
    frame.mark_changed();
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
            changed = frame.changed() => {
                if changed.is_err() { break; }
                let Some(raw) = frame.borrow_and_update().clone() else { continue };
                let Ok(Some(jpeg)) = tokio::task::spawn_blocking(move || encode(&raw)).await else { continue };
                if socket.send(Message::Binary(jpeg.into())).await.is_err() { break; }
            }
            message = socket.recv() => match message {
                Some(Ok(Message::Text(text))) => on_message(&hub, &text),
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                _ => {}
            },
        }
    }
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
        assert_eq!(e(r#"{"type":"pointer","kind":"down","x":1,"y":1}"#), None);
    }

    #[test]
    fn encodes_a_scaled_jpeg() {
        let raw = RawFrame { width: 4, height: 2, factor: 2, bgra: vec![200; 4 * 2 * 4] };
        let jpeg = encode(&raw).unwrap();
        assert_eq!(&jpeg[..2], &[0xff, 0xd8]);
    }
}
