# Fingerprint comparison

`fp.html` collects the browser signals bot-protection scripts commonly read (navigator and client hints,
`window.chrome`, permissions, screen and window geometry, media codecs and devices, WebGL, canvas, audio, fonts,
animation frame rate). `serve.py` serves it on 127.0.0.1, records the navigation request headers and stores one JSON
report per label. `compare.py` prints the signals that differ.

```sh
OUT=/tmp/fp   # any scratch directory; reports contain machine details, keep them out of the repo
python3 bench/fingerprint/serve.py $OUT 8770 &

# ghostpane, hidden and shown
printf '%s\n' "goto http://127.0.0.1:8770/fp.html?label=ghostpane-hidden" "wait-load" "wait 5000" "quit" \
  | target/bundle/ghostpane.app/Contents/MacOS/ghostpane --profile bench-fp
printf '%s\n' "goto http://127.0.0.1:8770/fp.html?label=ghostpane-shown" "wait-load" "wait 5000" "quit" \
  | target/bundle/ghostpane.app/Contents/MacOS/ghostpane --show --profile bench-fp

# Baseline: installed Chrome with a project profile (never a personal one); close it once the report is in
"/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" --user-data-dir="$PWD/profiles/chrome-baseline" \
  --no-first-run --no-default-browser-check "http://127.0.0.1:8770/fp.html?label=chrome"

python3 bench/fingerprint/compare.py $OUT/chrome.json $OUT/ghostpane-hidden.json $OUT/ghostpane-shown.json
```

Use a fresh profile per browser for a fair first-visit comparison: high-entropy client hints (`Accept-CH`) are
remembered per origin, so a second visit sends more headers than the first.
