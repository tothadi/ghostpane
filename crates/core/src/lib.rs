//! Sessions and tabs on top of the engine.
//!
//! A session is one profile (cookies, cache and storage in `profiles/<name>`, a CEF request context)
//! with its network store; a tab is one off-screen browser in a session, with its own page state and
//! input scheduler. Everything here runs on the CEF UI thread (the main thread): callers drive the
//! runtime with [`Runtime::tick`] after every round of the engine's message loop.

pub mod authenticator;
pub mod compare;
mod ops;
pub mod pixeldiff;
mod snapshot;

pub use ghostpane_engine::browser::{ConsoleMessage, PaintFrame};
pub use ghostpane_engine::policy::{self, Question, Verdict};
pub use ops::{OpId, OpOutput};
pub use snapshot::filter as filter_outline;


use ghostpane_engine::browser::{
    self, BrowserKey, BrowserSinks, Captured, EngineEvent, EventSender, NetStore, PageState, Viewport,
};
use ghostpane_engine::cef::{
    Browser, BrowserHost, CefString, ImplBrowser, ImplBrowserHost, ImplFrame, KeyEvent, Registration,
    RequestContext,
};
use ghostpane_engine::devtools;
use ghostpane_engine::display::Display;
use ghostpane_engine::input::{Scheduler, Step};
use ghostpane_engine::policy::Policy;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub type SessionId = u32;
pub type TabId = BrowserKey;
pub type PairId = u32;

/// What the runtime reports after each tick.
#[derive(Debug)]
pub enum Event {
    Engine(EngineEvent),
    /// An operation (snapshot, reference action, evaluation) finished.
    OpDone { op: OpId, tab: TabId, result: Result<OpOutput, String> },
}

/// A navigation counts as settled once loading stopped for this long.
const LOAD_SETTLE: Duration = Duration::from_millis(300);
/// Upper bound for waiting on a load: pages with endless ad refreshes never go quiet.
const LOAD_TIMEOUT: Duration = Duration::from_secs(30);

pub struct Session {
    pub id: SessionId,
    pub profile: String,
    context: RequestContext,
    net: NetStore,
    closing: bool,
    /// Set by CEF once the request context is initialized; tabs can open after that.
    ready: Arc<AtomicBool>,
}

impl Session {
    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }
}

/// What the agent did on a tab lately, for the window's overlay. Positions are CSS pixels in the
/// viewport. Only the agent's input counts: the user's own input in the window is not marked.
#[derive(Clone, Debug, Default)]
pub struct AgentMarks {
    /// Where the agent's pointer is; `None` until the agent moves it, and after the user moved theirs.
    pub pointer: Option<(i32, i32)>,
    /// Recent presses of the agent's mouse button, oldest first.
    pub clicks: Vec<(Instant, i32, i32)>,
    /// The element a reference action aims at: when it was measured, and its box (x, y, width, height).
    pub target: Option<(Instant, [f32; 4])>,
    /// Changes with every change above.
    pub seq: u64,
}

/// Who drives the browser. The user takes over by clicking, scrolling or typing on the page in the
/// window, or the agent hands over (`handoff`); the agent's input and navigation wait meanwhile.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Control {
    #[default]
    Agent,
    User {
        since: Instant,
        /// The agent's request when it handed over, e.g. "Solve the CAPTCHA, then hand back".
        request: Option<String>,
    },
}

/// Error of agent actions while the user has control.
pub const USER_IN_CONTROL: &str = "the user has control of the browser (they took over in the window)";

/// One step of the agent's work, as the user sees it in the window's timeline.
#[derive(Clone, Debug)]
pub struct Action {
    pub id: u64,
    pub tab: Option<TabId>,
    pub at: Instant,
    /// The tool, e.g. `click`.
    pub tool: String,
    /// What it acted on, e.g. `e12 button "Load data"` or a URL.
    pub detail: String,
    /// Why, in the agent's words (optional).
    pub reason: Option<String>,
    /// `None` while running, then `Ok` or the error.
    pub outcome: Option<Result<(), String>>,
    /// A step on a pair (compare mode): whether its pages differed afterwards.
    pub differs: Option<bool>,
}

/// The timeline keeps this many actions.
const TIMELINE_MAX: usize = 500;

/// Clicks older than this are dropped from [`AgentMarks::clicks`].
const CLICK_MARK_TTL: Duration = Duration::from_secs(2);

/// Error text of [`Runtime::open_tab`] while the session's profile is still starting: retry shortly.
pub const NOT_READY: &str = "profile is still starting";

