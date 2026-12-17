//! Virtual WebAuthn authenticator per profile, for testing passkey flows (registration, sign-in, a second factor).
//!
//! Chromium's virtual authenticator (the DevTools `WebAuthn` domain, called in-process) belongs to one tab and
//! forgets its credentials when the tab closes. GhostPane keeps them per profile instead, for the life of the
//! process: once the agent turns the authenticator on for a profile, every open and every new tab of it gets one
//! with the profile's credentials, and a credential a page creates in one tab is added to the others. A new tab of
//! such a profile starts on an empty page and loads its URL once its authenticator is ready: a WebAuthn request
//! made before that would hang (Chromium has no window to show its own passkey dialog in).
//!
//! The page can tell that an authenticator is present (`isUserVerifyingPlatformAuthenticatorAvailable()` is true
//! with an internal one), so it stays off until the agent asks for it. Private keys stay in memory, never on disk
//! and never in a tool result.

use crate::ops::{Next, OpOutput};
use crate::{Runtime, SessionId, TabId};
use ghostpane_engine::cef::{CefString, ImplBrowser, ImplFrame};
use serde_json::{Value, json};
use std::collections::VecDeque;

/// Credentials kept per profile; above it the oldest go.
pub const MAX_CREDENTIALS: usize = 100;
/// What each tab keeps of its authenticator's activity until a tool result reports it.
const MAX_EVENTS: usize = 20;

/// How the virtual authenticator behaves. Changing the transport, resident keys or user verification support
/// replaces the authenticators of the profile's tabs (their credentials carry over).
#[derive(Clone, Debug, PartialEq)]
pub struct AuthenticatorOptions {
    /// `internal` (a platform authenticator like Touch ID), `usb`, `nfc`, `ble` or `hybrid` (a phone).
    pub transport: String,
    /// Can store discoverable credentials (passkeys for sign-in without a user name).
    pub resident_key: bool,
    /// Supports user verification (a fingerprint or PIN).
    pub user_verification: bool,
    /// The user passes verification; false makes requests that require it fail.
    pub user_verified: bool,
    /// The user confirms presence (touches the key) on their own; false leaves requests waiting until they
    /// time out.
    pub presence: bool,
    /// Responses that are wrong on purpose, to test the server: `signature` (a bad signature), `user_verification`
    /// (the UV flag unset), `user_presence` (the UP flag unset).
    pub fail: Option<String>,
}

impl Default for AuthenticatorOptions {
    fn default() -> Self {
        AuthenticatorOptions {
            transport: "internal".into(),
            resident_key: true,
            user_verification: true,
            user_verified: true,
            presence: true,
            fail: None,
        }
    }
}

impl AuthenticatorOptions {
    pub fn validate(&self) -> Result<(), String> {
        if !["internal", "usb", "nfc", "ble", "hybrid"].contains(&self.transport.as_str()) {
            return Err(format!("unknown transport {:?} (internal, usb, nfc, ble, hybrid)", self.transport));
        }
        if let Some(f) = &self.fail
            && !["signature", "user_verification", "user_presence"].contains(&f.as_str())
        {
            return Err(format!("unknown failure {f:?} (signature, user_verification, user_presence)"));
        }
        Ok(())
    }

    pub fn to_json(&self) -> Value {
        json!({
            "transport": self.transport,
            "resident_key": self.resident_key,
            "user_verification": self.user_verification,
            "user_verified": self.user_verified,
            "presence": self.presence,
            "fail": self.fail,
        })
    }

    fn virtual_options(&self) -> Value {
        json!({
            "protocol": "ctap2",
            "ctap2Version": "ctap2_1",
            "transport": if self.transport == "hybrid" { "cable" } else { self.transport.as_str() },
            "hasResidentKey": self.resident_key,
            "hasUserVerification": self.user_verification,
            "isUserVerified": self.user_verified,
            "automaticPresenceSimulation": self.presence,
        })
    }

    fn override_bits(&self) -> Value {
        let f = self.fail.as_deref();
        json!({
            "isBogusSignature": f == Some("signature"),
            "isBadUV": f == Some("user_verification"),
            "isBadUP": f == Some("user_presence"),
        })
    }
}

/// A profile's authenticator: its options (`None` while turned off) and credentials.
#[derive(Default)]
pub(crate) struct ProfileAuthenticator {
    options: Option<AuthenticatorOptions>,
    /// DevTools `WebAuthn.Credential` objects (with their private keys), oldest first.
    credentials: Vec<Value>,
}

