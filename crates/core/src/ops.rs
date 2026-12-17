//! Operations built from in-process DevTools calls: snapshot, acting on snapshot references, and
//! evaluation in an isolated world. Each operation is a chain of calls; the runtime sends a call,
//! hands its result to the next step when it arrives, and reports the outcome as
//! [`crate::Event::OpDone`].

use crate::snapshot;
use crate::{Event, Runtime, TabId};
use ghostpane_engine::devtools;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub type OpId = u64;

/// How long one DevTools call may take before its operation fails.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub enum OpOutput {
    /// The page outline; references `e1..=e{refs}` are valid until the next snapshot of the tab.
    Snapshot { text: String, refs: usize, truncated: bool },
    /// The element was scrolled into view and a click at (x, y) is scheduled.
    Clicked { x: i32, y: i32 },
    /// Result of an evaluation, by value.
    Value(Value),
}

pub(crate) type Then = Box<dyn FnOnce(&mut Runtime, TabId, Result<Value, String>) -> Next>;

pub(crate) enum Next {
    Call(&'static str, Value, Then),
    Done(Result<OpOutput, String>),
}

pub(crate) struct PendingCall {
    op: OpId,
    tab: TabId,
    then: Then,
    since: Instant,
}

/// Runs `f` on a successful result, passes errors through.
fn then(f: impl FnOnce(&mut Runtime, TabId, Value) -> Next + 'static) -> Then {
    Box::new(move |rt, tab, res| match res {
        Ok(v) => f(rt, tab, v),
        Err(e) => Next::Done(Err(e)),
    })
}

impl Runtime {
    /// Outlines the page from its accessibility tree and assigns fresh references.
    pub fn snapshot(&mut self, tab: TabId) -> Result<OpId, String> {
        self.outline_op(tab, true)
    }

    /// The page's outline like [`Runtime::snapshot`], leaving the tab's references as they are (compare
    /// mode checks the pages after each step without changing what the agent's references mean).
    pub fn outline(&mut self, tab: TabId) -> Result<OpId, String> {
        self.outline_op(tab, false)
    }

    fn outline_op(&mut self, tab: TabId, keep_refs: bool) -> Result<OpId, String> {
        self.start(
            tab,
            Next::Call(
                "Accessibility.getFullAXTree",
                json!({}),
                then(move |rt, tab, tree| {
                    let snap = snapshot::format(&tree);
                    let refs = snap.refs.len();
                    match rt.tabs.get_mut(&tab) {
                        Some(t) if keep_refs => {
                            t.refs = snap.refs;
                            t.ref_labels = snap.labels;
                            t.snapshots += 1;
                        }
                        Some(_) => {}
                        None => return Next::Done(Err(format!("no tab {tab}"))),
                    }
                    Next::Done(Ok(OpOutput::Snapshot { text: snap.text, refs, truncated: snap.truncated }))
                }),
            ),
        )
    }

    /// Scrolls the referenced element into view and clicks its centre with a human-like mouse path.
    pub fn click_ref(&mut self, tab: TabId, reference: &str) -> Result<OpId, String> {
        let node = self.resolve_ref(tab, reference)?;
        self.start(tab, click_node(node, None))
    }

    /// Clicks the referenced element (to focus it) and types `text`.
    pub fn type_ref(&mut self, tab: TabId, reference: &str, text: &str) -> Result<OpId, String> {
        let node = self.resolve_ref(tab, reference)?;
        self.start(tab, click_node(node, Some(text.to_string())))
    }

    /// Evaluates `expression` in an isolated world of the main frame (the page's own scripts can't
    /// see it) and returns the result by value; promises are awaited.
    pub fn eval(&mut self, tab: TabId, expression: &str) -> Result<OpId, String> {
        let expression = expression.to_string();
        self.start(
            tab,
            Next::Call(
                "Page.getFrameTree",
                json!({}),
                then(move |_, _, tree| {
                    let Some(frame) = tree["frameTree"]["frame"]["id"].as_str() else {
                        return Next::Done(Err("no main frame".into()));
                    };
                    Next::Call(
                        "Page.createIsolatedWorld",
                        json!({"frameId": frame, "worldName": "ghostpane"}),
                        then(move |_, _, world| {
                            let Some(context) = world["executionContextId"].as_i64() else {
                                return Next::Done(Err("no isolated world".into()));
                            };
                            Next::Call(
                                "Runtime.evaluate",
                                json!({
                                    "expression": expression,
                                    "contextId": context,
                                    "returnByValue": true,
                                    "awaitPromise": true,
                                }),
                                then(|_, _, r| {
                                    if let Some(ex) = r.get("exceptionDetails") {
                                        let msg = ex["exception"]["description"]
                                            .as_str()
                                            .or(ex["text"].as_str())
                                            .unwrap_or("exception");
                                        return Next::Done(Err(msg.to_string()));
                                    }
                                    Next::Done(Ok(OpOutput::Value(r["result"]["value"].clone())))
                                }),
                            )
                        }),
                    )
                }),
            ),
        )
    }

