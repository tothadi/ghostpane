# Fingerprint comparison

`fp.html` collects the browser signals bot-protection scripts commonly read (navigator and client hints,
`window.chrome`, permissions, screen and window geometry, media codecs and devices, WebGL, canvas, audio, fonts,
animation frame rate). `serve.py` serves it on 127.0.0.1, records the navigation request headers and stores one JSON
report per label. `compare.py` prints the signals that differ.

`run.py` does a whole comparison on macOS or a Linux desktop with Google Chrome installed:

```sh
python3 bench/fingerprint/run.py --show --check
```

It serves `fp.html`, opens it in GhostPane (hidden, and in its window with `--show`) and in the installed Chrome,
each with a fresh profile in a temporary directory, closes them, and prints the signals that differ. A fresh profile
per browser makes it a fair first visit: high-entropy client hints (`Accept-CH`) are remembered per origin, so a second
visit sends more headers than the first. It finds the development app (`target/bundle/...`, else `ghostpane` on the
`PATH`) and Chrome by itself; `--ghostpane PATH` and `--chrome PATH` choose others. `--out DIR` keeps the reports;
they contain machine details, keep them out of the repo.

`--check` fails when a signal differs that [`expected.json`](expected.json) doesn't list for the OS: the known
differences (`common`, plus `macos` or `linux`), each with its reason. CI runs it on the macOS runner against its
preinstalled Chrome. Remove an entry once GhostPane matches Chrome; add one only with a reason. The Linux list is
still empty: measure on a Linux desktop and fill it in.

Chrome's major version is no listed difference: GhostPane's should match. While Chrome is one major version ahead
(Chrome stable updates every four weeks, CEF follows some weeks later, and people run the previous version for weeks
too), `--check` lets the user agent differ in that number only and says so; two versions behind fails, since then the
CEF update (`.github/workflows/cef-update.yml`) is overdue.

Measure on a real machine before and after any change that touches what a page can observe; the runner (virtual GPU
and display) catches regressions but isn't a user's computer. Results go into [`../README.md`](../README.md).

By hand, the same steps:

```sh
OUT=/tmp/fp   # any scratch directory
python3 bench/fingerprint/serve.py $OUT 8770 &
printf '%s\n' "goto http://127.0.0.1:8770/fp.html?label=ghostpane-hidden" "wait-load" "wait 5000" "quit" \
  | target/bundle/GhostPane.app/Contents/MacOS/ghostpane --profiles $OUT/gp --profile fp
"/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" --user-data-dir=$OUT/chrome \
  --no-first-run --no-default-browser-check "http://127.0.0.1:8770/fp.html?label=chrome"
python3 bench/fingerprint/compare.py $OUT/chrome.json $OUT/ghostpane-hidden.json
```