/// A tab's virtual authenticator.
#[derive(Default)]
pub(crate) struct TabAuthenticator {
    /// Chromium's id for it, once added.
    id: Option<String>,
    /// Counts setups: a setup that a newer one replaced removes what it added and stops.
    generation: u64,
    ready: bool,
    error: Option<String>,
    /// The URL a new tab loads once its authenticator is ready.
    pending_url: Option<String>,
    /// What it did that no tool result reported yet, newest last.
    events: VecDeque<String>,
    /// Credentials GhostPane is replacing (to update their sign count): their removal is not the page's.
    replacing: Vec<String>,
}

/// A credential as the agent sees it: no private key.
#[derive(Clone, Debug)]
pub struct CredentialInfo {
    pub id: String,
    pub rp: String,
    pub user: String,
    pub display_name: String,
    pub sign_count: u64,
    pub discoverable: bool,
}

fn info(c: &Value) -> CredentialInfo {
    CredentialInfo {
        id: url_safe(c["credentialId"].as_str().unwrap_or("")),
        rp: c["rpId"].as_str().unwrap_or("").into(),
        user: c["userName"].as_str().unwrap_or("").into(),
        display_name: c["userDisplayName"].as_str().unwrap_or("").into(),
        sign_count: c["signCount"].as_u64().unwrap_or(0),
        discoverable: c["isResidentCredential"].as_bool().unwrap_or(false),
    }
}

/// DevTools gives credential ids in standard base64; pages and servers use base64url without padding.
fn url_safe(id: &str) -> String {
    id.trim_end_matches('=').replace('+', "-").replace('/', "_")
}

fn same_id(c: &Value, id: &str) -> bool {
    c["credentialId"].as_str().is_some_and(|own| url_safe(own) == url_safe(id))
}

/// Who the credential belongs to, for the action log.
fn describe(c: &Value) -> String {
    let user = c["userName"].as_str().filter(|u| !u.is_empty()).unwrap_or("(no user name)");
    format!("{}, user {user}", c["rpId"].as_str().unwrap_or("?"))
}

/// The profile's state for the agent.
#[derive(Clone, Debug)]
pub struct AuthenticatorState {
    pub profile: String,
    pub options: Option<AuthenticatorOptions>,
    pub credentials: Vec<CredentialInfo>,
    /// The profile's open tabs: id, whether its authenticator is ready, and the error of its setup.
    pub tabs: Vec<(TabId, bool, Option<String>)>,
}

impl CredentialInfo {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "rp": self.rp,
            "user": self.user,
            "display_name": self.display_name,
            "sign_count": self.sign_count,
            "discoverable": self.discoverable,
        })
    }
}

impl AuthenticatorState {
    pub fn to_json(&self) -> Value {
        json!({
            "profile": self.profile,
            "options": self.options.as_ref().map(AuthenticatorOptions::to_json),
            "credentials": self.credentials.iter().map(CredentialInfo::to_json).collect::<Vec<_>>(),
            "tabs": self.tabs.iter().map(|(tab, ready, error)| json!({ "tab": tab, "ready": ready, "error": error })).collect::<Vec<_>>(),
        })
    }
}

impl Runtime {
    fn profile_of(&self, session: SessionId) -> Option<String> {
        self.sessions.get(&session).map(|s| s.profile.clone())
    }

    fn tabs_of_profile(&self, profile: &str) -> Vec<TabId> {
        self.tabs()
            .filter(|t| self.sessions.get(&t.session).is_some_and(|s| s.profile == profile))
            .map(|t| t.id)
            .collect()
    }

    /// Turns the profile's authenticator on with `options` (again, to change them) or off (`None`; its
    /// credentials are kept for when it comes back). Sets up every open tab of the profile; new tabs get it
    /// when they open. [`Runtime::authenticator_state`] tells when the tabs are ready.
    pub fn set_authenticator(&mut self, profile: &str, options: Option<AuthenticatorOptions>) -> Result<(), String> {
        if let Some(o) = &options {
            o.validate()?;
        }
        self.authenticators.entry(profile.to_string()).or_default().options = options.clone();
        for tab in self.tabs_of_profile(profile) {
            match &options {
                Some(_) => self.setup_authenticator(tab),
                None => self.remove_authenticator(tab),
            }
        }
        Ok(())
    }

    pub fn authenticator_state(&self, profile: &str) -> AuthenticatorState {
        let a = self.authenticators.get(profile);
        AuthenticatorState {
            profile: profile.to_string(),
            options: a.and_then(|a| a.options.clone()),
            credentials: a.map(|a| a.credentials.iter().map(info).collect()).unwrap_or_default(),
            tabs: self
                .tabs_of_profile(profile)
                .into_iter()
                .filter_map(|id| {
                    let auth = self.tabs.get(&id)?.authenticator.as_ref()?;
                    Some((id, auth.ready, auth.error.clone()))
                })
                .collect(),
        }
    }

