//! Requests from the MCP server (a tokio thread) to the host on the CEF main thread. Every request is
//! quick; waiting (for a load, for input to finish, for an operation) happens on the server side by
//! polling, so the main thread never blocks.

use serde_json::Value;
use std::sync::mpsc;
use tokio::sync::oneshot;

pub type TabId = u32;
pub type Reply = Result<Value, String>;

#[derive(Debug)]
pub enum Request {
    /// Opens a tab in the profile's session (the default profile when `None`).
    OpenTab { profile: Option<String>, url: String },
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
    /// Captured responses of the tab's session with `id >= since`.
    NetList { tab: TabId, since: usize, url_contains: Option<String>, limit: usize },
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
    /// Who has control: `{"agent": bool, "request": ...}`.
    Control,
    /// Control goes back to the agent (a handoff timed out).
    HandBack,
    /// Handled by the window host, not by [`crate::Host`].
    Show { tab: Option<TabId> },
    /// Shows the window with the agent's request and gives the user control (window host).
    Handoff { tab: Option<TabId>, message: String },
    Hide,
    /// The MCP client went away.
    Shutdown,
}

pub struct Call {
    pub request: Request,
    pub reply: oneshot::Sender<Reply>,
}

#[derive(Clone)]
pub struct Bridge {
    tx: mpsc::Sender<Call>,
}

impl Bridge {
    pub async fn call(&self, request: Request) -> Reply {
        let (reply, rx) = oneshot::channel();
        self.tx.send(Call { request, reply }).map_err(|_| "GhostPane is shutting down".to_string())?;
        rx.await.map_err(|_| "GhostPane is shutting down".to_string())?
    }

    /// Fire and forget (used for shutdown).
    pub fn notify(&self, request: Request) {
        let (reply, _) = oneshot::channel();
        let _ = self.tx.send(Call { request, reply });
    }
}

pub fn channel() -> (Bridge, mpsc::Receiver<Call>) {
    let (tx, rx) = mpsc::channel();
    (Bridge { tx }, rx)
}