pub struct Tab {
    pub id: TabId,
    pub session: SessionId,
    browser: Browser,
    page: Rc<PageState>,
    sched: Scheduler,
    closing: bool,
    /// Keeps DevTools results flowing to the runtime.
    _devtools: Option<Registration>,
    /// Backend DOM node ids of the last snapshot's references, and their names for people.
    refs: Vec<i64>,
    ref_labels: Vec<String>,
    /// Counts the tab's snapshots: a pair's references are valid while both tabs' counts are those of
    /// the pair's snapshot.
    snapshots: u64,
    marks: AgentMarks,
    /// The tab's virtual WebAuthn authenticator, while its profile has one.
    authenticator: Option<authenticator::TabAuthenticator>,
    /// The agent chose the viewport's size (`open` with a size, `resize`): the window shows the page scaled down
    /// instead of fitting the viewport to the window.
    fixed_size: bool,
}

/// Two tabs in compare mode: page A and page B, driven with the same actions.
#[derive(Clone, Debug)]
pub struct Pair {
    pub id: PairId,
    pub a: TabId,
    pub b: TabId,
    /// What the pair's reference `e{n}` means in A and in B (`refs[n - 1]`, reference numbers).
    refs: Vec<(Option<usize>, Option<usize>)>,
    /// The tabs' snapshot counts when `refs` were made.
    refs_of: (u64, u64),
    /// What the pair's last compared step found (the window and the viewer show it).
    pub diff: Option<PairDiff>,
}

/// What a step on a pair found when it compared the pages.
#[derive(Clone, Debug, Default)]
pub struct PairDiff {
    /// Counts up with every compared step.
    pub seq: u64,
    pub differs: bool,
    /// Regions of differing pixels (x, y, width, height; CSS pixels of the pages).
    pub regions: Vec<[u32; 4]>,
    /// What differs, one line each.
    pub lines: Vec<String>,
}

/// A pair reference resolved: the reference in page A and the one in page B (`None` where the page
/// doesn't have the element).
pub type PairRef = (Option<String>, Option<String>);

impl Tab {
    pub fn page(&self) -> &Rc<PageState> {
        &self.page
    }

    pub fn host(&self) -> Option<BrowserHost> {
        self.browser.host()
    }

    pub fn marks(&self) -> &AgentMarks {
        &self.marks
    }

    /// Whether the agent chose the viewport's size (see [`Runtime::resize`]).
    pub fn fixed_size(&self) -> bool {
        self.fixed_size
    }

    pub fn title(&self) -> String {
        self.page.title.borrow().clone()
    }

    pub fn url(&self) -> String {
        self.browser
            .main_frame()
            .map(|f| CefString::from(&f.url()).to_string())
            .unwrap_or_default()
    }
}

pub struct Runtime {
    display: Display,
    profiles_dir: PathBuf,
    sessions: BTreeMap<SessionId, Session>,
    tabs: BTreeMap<TabId, Tab>,
    next_session: SessionId,
    next_tab: TabId,
    events_tx: EventSender,
    events_rx: Receiver<EngineEvent>,
    next_op: OpId,
    next_call: i32,
    calls: HashMap<i32, ops::PendingCall>,
    /// Operation results not yet handed out by `drain_events`.
    done: Vec<Event>,
    timeline: Vec<Action>,
    next_action: u64,
    /// Changes with every change of the timeline or of `control`.
    timeline_seq: u64,
    control: Control,
    /// Domain rules and the request log (`None`: no checks, no log).
    policy: Option<Arc<Policy>>,
    pairs: BTreeMap<PairId, Pair>,
    next_pair: PairId,
    /// Virtual WebAuthn authenticators by profile name (kept while the process runs, also without tabs).
    authenticators: HashMap<String, authenticator::ProfileAuthenticator>,
    /// Operations the runtime runs for itself (authenticator setup): their results are not reported.
    internal_ops: HashSet<OpId>,
}

impl Runtime {
    /// `profiles_dir` must be the directory given to `Engine::start`. Call on the main thread.
    pub fn new(profiles_dir: &Path) -> Self {
        let (events_tx, events_rx) = channel();
        Runtime {
            display: Display::main(),
            profiles_dir: profiles_dir.to_path_buf(),
            sessions: BTreeMap::new(),
            tabs: BTreeMap::new(),
            next_session: 1,
            next_tab: 1,
            events_tx,
            events_rx,
            next_op: 1,
            next_call: 1,
            calls: HashMap::new(),
            done: Vec::new(),
            timeline: Vec::new(),
            next_action: 1,
            timeline_seq: 0,
            control: Control::Agent,
            policy: None,
            pairs: BTreeMap::new(),
            next_pair: 1,
            authenticators: HashMap::new(),
            internal_ops: HashSet::new(),
        }
    }

    pub fn display(&self) -> Display {
        self.display
    }

    /// Domain rules and the request log for sessions opened from now on: set it before the first
    /// session.
    pub fn set_policy(&mut self, policy: Arc<Policy>) {
        self.policy = Some(policy);
    }

    pub fn policy(&self) -> Option<&Arc<Policy>> {
        self.policy.as_ref()
    }

    // --- control -----------------------------------------------------------------------------

    pub fn control(&self) -> &Control {
        &self.control
    }

