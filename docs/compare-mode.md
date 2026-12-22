# Compare mode

Two versions of a UI as a pair of tabs (`compare_open`), differences per step and the report. Example in
`examples/compare/`, test in `bench/local/compare.py`.

## How a pair works

Compare mode (`compare_open`, `crates/core/src/compare.rs`, `Runtime::open_pair`): a pair is two tabs with one
input seed (`Scheduler::set_seed`) and reduced motion (`Emulation.setEmulatedMedia`, pair tabs only; it survives
navigations). Tools take `On` (`tab`, or `pair` with an optional `side`); `Ghostpane::run` acts in both tabs with
`tokio::join!`. A pair snapshot pairs the outlines with a patience diff (unique lines anchor, LCS below 4 M cells,
same roles in a stretch pair up as changed); pair references are checked against the tabs' snapshot counts, so a
snapshot of one tab alone makes them stale. Both tabs share one profile by default, and the network store is per
profile: an action's result lists only its own tab's responses (`NetList { own: true }`). Pages see coalesced
mouse moves (one per frame), so the same path shows as slightly different event lists in two tabs.
After each pair step `Ghostpane::pair_differences` compares the pages: pixels (`core::pixeldiff`, pixelmatch's
method in our code, CSS-pixel RGBA over the bridge as base64, diffed in `spawn_blocking`, after both frames stood
still 300 ms, at most 3 s), the outline (`Runtime::outline`: a snapshot that keeps the tab's references), the
step's own responses and the console. Console errors and warnings come from `DisplayHandler::on_console_message`
(browser side, `PageState::console`, the newest 200), never `Runtime.enable`. A blinking caret is a thin region
in a focused field: dropped. Each compared step goes into the client's `PairState` (`report::StepRecord`, the first
500) and its images into the report directory right away (A and B JPEG, the diff PNG with framed regions);
`compare_report` writes `report.html` (`crates/mcp/src/report.rs`: escaped page text, links only to its own file
names) and `report.json`. The directory comes from the host (`Request::CompareRoot`): the recording's `compare/`,
else `compare-reports/` beside the profiles directory, pruned to the newest 50.
