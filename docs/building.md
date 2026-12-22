# Building and running

Build steps, development commands and debugging switches. The README's "Building" section has the full setup for
users.

## Commands

macOS:

```sh
source ~/.cargo/env
export PATH="$PWD/.tools/bin:$PATH"     # cmake + ninja (project venv) for the CEF wrapper build
cargo run -p ghostpane-macos-bundle     # builds ghostpane and target/bundle/GhostPane.app
target/bundle/GhostPane.app/Contents/MacOS/ghostpane [--show] URL < commands.txt
```

Linux (details in the README's "Building"): `packaging/linux/package.sh [--deb]` builds the release tarball (and `.deb`)
into `target/package/`: the binary next to the CEF files, found through `rpath $ORIGIN` (`crates/cli/build.rs`);
`libcef.so` is stripped (1.5 GB with debug info). For quick debug runs, copy `target/debug/ghostpane` into such a
directory. Without `DISPLAY`/`WAYLAND_DISPLAY` it runs headless.

`ghostpane mcp [--profiles DIR]` serves the browser tools over MCP on stdin/stdout (`crates/mcp`; stdout belongs to
the protocol, so nothing else may print there). Register it in Claude Code with an absolute profiles directory, e.g.
`claude mcp add ghostpane -- $PWD/target/bundle/GhostPane.app/Contents/MacOS/ghostpane mcp --profiles $PWD/profiles`.
`ghostpane serve [--listen ADDR] [--token-file PATH]` serves the same tools over streamable HTTP
(`crates/mcp/src/http.rs`, axum + rmcp); a token is required off loopback, and on loopback rmcp's `Host` check stays
on (DNS rebinding). `bench/local/mcp_smoke.py --http` tests it. Without arguments, GhostPane reads development
commands from stdin instead.

The binary only runs from the bundle (it loads the framework relative to itself). Commands come one per line on stdin
(`ghostpane --help`) and act on the active tab (`tab-new`, `tab ID`, `tabs`, `tab-close`; `snapshot [PATH]`,
`click-ref eN`, `type-ref eN TEXT`, `eval EXPR` in an isolated world); results and events go to
stdout as `ok …`, `err …`, `event …` lines (load events carry `tab=N`, captures `id=N` in the session's store).
`GHOSTPANE_CEF_LOG=1`
enables Chromium logging to stderr, `GHOSTPANE_DEBUG=1` traces DevTools calls (sent, answered, expired). The
`bench/local` scripts write GhostPane's stderr into `$GHOSTPANE_TEST_LOGS` when set; CI uploads them when a job fails. Verify page rendering with `shot PATH`; to check the window itself, capture only
that window (`screencapture -l <window id>`), never the whole screen (the developer's other apps are on it).

## The CEF distribution

GhostPane uses CEF through the `cef` crate (tauri-apps/cef-rs), pinned with `=` in `Cargo.toml`; CLAUDE.md names
the version.
`.cargo/config.toml` points `CEF_PATH` at `vendor/cef` (gitignored). The build uses `vendor/cef/<CEF version>/`
when it exists and downloads the distribution there otherwise. A distribution directly in `vendor/cef`
(`archive.json` at its top) is used for any crate version it is not newer than: after a crate bump the build then
silently keeps the old CEF (`download-cef`'s `check_archive_json` accepts `archive <= expected`). Keep only the
versioned layout, and check the framework's version after a bump (`strings` on the bundle's `Chromium Embedded
Framework` binary). CEF follows Chrome stable about every four weeks.

## Experimental Chromium switches

`GHOSTPANE_CHROMIUM_SWITCHES` passes extra Chromium switches for experiments (development only; remote debugging
and `enable-automation` are refused).
