#!/usr/bin/env bash
# Installs the background service (launchd or systemd), checks that `ghostpane mcp --shared` reaches it, and
# uninstalls it. Run it against an installed package; set $GHOSTPANE_HOME to keep the service's data out of the
# user's (CI does). On failure it prints the service's log.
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

"$B" service install
"$B" service status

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

"$B" service uninstall
if "$B" service status > /dev/null; then
  echo "the service still runs after uninstall"; exit 1
fi
echo "service check passed"
