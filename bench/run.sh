#!/bin/sh
# Loads every site in bench/sites.txt once in one setup and saves a screenshot per site.
#
# Usage: bench/run.sh SETUP RUN_DIR
#   SETUP: chrome | chrome-headless | ghostpane-hidden | ghostpane-shown
#   Screenshots go to RUN_DIR/SETUP/<site>.png; GhostPane events to RUN_DIR/SETUP/events.txt.
#
# Each setup starts from a fresh profile under profiles/. The Chrome baseline is the installed Google Chrome,
# driven only by opening URLs (no remote debugging, no automation flags); only its own window is captured.
# Settle time after load: BENCH_WAIT_MS (default 8000).
set -eu

SETUP=$1
RUN=$(mkdir -p "$2" && cd "$2" && pwd)
OUT="$RUN/$SETUP"
ROOT=$(cd "$(dirname "$0")/.." && pwd)
WAIT=${BENCH_WAIT_MS:-8000}
mkdir -p "$OUT"
sites() { grep -v '^#' "$ROOT/bench/sites.txt" | awk 'NF { print $1, $2 }'; }

case $SETUP in
ghostpane-hidden | ghostpane-shown)
    PROFILE="bench-$SETUP"
    rm -rf "$ROOT/profiles/$PROFILE"
    FLAG=""
    [ "$SETUP" = ghostpane-shown ] && FLAG=--show
    {
        sites | while read -r name url; do
            printf '%s\n' "goto $url" "wait-load" "wait $WAIT" "shot $OUT/$name.png"
        done
        echo quit
    } | (cd "$ROOT" && target/bundle/GhostPane.app/Contents/MacOS/ghostpane $FLAG --profile "$PROFILE") \
        >"$OUT/events.txt" 2>"$OUT/stderr.txt"
    ;;
chrome)
    CHROME="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
    PROFILE="$ROOT/profiles/bench-chrome"
    rm -rf "$PROFILE"
    swiftc -O -o "$RUN/winid" "$ROOT/bench/macos/winid.swift"
    # Outer 1280x887 gives the same 1280x800 viewport as GhostPane's default.
    "$CHROME" --user-data-dir="$PROFILE" --no-first-run --no-default-browser-check --window-size=1280,887 \
        about:blank >/dev/null 2>&1 &
    PID=$!
    sleep 4
    sites | while read -r name url; do
        # Opens the URL in a new tab of the running instance.
        "$CHROME" --user-data-dir="$PROFILE" "$url" >/dev/null 2>&1
        sleep $((WAIT / 1000 + 7))
        WID=$("$RUN/winid" "$PID")
        screencapture -x -o -l "$WID" "$OUT/$name.png"
    done
    kill "$PID"
    ;;
chrome-headless)
    # Chrome's own headless mode, as most agent tools use it, but without any debugging port: the one-shot
    # screenshot mode. It captures right after load, so the settle time is virtual time, which also speeds up the
    # page's timers. The user agent is set to regular Chrome's (otherwise "HeadlessChrome" gives it away at once);
    # client hints still say HeadlessChrome, as they would for a typical agent.
    CHROME="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
    PROFILE="$ROOT/profiles/bench-chrome-headless"
    rm -rf "$PROFILE"
    UA="Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/$("$CHROME" --version | awk '{ split($3, v, "."); print v[1] }').0.0.0 Safari/537.36"
    sites | while read -r name url; do
        perl -e 'alarm 90; exec @ARGV' "$CHROME" --headless --user-data-dir="$PROFILE" --no-first-run \
            --user-agent="$UA" --window-size=1280,800 --hide-scrollbars --virtual-time-budget="$WAIT" \
            --screenshot="$OUT/$name.png" "$url" >>"$OUT/stderr.txt" 2>&1 || echo "failed: $name" >>"$OUT/stderr.txt"
    done
    ;;
*)
    echo "unknown setup: $SETUP" >&2
    exit 2
    ;;
esac
echo "done: $SETUP"
