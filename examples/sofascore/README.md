# Example: a player's match statistics from sofascore, through MCP

The M1 end-to-end example: an agent (Claude Code) uses ghostpane's MCP tools to find a match on sofascore.com and
return one player's statistics as JSON, taken from the page's own network responses.

## Setup

Build the bundle and register the MCP server for this repo only (`--scope local` keeps it out of git):

```sh
cargo run -p ghostpane-macos-bundle
claude mcp add --scope local ghostpane -- \
  "$PWD/target/bundle/ghostpane.app/Contents/MacOS/ghostpane" mcp --profiles "$PWD/profiles"
```

The tools appear in the next Claude Code session. After rebuilding the bundle, reconnect with `/mcp`.

## Prompt

> Use the ghostpane tools to open sofascore.com, find the Liverpool–Sunderland match (2026-12-02) and return
> Szoboszlai's match statistics as JSON, from the page's own network responses.

## What the agent did (2026-12-04, first run)

| Step | Tool | Result |
|---|---|---|
| 1 | `open` https://www.sofascore.com/ | 7 s, 77 responses captured |
| 2 | `snapshot` | 656 references, including the consent dialog and a footer link "Liverpool - Sunderland" |
| 3 | `click` "Nem járulok hozzá" (decline consent) | dialog closed |
| 4 | `click` the footer link | match page, 62 new responses, among them `event/16363687/lineups` |
| 5 | `network_get` on the lineups response | 106 KB of JSON with all players' statistics |

From the prompt to the answer took about 90 seconds, with no bot check. The answer had 70 statistics for Szoboszlai
(rating 7.2, 57/63 passes, 96 touches, 11.29 km, xG 0.19, xA 0.31, ...).

## What the run taught

- The agent sent the consent click and the link click in parallel. The link was measured while the dialog was still
  up, and the click landed on the closing dialog. Actions on one tab now take turns.
- `wait_for` matched a response that had arrived earlier; it now counts only responses after the call.
- The 106 KB lineups response didn't fit the agent's tool output limit, so the agent fell back to the shell.
  `network_get` now takes a `transform`, a JavaScript function run in an isolated world:

  ```text
  network_get tab=1 id=125 transform="d => d.home.players.find(p => p.player.slug === 'dominik-szoboszlai')"
  ```

- The store held empty copies of responses before the full ones: sofascore probes every endpoint with `HEAD` before
  the `GET`. HEAD requests are no longer captured.
