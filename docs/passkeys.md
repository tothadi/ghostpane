# Passkeys (virtual authenticator)

The `authenticator` and `passkeys` tools. Test in `bench/local/authenticator.py`.

## How the authenticator works

Virtual authenticator (`authenticator`, `passkeys`; `crates/core/src/authenticator.rs`): Chromium's DevTools
`WebAuthn` domain, in-process, `enableUI: false`. Its authenticators belong to a tab; GhostPane keeps the
credentials per profile in `Runtime::authenticators` (in memory, at most 100 per profile, private keys never in a
tool result) and gives every tab of the profile one, also new ones: `open_tab` then creates the browser with an
empty URL and loads the page when the setup's last call returned (`TabAuthenticator::pending_url`). A WebAuthn
request without an authenticator hangs past its timeout (seen 50+ s with `timeout: 2000`, CEF 158) and blocks the
tab's later requests ("A request is already pending"): Chrome's request dialog has no window in OSR. The engine
passes on only `WebAuthn.*` DevTools events (`EngineEvent::DevToolsEvent`); `credentialAdded`, `credentialAsserted`
and `credentialUpdated` update the profile's copy and the other tabs'. A sign count only goes up through
`removeCredential` + `addCredential` (`addCredential` refuses an id it has); the removal's own `credentialDeleted`
is ignored (`TabAuthenticator::replacing`), and an unchanged credential ends the echo of `addCredential`. DevTools
gives credential ids in standard base64, pages in base64url. Setup chains run as internal operations
(`Runtime::start_internal`: their results are dropped, not reported) and carry a generation, so a newer setup
wins. The registration counts too: the first sign-in's sign count is 2. The relying party must be a domain:
`localhost` works, `127.0.0.1` doesn't. Events wait in the tab (at most 20) for the next tool result
(`PasskeyEvents`): the passkey is made a moment after the click that asked for it.
