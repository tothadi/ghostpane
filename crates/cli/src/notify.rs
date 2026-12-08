//! Notifications to the user when the agent hands over (`handoff`) or a domain waits for approval
//! (`approval`): an HTTP POST with a JSON body to a webhook, so any service can receive them (Home
//! Assistant, ntfy, a Telegram bot, ...).

use ghostpane_core::TabId;
use serde_json::json;

pub struct Notifier {
    pub webhook: String,
    /// The request body with `{event}`, `{message}`, `{url}` and `{tab}` filled in (JSON-escaped).
    /// Default: `{"event": ..., "message": ..., "url": ..., "tab": ...}`.
    pub template: Option<String>,
    /// The viewer's address, for the link in the notification (no token: a device that opened the
    /// viewer once with the token keeps it in a cookie).
    pub link: String,
}

impl Notifier {
    /// Sends the notification from a thread of its own; failures are logged. `event` is `handoff`,
    /// `approval` or `memory` (the memory guard's warning and limit).
    pub fn send(&self, event: &str, message: &str, tab: Option<TabId>) {
        let body = match &self.template {
            Some(t) => fill(t, event, message, &self.link, tab),
            None => json!({ "event": event, "message": message, "url": self.link, "tab": tab }).to_string(),
        };
        let webhook = self.webhook.clone();
        std::thread::spawn(move || {
            let sent = ureq::post(&webhook).header("Content-Type", "application/json").send(body);
            if let Err(e) = sent {
                eprintln!("handoff notification to {} failed: {e}", host_of(&webhook));
            }
        });
    }
}

/// Fills the template's placeholders with JSON-escaped values (they sit inside JSON strings).
fn fill(template: &str, event: &str, message: &str, url: &str, tab: Option<TabId>) -> String {
    template
        .replace("{event}", &escaped(event))
        .replace("{message}", &escaped(message))
        .replace("{url}", &escaped(url))
        .replace("{tab}", &tab.map(|t| t.to_string()).unwrap_or_default())
}

fn escaped(s: &str) -> String {
    let quoted = serde_json::to_string(s).unwrap_or_default();
    quoted[1..quoted.len() - 1].to_string()
}

/// The webhook's host only: its path may hold a secret (Telegram's bot token).
fn host_of(url: &str) -> &str {
    url.split("://").nth(1).and_then(|rest| rest.split('/').next()).unwrap_or("the webhook")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_a_telegram_template() {
        let t = r#"{"chat_id": 42, "text": "GhostPane: {message}\n{url}"}"#;
        let body = fill(t, "handoff", "Solve the \"CAPTCHA\"", "http://h:7777/view", Some(3));
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["text"], "GhostPane: Solve the \"CAPTCHA\"\nhttp://h:7777/view");
    }

    #[test]
    fn hides_the_webhook_path() {
        assert_eq!(host_of("https://api.telegram.org/bot123:secret/sendMessage"), "api.telegram.org");
    }
}
