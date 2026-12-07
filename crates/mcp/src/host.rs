//! The main-thread side: carries out bridge requests on the core runtime.

use crate::bridge::{Reply, Request};
use base64::Engine as _;
use ghostpane_core::{Control, Event, OpId, OpOutput, Runtime, SessionId, TabId};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// What to do with a request.
pub enum Handled {
    Reply(Reply),
    /// A window request (show, hide): the caller owns the window.
    Window(Request),
    Shutdown,
}

pub struct Host {
    pub runtime: Runtime,
    default_profile: String,
    size: (u32, u32),
    sessions: HashMap<String, SessionId>,
    ops: HashMap<OpId, Result<OpOutput, String>>,
}

impl Host {
    /// Opens the default profile's session right away, so the first `open` doesn't wait for it.
    pub fn new(runtime: Runtime, default_profile: &str, size: (u32, u32)) -> Self {
        let mut host =
            Host { runtime, default_profile: default_profile.to_string(), size, sessions: HashMap::new(), ops: HashMap::new() };
        if let Err(e) = host.session(None) {
            eprintln!("cannot open profile {default_profile}: {e}");
        }
        host
    }

    /// Advances the runtime and collects finished operations; call after every engine round.
    pub fn tick(&mut self) {
        self.runtime.tick();
        for event in self.runtime.drain_events() {
            if let Event::OpDone { op, result, .. } = event {
                self.ops.insert(op, result);
            }
        }
    }

    pub fn handle(&mut self, request: Request) -> Handled {
        match request {
            Request::Show { .. } | Request::Hide | Request::Handoff { .. } => Handled::Window(request),
            Request::Shutdown => Handled::Shutdown,
            other => Handled::Reply(self.reply(other)),
        }
    }

    fn session(&mut self, profile: Option<String>) -> Result<SessionId, String> {
        let profile = profile.unwrap_or_else(|| self.default_profile.clone());
        // A session closes with its last tab; open it again on demand.
        if let Some(id) = self.sessions.get(&profile)
            && self.runtime.sessions().any(|s| s.id == *id)
        {
            return Ok(*id);
        }
        let id = self.runtime.open_session(&profile)?;
        self.sessions.insert(profile, id);
        Ok(id)
    }

    fn session_of(&self, tab: TabId) -> Result<SessionId, String> {
        Ok(self.runtime.tab(tab)?.session)
    }

