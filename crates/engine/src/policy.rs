//! Domain rules and the request log.
//!
//! Every request a page (or a worker) makes passes [`Policy::check`] on CEF's IO thread before it
//! starts. Its host is matched against the rules: deny wins, then allow, then what the user decided in
//! this run; what is left is allowed, blocked (an allow list is set) or asked (approval for new
//! domains). An asked request waits (`RV_CONTINUE_ASYNC`) until the user decides on the main thread
//! ([`Policy::decide`]) or the wait times out ([`Policy::expire`]). Only http(s) and ws(s) requests are
//! checked.
//!
//! A rule `example.com` covers the domain and its subdomains. `--domain-rules FILE` keeps the lists in
//! a JSON file (`{"allow": [...], "deny": [...]}`); "Always" decisions are written back to it.

use cef::{Callback, ImplCallback, ReturnValue};
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How long an asked request waits for the user.
pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Clone, Debug, Default)]
pub struct PolicyOptions {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    /// Ask the user about domains no rule covers (instead of allowing them, or blocking them when
    /// an allow list is set).
    pub approve_new: bool,
    /// Rules file: read at start, "Always" decisions written back.
    pub file: Option<PathBuf>,
}

/// What happened to a request, as the log and the agent see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Allowed,
    /// The user allowed the domain when asked.
    Approved,
    /// A deny rule, or not on the allow list.
    Blocked,
    /// The user denied the domain, or didn't answer in time.
    Denied,
    /// Waiting for the user.
    Asking,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Allowed => "allowed",
            Verdict::Approved => "approved",
            Verdict::Blocked => "blocked",
            Verdict::Denied => "denied",
            Verdict::Asking => "asking",
        }
    }
}

/// A domain waiting for the user's answer.
#[derive(Clone, Debug)]
pub struct Question {
    pub host: String,
    pub since: Instant,
    /// The first request that asked, and the tab it came from (if any).
    pub url: String,
    pub tab: Option<u32>,
    pub requests: usize,
}

struct Waiting {
    question: Question,
    callbacks: Vec<(Callback, LogEntry)>,
}

#[derive(Default)]
struct Rules {
    allow: Vec<String>,
    deny: Vec<String>,
    /// This run's answers.
    approved: HashSet<String>,
    denied: HashSet<String>,
}

/// One request in the log (written as a JSON line).
#[derive(Clone, Debug)]
pub struct LogEntry {
    pub tab: Option<u32>,
    pub method: String,
    pub resource_type: &'static str,
    pub url: String,
    pub host: String,
}

pub struct Policy {
    options: PolicyOptions,
    rules: RwLock<Rules>,
    waiting: Mutex<BTreeMap<String, Waiting>>,
    /// Blocked or denied hosts with when it happened, for the agent's action results.
    refused: Mutex<Vec<(Instant, String, Verdict)>>,
    log: Option<Mutex<Sender<String>>>,
    /// Changes when the questions change.
    seq: AtomicU64,
}

