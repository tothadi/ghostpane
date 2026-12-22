# Fingerprint

What pages can observe, how it compares with Chrome, and the two build variants. Measure with
`bench/fingerprint/run.py` (see [testing.md](testing.md)) before and after any change that touches what a page can see.

## Status

Measure against installed Chrome with `bench/fingerprint/run.py` before and after any change. Fixed: window
geometry, screen, languages, frame rate. Still open (2026-12-03): client-hint brands say only "Chromium" (Chrome
adds "Google Chrome"); no H.264/AAC/HEVC and no Widevine (prebuilt CEF); no HDR/P3 media queries; speech synthesis
lists every macOS voice (180) where Chrome lists 19 (seen 2026-12-08, same on CEF 158.0.6 and 158.0.7).

## Window and screen geometry

OSR geometry: without `root_screen_rect` CEF reports `outerWidth/Height` equal to the viewport at (0,0), a classic
headless signal. `display.rs` reports the real main screen and a virtual Chrome window around the viewport (87 px
toolbar). `CefScreenInfo` has no color space, so report depth 24: Chrome pairs depth 30 only with HDR.

## Locale and frame rate

Locale: CEF defaults to en-US; `Settings.locale` and `accept_language_list` come from the macOS language list,
expanded like Chrome (`hu-HU, en-US` → `hu-HU,hu,en-US,en`). `windowless_frame_rate` is 60 (CEF's software OSR
maximum; the default 30 shows up in `requestAnimationFrame` timing).

## WebGL

WebGL runs on the real GPU (ANGLE Metal on the Mac); SwiftShader without a GPU would be a strong bot signal.

## Media permissions

Media permissions: CEF's `CheckMediaAccessPermission` always answers "allowed" (libcef `media_access_query.cc`),
so `enumerateDevices` would expose every camera, microphone and speaker. The `use-fake-ui-for-media-stream=deny`
switch makes Chromium answer "not allowed": devices are hidden like in Chrome, but camera and microphone then read
`denied` and `getUserMedia` fails at once (a user who blocked capture). Only a CEF patch gives `prompt` plus hidden
devices; that patch belongs to the codecs build.

## Variants: standard and codecs build

Variants (decided 2026-12-03): CI builds and releases the standard variant on prebuilt CEF (Chromium brand, no
proprietary codecs). The codecs build (custom CEF with proprietary codecs plus our patches: Chrome brands, media
permission check) is documented in the README for users to build themselves, never distributed (codec patent
licensing). Claim the Google Chrome brand only in the codecs build: a "Chrome" without H.264 is worse than an honest
Chromium. Keep everything that works on prebuilt CEF working there; patches only add to it.