    fn reply(&mut self, request: Request) -> Reply {
        let rt = &mut self.runtime;
        match request {
            Request::OpenTab { profile, url } => {
                let session = self.session(profile)?;
                // Responses from before this tab (other tabs of the session) aren't news.
                let net_before = self.runtime.net(session)?.lock().unwrap().len();
                let tab = self.runtime.open_tab(session, &url, self.size)?;
                Ok(json!({ "tab": tab, "net_before": net_before }))
            }
            Request::Goto { tab, url } => rt.goto(tab, &url).map(|_| Value::Null),
            Request::StartSnapshot { tab } => rt.snapshot(tab).map(|op| json!({ "op": op })),
            Request::StartClickRef { tab, reference } => rt.click_ref(tab, &reference).map(|op| json!({ "op": op })),
            Request::StartTypeRef { tab, reference, text } => {
                rt.type_ref(tab, &reference, &text).map(|op| json!({ "op": op }))
            }
            Request::StartEval { tab, expression } => rt.eval(tab, &expression).map(|op| json!({ "op": op })),
            Request::PollOp { op } => match self.ops.remove(&op) {
                None => Ok(Value::Null),
                Some(Err(e)) => Err(e),
                Some(Ok(OpOutput::Snapshot { text, refs, truncated })) => {
                    Ok(json!({ "text": text, "refs": refs, "truncated": truncated }))
                }
                Some(Ok(OpOutput::Clicked { x, y })) => Ok(json!({ "x": x, "y": y })),
                Some(Ok(OpOutput::Value(v))) => Ok(json!({ "value": v })),
            },
            Request::Type { tab, text } => rt.type_text(tab, &text).map(|_| Value::Null),
            Request::Press { tab, key } => rt.press(tab, &key).map(|_| Value::Null),
            // CEF's wheel delta is positive for scrolling up.
            Request::Scroll { tab, dx, dy } => rt.scroll(tab, -dx, -dy).map(|_| Value::Null),
            Request::Status { tab, since_ms } => {
                let since = Instant::now().checked_sub(Duration::from_millis(since_ms)).unwrap_or_else(Instant::now);
                let t = rt.tab(tab)?;
                let net_count = rt.net(t.session)?.lock().unwrap().len();
                // Domain rules: what was refused since the action started, and what waits for the user.
                let (refused, asking) = match rt.policy() {
                    Some(p) => (
                        p.refused_since(since)
                            .into_iter()
                            .map(|(host, verdict, n)| json!({ "host": host, "verdict": verdict.as_str(), "requests": n }))
                            .collect::<Vec<_>>(),
                        p.questions().into_iter().map(|q| q.host).collect::<Vec<_>>(),
                    ),
                    None => (Vec::new(), Vec::new()),
                };
                Ok(json!({
                    "refused": refused,
                    "asking": asking,
                    "url": t.url(),
                    "title": t.title(),
                    "loading": t.page().loading.get(),
                    "input_idle": rt.input_idle(tab)?,
                    "load_settled": rt.load_settled(tab, since)?,
                    "net_count": net_count,
                }))
            }
            Request::NetList { tab, since, url_contains, limit } => {
                let session = self.session_of(tab)?;
                let net = self.runtime.net(session)?.lock().unwrap();
                let items: Vec<Value> = net
                    .iter()
                    .skip(since)
                    .filter(|c| url_contains.as_ref().is_none_or(|f| c.url.contains(f.as_str())))
                    .take(limit)
                    .map(|c| {
                        json!({
                            "id": c.id, "tab": c.tab, "kind": c.kind.as_str(), "method": c.method,
                            "type": c.resource_type, "status": c.status,
                            "bytes": c.body.len(), "truncated": c.truncated, "mime": c.mime, "url": c.url,
                        })
                    })
                    .collect();
                Ok(json!({ "items": items, "total": net.len() }))
            }
            Request::NetGet { tab, id } => {
                let session = self.session_of(tab)?;
                self.runtime.with_capture(session, id, |c| {
                    json!({
                        "id": c.id, "status": c.status, "mime": c.mime, "url": c.url,
                        "truncated": c.truncated, "body": String::from_utf8_lossy(&c.body),
                    })
                })
            }
            Request::Screenshot { tab } => {
                let (png, w, h) = rt.screenshot_png(tab, true)?;
                Ok(json!({
                    "png_base64": base64::engine::general_purpose::STANDARD.encode(png),
                    "width": w, "height": h,
                }))
            }
            Request::Tabs => {
                let profiles: HashMap<SessionId, String> = rt.sessions().map(|s| (s.id, s.profile.clone())).collect();
                let tabs: Vec<Value> = rt
                    .tabs()
                    .map(|t| {
                        json!({
                            "tab": t.id, "url": t.url(), "title": t.title(),
                            "profile": profiles.get(&t.session),
                        })
                    })
                    .collect();
                Ok(json!(tabs))
            }
            Request::Close { tab } => rt.close_tab(tab).map(|_| Value::Null),
            Request::ActionBegin { tab, tool, detail, reference, reason } => {
                Ok(json!(rt.begin_action(tab, tool, &detail, reference.as_deref(), reason)))
            }
            Request::ActionEnd { id, error } => {
                rt.end_action(id, error.map_or(Ok(()), Err));
                Ok(Value::Null)
            }
            Request::Control => Ok(match rt.control() {
                Control::Agent => json!({ "agent": true }),
                Control::User { request, .. } => json!({ "agent": false, "request": request }),
            }),
            Request::HandBack => {
                rt.hand_back();
                Ok(Value::Null)
            }
            Request::Show { .. } | Request::Hide | Request::Handoff { .. } | Request::Shutdown => {
                Err("not handled here".into())
            }
        }
    }
}
