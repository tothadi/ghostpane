#!/usr/bin/env python3
"""Virtual authenticator test: passkey sign-up and sign-in on a local page, without a person.

Usage (from the repo root):
    python3 bench/local/authenticator.py [path/to/ghostpane]

Serves a page with "Register" and "Sign in" buttons (the page's own WebAuthn calls; it checks each sign-in's
signature against the public key from the registration with WebCrypto, like a server would), starts
`ghostpane serve` and checks over MCP:
  - `authenticator` turns it on for a profile before any tab: the page sees it from its first script on;
  - a click on "Register" creates a passkey and a click on "Sign in" uses it, with a valid signature; the next
    tool result reports both ("passkey created", "passkey used");
  - `passkeys` lists it (site, user, sign count), never its private key;
  - a second tab of the profile has the passkey too, and the sign count goes up across both tabs (servers reject
    one that doesn't);
  - `user_verified: false` makes the sign-in fail, `fail: "signature"` makes its signature invalid;
  - turned off and on again, the profile keeps its passkeys; `passkeys` with `remove` deletes them.

The page must be on `localhost`: an IP address is no valid WebAuthn relying party.
"""

import os
import re
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "perf"))
from soak import Server, Session  # noqa: E402

BINARY = sys.argv[1] if len(sys.argv) > 1 else "target/bundle/GhostPane.app/Contents/MacOS/ghostpane"

PAGE = """<!doctype html><title>Passkeys</title>
<p id="platform">checking</p>
<button onclick="register()">Register</button> <button onclick="signIn()">Sign in</button>
<p id="out">ready</p>
<script>
// Whether a user-verifying platform authenticator is there, from the page's first script on.
PublicKeyCredential.isUserVerifyingPlatformAuthenticatorAvailable().then(v => platform.textContent = 'platform ' + v);
const b64u = b => btoa(String.fromCharCode(...new Uint8Array(b))).replace(/\\+/g, '-').replace(/\\//g, '_').replace(/=+$/, '');
const unb64u = s => Uint8Array.from(atob(s.replace(/-/g, '+').replace(/_/g, '/')), c => c.charCodeAt(0));
// WebAuthn signs ECDSA in DER, WebCrypto verifies r || s.
function derToRaw(d) {
  const raw = new Uint8Array(64);
  let i = 2;
  for (let k = 0; k < 2; k++) {
    if (d[i++] !== 2) throw new Error('not DER');
    const len = d[i++];
    let v = d.slice(i, i + len);
    i += len;
    while (v.length > 32 && v[0] === 0) v = v.slice(1);
    raw.set(v, k * 32 + 32 - v.length);
  }
  return raw;
}
async function register() {
  try {
    const c = await navigator.credentials.create({ publicKey: {
      challenge: crypto.getRandomValues(new Uint8Array(32)),
      rp: { name: 'Test', id: location.hostname },
      user: { id: new Uint8Array([1, 2, 3, 4]), name: 'anna@example.test', displayName: 'Anna' },
      pubKeyCredParams: [{ type: 'public-key', alg: -7 }],
      authenticatorSelection: { residentKey: 'required', userVerification: 'required' },
      timeout: 10000 } });
    localStorage.publicKey = b64u(c.response.getPublicKey());
    out.textContent = 'created ' + c.id;
  } catch (e) { out.textContent = 'error ' + e.name; }
}
async function signIn() {
  try {
    const c = await navigator.credentials.get({ publicKey: {
      challenge: crypto.getRandomValues(new Uint8Array(32)), rpId: location.hostname,
      userVerification: 'required', timeout: 10000 } });
    const r = c.response, ad = new Uint8Array(r.authenticatorData);
    const count = new DataView(ad.buffer).getUint32(33);
    const key = await crypto.subtle.importKey('spki', unb64u(localStorage.publicKey),
      { name: 'ECDSA', namedCurve: 'P-256' }, false, ['verify']);
    const signed = new Uint8Array(ad.length + 32);
    signed.set(ad);
    signed.set(new Uint8Array(await crypto.subtle.digest('SHA-256', r.clientDataJSON)), ad.length);
    let valid = false;
    try {
      valid = await crypto.subtle.verify({ name: 'ECDSA', hash: 'SHA-256' }, key, derToRaw(new Uint8Array(r.signature)), signed);
    } catch (e) {}
    out.textContent = 'signed in count ' + count + ' signature ' + (valid ? 'valid' : 'invalid');
  } catch (e) { out.textContent = 'error ' + e.name; }
}
</script>"""


