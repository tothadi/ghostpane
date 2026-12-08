# Benchmark

Does GhostPane get through where Chrome does? Each run loads every site in [`sites.txt`](sites.txt) once per setup,
from a fresh profile, and screenshots the page 8 seconds after load. The screenshots are judged by eye.

```sh
bench/run.sh chrome RUN_DIR             # installed Google Chrome, visible window (baseline)
bench/run.sh chrome-headless RUN_DIR    # the same Chrome in headless mode, as agent tools use it
bench/run.sh ghostpane-hidden RUN_DIR   # ghostpane without a window
bench/run.sh ghostpane-shown RUN_DIR    # ghostpane with its window
swiftc -O -o RUN_DIR/contact bench/macos/contact.swift
RUN_DIR/contact RUN_DIR sheet.png chrome ghostpane-hidden ghostpane-shown -- tme amazon g2
```

Keep runs rare: every run hits each site once per setup, and a flagged IP spoils the next run. Other tools:
[`local/`](local/) is the offline smoke test, [`fingerprint/`](fingerprint/) compares fingerprints with Chrome,
[`perf/`](perf/) is the soak test (memory under steady load).

## Results

**2026-12-03**, macOS 27 on Apple M1, home connection in Hungary, Chrome 158.0.8127.89 and GhostPane on CEF 158.0.6
(same Chromium). Order: Chrome, GhostPane hidden, GhostPane shown, headless Chrome, a few minutes apart per site.
Headless Chrome runs in its one-shot `--screenshot` mode (no debugging port) with the regular Chrome user agent; its
8 second settle time is virtual time, which also speeds up the page's timers.

✅ page loaded (consent dialogs count as loaded) · ⚠️ challenge or soft block · ❌ blocked behind a human check

| Site | Protection | Chrome | Chrome headless | GhostPane hidden | GhostPane shown |
|---|---|---|---|---|---|
| tme.eu | Cloudflare | ⚠️ Turnstile checkbox | ⚠️ still verifying | ✅ | ⚠️ Turnstile checkbox (403) |
| manuals.plus | 403 to plain fetches | ✅ | ✅ | ✅ | ✅ |
| amazon.com | Amazon | ⚠️ "Continue shopping" button | ⚠️ "Continue shopping" button | ✅ | ✅ |
| allegro.pl | DataDome | ✅ | ✅ | ✅ | ✅ |
| ebay.com | Akamai | ✅ | ✅ | ✅ | ✅ |
| money.hu | 403 to plain fetches | ✅ | ✅ | ✅ | ✅ |
| sofascore.com | SPA | ✅ | ✅ | ✅ | ✅ |
| g2.com | DataDome | ✅ | ❌ blank page | ❌ slider (403) | ❌ slider (403) |
| leboncoin.fr | DataDome | ✅ | ✅ | ✅ | ✅ |
| zillow.com | HUMAN (PerimeterX) | ✅ | ✅ | ✅ | ✅ |
| nike.com | Akamai | ✅ | no screenshot within 90 s (see below) | ✅ | ✅ |
| deviceandbrowserinfo.com | bot test page | ✅ "You are human" | ✅ "You are human" | ✅ "You are human" | ✅ "You are human" |
| nowsecure.nl | Cloudflare test page | Turnstile widget shown to everyone, no verdict | same | same | same |
| fingerprint.com bot demo | test page | no verdict on the page | same | same | same |

Of the 12 sites with a verdict: Chrome 10, GhostPane hidden 11, GhostPane shown 10, headless Chrome 8 of 11 (nike.com
left out: virtual time doesn't advance while requests are pending, so a page that never goes quiet never gets its
screenshot; that is the measurement mode, not a block).

Reading it:

- One load per cell is a sample, not a rate. Cloudflare on tme.eu challenged Chrome and shown GhostPane but not
  hidden GhostPane, and Amazon challenged both Chromes but neither GhostPane; both look like per-visit decisions,
  not a fingerprint. Headless Chrome's blank g2.com page is counted as blocked, but its status is unknown (the
  screenshot mode doesn't report it).
- **g2.com is the one consistent gap**: DataDome let visible Chrome through and blocked GhostPane in both modes and
  headless Chrome. allegro.pl and leboncoin.fr, also DataDome, let everyone through, so g2 runs a stricter policy.
  Visible Chrome went first; every later setup may have inherited a flag on the IP from the first block.
- Headless Chrome with a fixed user agent did better than the 2026-11-10 test suggested (4 of the 6 original sites,
  the same as visible Chrome today). The difference between setups is smaller than one run can show.
- Hidden and shown behave the same; nothing here points at headless mode.
- Remaining known differences from Chrome (see `fingerprint/`): client-hint brands, proprietary codecs, camera and
  microphone permissions read `denied`, no HDR, and `speechSynthesis.getVoices()` lists every macOS voice (180 against
  Chrome's 19). The codecs build would close the first two.
- CEF 158.0.7 (Chromium 158.0.8127.108, 2026-12-08) against Chrome 158.0.8127.108: the same differences as on
  158.0.6; only the version numbers changed.
