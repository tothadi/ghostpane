//! Requests from the MCP server (a tokio thread) to the host on the CEF main thread. Every request is
//! quick; waiting (for a load, for input to finish, for an operation) happens on the server side by
//! polling, so the main thread never blocks.

pub use ghostpane_core::authenticator::AuthenticatorOptions;
use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use tokio::sync::oneshot;

pub type TabId = u32;
pub type PairId = u32;
pub type Reply = Result<Value, String>;
/// One MCP client (a stdio connection or an HTTP session): the tabs it opens are its own.
pub type ClientId = u64;

#[derive(Debug)]
pub enum Request {
    /// Opens a tab in the profile's session (the default profile when `None`).
    /// With a `size` (CSS pixels) the tab keeps it in the window; without, it gets the server's size.
    OpenTab { profile: Option<String>, url: String, size: Option<(u32, u32)> },
    /// Gives the tab a viewport of `size` CSS pixels and keeps it; `None` goes back to the server's size, and a shown
    /// window fits the viewport to itself again. Replies `{"width", "height"}`.
    Resize { tab: TabId, size: Option<(u32, u32)> },
    Goto { tab: TabId, url: String },
    StartSnapshot { tab: TabId },
    StartClickRef { tab: TabId, reference: String },
    StartTypeRef { tab: TabId, reference: String, text: String },
    StartEval { tab: TabId, expression: String },
    /// `null` while the operation runs, then its result.
    PollOp { op: u64 },
    Type { tab: TabId, text: String },
    Press { tab: TabId, key: String },
    /// Wheel scroll; positive `dy` scrolls down (unlike CEF).
    Scroll { tab: TabId, dx: i32, dy: i32 },
    /// URL, title, input idle, and whether a navigation started `since_ms` ago has settled.
    Status { tab: TabId, since_ms: u64 },
    /// Captured responses of the tab's session with `id >= since` (with `own`, only the tab's own).
    NetList { tab: TabId, since: usize, url_contains: Option<String>, limit: usize, own: bool },
    NetGet { tab: TabId, id: usize },
    Screenshot { tab: TabId },
    Tabs,
    Close { tab: TabId },
    /// Starts a timeline entry for a tool call (shown in the window); replies with its id.
    ActionBegin {
        tab: Option<TabId>,
        tool: &'static str,
        detail: String,
        /// A snapshot reference the action is on; the timeline adds its name.
        reference: Option<String>,
        reason: Option<String>,
    },
    ActionEnd { id: u64, error: Option<String> },
    /// Makes two tabs a pair (compare mode); replies with the pair id.
    PairOpen { a: TabId, b: TabId },
    /// The pair's tabs: `{"a": tab, "b": tab}`.
    PairTabs { pair: PairId },
    /// The pair's references from its tabs' latest snapshots (reference numbers in A and B).
    PairSetRefs { pair: PairId, refs: Vec<(Option<usize>, Option<usize>)> },
    /// What a pair reference means: `{"a": "e12" | null, "b": ...}`.
    PairRef { pair: PairId, reference: String },
    /// `prefers-reduced-motion: reduce` for a tab of a pair (an operation).
    StartReduceMotion { tab: TabId },
    /// The page's outline without new references (an operation).
    StartOutline { tab: TabId },
    /// The tab's latest frame in CSS pixels: `{"width", "height", "rgba": base64}`.
    FrameRgba { tab: TabId },
    /// The page's console errors and warnings with `seq >= since`.
    Console { tab: TabId, since: u64 },
    /// What a step on a pair found, for the window, the viewer and the timeline.
    PairDiff { pair: PairId, differs: bool, regions: Vec<[u32; 4]>, lines: Vec<String> },
    /// Where compare reports go: `{"dir": path, "prune": bool}` (prune: GhostPane keeps only the newest there).
    CompareRoot,
    /// Who has control: `{"agent": bool, "request": ...}`.
    Control,
    /// Control goes back to the agent (a handoff timed out).
    HandBack,
    /// Handled by the window host, not by [`crate::Host`].
    Show { tab: Option<TabId> },
    /// Shows the window with the agent's request and gives the user control (window host).
    Handoff { tab: Option<TabId>, message: String },
    Hide,
    /// Turns the virtual authenticator of a profile (the tab's, else `profile`, else the default) on with
    /// `options` or off (`None`); replies with its state like [`Request::AuthenticatorState`].
    AuthenticatorSet { tab: Option<TabId>, profile: Option<String>, options: Option<AuthenticatorOptions> },
    /// A profile's authenticator: `{"profile", "options" | null, "credentials": [...], "tabs": [{"tab", "ready",
    /// "error"}]}`.
    AuthenticatorState { tab: Option<TabId>, profile: Option<String> },
    /// What the tab's virtual authenticator did since the last call: `["passkey created: ...", ...]`.
    PasskeyEvents { tab: TabId },
    /// Removes a profile's passkeys: the one with `id`, those of `rp`, or all; replies `{"removed": n}`.
    PasskeyRemove { tab: Option<TabId>, profile: Option<String>, id: Option<String>, rp: Option<String> },
    /// One MCP client went away (its HTTP session ended): its tabs close.
    ClientGone,
    /// The MCP client went away (stdio): GhostPane quits.
    Shutdown,
}