impl Policy {
    /// Builds the policy, reading the rules file if one is given. `log` receives one JSON line per
    /// request.
    pub fn new(options: PolicyOptions, log: Option<Sender<String>>) -> Result<Self, String> {
        let mut rules = Rules {
            allow: options.allow.iter().map(|r| normalize(r)).collect(),
            deny: options.deny.iter().map(|r| normalize(r)).collect(),
            ..Default::default()
        };
        if let Some(file) = &options.file
            && file.exists()
        {
            let text = std::fs::read_to_string(file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
            let v: serde_json::Value =
                serde_json::from_str(&text).map_err(|e| format!("{} is not valid JSON: {e}", file.display()))?;
            for (key, list) in [("allow", &mut rules.allow), ("deny", &mut rules.deny)] {
                for r in v[key].as_array().into_iter().flatten().filter_map(|r| r.as_str()) {
                    list.push(normalize(r));
                }
            }
        }
        Ok(Policy {
            options,
            rules: RwLock::new(rules),
            waiting: Mutex::new(BTreeMap::new()),
            refused: Mutex::new(Vec::new()),
            log: log.map(Mutex::new),
            seq: AtomicU64::new(0),
        })
    }

    /// Whether any rule or approval applies; without, requests aren't checked (only logged).
    pub fn restricts(&self) -> bool {
        let r = self.rules.read().unwrap();
        self.options.approve_new || !r.allow.is_empty() || !r.deny.is_empty()
    }

    fn verdict(&self, host: &str) -> Verdict {
        let r = self.rules.read().unwrap();
        if r.deny.iter().any(|rule| covers(rule, host)) {
            Verdict::Blocked
        } else if r.allow.iter().any(|rule| covers(rule, host)) {
            Verdict::Allowed
        } else if r.approved.contains(host) {
            Verdict::Approved
        } else if r.denied.contains(host) {
            Verdict::Denied
        } else if self.options.approve_new {
            Verdict::Asking
        } else if r.allow.is_empty() {
            Verdict::Allowed
        } else {
            Verdict::Blocked
        }
    }

    /// Decides a request before it starts (IO thread). Returns what to tell CEF and the verdict;
    /// for `Asking` the request waits on `callback`.
    pub fn check(&self, entry: LogEntry, callback: Option<&Callback>) -> (ReturnValue, Verdict) {
        if entry.host.is_empty() {
            return (ReturnValue::CONTINUE, Verdict::Allowed);
        }
        match self.verdict(&entry.host) {
            v @ (Verdict::Allowed | Verdict::Approved) => (ReturnValue::CONTINUE, v),
            v @ (Verdict::Blocked | Verdict::Denied) => {
                self.refuse(&entry, v);
                (ReturnValue::CANCEL, v)
            }
            Verdict::Asking => {
                let Some(callback) = callback else {
                    self.refuse(&entry, Verdict::Denied);
                    return (ReturnValue::CANCEL, Verdict::Denied);
                };
                let mut waiting = self.waiting.lock().unwrap();
                let w = waiting.entry(entry.host.clone()).or_insert_with(|| {
                    self.seq.fetch_add(1, Ordering::Relaxed);
                    Waiting {
                        question: Question {
                            host: entry.host.clone(),
                            since: Instant::now(),
                            url: entry.url.clone(),
                            tab: entry.tab,
                            requests: 0,
                        },
                        callbacks: Vec::new(),
                    }
                });
                w.question.requests += 1;
                w.callbacks.push((callback.clone(), entry));
                (ReturnValue::CONTINUE_ASYNC, Verdict::Asking)
            }
        }
    }

    fn refuse(&self, entry: &LogEntry, verdict: Verdict) {
        let mut refused = self.refused.lock().unwrap();
        refused.push((Instant::now(), entry.host.clone(), verdict));
        if refused.len() > 1000 {
            refused.drain(..500);
        }
        drop(refused);
        self.write_log(entry, verdict, None);
    }

    /// The user's answer for `host` (main thread): waiting requests continue or are cancelled.
    /// `always` also writes the rule into the rules file.
    pub fn decide(&self, host: &str, allow: bool, always: bool) {
        {
            let mut r = self.rules.write().unwrap();
            if allow {
                r.approved.insert(host.to_string());
                if always {
                    r.allow.push(host.to_string());
                }
            } else {
                r.denied.insert(host.to_string());
                if always {
                    r.deny.push(host.to_string());
                }
            }
        }
        if always {
            self.save();
        }
        self.release(host, if allow { Verdict::Approved } else { Verdict::Denied });
    }

    /// Denies questions older than [`APPROVAL_TIMEOUT`] (for this run). Returns the hosts.
    pub fn expire(&self) -> Vec<String> {
        let old: Vec<String> = self
            .waiting
            .lock()
            .unwrap()
            .values()
            .filter(|w| w.question.since.elapsed() > APPROVAL_TIMEOUT)
            .map(|w| w.question.host.clone())
            .collect();
        for host in &old {
            self.rules.write().unwrap().denied.insert(host.clone());
            self.release(host, Verdict::Denied);
        }
        old
    }

    fn release(&self, host: &str, verdict: Verdict) {
        let Some(w) = self.waiting.lock().unwrap().remove(host) else { return };
        self.seq.fetch_add(1, Ordering::Relaxed);
        for (callback, entry) in w.callbacks {
            if verdict == Verdict::Approved {
                // Logged again when it completes, with its status.
                callback.cont();
            } else {
                self.refuse(&entry, verdict);
                callback.cancel();
            }
        }
    }

    /// The domains waiting for the user, oldest first.
    pub fn questions(&self) -> Vec<Question> {
        let mut q: Vec<Question> = self.waiting.lock().unwrap().values().map(|w| w.question.clone()).collect();
        q.sort_by_key(|q| q.since);
        q
    }

    pub fn seq(&self) -> u64 {
        self.seq.load(Ordering::Relaxed)
    }

    /// Hosts refused since `since`, with how many requests and why.
    pub fn refused_since(&self, since: Instant) -> Vec<(String, Verdict, usize)> {
        let mut out: Vec<(String, Verdict, usize)> = Vec::new();
        for (at, host, verdict) in self.refused.lock().unwrap().iter() {
            if *at < since {
                continue;
            }
            match out.iter_mut().find(|(h, v, _)| h == host && v == verdict) {
                Some(e) => e.2 += 1,
                None => out.push((host.clone(), *verdict, 1)),
            }
        }
        out
    }

    /// Logs a finished request (or a refused one when `status` is `None`).
    pub fn write_log(&self, entry: &LogEntry, verdict: Verdict, status: Option<(i32, &str, i64)>) {
        let Some(log) = &self.log else { return };
        let t = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        let mut line = json!({
            "t": t, "tab": entry.tab, "method": entry.method, "type": entry.resource_type,
            "host": entry.host, "url": entry.url, "verdict": verdict.as_str(),
        });
        if let Some((status, outcome, bytes)) = status {
            line["status"] = json!(status);
            line["outcome"] = json!(outcome);
            line["bytes"] = json!(bytes);
        }
        let _ = log.lock().unwrap().send(line.to_string());
    }

    fn save(&self) {
        let Some(file) = &self.options.file else { return };
        let r = self.rules.read().unwrap();
        let text = serde_json::to_string_pretty(&json!({ "allow": r.allow, "deny": r.deny })).unwrap_or_default();
        if let Err(e) = std::fs::write(file, text + "\n") {
            eprintln!("cannot write {}: {e}", file.display());
        }
    }

    pub fn file(&self) -> Option<&Path> {
        self.options.file.as_deref()
    }
}

/// The host of an http(s) or ws(s) URL, lower case, without port and user info; empty for other
/// schemes (data:, blob:, about:, chrome:, ...), which are never checked.
pub fn host_of(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else { return String::new() };
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https" | "ws" | "wss") {
        return String::new();
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or("");
    let host = if let Some(v6) = host_port.strip_prefix('[') {
        v6.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    host.trim_end_matches('.').to_ascii_lowercase()
}

/// `*.example.com`, `.example.com` and `Example.COM` all mean `example.com` (and its subdomains).
fn normalize(rule: &str) -> String {
    rule.trim().trim_start_matches("*.").trim_start_matches('.').to_ascii_lowercase()
}

fn covers(rule: &str, host: &str) -> bool {
    rule == "*" || host == rule || host.strip_suffix(rule).is_some_and(|prefix| prefix.ends_with('.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(url: &str) -> LogEntry {
        LogEntry { tab: Some(1), method: "GET".into(), resource_type: "script", url: url.into(), host: host_of(url) }
    }

    fn policy(allow: &[&str], deny: &[&str], approve_new: bool) -> Policy {
        let options = PolicyOptions {
            allow: allow.iter().map(|s| s.to_string()).collect(),
            deny: deny.iter().map(|s| s.to_string()).collect(),
            approve_new,
            file: None,
        };
        Policy::new(options, None).unwrap()
    }

    #[test]
    fn hosts() {
        assert_eq!(host_of("https://User:pw@WWW.Example.com:8443/a?b#c"), "www.example.com");
        assert_eq!(host_of("http://[::1]:8080/"), "::1");
        assert_eq!(host_of("wss://live.example.com."), "live.example.com");
        assert_eq!(host_of("data:text/plain,hi"), "");
        assert_eq!(host_of("blob:https://example.com/x"), "");
    }

    #[test]
    fn rules_cover_subdomains() {
        assert!(covers("example.com", "example.com"));
        assert!(covers("example.com", "api.example.com"));
        assert!(!covers("example.com", "badexample.com"));
        assert_eq!(normalize("*.Example.com"), "example.com");
    }

    #[test]
    fn deny_wins_then_allow_then_default() {
        let p = policy(&["example.com"], &["ads.example.com"], false);
        assert_eq!(p.check(entry("https://ads.example.com/x"), None).1, Verdict::Blocked);
        assert_eq!(p.check(entry("https://www.example.com/"), None).1, Verdict::Allowed);
        // An allow list blocks the rest.
        assert_eq!(p.check(entry("https://other.org/"), None).1, Verdict::Blocked);
        // No rules: everything goes.
        assert_eq!(policy(&[], &[], false).check(entry("https://other.org/"), None).1, Verdict::Allowed);
        assert!(!policy(&[], &[], false).restricts());
    }

    #[test]
    fn asking_without_a_callback_denies_and_answers_stick() {
        let p = policy(&["example.com"], &[], true);
        assert_eq!(p.check(entry("https://example.com/"), None).1, Verdict::Allowed);
        assert_eq!(p.check(entry("https://new.org/"), None).1, Verdict::Denied);
        p.decide("new.org", true, false);
        assert_eq!(p.check(entry("https://new.org/x"), None).1, Verdict::Approved);
        let refused = p.refused_since(Instant::now() - Duration::from_secs(5));
        assert_eq!(refused, vec![("new.org".to_string(), Verdict::Denied, 1)]);
    }
}
