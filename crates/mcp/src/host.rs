//! The main-thread side: carries out bridge requests on the core runtime.

use crate::bridge::{ClientId, Reply, Request};
use base64::Engine as _;
use ghostpane_core::{Control, Event, OpId, OpOutput, Runtime, SessionId, TabId};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};

/// How often idle tabs are looked for.
const IDLE_CHECK: Duration = Duration::from_secs(1);
/// An operation's result waits this long for its client.
const OP_RESULT_TTL: Duration = Duration::from_secs(600);
/// Tabs closed for being idle that a late call is still told about.
const CLOSED_IDLE_MAX: usize = 1000;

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
    /// Finished operations until their client collects them (`PollOp`), with when they finished. Results nobody
    /// collects (the client went away mid-operation) go after [`OP_RESULT_TTL`].
    ops: HashMap<OpId, (Instant, Result<OpOutput, String>)>,
    /// The MCP client that opened each tab: only it sees and uses the tab, and its tabs close when it goes away.
    /// Tabs nobody opened through MCP (a page's popup) are open to every client.
    owners: HashMap<TabId, ClientId>,
    /// The client and tab of each operation (snapshot, click, eval) whose result hasn't been collected yet.
    op_owners: HashMap<OpId, (ClientId, TabId)>,
    /// When an agent last used each of its tabs.
    used: HashMap<TabId, Instant>,
    /// Tabs close after this long without use (`None`: never).
    idle_timeout: Option<Duration>,
    /// Tabs closed for being idle, so a late call gets told why.
    /// Tabs closed for being idle (the newest [`CLOSED_IDLE_MAX`]; tab ids only grow).
    closed_idle: BTreeSet<TabId>,
    last_idle_check: Instant,
    /// Where compare reports go, and whether GhostPane prunes old ones there (not in a recording).
    compare_root: Option<(std::path::PathBuf, bool)>,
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
            op_owners: HashMap::new(),
            used: HashMap::new(),
            idle_timeout,
            closed_idle: BTreeSet::new(),
            last_idle_check: Instant::now(),
            compare_root: None,
        };
        if let Err(e) = host.session(None) {
            eprintln!("cannot open profile {default_profile}: {e}");
        }
        host
    }

    /// Compare reports go into `dir`; with `prune`, only the newest are kept there.
    pub fn set_compare_root(&mut self, dir: std::path::PathBuf, prune: bool) {
        self.compare_root = Some((dir, prune));
    }

    /// Advances the runtime and collects finished operations; call after every engine round.
    pub fn tick(&mut self) {
        self.runtime.tick();
        for event in self.runtime.drain_events() {
            if let Event::OpDone { op, result, .. } = event {
                self.ops.insert(op, (Instant::now(), result));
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
            if self.foreign(client, Some(tab)) {
                return Handled::Reply(Err(format!("tab {tab} belongs to another agent; open a tab of your own")));
            }
            if self.owners.contains_key(&tab) {
                self.used.insert(tab, Instant::now());
            }
        }
        // A pair is its tabs' owner's; `PairOpen` takes two of the client's own tabs.
        if let Some(pair) = request.pair()
            && let Ok(p) = self.runtime.pair(pair)
            && (self.foreign(client, Some(p.a)) || self.foreign(client, Some(p.b)))
        {
            return Handled::Reply(Err(format!("pair {pair} belongs to another agent")));
        }
        if let Request::PairOpen { a, b } = &request
            && let Some(tab) = [*a, *b].into_iter().find(|t| self.foreign(client, Some(*t)))
        {
            return Handled::Reply(Err(format!("tab {tab} belongs to another agent; open a tab of your own")));
        }
        if let Request::PollOp { op } = &request
            && self.op_owners.get(op).is_some_and(|(c, _)| *c != client)
        {
            return Handled::Reply(Err(format!("operation {op} belongs to another agent")));
        }
        // A response of another agent's tab (the profile's store is shared).
        if let Request::NetGet { tab, id } = &request
            && let Ok(session) = self.session_of(*tab)
            && let Ok(of_tab) = self.runtime.with_capture(session, *id, |c| c.tab)
            && self.foreign(client, Some(of_tab))
        {
            return Handled::Reply(Err(format!("response {id} belongs to another agent's tab")));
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
                let op_tab = match &other {
                    Request::StartSnapshot { tab }
                    | Request::StartClickRef { tab, .. }
                    | Request::StartTypeRef { tab, .. }
                    | Request::StartEval { tab, .. }
                    | Request::StartReduceMotion { tab }
                    | Request::StartOutline { tab } => Some(*tab),
                    _ => None,
                };
                let polled = match &other {
                    Request::PollOp { op } => Some(*op),
                    _ => None,
                };
                let reply = self.reply(client, other);
                if opens
                    && let Ok(v) = &reply
                    && let Some(tab) = v["tab"].as_u64().and_then(|t| TabId::try_from(t).ok())
                {
                    self.owners.insert(tab, client);
                    self.used.insert(tab, Instant::now());
                }
                if let (Some(tab), Ok(v)) = (op_tab, &reply)
                    && let Some(op) = v["op"].as_u64()
                {
                    self.op_owners.insert(op as OpId, (client, tab));
                }
                // A finished operation's result is collected once.
                if let Some(op) = polled
                    && !matches!(reply, Ok(Value::Null))
                {
                    self.op_owners.remove(&op);
                }
                Handled::Reply(reply)
            }
        }
    }

    /// Is `tab` another client's? Tabs nobody owns are not.
    fn foreign(&self, client: ClientId, tab: Option<TabId>) -> bool {
        tab.and_then(|t| self.owners.get(&t)).is_some_and(|owner| *owner != client)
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
        self.op_owners.retain(|_, (_, tab)| rt.tab(*tab).is_ok());
        let now = Instant::now();
        self.ops.retain(|_, (done, _)| now.duration_since(*done) < OP_RESULT_TTL);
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
                if self.closed_idle.len() > CLOSED_IDLE_MAX {
                    self.closed_idle.pop_first();
                }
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

    /// The profile a request is about: the tab's, else the one named, else the default.
    fn profile_for(&self, tab: Option<TabId>, profile: Option<String>) -> Result<String, String> {
        if let Some(tab) = tab {
            let session = self.session_of(tab)?;
            return self
                .runtime
                .sessions()
                .find(|s| s.id == session)
                .map(|s| s.profile.clone())
                .ok_or_else(|| format!("no session {session}"));
        }
        let profile = profile.unwrap_or_else(|| self.default_profile.clone());
        ghostpane_core::check_profile_name(&profile)?;
        Ok(profile)
    }

    fn session_of(&self, tab: TabId) -> Result<SessionId, String> {
        Ok(self.runtime.tab(tab)?.session)
    }

    fn reply(&mut self, client: ClientId, request: Request) -> Reply {
        let rt = &mut self.runtime;
        match request {
            Request::OpenTab { profile, url, size } => {
                let session = self.session(profile)?;
                // Responses from before this tab (other tabs of the session) aren't news.
                let net_before = self.runtime.net(session)?.lock().unwrap().next_id();
                let tab = self.runtime.open_tab(session, &url, size.unwrap_or(self.size), size.is_some())?;
                Ok(json!({ "tab": tab, "net_before": net_before }))
            }
            Request::Goto { tab, url } => rt.goto(tab, &url).map(|_| Value::Null),
            Request::StartSnapshot { tab } => rt.snapshot(tab).map(|op| json!({ "op": op })),
            Request::StartClickRef { tab, reference } => rt.click_ref(tab, &reference).map(|op| json!({ "op": op })),
            Request::StartTypeRef { tab, reference, text } => {
                rt.type_ref(tab, &reference, &text).map(|op| json!({ "op": op }))
            }
            Request::StartEval { tab, expression } => rt.eval(tab, &expression).map(|op| json!({ "op": op })),
            Request::PollOp { op } => match self.ops.remove(&op).map(|(_, result)| result) {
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
                let net_count = rt.net(t.session)?.lock().unwrap().next_id();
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
                    "frame_seq": rt.frame_seq(tab)?,
                    "frame_size": rt.frame_size(tab)?,
                    "console_next": rt.console_since(tab, u64::MAX)?.1,
                }))
            }
            Request::AuthenticatorSet { tab, profile, options } => {
                let profile = self.profile_for(tab, profile)?;
                self.runtime.set_authenticator(&profile, options)?;
                Ok(self.runtime.authenticator_state(&profile).to_json())
            }
            Request::AuthenticatorState { tab, profile } => {
                let profile = self.profile_for(tab, profile)?;
                Ok(self.runtime.authenticator_state(&profile).to_json())
            }
            Request::Resize { tab, size } => {
                let (width, height) = size.unwrap_or(self.size);
                self.runtime.resize(tab, (width, height), size.is_some())?;
                Ok(json!({ "width": width, "height": height }))
            }
            Request::PasskeyEvents { tab } => Ok(json!(self.runtime.take_authenticator_events(tab))),
            Request::PasskeyRemove { tab, profile, id, rp } => {
                let profile = self.profile_for(tab, profile)?;
                let removed = self.runtime.remove_credentials(&profile, id.as_deref(), rp.as_deref());
                Ok(json!({ "removed": removed }))
            }
            Request::NetList { tab, since, url_contains, limit, own } => {
                let session = self.session_of(tab)?;
                let net = self.runtime.net(session)?.lock().unwrap();
                let matching = || {
                    net.since(since)
                        .filter(|c| self.owners.get(&c.tab).is_none_or(|owner| *owner == client))
                        .filter(|c| !own || c.tab == tab)
                        .filter(|c| url_contains.as_ref().is_none_or(|f| c.url.contains(f.as_str())))
                };
                let matched = matching().count();
                let items: Vec<Value> = matching()
                    .take(limit)
                    .map(|c| {
                        json!({
                            "id": c.id, "tab": c.tab, "kind": c.kind.as_str(), "method": c.method,
                            "type": c.resource_type, "status": c.status,
                            "bytes": c.body.len(), "truncated": c.truncated, "mime": c.mime, "url": c.url,
                        })
                    })
                    .collect();
                // `total`: responses captured so far (the next id); `kept`: how many the store still holds.
                Ok(json!({ "items": items, "matched": matched, "total": net.next_id(), "kept": net.len() }))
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
                    .filter(|t| self.owners.get(&t.id).is_none_or(|owner| *owner == client))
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
            Request::PairOpen { a, b } => rt.open_pair(a, b).map(|pair| json!({ "pair": pair })),
            Request::PairTabs { pair } => rt.pair(pair).map(|p| json!({ "a": p.a, "b": p.b })),
            Request::PairSetRefs { pair, refs } => rt.set_pair_refs(pair, refs).map(|_| Value::Null),
            Request::PairRef { pair, reference } => {
                rt.pair_ref(pair, &reference).map(|(a, b)| json!({ "a": a, "b": b }))
            }
            Request::StartReduceMotion { tab } => rt.reduce_motion(tab).map(|op| json!({ "op": op })),
            Request::PairDiff { pair, differs, regions, lines } => {
                rt.set_pair_diff(pair, differs, regions, lines).map(|_| Value::Null)
            }
            Request::CompareRoot => match &self.compare_root {
                Some((dir, prune)) => Ok(json!({ "dir": dir, "prune": prune })),
                None => Err("this GhostPane has no directory for compare reports".into()),
            },
            Request::StartOutline { tab } => rt.outline(tab).map(|op| json!({ "op": op })),
            Request::FrameRgba { tab } => {
                let (rgba, w, h) = rt.frame_rgba(tab, true)?;
                Ok(json!({
                    "width": w, "height": h,
                    "rgba": base64::engine::general_purpose::STANDARD.encode(rgba),
                }))
            }
            Request::Console { tab, since } => {
                let (items, next) = rt.console_since(tab, since)?;
                let items: Vec<Value> = items
                    .into_iter()
                    .map(|m| json!({ "error": m.error, "text": m.text, "source": m.source, "line": m.line }))
                    .collect();
                Ok(json!({ "items": items, "next": next }))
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
