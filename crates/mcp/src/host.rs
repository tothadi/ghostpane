//! The main-thread side: carries out bridge requests on the core runtime.

use crate::bridge::{ClientId, Reply, Request};
use base64::Engine as _;
use ghostpane_core::{Control, Event, OpId, OpOutput, Runtime, SessionId, TabId};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// How often idle tabs are looked for.
const IDLE_CHECK: Duration = Duration::from_secs(1);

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
    /// The MCP client that opened each tab; its tabs close when it goes away.
    owners: HashMap<TabId, ClientId>,
    /// When an agent last used each of its tabs.
    used: HashMap<TabId, Instant>,
    /// Tabs close after this long without use (`None`: never).
    idle_timeout: Option<Duration>,
    /// Tabs closed for being idle, so a late call gets told why.
    closed_idle: HashSet<TabId>,
    last_idle_check: Instant,
}

impl Host {
    /// Opens the default profile's session right away, so the first `open` doesn't wait for it.
    pub fn new(runtime: Runtime, default_profile: &str, size: (u32, u32), idle_timeout: Option<Duration>) -> Self {
        let mut host = Host {
            runtime,
            default_profile: default_profile.to_string(),
            size,
            sessions: HashMap::new(),
            ops: HashMap::new(),
            owners: HashMap::new(),
            used: HashMap::new(),
            idle_timeout,
            closed_idle: HashSet::new(),
            last_idle_check: Instant::now(),
        };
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
        if self.last_idle_check.elapsed() >= IDLE_CHECK {
            self.last_idle_check = Instant::now();
            self.close_idle_tabs();
        }
    }

    /// Carries out a request of MCP client `client`.
    pub fn handle(&mut self, client: ClientId, request: Request) -> Handled {
        if let Some(tab) = request.tab() {
            if self.closed_idle.contains(&tab) {
                let idle = self.idle_timeout.map_or(String::new(), |t| match t.as_secs() {
                    s if s % 60 == 0 => format!(" after {} minutes without use", s / 60),
                    s => format!(" after {s} seconds without use"),
                });
                return Handled::Reply(Err(format!("tab {tab} was closed{idle}; open the page again")));
            }
            if self.owners.contains_key(&tab) {
                self.used.insert(tab, Instant::now());
            }
        }
        match request {
            Request::Show { .. } | Request::Hide | Request::Handoff { .. } => Handled::Window(request),
            Request::Shutdown => Handled::Shutdown,
            Request::ClientGone => {
                self.close_tabs_of(client);
                Handled::Reply(Ok(Value::Null))
            }
            other => {
                let opens = matches!(other, Request::OpenTab { .. });
                let reply = self.reply(other);
                if opens
                    && let Ok(v) = &reply
                    && let Some(tab) = v["tab"].as_u64().and_then(|t| TabId::try_from(t).ok())
                {
                    self.owners.insert(tab, client);
                    self.used.insert(tab, Instant::now());
                }
                Handled::Reply(reply)
            }
        }
    }

    /// A client went away: its tabs close.
    fn close_tabs_of(&mut self, client: ClientId) {
        let tabs: Vec<TabId> = self.owners.iter().filter(|(_, c)| **c == client).map(|(t, _)| *t).collect();
        for tab in tabs {
            self.owners.remove(&tab);
            self.used.remove(&tab);
            if self.runtime.close_tab(tab).is_ok() {
                eprintln!("closed tab {tab}: its MCP client went away");
            }
        }
    }

    /// Closes agents' tabs unused for longer than the idle timeout. Nothing times out while the user has
    /// control (a takeover or a handoff) or a domain waits for approval: the agent is waiting for them.
    fn close_idle_tabs(&mut self) {
        let rt = &self.runtime;
        self.owners.retain(|tab, _| rt.tab(*tab).is_ok());
        self.used.retain(|tab, _| rt.tab(*tab).is_ok());
        let Some(timeout) = self.idle_timeout else { return };
        let now = Instant::now();
        let waiting_for_user = matches!(rt.control(), Control::User { .. })
            || rt.policy().is_some_and(|p| !p.questions().is_empty());
        if waiting_for_user {
            self.used.values_mut().for_each(|t| *t = now);
            return;
        }
        let idle: Vec<TabId> =
            self.used.iter().filter(|(_, t)| now.duration_since(**t) >= timeout).map(|(tab, _)| *tab).collect();
        for tab in idle {
            self.owners.remove(&tab);
            self.used.remove(&tab);
            if self.runtime.close_tab(tab).is_ok() {
                eprintln!("closed tab {tab} after {} s without use", timeout.as_secs());
                self.closed_idle.insert(tab);
            }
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
            Request::Show { .. } | Request::Hide | Request::Handoff { .. } | Request::ClientGone | Request::Shutdown => {
                Err("not handled here".into())
            }
        }
    }
}
