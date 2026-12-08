# Soak test

`soak.py` runs GhostPane under steady load and checks that its memory stops growing. It came out of 2026-12-08: a
window covered by other windows kept every frame of an animated page, the service reached 42.6 GB in twelve minutes
and the Mac hung. None of the functional tests ran long enough, or with a covered window, to see it.

```sh
python3 bench/perf/soak.py                        # every scenario, 90 s each
python3 bench/perf/soak.py --only window,tabs --duration 600 --max-slope 5
```

Each scenario starts `ghostpane serve` with fresh profiles, serves its own test pages, drives one kind of load and
samples every 3 seconds:

- **the browser process's memory:** the physical footprint on macOS, RssAnon + RssShmem + VmSwap on Linux (not the library pages RSS counts as more code runs);
- **the whole process tree's resident memory.**

| scenario | load |
|---|---|
| idle | the server without tabs |
| animate | a page that repaints every frame, no window |
| window | the same page in a shown window (needs a display) |
| occluded | the same, the app hidden behind other windows (macOS; System Events) |
| tabs | tabs opened, snapshotted and closed in a loop (shown in the window when there is a display) |
| tools | snapshot, screenshot, click, type, eval and network_list in a loop |
| polling | a page that fetches a 100 KB JSON every 20 ms; the network store has to stay bounded |
| viewer | the remote viewer connects, takes frames for 10 s and disconnects, in a loop |
| record | the animated page with `--record` |
| sessions | MCP sessions that open a tab and end, in a loop |

## How it judges

Memory steps up during the first minutes (caches, the allocator), then levels off. Measured over ten minutes on a
Mac (2026-12-08), animate went 75 → 101 → 104 MB and viewer 106 → 136 → 138 MB; after 200 s both grew by about
0.1 MB/min. So after a warm-up (a third of the run, at least 30 s; 110 s for polling, whose store fills up first),
the script measures the browser process's growth two ways:

- the slope of a line through the samples;
- the median of the last third against the median of the first third.

A step that stays moves one of them, a leak moves both. A scenario fails when:

- both are above `--max-slope` MB/min;
- the browser process goes over `--max-peak` MB;
- for polling, the browser grows by more than the store's limit (256 MB) plus 150 MB.

The process tree swings with renderers starting and stopping. Its numbers are reported, and checked only in runs of
5 minutes or more. Above 2 GB GhostPane is killed, so a leak can't hang the machine. `--report FILE` writes every
sample as JSON.

## Where it runs

- **CI, every push:** 60 s per scenario with `--max-slope 60`. This is loose enough for the warm-up's steps, and still
  catches a leak of a megabyte a second (the window's was a gigabyte). Linux runs the scenarios without a window, and
  the macOS job runs `window` and `occluded`.
- **The `Soak` workflow, nightly and by hand:** on Linux, 15 minutes per scenario with `--max-slope 5`, against the
  installed `.deb`. The nightly run only happens when `development`'s code changed since the last successful soak
  (docs don't count). Its report is kept as an artifact.
- **Locally:** run it after changes to rendering, the window, the viewer, the network store or anything that keeps
  state per request, tab or session. On a Mac it covers the window scenarios as well.
