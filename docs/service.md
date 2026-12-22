# Local service and long runs

The background service (`ghostpane service`, `mcp --shared`) and what keeps a process healthy for weeks:
the memory guard and shutdown. Long-lived state needs a bound: see CLAUDE.md.

## The local service

Local service (`crates/cli/src/service.rs`, `shared.rs`): `ghostpane service install` writes a launchd agent
(`~/Library/LaunchAgents/io.github.tothadi.ghostpane.plist`, log in `~/Library/Logs/GhostPane/`) or a systemd user
unit (`ghostpane.service`; tied to `graphical-session.target` when installed with a display, else
`default.target`) running `ghostpane serve --service` on the data directory (`$GHOSTPANE_HOME`, else
`~/Library/Application Support/GhostPane` or `~/.local/share/ghostpane`: `profiles/`, `token`). `mcp --shared`
reads `profiles/ghostpane-serve.json` and bridges stdio to `/mcp` with `ureq` (no CEF): parallel requests in
threads, `initialize` and notifications in order, a 404 opens a new session with the agent's stored
`initialize`, stdin EOF sends `DELETE`. `serve --service` watches its binary (device and inode, every 10 s): a
replaced one first runs the new binary once (`--version`, up to 4 tries 5 s apart, `service::first_run`), then
exits with 75 (launchd `KeepAlive.SuccessfulExit=false`, systemd `Restart=on-failure` start the new one); a
removed one exits with 0. `bench/local/service_check.sh` replaces the binary with a copy to test it. Homebrew runs `uninstall launchctl:` on upgrades too (it deletes the plist), so
the cask only has it under `zap`. On Linux the unit runs the binary by the path it was started with (Homebrew's
Cellar path changes with each version, `bin/ghostpane` doesn't). Chromium moves the browser process out of the
unit's cgroup into a scope of its own (`app-org.chromium.Chromium-PID.scope`, `components/dbus/xdg/systemd.cc`,
for the XDG desktop portal; every D-Bus portal user triggers it), so journald files GhostPane's lines after the
start under that scope: read the log with `service::JOURNAL_MATCH` (unit or identifier), not `-u ghostpane`.
systemd still tracks the main PID, so stop and restart work.

## Memory guard

Memory guard (`crates/cli/src/memguard.rs`, MCP modes): every 2 s the browser process's own footprint
(`proc_pid_rusage` phys_footprint on macOS, VmRSS + VmSwap on Linux; renderers are Chromium's business) is compared
with `--memory-limit` (default 40% of the machine's memory, 2–8 GB; 0 turns it off). Above two thirds of it the
window closes and the webhook gets a `memory` event (once, until it drops to three quarters of that); above the limit
the process exits with 70, which the service's launchd agent (`KeepAlive.SuccessfulExit=false`,
`ThrottleInterval` 10 s) or systemd unit (`Restart=on-failure`) restarts. Exiting to be restarted (70, or 75 after
an upgrade) waits up to 10 s for Chromium's helpers first (`wait_for_children`). After an upgrade on 2026-12-08 the
new binary's first launch by launchd was killed by macOS ("Code Signature Invalid", "Launch Constraint Violation",
syspolicyd "cache miss") and the second one, 30 s later, ran; the 0.2.3 upgrade wasn't. The likely cause is the
first background launch of a newly downloaded ad-hoc signed binary, so the service runs the new binary itself
before it exits (see [The local service](#the-local-service)).

## SIGTERM and Ctrl-C

SIGTERM and Ctrl-C reach Chromium's own handler too (tokio chains to it), which ends the process after a clean
shutdown: code after `driver::run` doesn't run then. `ghostpane-serve.json` (for `ghostpane view`) can therefore be
stale; `view` checks that the address answers.
