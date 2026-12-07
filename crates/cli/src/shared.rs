//! `ghostpane mcp --shared` with the service running: a bridge between the agent's stdio and the service's
//! streamable HTTP endpoint, without a browser of its own (no CEF starts). Each line from stdin is POSTed; the
//! answers (a JSON body or an SSE stream) go to stdout as lines. Requests run in parallel, like the agent sends
//! them; `initialize` and notifications are sent in order, so the session exists before anything uses it.
//!
//! When the service restarts (an upgrade, a crash), the session is gone (404): the bridge opens a new one with the
//! agent's own `initialize` and sends the request again. The old session's tabs are gone, which the next call on
//! one of them says. When stdin closes, the bridge ends the session (`DELETE`), which closes its tabs.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PROTOCOL_DEFAULT: &str = "2025-06-18";

struct Session {
    id: Option<String>,
    protocol: String,
    /// The agent's `initialize` and `notifications/initialized`, replayed for a new session.
    initialize: Option<Value>,
    initialized: Option<Value>,
    /// Counts new sessions, so parallel requests that all got a 404 open only one.
    generation: u64,
}

struct Bridge {
    agent: ureq::Agent,
    url: String,
    token: Option<String>,
    session: Mutex<Session>,
    out: Mutex<std::io::Stdout>,
}

pub fn run(url: String, token: Option<String>) -> ExitCode {
    let config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(5)))
        .build();
    let bridge = Arc::new(Bridge {
        agent: config.into(),
        url,
        token,
        session: Mutex::new(Session {
            id: None,
            protocol: PROTOCOL_DEFAULT.into(),
            initialize: None,
            initialized: None,
            generation: 0,
        }),
        out: Mutex::new(std::io::stdout()),
    });
    eprintln!("GhostPane MCP: connected to the service at {}", bridge.url);
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let message: Value = match serde_json::from_str(&line) {
            Ok(message) => message,
            Err(e) => {
                let error = json!({"code": -32700, "message": format!("parse error: {e}")});
                bridge.write(&json!({"jsonrpc": "2.0", "id": null, "error": error}));
                continue;
            }
        };
        let method = message["method"].as_str().unwrap_or_default().to_string();
        let is_request = !method.is_empty() && message.get("id").is_some_and(|id| !id.is_null());
        match method.as_str() {
            "initialize" => {
                bridge.session.lock().unwrap().initialize = Some(message.clone());
                bridge.send(&message, true);
            }
            "notifications/initialized" => {
                bridge.session.lock().unwrap().initialized = Some(message.clone());
                bridge.send(&message, false);
            }
            _ if is_request => {
                let bridge = bridge.clone();
                std::thread::spawn(move || bridge.send(&message, true));
            }
            // Notifications and answers to the server's requests: in order.
            _ => bridge.send(&message, false),
        }
    }
    bridge.end();
    ExitCode::SUCCESS
}

enum Sent {
    /// Answered (or accepted, 202).
    Done,
    /// The session is gone (404): open a new one, then send again.
    SessionGone(u64),
    Failed(String),
}

impl Bridge {
    /// Sends one message and writes the answers. A request that fails gets an error answer, so the agent doesn't
    /// wait for it forever.
    fn send(&self, message: &Value, is_request: bool) {
        let mut retried = false;
        loop {
            match self.post(message, None) {
                Sent::Done => return,
                Sent::SessionGone(generation) if !retried => {
                    retried = true;
                    if let Err(e) = self.new_session(generation) {
                        self.fail(message, is_request, &e);
                        return;
                    }
                }
                Sent::SessionGone(_) => {
                    self.fail(message, is_request, "the service ended the session");
                    return;
                }
                Sent::Failed(e) => {
                    self.fail(message, is_request, &e);
                    return;
                }
            }
        }
    }

