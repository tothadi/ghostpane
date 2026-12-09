#!/usr/bin/env bash
# Installs the background service (launchd or systemd), checks that `ghostpane mcp --shared` reaches it, replaces
# the binary with a copy of itself like an upgrade and checks that the service restarts on it, and uninstalls it.
# Run it against an installed package; set $GHOSTPANE_HOME to keep the service's data out of the user's (CI does).
# It replaces a service that is already installed and leaves none behind. On failure it prints the service's log.
#
# Usage: bench/local/service_check.sh [path/to/ghostpane]
set -euo pipefail
B=${1:-ghostpane}
out=$(mktemp)
err=$(mktemp)

log() {
  if [ "$(uname)" = Darwin ]; then
    tail -50 ~/Library/Logs/GhostPane/service.log 2>/dev/null || true
  else
    journalctl --user -u ghostpane --no-pager -n 50 2>/dev/null || true
  fi
}
trap 'echo "service check failed; service log:"; log; "$B" service uninstall 2>/dev/null || true' ERR

service_pid() {
  pgrep -f 'ghostpane serve --service' | head -1 || true
}

check_shared() {
  {
    echo '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"service-check","version":"0"}}}'
    echo '{"jsonrpc":"2.0","method":"notifications/initialized"}'
    echo '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"tabs","arguments":{}}}'
    sleep 5
  } | "$B" mcp --shared > "$out" 2> "$err"
  cat "$err"
  grep -q 'connected to the service' "$err"
  grep -q '"id":2' "$out"
  grep -q 'no open tabs' "$out"
  echo "mcp --shared reached the service"
}

"$B" service install
"$B" service status
check_shared

# An upgrade: a new file takes the binary's place. The service runs the new binary once, exits, and its manager
# starts it again.
exe=$(realpath "$B")
old_pid=$(service_pid)
sudo_if() { if [ -w "$(dirname "$exe")" ]; then "$@"; else sudo "$@"; fi; }
sudo_if cp -p "$exe" "$exe.new"
sudo_if mv -f "$exe.new" "$exe"
new_pid=
for _ in $(seq 1 60); do
  new_pid=$(service_pid)
  [ -n "$new_pid" ] && [ "$new_pid" != "$old_pid" ] && break
  sleep 2
done
if [ -z "$new_pid" ] || [ "$new_pid" = "$old_pid" ]; then
  echo "the service didn't restart after its binary was replaced"; false
fi
# The first run's line is checked in the launchd log only: in CI, the systemd journal had none of GhostPane's own
# stderr lines after its start (issue #61).
if [ "$(uname)" = Darwin ]; then
  log | grep -q 'the new binary runs: ghostpane '
fi
echo "the service ran the new binary and restarted (pid $old_pid -> $new_pid)"
for _ in $(seq 1 30); do "$B" service status > /dev/null && break; sleep 2; done
"$B" service status
check_shared

"$B" service uninstall
if "$B" service status > /dev/null; then
  echo "the service still runs after uninstall"; exit 1
fi
echo "service check passed"
