# Testing

Which test to run after which change. The `bench/local` scripts use no network beyond 127.0.0.1 and write
GhostPane's stderr into `$GHOSTPANE_TEST_LOGS` when set (CI uploads them when a job fails).

## Local tests by change

| After a change to | Run |
| --- | --- |
| the engine | `bench/local/` (the smoke test) |
| the MCP tools | `bench/local/mcp_smoke.py` and `mcp_smoke.py --http` (calls every tool over stdio or HTTP) |
| handoff, the viewer, the webhook | `bench/local/viewer_handoff.py` |
| domain rules, approval, the request log | `bench/local/domain_rules.py` |
| tab ownership, the idle timeout | `bench/local/tab_ownership.py` (tabs close with their HTTP session and after the timeout) |
| `mcp --shared` | `bench/local/shared_service.py` |
| the service | `bench/local/service_check.sh` (installs the real launchd or systemd service, uses it and removes it; CI runs it against the packages; locally set `$GHOSTPANE_HOME` to a scratch directory) |
| compare mode | `bench/local/compare.py` (a pair on two local servers with different pages; run it headless) |
| passkeys | `bench/local/authenticator.py` (passkeys on a `localhost` page) |
| tab sizes | `bench/local/viewport.py` (`--window` also checks the window; macOS or a Linux desktop) |
| closing the window | `bench/local/window_last_tab.py` (closes with its last tab and its close button; macOS with a display, System Events) |
| the window's rendering | `bench/local/window_occluded.py` (a hidden window doesn't keep the page's frames; macOS with a display) |
| recording and replay | `bench/local/recording.py` |
| the memory guard | `bench/local/memory_guard.py` (the limit's exit, message, webhook, and that no helper outlives it) |
| what a page can observe | `bench/fingerprint/run.py` (below) |
| rendering, the window, the viewer, long-lived state | `bench/perf/soak.py` (below) |

## Soak test

`bench/perf/soak.py` runs GhostPane under steady load per scenario (idle, animated page, shown and covered window,
tab churn, tool loop, polling page, viewer, recording, sessions) and fails on sustained growth of the browser
process (slope and late-vs-early median both over `--max-slope`). Memory steps up for the first 2–3 minutes and
then levels off, so short runs need a loose limit: CI runs 60 s per scenario at 60 MB/min (Linux without a window,
macOS the window ones), the nightly `Soak` workflow 15 minutes at 5 MB/min (only when `development`'s code changed
since its last success). Details in `bench/perf/README.md`.

## Fingerprint

`bench/fingerprint/run.py [--show] [--check]` compares GhostPane's fingerprint with the installed Chrome (macOS or a
Linux desktop), fresh profiles each. `--check` fails on a difference `bench/fingerprint/expected.json` doesn't list
(with a reason per entry); CI runs it on the macOS runner's preinstalled Chrome. Keep `expected.json` in step with
the "Still open" list in [fingerprint.md](fingerprint.md). A user agent one Chrome major version behind passes with
a note (the runner's Chrome updates before CEF follows; seen with Chrome 159 against CEF 158 on 2026-12-17); two
behind fails.

## Real sites and benchmarks

* Hit real sites sparingly (a handful of requests, no loops), especially protected ones: getting rate limited or
  flagged spoils the benchmark.
* The benchmark baseline is the installed Google Chrome; results go into `bench/README.md` as a table.