    /// Removes one credential of the profile (`id`), those of a relying party (`rp`), or all, from GhostPane and
    /// from the profile's tabs. Returns how many went.
    pub fn remove_credentials(&mut self, profile: &str, id: Option<&str>, rp: Option<&str>) -> usize {
        let Some(a) = self.authenticators.get_mut(profile) else { return 0 };
        let (gone, kept): (Vec<Value>, Vec<Value>) = a.credentials.drain(..).partition(|c| {
            id.is_none_or(|id| same_id(c, id)) && rp.is_none_or(|rp| c["rpId"].as_str() == Some(rp))
        });
        a.credentials = kept;
        for c in &gone {
            let cid = c["credentialId"].as_str().unwrap_or("").to_string();
            for tab in self.tabs_of_profile(profile) {
                self.tab_call(tab, |aid| ("WebAuthn.removeCredential", json!({ "authenticatorId": aid, "credentialId": cid })));
            }
        }
        gone.len()
    }

    /// What the tab's authenticator did since the last call (newest last): a passkey is created or used a moment
    /// after the click that asked for it, so the next tool result reports it.
    pub fn take_authenticator_events(&mut self, tab: TabId) -> Vec<String> {
        self.tabs
            .get_mut(&tab)
            .and_then(|t| t.authenticator.as_mut())
            .map(|a| a.events.drain(..).collect())
            .unwrap_or_default()
    }

    /// The URL a new tab should open with: empty while its authenticator has to be set up first (the URL loads
    /// once it is ready).
    pub(crate) fn initial_url(&self, session: SessionId, url: &str) -> (String, bool) {
        let on = self
            .profile_of(session)
            .and_then(|p| self.authenticators.get(&p))
            .is_some_and(|a| a.options.is_some());
        if on { (String::new(), true) } else { (url.to_string(), false) }
    }

    /// Sets up a tab opened with [`Runtime::initial_url`]'s empty URL, then loads `url`.
    pub(crate) fn setup_new_tab(&mut self, tab: TabId, url: &str) {
        if let Some(t) = self.tabs.get_mut(&tab) {
            t.authenticator.get_or_insert_with(Default::default).pending_url = Some(url.to_string());
        }
        self.setup_authenticator(tab);
    }

    /// Gives the tab a fresh virtual authenticator with the profile's options and credentials, replacing the one
    /// it has.
    fn setup_authenticator(&mut self, tab: TabId) {
        let Some(t) = self.tabs.get_mut(&tab) else { return };
        let auth = t.authenticator.get_or_insert_with(Default::default);
        auth.generation += 1;
        auth.ready = false;
        auth.error = None;
        let generation = auth.generation;
        let first = match auth.id.take() {
            Some(old) => Next::Call(
                "WebAuthn.removeVirtualAuthenticator",
                json!({ "authenticatorId": old }),
                Box::new(move |rt, tab, _| add_authenticator(rt, tab, generation)),
            ),
            None => Next::Call(
                "WebAuthn.enable",
                json!({ "enableUI": false }),
                Box::new(move |rt, tab, r| match r {
                    Ok(_) => add_authenticator(rt, tab, generation),
                    Err(e) => rt.setup_failed(tab, generation, format!("WebAuthn.enable: {e}")),
                }),
            ),
        };
        self.start_internal(tab, first);
    }

    /// Takes the tab's authenticator away (the profile's was turned off).
    fn remove_authenticator(&mut self, tab: TabId) {
        let Some(t) = self.tabs.get_mut(&tab) else { return };
        if let Some(auth) = t.authenticator.take() {
            // A new tab still waiting for its authenticator opens its page now.
            if let Some(url) = auth.pending_url
                && let Some(frame) = t.browser.main_frame()
            {
                t.page.nav_pending.set(true);
                frame.load_url(Some(&CefString::from(url.as_str())));
            }
            // Disabling the domain removes the tab's virtual authenticators.
            self.start_internal(tab, Next::Call("WebAuthn.disable", json!({}), Box::new(|_, _, _| Next::Done(Ok(OpOutput::Value(Value::Null))))));
        }
    }

    fn is_current(&self, tab: TabId, generation: u64) -> bool {
        self.tabs
            .get(&tab)
            .and_then(|t| t.authenticator.as_ref())
            .is_some_and(|a| a.generation == generation)
    }