    /// The user acted on the page in the window: the agent pauses. Its queued input is dropped.
    pub fn user_takes_control(&mut self) {
        if self.control == Control::Agent {
            self.give_to_user(None);
            self.log_user("took over");
        }
    }

    /// The agent hands the browser to the user with a request (shown in the window).
    pub fn hand_over(&mut self, request: String) {
        self.give_to_user(Some(request));
    }

    /// Control goes back to the agent (the user's button, the window closed, or a handoff timed out).
    pub fn hand_back(&mut self) {
        if self.control != Control::Agent {
            self.control = Control::Agent;
            self.timeline_seq += 1;
            self.log_user("handed back");
        }
    }

    fn give_to_user(&mut self, request: Option<String>) {
        for t in self.tabs.values_mut() {
            t.sched.cancel();
            t.marks.pointer = None;
            t.marks.seq += 1;
        }
        self.control = Control::User { since: Instant::now(), request };
        self.timeline_seq += 1;
    }

    /// The user's answer about a domain (from the window or the viewer); noted in the timeline.
    pub fn answer_domain(&mut self, host: &str, allow: bool, always: bool) {
        let Some(policy) = self.policy.clone() else { return };
        policy.decide(host, allow, always);
        let what = format!("{} {host}{}", if allow { "allowed" } else { "denied" }, if always { " (always)" } else { "" });
        self.log_user(&what);
    }

    /// Denies domains that waited too long for an answer; noted in the timeline. Call every round.
    pub fn expire_questions(&mut self) {
        let Some(policy) = self.policy.clone() else { return };
        for host in policy.expire() {
            self.log_user(&format!("didn't answer about {host}: denied"));
        }
    }

    fn log_user(&mut self, what: &str) {
        let id = self.begin_action(None, "user", what, None, None);
        self.end_action(id, Ok(()));
    }

    fn agent_may_act(&self) -> Result<(), String> {
        match self.control {
            Control::Agent => Ok(()),
            Control::User { .. } => Err(USER_IN_CONTROL.into()),
        }
    }

    // --- timeline ----------------------------------------------------------------------------

    /// Records the start of an agent action. A `reference` (e.g. `e12`) is completed with the name
    /// the tab's last snapshot gave it.
    pub fn begin_action(
        &mut self,
        tab: Option<TabId>,
        tool: &str,
        detail: &str,
        reference: Option<&str>,
        reason: Option<String>,
    ) -> u64 {
        let label = tab.zip(reference).and_then(|(tab, r)| self.ref_label(tab, r));
        let detail = [reference.map(str::to_string), label, Some(detail.to_string())]
            .into_iter()
            .flatten()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let id = self.next_action;
        self.next_action += 1;
        let reason = reason.map(|r| r.trim().to_string()).filter(|r| !r.is_empty());
        self.timeline.push(Action { id, tab, at: Instant::now(), tool: tool.into(), detail, reason, outcome: None, differs: None });
        if self.timeline.len() > TIMELINE_MAX {
            self.timeline.remove(0);
        }
        self.timeline_seq += 1;
        id
    }

    pub fn end_action(&mut self, id: u64, outcome: Result<(), String>) {
        if let Some(a) = self.timeline.iter_mut().rev().find(|a| a.id == id) {
            a.outcome = Some(outcome);
            self.timeline_seq += 1;
        }
    }

    /// The agent's actions, oldest first.
    pub fn timeline(&self) -> &[Action] {
        &self.timeline
    }

    pub fn timeline_seq(&self) -> u64 {
        self.timeline_seq
    }

    /// What reference `e12` of the tab's last snapshot is, e.g. `button "Load data"`.
    pub fn ref_label(&self, tab: TabId, reference: &str) -> Option<String> {
        let t = self.tabs.get(&tab)?;
        let i = reference.strip_prefix('e')?.parse::<usize>().ok()?.checked_sub(1)?;
        t.ref_labels.get(i).cloned()
    }

    // --- sessions ----------------------------------------------------------------------------

    /// Opens the session for `profile`, or returns the one already open: a profile directory can
    /// only be used by one request context at a time.
    pub fn open_session(&mut self, profile: &str) -> Result<SessionId, String> {
        check_profile_name(profile)?;
        if let Some(s) = self.sessions.values().find(|s| s.profile == profile && !s.closing) {
            return Ok(s.id);
        }
        let dir = self.profiles_dir.join(profile);
        std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let ready = Arc::new(AtomicBool::new(false));
        let context = browser::create_request_context(&dir, ready.clone(), self.policy.clone())
            .ok_or_else(|| format!("cannot create request context for profile {profile}"))?;
        let id = self.next_session;
        self.next_session += 1;
        self.sessions.insert(
            id,
            Session {
                id,
                profile: profile.to_string(),
                context,
                net: Arc::new(Mutex::new(Default::default())),
                closing: false,
                ready,
            },
        );
        Ok(id)
    }

    pub fn sessions(&self) -> impl Iterator<Item = &Session> {
        self.sessions.values().filter(|s| !s.closing)
    }