    fn resolve_ref(&self, tab: TabId, reference: &str) -> Result<i64, String> {
        let t = self.tab(tab)?;
        reference
            .strip_prefix('e')
            .and_then(|n| n.parse::<usize>().ok())
            .and_then(|n| n.checked_sub(1))
            .and_then(|i| t.refs.get(i).copied())
            .ok_or_else(|| format!("unknown reference {reference} (take a snapshot first)"))
    }

    pub(crate) fn start(&mut self, tab: TabId, first: Next) -> Result<OpId, String> {
        self.tab(tab)?;
        let op = self.next_op;
        self.next_op += 1;
        self.drive(op, tab, first);
        Ok(op)
    }

    /// Starts an operation the runtime runs for itself: its result is dropped, not reported.
    pub(crate) fn start_internal(&mut self, tab: TabId, first: Next) {
        if self.tab(tab).is_err() {
            return;
        }
        let op = self.next_op;
        self.next_op += 1;
        self.internal_ops.insert(op);
        self.drive(op, tab, first);
    }

    fn drive(&mut self, op: OpId, tab: TabId, next: Next) {
        match next {
            Next::Done(result) => self.done.push(Event::OpDone { op, tab, result }),
            Next::Call(method, params, then) => {
                let id = self.next_call;
                self.next_call += 1;
                let sent = self
                    .tab(tab)
                    .ok()
                    .and_then(|t| t.host())
                    .is_some_and(|host| devtools::send(&host, id, method, &params.to_string()));
                debug(format_args!("devtools call {id} tab {tab} {method}: {}", if sent { "sent" } else { "NOT SENT" }));
                if sent {
                    self.calls.insert(id, PendingCall { op, tab, then, since: Instant::now() });
                } else {
                    self.done.push(Event::OpDone { op, tab, result: Err(format!("{method}: not sent")) });
                }
            }
        }
    }

    pub(crate) fn on_devtools_result(&mut self, id: i32, ok: bool, json: &[u8]) {
        let Some(call) = self.calls.remove(&id) else {
            debug(format_args!("devtools result {id} for no pending call ({} bytes)", json.len()));
            return;
        };
        debug(format_args!("devtools result {id} ok={ok} after {} ms ({} bytes)", call.since.elapsed().as_millis(), json.len()));
        let value: Value = serde_json::from_slice(json).unwrap_or(Value::Null);
        let result = if ok {
            Ok(value)
        } else {
            Err(value["message"].as_str().unwrap_or("DevTools error").to_string())
        };
        let next = (call.then)(self, call.tab, result);
        self.drive(call.op, call.tab, next);
    }

    /// Fails calls whose tab is gone or that took too long.
    pub(crate) fn expire_calls(&mut self) {
        let expired: Vec<i32> = self
            .calls
            .iter()
            .filter(|(_, c)| !self.tabs.contains_key(&c.tab) || c.since.elapsed() > CALL_TIMEOUT)
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            if let Some(c) = self.calls.remove(&id) {
                debug(format_args!("devtools call {id} tab {} EXPIRED", c.tab));
                self.done.push(Event::OpDone { op: c.op, tab: c.tab, result: Err("timed out".into()) });
            }
        }
    }
}

/// Scrolls the node into view, clicks the centre of its first content quad, then optionally types.
fn click_node(node: i64, text: Option<String>) -> Next {
    Next::Call(
        "DOM.scrollIntoViewIfNeeded",
        json!({"backendNodeId": node}),
        then(move |_, _, _| {
            // Content quads work for elements and text nodes alike; the first one is where the node
            // starts (an inline element can wrap over several lines).
            Next::Call(
                "DOM.getContentQuads",
                json!({"backendNodeId": node}),
                then(move |rt, tab, quads| {
                    let quad: Vec<f64> = quads["quads"][0]
                        .as_array()
                        .map(|a| a.iter().filter_map(Value::as_f64).collect())
                        .unwrap_or_default();
                    if quad.len() != 8 {
                        return Next::Done(Err("element is not rendered".into()));
                    }
                    let x = ((quad[0] + quad[2] + quad[4] + quad[6]) / 4.0).round() as i32;
                    let y = ((quad[1] + quad[3] + quad[5] + quad[7]) / 4.0).round() as i32;
                    rt.mark_target(tab, &quad);
                    if let Err(e) = rt.click(tab, x, y) {
                        return Next::Done(Err(e));
                    }
                    if let Some(text) = text
                        && let Err(e) = rt.type_text(tab, &text)
                    {
                        return Next::Done(Err(e));
                    }
                    Next::Done(Ok(OpOutput::Clicked { x, y }))
                }),
            )
        }),
    )
}

/// `GHOSTPANE_DEBUG=1`: traces DevTools calls on stderr (sent, answered, expired), for chasing lost results.
fn debug(args: std::fmt::Arguments) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("GHOSTPANE_DEBUG").is_some()) {
        eprintln!("[ghostpane] {args}");
    }
}