impl Request {
    /// The tab the request is about, if any.
    pub fn tab(&self) -> Option<TabId> {
        match self {
            Request::Goto { tab, .. }
            | Request::StartSnapshot { tab }
            | Request::StartClickRef { tab, .. }
            | Request::StartTypeRef { tab, .. }
            | Request::StartEval { tab, .. }
            | Request::Type { tab, .. }
            | Request::Press { tab, .. }
            | Request::Scroll { tab, .. }
            | Request::Status { tab, .. }
            | Request::NetList { tab, .. }
            | Request::NetGet { tab, .. }
            | Request::Screenshot { tab }
            | Request::StartReduceMotion { tab }
            | Request::StartOutline { tab }
            | Request::FrameRgba { tab }
            | Request::Console { tab, .. }
            | Request::PasskeyEvents { tab }
            | Request::Resize { tab, .. }
            | Request::Close { tab } => Some(*tab),
            Request::ActionBegin { tab, .. }
            | Request::Show { tab }
            | Request::Handoff { tab, .. }
            | Request::AuthenticatorSet { tab, .. }
            | Request::AuthenticatorState { tab, .. }
            | Request::PasskeyRemove { tab, .. } => *tab,
            Request::OpenTab { .. }
            | Request::PollOp { .. }
            | Request::Tabs
            | Request::ActionEnd { .. }
            | Request::PairOpen { .. }
            | Request::PairTabs { .. }
            | Request::PairSetRefs { .. }
            | Request::PairRef { .. }
            | Request::PairDiff { .. }
            | Request::CompareRoot
            | Request::Control
            | Request::HandBack
            | Request::Hide
            | Request::ClientGone
            | Request::Shutdown => None,
        }
    }

    /// The pair the request is about, if any.
    pub fn pair(&self) -> Option<PairId> {
        match self {
            Request::PairTabs { pair }
            | Request::PairSetRefs { pair, .. }
            | Request::PairRef { pair, .. }
            | Request::PairDiff { pair, .. } => Some(*pair),
            _ => None,
        }
    }
}

pub struct Call {
    pub client: ClientId,
    pub request: Request,
    pub reply: oneshot::Sender<Reply>,
}

#[derive(Clone)]
pub struct Bridge {
    tx: mpsc::Sender<Call>,
    client: ClientId,
}

static NEXT_CLIENT: AtomicU64 = AtomicU64::new(1);

impl Bridge {
    pub async fn call(&self, request: Request) -> Reply {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Call { client: self.client, request, reply })
            .map_err(|_| "GhostPane is shutting down".to_string())?;
        rx.await.map_err(|_| "GhostPane is shutting down".to_string())?
    }

    /// Fire and forget (used for shutdown).
    pub fn notify(&self, request: Request) {
        let (reply, _) = oneshot::channel();
        let _ = self.tx.send(Call { client: self.client, request, reply });
    }

    /// The same channel for a new MCP client.
    pub fn for_new_client(&self) -> Bridge {
        Bridge { tx: self.tx.clone(), client: NEXT_CLIENT.fetch_add(1, Ordering::Relaxed) }
    }
}

pub fn channel() -> (Bridge, mpsc::Receiver<Call>) {
    let (tx, rx) = mpsc::channel();
    (Bridge { tx, client: 0 }, rx)
}