    /// The session's captured responses (JSON and HTML documents), in capture order.
    pub fn net(&self, session: SessionId) -> Result<&NetStore, String> {
        self.sessions
            .get(&session)
            .map(|s| &s.net)
            .ok_or_else(|| format!("no session {session}"))
    }

    /// Calls `f` with one captured response of the session.
    pub fn with_capture<R>(
        &self,
        session: SessionId,
        id: usize,
        f: impl FnOnce(&Captured) -> R,
    ) -> Result<R, String> {
        let net = self.net(session)?.lock().unwrap();
        if id < net.first_id() {
            return Err(format!(
                "response {id} is no longer kept: a session keeps its newest {} responses (and up to {} MB of bodies)",
                ghostpane_engine::browser::NET_MAX_ITEMS,
                ghostpane_engine::browser::NET_MAX_BYTES / 1024 / 1024
            ));
        }
        net.get(id).map(f).ok_or_else(|| format!("no response {id}"))
    }

    /// Closes every tab of the session; the session itself goes once they are gone.
    pub fn close_session(&mut self, session: SessionId) -> Result<(), String> {
        let s = self.sessions.get_mut(&session).filter(|s| !s.closing).ok_or_else(|| format!("no session {session}"))?;
        s.closing = true;
        let tabs: Vec<TabId> = self.tabs().filter(|t| t.session == session).map(|t| t.id).collect();
        for tab in tabs {
            self.close_tab(tab)?;
        }
        Ok(())
    }

    // --- tabs --------------------------------------------------------------------------------

    /// Opens a tab in `session` with a viewport of `size` CSS pixels and starts loading `url`. Fails
    /// with [`NOT_READY`] until the session's profile has started. `fixed`: the agent chose the size, and the
    /// window keeps it (see [`Runtime::resize`]).
    pub fn open_tab(&mut self, session: SessionId, url: &str, size: (u32, u32), fixed: bool) -> Result<TabId, String> {
        check_size(size)?;
        let id = self.next_tab;
        let page = Rc::new(PageState::default());
        page.viewport.set(Some(Viewport { width: size.0, height: size.1, scale: self.display.scale }));
        page.nav_pending.set(true);
        let s = self
            .sessions
            .get_mut(&session)
            .filter(|s| !s.closing)
            .ok_or_else(|| format!("no session {session}"))?;
        if !s.is_ready() {
            return Err(NOT_READY.into());
        }
        let sinks = BrowserSinks {
            key: id,
            page: page.clone(),
            net: s.net.clone(),
            events: self.events_tx.clone(),
            policy: self.policy.clone(),
        };
        // With a virtual authenticator, the page loads once the authenticator is ready.
        let (first_url, authenticator) = self.initial_url(session, url);
        let s = self.sessions.get_mut(&session).ok_or_else(|| format!("no session {session}"))?;
        let browser = browser::create_browser(&first_url, self.display, sinks, Some(&mut s.context))
            .ok_or("cannot create browser")?;
        self.next_tab += 1;
        let devtools = browser.host().and_then(|h| devtools::attach(&h, id, self.events_tx.clone()));
        // A person's pointer rests somewhere on the page, not in the corner: paths from (0, 0) cross
        // the site's navigation and open its hover menus on the way.
        let mut sched = Scheduler::new();
        sched.set_mouse(size.0 as i32 / 2, size.1 as i32 / 2);
        self.tabs.insert(
            id,
            Tab {
                id,
                session,
                browser,
                page,
                sched,
                closing: false,
                _devtools: devtools,
                refs: Vec::new(),
                ref_labels: Vec::new(),
                snapshots: 0,
                marks: AgentMarks::default(),
                authenticator: None,
                fixed_size: fixed,
            },
        );
        if authenticator {
            self.setup_new_tab(id, url);
        }
        Ok(id)
    }

    pub fn tab(&self, tab: TabId) -> Result<&Tab, String> {
        self.tabs.get(&tab).filter(|t| !t.closing).ok_or_else(|| format!("no tab {tab}"))
    }

    /// Marks the element an action aims at (its content quad, CSS pixels) for the overlay.
    fn mark_target(&mut self, tab: TabId, quad: &[f64]) {
        let Ok(t) = self.tab_mut(tab) else { return };
        let xs = [quad[0], quad[2], quad[4], quad[6]];
        let ys = [quad[1], quad[3], quad[5], quad[7]];
        let (x0, x1) = (xs.iter().cloned().fold(f64::MAX, f64::min), xs.iter().cloned().fold(f64::MIN, f64::max));
        let (y0, y1) = (ys.iter().cloned().fold(f64::MAX, f64::min), ys.iter().cloned().fold(f64::MIN, f64::max));
        t.marks.target = Some((Instant::now(), [x0 as f32, y0 as f32, (x1 - x0) as f32, (y1 - y0) as f32]));
        t.marks.seq += 1;
    }