    /// POSTs `message`. The answers go to stdout, or into `keep` (a session the bridge opens itself).
    fn post(&self, message: &Value, mut keep: Option<&mut Vec<Value>>) -> Sent {
        let (id, protocol, generation) = {
            let s = self.session.lock().unwrap();
            (s.id.clone(), s.protocol.clone(), s.generation)
        };
        let mut request = self
            .agent
            .post(&self.url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");
        if let Some(token) = &self.token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        if let Some(id) = &id {
            request = request
                .header("Mcp-Session-Id", id)
                .header("MCP-Protocol-Version", &protocol);
        }
        let response = match request.send(message.to_string()) {
            Ok(response) => response,
            Err(e) => {
                return Sent::Failed(format!(
                    "the GhostPane service at {} doesn't answer: {e}",
                    self.url
                ));
            }
        };
        let status = response.status().as_u16();
        if status == 404 && id.is_some() {
            return Sent::SessionGone(generation);
        }
        if status == 202 {
            return Sent::Done;
        }
        let new_id = response
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(String::from);
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let mut reader = BufReader::new(response.into_body().into_reader());
        if !(200..300).contains(&status) {
            let mut body = String::new();
            let _ = std::io::Read::read_to_string(&mut reader, &mut body);
            return Sent::Failed(format!(
                "the GhostPane service answered {status}: {}",
                body.trim()
            ));
        }
        if let Some(new_id) = new_id {
            self.session.lock().unwrap().id = Some(new_id);
        }
        let mut deliver = |answer: Value| {
            // The negotiated protocol version goes into every later request's header.
            if let Some(version) = answer["result"]["protocolVersion"].as_str() {
                self.session.lock().unwrap().protocol = version.to_string();
            }
            match keep.as_deref_mut() {
                Some(keep) => keep.push(answer),
                None => self.write(&answer),
            }
        };
        if content_type.starts_with("text/event-stream") {
            // Events are separated by blank lines; an event's data lines join with newlines. Events without JSON
            // data (priming, retry) are skipped.
            let mut data = String::new();
            for line in reader.lines() {
                let Ok(line) = line else { break };
                if line.is_empty() {
                    if let Ok(answer) = serde_json::from_str::<Value>(&data) {
                        deliver(answer);
                    }
                    data.clear();
                } else if let Some(rest) = line.strip_prefix("data:") {
                    if !data.is_empty() {
                        data.push('\n');
                    }
                    data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
                }
            }
            if let Ok(answer) = serde_json::from_str::<Value>(&data) {
                deliver(answer);
            }
        } else {
            let mut body = String::new();
            let _ = std::io::Read::read_to_string(&mut reader, &mut body);
            if let Ok(answer) = serde_json::from_str::<Value>(&body) {
                deliver(answer);
            }
        }
        Sent::Done
    }

    /// Opens a new session with the agent's `initialize` (its answer isn't forwarded: the agent has one), unless
    /// another request did so since `generation`.
    fn new_session(&self, generation: u64) -> Result<(), String> {
        let (initialize, initialized) = {
            let mut s = self.session.lock().unwrap();
            if s.generation != generation {
                return Ok(());
            }
            s.generation += 1;
            s.id = None;
            (s.initialize.clone(), s.initialized.clone())
        };
        let mut initialize = initialize.ok_or("the session ended before it was initialized")?;
        initialize["id"] = json!("ghostpane-shared-reinitialize");
        eprintln!("GhostPane MCP: the service ended the session (restarted?): opening a new one");
        let mut answers = Vec::new();
        match self.post(&initialize, Some(&mut answers)) {
            Sent::Done => {}
            Sent::Failed(e) => return Err(e),
            Sent::SessionGone(_) => return Err("the service refused a new session".into()),
        }
        if let Some(error) = answers.iter().find_map(|a| a.get("error")) {
            return Err(format!("the service refused a new session: {error}"));
        }
        if let Some(initialized) = initialized
            && let Sent::Failed(e) = self.post(&initialized, None)
        {
            return Err(e);
        }
        Ok(())
    }

    fn fail(&self, message: &Value, is_request: bool, error: &str) {
        eprintln!("GhostPane MCP: {error}");
        if is_request {
            self.write(&json!({"jsonrpc": "2.0", "id": message["id"], "error": {"code": -32603, "message": error}}));
        }
    }

    fn write(&self, message: &Value) {
        let mut out = self.out.lock().unwrap();
        let _ = writeln!(out, "{message}").and_then(|_| out.flush());
    }

    /// Ends the session, which closes its tabs.
    fn end(&self) {
        let (id, protocol) = {
            let s = self.session.lock().unwrap();
            (s.id.clone(), s.protocol.clone())
        };
        let Some(id) = id else { return };
        let mut request = self
            .agent
            .delete(&self.url)
            .header("Mcp-Session-Id", &id)
            .header("MCP-Protocol-Version", &protocol);
        if let Some(token) = &self.token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        let _ = request.call();
    }
}
