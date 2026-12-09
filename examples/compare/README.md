# Example: comparing two builds of a UI after a dependency upgrade

An agent (Claude Code) uses GhostPane's compare mode to click through two builds of a small orders UI, one from
before a dependency upgrade and one from after it. It reports every difference it finds.

| Before the upgrade (page A) | After the upgrade (page B) |
|---|---|
| ![Page A after opening order #1042](report/step-004-a.jpg) | ![Page B after opening order #1042: the details panel stays empty](report/step-004-b.jpg) |

Step 4 opens order #1042. Page A shows the order's details. Page B shows every order instead of Acme's two, and its
details panel stays empty.

## The app

[`app/`](app) is one small page served as two builds by [`serve.py`](serve.py) (standard library only):

- port 8601 is the build before the upgrade;
- port 8602 is the build after it.

Both builds read the same API and data, so every difference is the upgrade's. The "after" build carries five
changes, the kind a component library's major version brings. The comments in [`app/app.js`](app/app.js) mark
them:

1. **Header:** it is 8 px taller, a new default.
2. **Export button:** it says "Export" instead of "Export CSV".
3. **Dates:** they are shown in the US format, not ISO.
4. **Search:** the parameter was renamed from `q` to `query`. The API doesn't know it, so nothing is filtered.
5. **Order details:** they come from a path that no longer exists (`/api/order/` instead of `/api/orders/`). The
   panel stays empty and an error goes to the console.

## Setup

```sh
python3 examples/compare/serve.py
```

The agent needs GhostPane 0.3.0 or later with the Claude Code plugin; see the main [README](../../README.md#usage).

## Prompt

> We upgraded a dependency of our orders UI and want to know whether anything changed for users. Compare the two
> builds with GhostPane: before the upgrade is http://127.0.0.1:8601/ and after it is http://127.0.0.1:8602/. Click
> through like a user would: search for the customer "Acme", open the first order in the results to see its details,
> then export the orders. Report every difference you find with the step where it appeared, and write the compare
> report. Give a short reason with every tool call.

## The run of 2026-12-09

The agent was a fresh, non-interactive Claude Code session (`claude -p`) with the `ghostpane:browser` skill. It
loaded the skill by itself and worked through compare mode's tools:

| # | Step | What happened |
|---|---|---|
| 1 | `compare_open` | both builds as a pair; already differing in dates, the button's label and the layout |
| | `snapshot` on the pair | one outline for both pages: the six changed lines marked `~` |
| 2 | `type` "Acme" + Enter | Enter doesn't search in either build: the same in both, so no regression |
| 3 | `click` Search | A asks for `?q=Acme` and lists 2 orders, B asks for `?query=Acme` and lists all 5 (the outline: 18 lines only in B) |
| | `network_get` on each page | the two responses: 2 orders against 5 |
| 4 | `click` the first result (#1042) | A loads `/api/orders/1042.json` and shows the order; B requests `/api/order/1042.json`, gets a 404 and logs "Failed to load order 1042: HTTP 404" |
| 5 | `click` Export | both say "Exported orders.csv" without a request; only the label differs |
| | `compare_report`, `close` | the report below |

The run took 58 seconds and 21 turns. The agent found all five changes. Its answer, shortened:

> Yes, the upgrade changed things for users. Two parts of the flow are broken in the new build: the Acme search
> doesn't filter, and opening an order shows nothing. There are also visible changes to dates, the export button
> label and the layout. The compare report flagged differences at all 5 steps.
>
> - **Step 1, page load:** dates changed from `2026-12-01` to `12/1/2026`; the export button says "Export" instead
>   of "Export CSV"; the header is 8 px taller (57 px → 65 px), so everything below it moves down, which causes most
>   of the pixel differences at every step; the search request sends `?query=` where the old build sent `?q=`.
> - **Step 3, clicking Search (regression):** the old build got only Acme Corp's two orders (#1042, #1044); the new
>   one sent `query=Acme`, the server ignored it, and all 5 orders came back.
> - **Step 4, opening #1042 (regression):** the old build showed "Order #1042 · Acme Corp · 2 items"; the new one
>   requested `/api/order/1042.json`, got a 404, and the panel stays on "Select an order" with no error for the
>   user; the only trace is in the console.
> - **Step 5, export:** neither build made a request, and both showed "Exported orders.csv". The new build's file
>   probably holds all 5 orders, since its table wasn't filtered (an inference).

## The report

[report/](report) is what `compare_report` wrote:

- `report.html`: open it from disk in a browser. It needs no network and runs no scripts.
- `report.json`: the same data, for tools.
- For each step, a screenshot of page A and page B, and the difference with its regions framed in red.

The header's shift moves everything below it, so the pixels differ almost everywhere. The outline (changed lines,
lines only in A or B), the responses and the console say what actually changed, which is why the report lists them
alongside the pixels.

The rows of the orders table are clickable through a script, as in many apps, and have no link or button. The
agent clicks the row's cell (`cell "#1042"`), which has a reference since GhostPane 0.3.0. Before that, such cells
had none, and an earlier run of this example couldn't open the order.