    fn tab_mut(&mut self, tab: TabId) -> Result<&mut Tab, String> {
        self.tabs.get_mut(&tab).filter(|t| !t.closing).ok_or_else(|| format!("no tab {tab}"))
    }

    /// Open tabs, oldest first.
    pub fn tabs(&self) -> impl Iterator<Item = &Tab> {
        self.tabs.values().filter(|t| !t.closing)
    }

    pub fn goto(&mut self, tab: TabId, url: &str) -> Result<(), String> {
        self.agent_may_act()?;
        let t = self.tab(tab)?;
        let frame = t.browser.main_frame().ok_or("no main frame")?;
        t.page.nav_pending.set(true);
        frame.load_url(Some(&CefString::from(url)));
        Ok(())
    }

    pub fn close_tab(&mut self, tab: TabId) -> Result<(), String> {
        let t = self.tab_mut(tab)?;
        t.closing = true;
        if let Some(host) = t.browser.host() {
            host.close_browser(1);
        }
        Ok(())
    }

    /// Asks every tab to close; [`Runtime::all_closed`] tells when they are gone.
    pub fn close_all(&mut self) {
        let ids: Vec<TabId> = self.tabs().map(|t| t.id).collect();
        for id in ids {
            let _ = self.close_tab(id);
        }
    }

    pub fn all_closed(&self) -> bool {
        self.tabs.is_empty()
    }

    /// Sets the viewport (CSS pixels and device scale) and tells the page.
    pub fn set_viewport(&mut self, tab: TabId, viewport: Viewport) -> Result<(), String> {
        let t = self.tab(tab)?;
        let old = t.page.viewport.replace(Some(viewport));
        if let Some(host) = t.browser.host() {
            if old.is_none_or(|o| (o.scale - viewport.scale).abs() > f32::EPSILON) {
                host.notify_screen_info_changed();
            }
            host.was_resized();
        }
        Ok(())
    }

    /// Gives the tab a viewport of `size` CSS pixels, like a person resizing the browser window (no device
    /// emulation: the page sees a narrow desktop window, not a phone). With `fixed`, the window keeps that size
    /// and shows the page scaled down; without, a shown window fits the viewport to itself again.
    pub fn resize(&mut self, tab: TabId, size: (u32, u32), fixed: bool) -> Result<(), String> {
        check_size(size)?;
        let scale = self.tab(tab)?.page.viewport.get().map_or(self.display.scale, |vp| vp.scale);
        self.set_viewport(tab, Viewport { width: size.0, height: size.1, scale })?;
        let t = self.tab_mut(tab)?;
        t.fixed_size = fixed;
        // The agent's next mouse path starts inside the page.
        let (x, y) = t.sched.mouse();
        if x >= size.0 as i32 || y >= size.1 as i32 {
            t.sched.set_mouse(size.0 as i32 / 2, size.1 as i32 / 2);
        }
        Ok(())
    }

    // --- pairs (compare mode) -----------------------------------------------------------------

