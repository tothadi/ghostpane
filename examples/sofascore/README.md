# Example: a player's match statistics from sofascore, through MCP

An agent (Claude Code) uses GhostPane's tools to find a match on sofascore.com by clicking through the site, and
returns one player's statistics as JSON, taken from the page's own network responses.

![The agent's run: the page, the agent's pointer and clicks, and its steps](run.gif)

The GIF plays at twice the speed. [run.mp4](run.mp4) is the run at full size and normal speed. It is the replay
page's "Export video" of the recording below, re-encoded with ffmpeg to be smaller. The video shows the agent's
pointer, its clicks and the element each click aims at, and names the step in a caption.

## Setup

Install GhostPane, start its background service and add the Claude Code plugin (MCP server and the
`ghostpane:browser` skill):

```sh
brew install --cask tothadi/tap/ghostpane
ghostpane service install
```

```text
/plugin install ghostpane --marketplace tothadi/ghostpane
```

## Prompt

> Use the GhostPane tools to open sofascore.com, find the Liverpool–Sunderland match (2026-12-02) and return
> Szoboszlai's match statistics as JSON, from the page's own network responses. Get there through the site's
> interface like a person would, by clicking: decline the consent dialog, open the match from the site's pages, then
> open Szoboszlai in the lineups. Give a short reason with every tool call. Close your tab at the end.

## The run of 2026-12-09 (GhostPane 0.2.3)

The agent was a fresh, non-interactive Claude Code session (`claude -p`) with the plugin. The service ran with
`--record`.

| # | Step | What happened |
|---|---|---|
| | `Skill` | loaded `ghostpane:browser` on its own |
| 1 | `open` https://www.sofascore.com/ | the home page, a consent dialog in Hungarian on top |
| 2–3 | `snapshot`, `screenshot` | the dialog had no "reject" button, only a link to the privacy settings |
| 4 | `click` "adatvédelmi beállításokat" | the privacy settings, every consent switched off by default |
| 5–6 | `screenshot`, `snapshot` | the snapshot was too long for the agent's tool output, and the agent read it from the saved file |
| 7 | `click` "Választások megerősítése" (confirm choices) | consent declined, dialog closed |
| 8–9 | `snapshot`, `click` | closed the language prompt, keeping English |
| 10–13 | `click` the calendar, then 2 December | the day's fixtures |
| 14–15 | `snapshot`, `click` Liverpool–Sunderland | the match in the side panel (event 16363687) |
| 16–18 | `click` the "Lineups" tab | the lineups on a pitch graphic |
| 19–20 | `snapshot`, `click` "D. Szoboszlai" | the player's popup, which loads `event/16363687/player/869856/statistics` |
| 21 | `network_get` #175 | that response |
| 22 | `close` | |

The run took 100 seconds and 28 turns, with eight clicks and no bot check. The answer is [answer.json](answer.json):

- the match: Liverpool 2–1 Sunderland, Premier League;
- Szoboszlai's 79 statistics: rating 7.2, 57/63 passes, 96 touches, 11.29 km, xG 0.19, xA 0.31, and the rest.

Every click is a host mouse event along a curved path, the way a person moves the mouse. The video shows each path,
the click ripple and the target box.

## The recording

[recording/2026-12-09T08-53-53Z](recording/2026-12-09T08-53-53Z) is the service's recording of the run:

- `actions.jsonl`: the agent's steps with reasons and timing;
- `marks.jsonl`: the agent's pointer, clicks and target boxes;
- `network.jsonl`: the 180 captured responses, without bodies;
- `frames/`: the page whenever it changed.

The request log (`requests.jsonl`) is left out. It lists the page's 959 requests, many of them to ad and tracking
hosts with session identifiers.

To replay the recording, use a copy, because `serve --record` starts a recording of its own in that directory. Use
another port too, since the service has 7777:

```sh
cp -R examples/sofascore/recording /tmp/ghostpane-replay
ghostpane serve --listen 127.0.0.1:7788 --record /tmp/ghostpane-replay --profiles /tmp/ghostpane-replay-profiles
# then open http://127.0.0.1:7788/recordings
```

The replay page shows the steps on a timeline and draws the agent's pointer over the page. "Export video" saves the
run as a video.

## Earlier runs

**2026-12-08 (GhostPane 0.2.2).** The prompt didn't ask for clicks. The agent never used the page's interface and
left the consent dialog open. It went to `/football/2026-12-02`, found the match link with `eval`, then took the
statistics out of the 107 KB lineups response with `network_get` and a `transform`. That took 42 seconds and 13
turns.

**2026-12-04 (M1).** The first run declined consent, clicked a footer link to the match and read the lineups
response. It took about 90 seconds. What it taught:

- **Parallel clicks.** The agent sent the consent click and the link click in parallel. The link was measured while
  the dialog was still up, and the click landed on the closing dialog. Actions on one tab now take turns.
- **`wait_for`** matched a response that had arrived earlier. It now counts only responses after the call.
- **Large responses.** The 106 KB lineups response didn't fit the agent's tool output limit, so the agent fell back to
  the shell. `network_get` now takes a `transform`, a JavaScript function run in an isolated world:

  ```text
  network_get tab=1 id=125 transform="d => d.home.players.find(p => p.player.slug === 'dominik-szoboszlai')"
  ```

- **`HEAD` requests.** The store held empty copies of responses before the full ones: sofascore probes every endpoint
  with `HEAD` before the `GET`. HEAD requests are no longer captured.
