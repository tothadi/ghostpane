//! In-process DevTools protocol calls (`CefBrowserHost::SendDevToolsMessage`): no remote-debugging
//! port, nothing the page can see. Results come back as [`EngineEvent::DevToolsResult`] on the
//! owner's event channel.
//!
//! Events are passed on only for the `WebAuthn` domain (the virtual authenticator reports the credentials it
//! creates and uses); the runtime enables no other domain that sends events.
//!
//! Avoid methods with page-visible side effects, notably `Runtime.enable` (it changes how console
//! and stack traces behave, a known automation signal); page scripts run in isolated worlds created
//! with `Page.createIsolatedWorld` instead.

use crate::browser::{BrowserKey, EngineEvent, EventSender};
use cef::*;
use std::os::raw::c_int;

wrap_dev_tools_message_observer! {
    struct ResultObserver {
        key: BrowserKey,
        events: EventSender,
    }

    impl DevToolsMessageObserver {
        // The generated default (0, "not handled") matches CEF's, so method results and events are
        // still delivered to the callbacks below.

        fn on_dev_tools_event(&self, _browser: Option<&mut Browser>, method: Option<&CefString>, params: Option<&[u8]>) {
            let method = method.map(CefString::to_string).unwrap_or_default();
            if !method.starts_with("WebAuthn.") {
                return;
            }
            let _ = self.events.send(EngineEvent::DevToolsEvent {
                tab: self.key,
                method,
                params: params.map(<[u8]>::to_vec).unwrap_or_default(),
            });
        }

        fn on_dev_tools_method_result(
            &self,
            _browser: Option<&mut Browser>,
            message_id: c_int,
            success: c_int,
            result: Option<&[u8]>,
        ) {
            let _ = self.events.send(EngineEvent::DevToolsResult {
                tab: self.key,
                id: message_id,
                ok: success != 0,
                json: result.map(<[u8]>::to_vec).unwrap_or_default(),
            });
        }
    }
}

/// Starts delivering DevTools results of `host` to `events`; they stop when the returned
/// registration is dropped.
pub fn attach(host: &BrowserHost, key: BrowserKey, events: EventSender) -> Option<Registration> {
    let mut observer = ResultObserver::new(key, events);
    host.add_dev_tools_message_observer(Some(&mut observer))
}

/// Sends `{"id": id, "method": method, "params": params}`; `params_json` must be a JSON object.
/// Returns false if CEF refused the message.
pub fn send(host: &BrowserHost, id: i32, method: &str, params_json: &str) -> bool {
    let method = method.replace('\\', "\\\\").replace('"', "\\\"");
    let message = format!(r#"{{"id":{id},"method":"{method}","params":{params_json}}}"#);
    host.send_dev_tools_message(Some(message.as_bytes())) != 0
}