    /// Makes tabs `a` and `b` a pair: their input gets the same random seed, so the same actions move
    /// the mouse and type alike in both. A tab is in one pair at most.
    pub fn open_pair(&mut self, a: TabId, b: TabId) -> Result<PairId, String> {
        if a == b {
            return Err("a pair needs two different tabs".into());
        }
        self.tab(a)?;
        self.tab(b)?;
        if let Some(p) = self.pairs.values().find(|p| [p.a, p.b].iter().any(|t| *t == a || *t == b)) {
            return Err(format!("tab {} is already in pair {}", if p.a == a || p.b == a { a } else { b }, p.id));
        }
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x2545_f491_4f6c_dd1d);
        for tab in [a, b] {
            self.tab_mut(tab)?.sched.set_seed(seed);
        }
        let id = self.next_pair;
        self.next_pair += 1;
        self.pairs.insert(id, Pair { id, a, b, refs: Vec::new(), refs_of: (u64::MAX, u64::MAX), diff: None });
        Ok(id)
    }

    /// An open pair; it ends when one of its tabs closes.
    pub fn pair(&self, pair: PairId) -> Result<&Pair, String> {
        let p = self.pairs.get(&pair).ok_or_else(|| format!("no pair {pair} (a pair ends when one of its tabs closes)"))?;
        for tab in [p.a, p.b] {
            if self.tab(tab).is_err() {
                return Err(format!("pair {pair} ended: its tab {tab} was closed"));
            }
        }
        Ok(p)
    }

    pub fn pairs(&self) -> impl Iterator<Item = &Pair> {
        self.pairs.values().filter(|p| self.tab(p.a).is_ok() && self.tab(p.b).is_ok())
    }

    /// The pair a tab belongs to.
    pub fn pair_of(&self, tab: TabId) -> Option<PairId> {
        self.pairs().find(|p| p.a == tab || p.b == tab).map(|p| p.id)
    }

    /// Sets the pair's references from its tabs' latest snapshots (see [`compare::pair_outlines`]).
    pub fn set_pair_refs(&mut self, pair: PairId, refs: Vec<(Option<usize>, Option<usize>)>) -> Result<(), String> {
        let (a, b) = {
            let p = self.pair(pair)?;
            (p.a, p.b)
        };
        let refs_of = (self.tab(a)?.snapshots, self.tab(b)?.snapshots);
        let p = self.pairs.get_mut(&pair).ok_or_else(|| format!("no pair {pair}"))?;
        p.refs = refs;
        p.refs_of = refs_of;
        Ok(())
    }

    /// What pair reference `e12` means in A and in B.
    pub fn pair_ref(&self, pair: PairId, reference: &str) -> Result<PairRef, String> {
        let p = self.pair(pair)?;
        if (self.tab(p.a)?.snapshots, self.tab(p.b)?.snapshots) != p.refs_of {
            return Err(format!("pair {pair} has no current snapshot (one of its tabs was snapshotted alone): take a snapshot of the pair"));
        }
        let (a, b) = reference
            .strip_prefix('e')
            .and_then(|n| n.parse::<usize>().ok())
            .and_then(|n| n.checked_sub(1))
            .and_then(|i| p.refs.get(i).copied())
            .ok_or_else(|| format!("unknown reference {reference} (take a snapshot of the pair first)"))?;
        Ok((a.map(|n| format!("e{n}")), b.map(|n| format!("e{n}"))))
    }

    /// Notes what a step on the pair found: the window and the viewer show it, and the step's running entries in the
    /// timeline (one per tab) are marked as differing or not.
    pub fn set_pair_diff(&mut self, pair: PairId, differs: bool, regions: Vec<[u32; 4]>, lines: Vec<String>) -> Result<(), String> {
        let (a, b) = {
            let p = self.pair(pair)?;
            (p.a, p.b)
        };
        let p = self.pairs.get_mut(&pair).ok_or_else(|| format!("no pair {pair}"))?;
        let seq = p.diff.as_ref().map_or(1, |d| d.seq + 1);
        p.diff = Some(PairDiff { seq, differs, regions, lines });
        for tab in [a, b] {
            if let Some(action) = self.timeline.iter_mut().rev().find(|x| x.tab == Some(tab) && x.outcome.is_none()) {
                action.differs = Some(differs);
            }
        }
        self.timeline_seq += 1;
        Ok(())
    }

    /// Lets the page know the user prefers reduced motion (`prefers-reduced-motion: reduce`, in-process
    /// DevTools emulation), so animations don't make two pages differ. The page can observe it: compare
    /// mode uses it on its own tabs only.
    pub fn reduce_motion(&mut self, tab: TabId) -> Result<OpId, String> {
        self.start(
            tab,
            ops::Next::Call(
                "Emulation.setEmulatedMedia",
                serde_json::json!({ "features": [{ "name": "prefers-reduced-motion", "value": "reduce" }] }),
                Box::new(|_, _, r| ops::Next::Done(r.map(|_| OpOutput::Value(serde_json::Value::Null)))),
            ),
        )
    }

    // --- input -------------------------------------------------------------------------------

    /// Human-like mouse path to (x, y) and a click there (CSS pixels).
    pub fn click(&mut self, tab: TabId, x: i32, y: i32) -> Result<(), String> {
        self.agent_may_act()?;
        self.tab_mut(tab)?.sched.click(x, y);
        Ok(())
    }

    pub fn move_to(&mut self, tab: TabId, x: i32, y: i32) -> Result<(), String> {
        self.agent_may_act()?;
        self.tab_mut(tab)?.sched.move_to(x, y);
        Ok(())
    }

    pub fn type_text(&mut self, tab: TabId, text: &str) -> Result<(), String> {
        self.agent_may_act()?;
        self.tab_mut(tab)?.sched.type_text(text);
        Ok(())
    }

    /// Presses a named key (enter, tab, escape, arrows, ...).
    pub fn press(&mut self, tab: TabId, key: &str) -> Result<(), String> {
        self.agent_may_act()?;
        if self.tab_mut(tab)?.sched.press(key) { Ok(()) } else { Err(format!("unknown key {key}")) }
    }

    /// Wheel scroll at the mouse position; positive `dy` scrolls up (CEF's convention).
    pub fn scroll(&mut self, tab: TabId, dx: i32, dy: i32) -> Result<(), String> {
        self.agent_may_act()?;
        self.tab_mut(tab)?.sched.scroll(dx, dy);
        Ok(())
    }

    /// Key events to send right away, in order (the user's own typing in the window).
    pub fn send_keys_now(&mut self, tab: TabId, keys: Vec<KeyEvent>) -> Result<(), String> {
        self.tab_mut(tab)?.sched.now_keys(keys);
        Ok(())
    }

    /// Sends one input step right away (the user's own mouse in the window) and keeps the agent's
    /// next mouse path starting from where the user left the pointer.
    pub fn send_user_step(&mut self, tab: TabId, step: Step) -> Result<(), String> {
        let t = self.tab_mut(tab)?;
        if let Step::MouseMove { x, y, .. } = step {
            t.sched.set_mouse(x, y);
            // The user's own pointer is on screen now; the agent's shows again when it moves.
            if t.marks.pointer.take().is_some() {
                t.marks.seq += 1;
            }
        }
        if let Some(host) = t.browser.host() {
            if matches!(step, Step::MouseDown { .. }) {
                host.set_focus(1);
            }
            step.send(&host, &t.page);
        }
        Ok(())
    }

    // --- waiting -----------------------------------------------------------------------------

    /// True once the tab's navigation (requested at `since` or earlier) has settled, or after the
    /// load timeout.
    pub fn load_settled(&self, tab: TabId, since: Instant) -> Result<bool, String> {
        let t = self.tab(tab)?;
        let settled = !t.page.loading.get() && !t.page.nav_pending.get();
        Ok((settled && since.elapsed() > LOAD_SETTLE) || since.elapsed() > LOAD_TIMEOUT)
    }

    /// True when the tab has no scheduled input events left.
    pub fn input_idle(&self, tab: TabId) -> Result<bool, String> {
        Ok(self.tab(tab)?.sched.is_idle())
    }

    // --- output ------------------------------------------------------------------------------

    /// The tab's latest frame as PNG with its size. With `css_pixels`, a high-DPI frame is scaled down
    /// to CSS pixels (box filter), which is what vision models need and a quarter of the size at 2x.
    pub fn screenshot_png(&self, tab: TabId, css_pixels: bool) -> Result<(Vec<u8>, u32, u32), String> {
        let (rgba, w, h) = self.frame_rgba(tab, css_pixels)?;
        let mut png = Vec::new();
        let mut enc = png::Encoder::new(&mut png, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().map_err(|e| e.to_string())?;
        writer.write_image_data(&rgba).map_err(|e| e.to_string())?;
        writer.finish().map_err(|e| e.to_string())?;
        Ok((png, w, h))
    }

    /// The size of the tab's latest frame in CSS pixels (`None` before the first paint).
    pub fn frame_size(&self, tab: TabId) -> Result<Option<(u32, u32)>, String> {
        let t = self.tab(tab)?;
        let frame = t.page.frame.borrow();
        let scale = t.page.viewport.get().map_or(1.0, |vp| vp.scale).max(f32::EPSILON);
        Ok((frame.width > 0).then(|| ((frame.width as f32 / scale).round() as u32, (frame.height as f32 / scale).round() as u32)))
    }

    /// Counts the tab's paints: unchanged while the page shows the same frame.
    pub fn frame_seq(&self, tab: TabId) -> Result<u64, String> {
        Ok(self.tab(tab)?.page.frame.borrow().seq)
    }

    /// The page's console errors and warnings with `seq >= since`, and the cursor for the next call.
    pub fn console_since(&self, tab: TabId, since: u64) -> Result<(Vec<browser::ConsoleMessage>, u64), String> {
        let console = self.tab(tab)?.page.console.borrow();
        Ok((console.since(since).cloned().collect(), console.next_seq()))
    }

    /// The tab's latest frame as RGBA with its size (see [`Runtime::screenshot_png`] for `css_pixels`).
    pub fn frame_rgba(&self, tab: TabId, css_pixels: bool) -> Result<(Vec<u8>, u32, u32), String> {
        let t = self.tab(tab)?;
        let frame = t.page.frame.borrow();
        if frame.width == 0 {
            return Err("no frame painted yet".into());
        }
        let scale = t.page.viewport.get().map_or(1.0, |vp| vp.scale);
        let factor = if css_pixels { scale.round().max(1.0) as u32 } else { 1 };
        let (w, h) = (frame.width / factor, frame.height / factor);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        let n = factor * factor;
        for y in 0..h {
            for x in 0..w {
                let mut acc = [0u32; 4];
                for dy in 0..factor {
                    for dx in 0..factor {
                        let i = (((y * factor + dy) * frame.width + x * factor + dx) * 4) as usize;
                        for c in 0..4 {
                            acc[c] += frame.bgra[i + c] as u32;
                        }
                    }
                }
                let o = ((y * w + x) * 4) as usize;
                // BGRA to RGBA.
                rgba[o] = (acc[2] / n) as u8;
                rgba[o + 1] = (acc[1] / n) as u8;
                rgba[o + 2] = (acc[0] / n) as u8;
                rgba[o + 3] = (acc[3] / n) as u8;
            }
        }
        Ok((rgba, w, h))
    }

    // --- driving -----------------------------------------------------------------------------

    /// One round of work after the engine's message loop: sends due input events and drops tabs
    /// (and emptied sessions) whose browsers have closed.
    pub fn tick(&mut self) {
        let now = Instant::now();
        for t in self.tabs.values_mut().filter(|t| !t.closing) {
            let before = t.marks.clicks.len();
            t.marks.clicks.retain(|(at, ..)| now.duration_since(*at) < CLICK_MARK_TTL);
            if t.marks.clicks.len() != before {
                t.marks.seq += 1;
            }
            let steps = t.sched.due(now);
            if steps.is_empty() {
                continue;
            }
            if let Some(host) = t.browser.host() {
                for step in steps {
                    match step {
                        Step::MouseMove { x, y, .. } => t.marks.pointer = Some((x, y)),
                        Step::MouseDown { x, y } => {
                            t.marks.pointer = Some((x, y));
                            t.marks.clicks.push((now, x, y));
                        }
                        _ => {}
                    }
                    t.marks.seq += 1;
                    step.send(&host, &t.page);
                }
            }
        }
        self.tabs.retain(|_, t| !t.page.closed.get());
        let tabs = &self.tabs;
        self.sessions.retain(|id, s| !s.closing || tabs.values().any(|t| t.session == *id));
        // A pair goes once both its tabs are gone (until then `pair` says which one closed).
        self.pairs.retain(|_, p| tabs.contains_key(&p.a) || tabs.contains_key(&p.b));
        self.expire_calls();
    }

    /// Events since the last call: the tabs' engine events and finished operations. DevTools results
    /// are consumed here, advancing the operations waiting for them.
    pub fn drain_events(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        let engine: Vec<EngineEvent> = self.events_rx.try_iter().collect();
        for event in engine {
            match event {
                EngineEvent::DevToolsResult { id, ok, json, .. } => self.on_devtools_result(id, ok, &json),
                EngineEvent::DevToolsEvent { tab, method, params } => self.on_webauthn_event(tab, &method, &params),
                other => events.push(Event::Engine(other)),
            }
        }
        let internal = &mut self.internal_ops;
        self.done.retain(|e| !matches!(e, Event::OpDone { op, .. } if internal.remove(op)));
        events.append(&mut self.done);
        events
    }
}