    fn setup_failed(&mut self, tab: TabId, generation: u64, error: String) -> Next {
        eprintln!("tab {tab}: virtual authenticator: {error}");
        if self.is_current(tab, generation) {
            if let Some(a) = self.tabs.get_mut(&tab).and_then(|t| t.authenticator.as_mut()) {
                a.error = Some(error.clone());
            }
            self.setup_done(tab);
        }
        Next::Done(Err(error))
    }

    /// The tab's setup ended: it is ready, and a new tab loads its URL (also after a failed setup: the page
    /// still opens).
    fn setup_done(&mut self, tab: TabId) {
        let Some(a) = self.tabs.get_mut(&tab).and_then(|t| t.authenticator.as_mut()) else { return };
        a.ready = true;
        if let Some(url) = a.pending_url.take()
            && let Ok(t) = self.tab(tab)
            && let Some(frame) = t.browser.main_frame()
        {
            t.page.nav_pending.set(true);
            frame.load_url(Some(&CefString::from(url.as_str())));
        }
    }

    /// A call on the tab's authenticator, if it has one, as an operation nobody waits for.
    fn tab_call(&mut self, tab: TabId, call: impl FnOnce(&str) -> (&'static str, Value)) {
        let Some(id) = self.tabs.get(&tab).and_then(|t| t.authenticator.as_ref()).and_then(|a| a.id.clone()) else {
            return;
        };
        let (method, params) = call(&id);
        self.start_internal(tab, Next::Call(method, params, Box::new(|_, _, r| Next::Done(r.map(OpOutput::Value)))));
    }

    fn log_event(&mut self, tab: TabId, text: String) {
        if let Some(a) = self.tabs.get_mut(&tab).and_then(|t| t.authenticator.as_mut()) {
            a.events.push_back(text);
            while a.events.len() > MAX_EVENTS {
                a.events.pop_front();
            }
        }
    }

    /// A `WebAuthn.*` event of the tab's authenticator: keeps the profile's credentials and the other tabs' copies
    /// up to date. Adding a credential to another tab may report it again; an unchanged credential is ignored, so
    /// that ends there.
    pub(crate) fn on_webauthn_event(&mut self, tab: TabId, method: &str, params: &[u8]) {
        let params: Value = serde_json::from_slice(params).unwrap_or(Value::Null);
        let Some(t) = self.tabs.get(&tab) else { return };
        let own = t.authenticator.as_ref().and_then(|a| a.id.as_deref());
        if own.is_none() || params["authenticatorId"].as_str() != own {
            return;
        }
        let Some(profile) = self.profile_of(t.session) else { return };
        let credential = &params["credential"];
        match method {
            "WebAuthn.credentialAdded" | "WebAuthn.credentialAsserted" | "WebAuthn.credentialUpdated" => {
                let Some(id) = credential["credentialId"].as_str() else { return };
                let a = self.authenticators.entry(profile.clone()).or_default();
                let known = a.credentials.iter().position(|c| same_id(c, id));
                if known.is_some_and(|i| a.credentials[i] == *credential) {
                    return;
                }
                let text = match method {
                    "WebAuthn.credentialAdded" => format!("passkey created: {}", describe(credential)),
                    "WebAuthn.credentialAsserted" => format!(
                        "passkey used: {} (sign count {})",
                        describe(credential),
                        credential["signCount"].as_u64().unwrap_or(0)
                    ),
                    _ => format!("passkey updated by the page: {}", describe(credential)),
                };
                match known {
                    Some(i) => a.credentials[i] = credential.clone(),
                    None => {
                        a.credentials.push(credential.clone());
                        if a.credentials.len() > MAX_CREDENTIALS {
                            let old = a.credentials.remove(0);
                            eprintln!("profile {profile}: more than {MAX_CREDENTIALS} passkeys, forgot {}", describe(&old));
                        }
                    }
                }
                self.log_event(tab, text);
                // The other tabs get the new state (a sign count that went up must go up everywhere: servers
                // reject one that didn't).
                for other in self.tabs_of_profile(&profile).into_iter().filter(|o| *o != tab) {
                    let (c, cid) = (credential.clone(), id.to_string());
                    let replace = known.is_some();
                    let Some(aid) = self.tabs.get(&other).and_then(|t| t.authenticator.as_ref()).and_then(|a| a.id.clone())
                    else {
                        continue;
                    };
                    let add = move |aid: String| -> Next {
                        Next::Call(
                            "WebAuthn.addCredential",
                            json!({ "authenticatorId": aid, "credential": c }),
                            Box::new(|_, _, r| Next::Done(r.map(OpOutput::Value))),
                        )
                    };
                    let first = if replace {
                        if let Some(a) = self.tabs.get_mut(&other).and_then(|t| t.authenticator.as_mut()) {
                            a.replacing.push(url_safe(&cid));
                            if a.replacing.len() > MAX_CREDENTIALS {
                                a.replacing.remove(0);
                            }
                        }
                        let aid2 = aid.clone();
                        Next::Call(
                            "WebAuthn.removeCredential",
                            json!({ "authenticatorId": aid, "credentialId": cid }),
                            Box::new(move |_, _, _| add(aid2)),
                        )
                    } else {
                        add(aid)
                    };
                    self.start_internal(other, first);
                }
            }
            "WebAuthn.credentialDeleted" => {
                let Some(id) = params["credentialId"].as_str() else { return };
                if let Some(a) = self.tabs.get_mut(&tab).and_then(|t| t.authenticator.as_mut())
                    && let Some(i) = a.replacing.iter().position(|r| *r == url_safe(id))
                {
                    a.replacing.remove(i);
                    return;
                }
                let removed = self
                    .authenticators
                    .get(&profile)
                    .and_then(|a| a.credentials.iter().find(|c| same_id(c, id)))
                    .map(describe);
                if let Some(who) = removed {
                    self.log_event(tab, format!("passkey removed by the page: {who}"));
                    self.remove_credentials(&profile, Some(id), None);
                }
            }
            _ => {}
        }
    }
}

/// Adds the tab's virtual authenticator, then the profile's credentials and failure settings.
fn add_authenticator(rt: &Runtime, tab: TabId, generation: u64) -> Next {
    let options = rt.options_of(tab).unwrap_or_default();
    Next::Call(
        "WebAuthn.addVirtualAuthenticator",
        json!({ "options": options.virtual_options() }),
        Box::new(move |rt, tab, r| {
            let id = match r {
                Ok(v) => v["authenticatorId"].as_str().unwrap_or("").to_string(),
                Err(e) => return rt.setup_failed(tab, generation, format!("WebAuthn.addVirtualAuthenticator: {e}")),
            };
            if !rt.is_current(tab, generation) {
                // A newer setup took over: take this one away again.
                return Next::Call(
                    "WebAuthn.removeVirtualAuthenticator",
                    json!({ "authenticatorId": id }),
                    Box::new(|_, _, _| Next::Done(Err("replaced by a newer setup".into()))),
                );
            }
            if let Some(a) = rt.tabs.get_mut(&tab).and_then(|t| t.authenticator.as_mut()) {
                a.id = Some(id.clone());
            }
            let credentials = rt
                .tabs
                .get(&tab)
                .and_then(|t| rt.profile_of(t.session))
                .and_then(|p| rt.authenticators.get(&p))
                .map(|a| a.credentials.clone())
                .unwrap_or_default();
            add_credentials(rt, tab, generation, id, credentials.into())
        }),
    )
}

fn add_credentials(rt: &Runtime, tab: TabId, generation: u64, id: String, mut rest: VecDeque<Value>) -> Next {
    let Some(c) = rest.pop_front() else { return finish_setup(rt, tab, generation, id) };
    Next::Call(
        "WebAuthn.addCredential",
        json!({ "authenticatorId": id.clone(), "credential": c }),
        Box::new(move |rt, tab, r| {
            if let Err(e) = r {
                eprintln!("tab {tab}: cannot add a passkey to the virtual authenticator: {e}");
            }
            if !rt.is_current(tab, generation) {
                return Next::Done(Err("replaced by a newer setup".into()));
            }
            add_credentials(rt, tab, generation, id, rest)
        }),
    )
}

fn finish_setup(rt: &Runtime, tab: TabId, generation: u64, id: String) -> Next {
    let mut bits = rt.options_of(tab).unwrap_or_default().override_bits();
    bits["authenticatorId"] = json!(id);
    Next::Call(
        "WebAuthn.setResponseOverrideBits",
        bits,
        Box::new(move |rt, tab, r| {
            if let Err(e) = r {
                return rt.setup_failed(tab, generation, format!("WebAuthn.setResponseOverrideBits: {e}"));
            }
            if rt.is_current(tab, generation) {
                rt.setup_done(tab);
            }
            Next::Done(Ok(OpOutput::Value(Value::Null)))
        }),
    )
}

impl Runtime {
    fn options_of(&self, tab: TabId) -> Option<AuthenticatorOptions> {
        let t = self.tabs.get(&tab)?;
        self.authenticators.get(&self.profile_of(t.session)?)?.options.clone()
    }
}