def serve() -> int:
    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            body = PAGE.encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *args):
            pass

    httpd = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=httpd.serve_forever, daemon=True).start()
    return httpd.server_address[1]


def ok(result):
    failed, text = result
    assert not failed, text
    return text


port = serve()
url = f"http://localhost:{port}/"
server = Server(BINARY, [], tempfile.mkdtemp(prefix="ghostpane-authenticator-"))
try:
    s = Session(server)
    on = ok(s.tool("authenticator", profile="passkeys", reason="Passkeys without a person"))
    assert "virtual authenticator of profile passkeys: on (internal, discoverable passkeys, user verification passes)" in on, on
    assert "no passkeys" in on, on

    tab = int(ok(s.tool("open", url=url, profile="passkeys")).split()[1])
    # The page loaded only once the authenticator was there: its first script saw it.
    ok(s.tool("wait_for", tab=tab, text="platform true", timeout_ms=5000))

    def click(tab, name, expect):
        snap = ok(s.tool("snapshot", tab=tab))
        ref = re.search(rf'button "{name}" \[ref=(e\d+)\]', snap).group(1)
        clicked = ok(s.tool("click", tab=tab, ref=ref, reason=name))
        found = ok(s.tool("wait_for", tab=tab, text=expect, timeout_ms=10000))
        return clicked + found, ok(s.tool("eval", tab=tab, expression="document.querySelector('#out').textContent"))

    # The passkey is created a moment after the click: the click's result or the next one reports it.
    results, out = click(tab, "Register", "created ")
    assert "passkey created: localhost, user anna@example.test" in results, results
    def signed_in(out):
        m = re.search(r"signed in count (\d+) signature valid", out)
        assert m, out
        return int(m.group(1))

    # Chromium's virtual authenticator counts the registration too: the first sign-in's count is above 1.
    results, out = click(tab, "Sign in", "signed in")
    first = signed_in(out)
    assert f"passkey used: localhost, user anna@example.test (sign count {first})" in results, results

    listed = ok(s.tool("passkeys", tab=tab))
    assert re.search(rf'localhost user "anna@example.test" \("Anna"\) sign count {first} id [A-Za-z0-9_-]+', listed), listed
    assert "privateKey" not in listed and "private" not in listed.lower(), listed
    print("passkey listed:", re.search(r"localhost user .*", listed).group(0))

    # A second tab of the profile has it too; the sign count goes up across the tabs.
    tab2 = int(ok(s.tool("open", url=url, profile="passkeys")).split()[1])
    _, out = click(tab2, "Sign in", "signed in")
    second = signed_in(out)
    _, out = click(tab, "Sign in", "signed in")
    third = signed_in(out)
    assert first < second < third, (first, second, third)
    print(f"sign count across tabs: {first}, {second}, {third}")

    # The user fails verification; then the authenticator signs wrongly.
    ok(s.tool("authenticator", tab=tab, user_verified=False))
    _, out = click(tab, "Sign in", "error")
    assert "error NotAllowedError" in out, out
    set_bad = ok(s.tool("authenticator", tab=tab, fail="signature"))
    assert "answers with a bad signature" in set_bad, set_bad
    _, out = click(tab2, "Sign in", "signed in")
    assert "signature invalid" in out, out
    ok(s.tool("authenticator", tab=tab))
    _, out = click(tab2, "Sign in", "signed in")
    assert "signature valid" in out, out
    print("failed verification and a bad signature: as asked")

    # Off and on again: the passkey stays with the profile.
    off = ok(s.tool("authenticator", tab=tab, enabled=False))
    assert "profile passkeys: off" in off and "sign count" in off, off
    on = ok(s.tool("authenticator", tab=tab))
    assert "tab %d ready" % tab in on and "tab %d ready" % tab2 in on, on
    _, out = click(tab, "Sign in", "signed in")
    assert "signature valid" in out, out

    removed = ok(s.tool("passkeys", tab=tab, remove="all", rp="localhost"))
    assert "removed 1 passkey(s)" in removed and "no passkeys" in removed, removed
    _, out = click(tab2, "Sign in", "error")
    assert "error NotAllowedError" in out, out
    print("removed: the page finds no passkey")
    s.end()
    print("authenticator: ok")
finally:
    server.stop()