/// The smallest and largest viewport an agent may ask for (CSS pixels). Frames grow with the size: a 3840×2160
/// viewport is 33 MB per frame at 1x, 133 MB at 2x.
pub const MIN_SIZE: (u32, u32) = (200, 200);
pub const MAX_SIZE: (u32, u32) = (3840, 2160);

/// Checks a viewport size against [`MIN_SIZE`] and [`MAX_SIZE`].
pub fn check_size(size: (u32, u32)) -> Result<(), String> {
    if size.0 < MIN_SIZE.0 || size.1 < MIN_SIZE.1 || size.0 > MAX_SIZE.0 || size.1 > MAX_SIZE.1 {
        return Err(format!(
            "size {}x{} is out of range ({}x{} to {}x{})",
            size.0, size.1, MIN_SIZE.0, MIN_SIZE.1, MAX_SIZE.0, MAX_SIZE.1
        ));
    }
    Ok(())
}

/// A size given as `WIDTHxHEIGHT` (`390x844`; `×` works too).
pub fn parse_size(s: &str) -> Result<(u32, u32), String> {
    let bad = || format!("size {s:?}: use WIDTHxHEIGHT in CSS pixels, e.g. \"390x844\"");
    let (w, h) = s.trim().split_once(['x', 'X', '×']).ok_or_else(bad)?;
    let size = (w.trim().parse().map_err(|_| bad())?, h.trim().parse().map_err(|_| bad())?);
    check_size(size)?;
    Ok(size)
}

/// A profile name is a directory under the profiles root: no path separators, not hidden, and not
/// `default` (the global request context's).
pub fn check_profile_name(profile: &str) -> Result<(), String> {
    if profile.is_empty() || profile.contains(['/', '\\']) || profile.starts_with('.') || profile == "default" {
        return Err(format!("invalid profile name: {profile:?}"));
    }
    Ok(())
}

/// `2026-12-04T16-30-00Z`: sortable, and valid in file names everywhere.
pub fn utc_stamp(t: std::time::SystemTime) -> String {
    let secs = t.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}-{:02}-{:02}Z", rem / 3600, rem / 60 % 60, rem % 60)
}

/// Days since 1970-01-01 to a Gregorian date (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod size_tests {
    use super::*;

    #[test]
    fn parses_sizes_in_range() {
        assert_eq!(parse_size("390x844"), Ok((390, 844)));
        assert_eq!(parse_size(" 1280 × 800 "), Ok((1280, 800)));
        assert!(parse_size("390").is_err());
        assert!(parse_size("100x800").unwrap_err().contains("out of range"));
        assert!(parse_size("4000x800").is_err());
    }
}

#[cfg(test)]
mod time_tests {
    use super::*;

    #[test]
    fn stamps_utc_dates() {
        let t = std::time::UNIX_EPOCH + Duration::from_secs(1_796_401_800); // 2026-12-04 16:30:00 UTC
        assert_eq!(utc_stamp(t), "2026-12-04T16-30-00Z");
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
    }
}
