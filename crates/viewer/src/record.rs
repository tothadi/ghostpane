//! Recording: what the agent did and what the pages showed, into a directory per run, for replay in
//! the viewer (`/recordings`). Opt-in (`--record DIR`); recordings stay local.
//!
//! Layout of `DIR/<UTC start, e.g. 2026-12-04T16-30-00Z>/`:
//! - `meta.json`: start time and profile;
//! - `actions.jsonl`: finished timeline steps (`t` and `end` in ms since the start);
//! - `network.jsonl`: captured responses (URL, status, type, size; no bodies);
//! - `marks.jsonl`: the agent's marks per tab, for the replay's overlay: `pointer` (where the agent's pointer moved,
//!   or `null` when it's gone), `click` (a press of its button) and `target` (the box of the element a reference
//!   action aims at), each with `t` in ms since the start and the tab; CSS pixels, like the frames;
//! - `frames/<ms>-t<tab>.jpg`: each tab's page when it changed, at most every [`FRAME_INTERVAL`].
//!
//! The main thread only copies frames into a bounded queue; a writer thread encodes and writes them.
//! When the queue is full a frame is skipped rather than slowing the browser. Lines (steps, responses, marks) have a
//! queue and a writer of their own, so a frame being encoded never holds them up; marks are dropped rather than
//! wait when that queue is full (a stuck disk), steps and responses wait.

use crate::{RawFrame, encode};
use ghostpane_core::{AgentMarks, Runtime, SessionId, TabId};
use serde_json::json;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const FRAME_INTERVAL: Duration = Duration::from_millis(500);

struct Frame {
    t: u64,
    tab: TabId,
    raw: RawFrame,
}

enum Line {
    Action(String),
    Net(String),
    Mark(String),
}

/// Lines waiting for their writer at most; marks come many to a second while the pointer moves.
const LINE_QUEUE: usize = 10_000;

/// What of a tab's marks is written already.
#[derive(Default)]
struct MarksDone {
    seq: u64,
    pointer: Option<(i32, i32)>,
    click: Option<Instant>,
    target: Option<Instant>,
}

pub struct Recorder {
    dir: PathBuf,
    start: Instant,
    frames_tx: SyncSender<Frame>,
    lines_tx: SyncSender<Line>,
    /// Per tab: the last recorded frame's paint sequence and when it was taken.
    frames: HashMap<TabId, (u64, Instant)>,
    /// Timeline steps up to this id are written.
    actions_done: u64,
    /// Per session: how many captured responses are written.
    net_done: HashMap<SessionId, usize>,
    marks_done: HashMap<TabId, MarksDone>,
}

impl Recorder {
    /// Starts a recording in a new directory under `base`.
    pub fn start(base: &Path, profile: &str) -> std::io::Result<Self> {
        let now = SystemTime::now();
        let dir = base.join(utc_stamp(now));
        fs::create_dir_all(dir.join("frames"))?;
        let started = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        fs::write(dir.join("meta.json"), json!({ "started": started, "profile": profile }).to_string())?;
        let actions = BufWriter::new(File::create(dir.join("actions.jsonl"))?);
        let network = BufWriter::new(File::create(dir.join("network.jsonl"))?);
        let marks = BufWriter::new(File::create(dir.join("marks.jsonl"))?);
        let (frames_tx, frames_rx) = sync_channel::<Frame>(8);
        let frames_dir = dir.join("frames");
        std::thread::spawn(move || {
            for Frame { t, tab, raw } in frames_rx {
                if let Some(jpeg) = encode(&raw)
                    && let Err(e) = fs::write(frames_dir.join(format!("{t:010}-t{tab}.jpg")), jpeg)
                {
                    eprintln!("recording: {e}");
                }
            }
        });
        let (lines_tx, lines_rx) = sync_channel::<Line>(LINE_QUEUE);
        std::thread::spawn(move || {
            let (mut actions, mut network, mut marks) = (actions, network, marks);
            for line in lines_rx {
                let written = match line {
                    Line::Action(line) => {
                        let _ = marks.flush();
                        writeln!(actions, "{line}").and_then(|_| actions.flush())
                    }
                    Line::Net(line) => writeln!(network, "{line}").and_then(|_| network.flush()),
                    // Pointer moves come many to a second: flushed with the next step.
                    Line::Mark(line) => writeln!(marks, "{line}"),
                };
                if let Err(e) = written {
                    eprintln!("recording: {e}");
                }
            }
            let _ = marks.flush();
        });
        Ok(Recorder {
            dir,
            start: Instant::now(),
            frames_tx,
            lines_tx,
            frames: HashMap::new(),
            actions_done: 0,
            net_done: HashMap::new(),
            marks_done: HashMap::new(),
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn ms(&self, at: Instant) -> u64 {
        at.saturating_duration_since(self.start).as_millis() as u64
    }

    /// Records what changed since the last call; call after every round of work.
    pub fn record(&mut self, rt: &Runtime) {
        let now = Instant::now();
        let now_ms = self.ms(now);
        // Finished steps, in order; a running step waits until it ends.
        let done = self.actions_done;
        for a in rt.timeline().iter().filter(|a| a.id > done) {
            let Some(outcome) = &a.outcome else { break };
            let line = json!({
                "id": a.id, "tab": a.tab, "t": self.ms(a.at), "end": now_ms, "tool": a.tool,
                "detail": a.detail, "reason": a.reason, "error": outcome.as_ref().err(),
            });
            let _ = self.lines_tx.send(Line::Action(line.to_string()));
            self.actions_done = a.id;
        }
        let sessions: Vec<SessionId> = rt.sessions().map(|s| s.id).collect();
        for session in sessions {
            let Ok(store) = rt.net(session) else { continue };
            let store = store.lock().unwrap();
            let done = self.net_done.entry(session).or_default();
            for c in store.since(*done) {
                let line = json!({
                    "t": now_ms, "session": session, "id": c.id, "tab": c.tab, "method": c.method,
                    "type": c.resource_type, "status": c.status, "mime": c.mime, "bytes": c.body.len(), "url": c.url,
                });
                let _ = self.lines_tx.send(Line::Net(line.to_string()));
            }
            *done = store.next_id();
        }
        for t in rt.tabs() {
            self.record_marks(t.id, t.marks(), now_ms);
        }
        self.marks_done.retain(|tab, _| rt.tab(*tab).is_ok());
        for t in rt.tabs() {
            let frame = t.page().frame.borrow();
            if frame.width == 0 {
                continue;
            }
            let last = self.frames.get(&t.id);
            if last.is_some_and(|(seq, at)| *seq == frame.seq || now.duration_since(*at) < FRAME_INTERVAL) {
                continue;
            }
            let scale = t.page().viewport.get().map_or(1.0, |vp| vp.scale);
            let raw = RawFrame::copy(&frame, scale);
            match self.frames_tx.try_send(Frame { t: now_ms, tab: t.id, raw }) {
                Ok(()) => {
                    self.frames.insert(t.id, (frame.seq, now));
                }
                // The writer is behind: try again next round.
                Err(TrySendError::Full(_)) => {}
                Err(TrySendError::Disconnected(_)) => {}
            }
        }
    }
}

impl Recorder {
    /// Writes what changed in a tab's marks: the pointer moves at most once a round.
    fn record_marks(&mut self, tab: TabId, m: &AgentMarks, now_ms: u64) {
        let start = self.start;
        let ms = |at: Instant| at.saturating_duration_since(start).as_millis() as u64;
        let done = self.marks_done.entry(tab).or_default();
        if done.seq == m.seq {
            return;
        }
        done.seq = m.seq;
        let mut lines = Vec::new();
        if m.pointer != done.pointer {
            done.pointer = m.pointer;
            lines.push(json!({ "t": now_ms, "tab": tab, "pointer": m.pointer }));
        }
        let last_click = done.click;
        for (at, x, y) in m.clicks.iter().filter(|(at, ..)| last_click.is_none_or(|d| *at > d)) {
            lines.push(json!({ "t": ms(*at), "tab": tab, "click": [x, y] }));
            done.click = Some(*at);
        }
        if let Some((at, r)) = m.target
            && done.target != Some(at)
        {
            done.target = Some(at);
            lines.push(json!({ "t": ms(at), "tab": tab, "target": r }));
        }
        for line in lines {
            let _ = self.lines_tx.try_send(Line::Mark(line.to_string()));
        }
    }
}

/// `2026-12-04T16-30-00Z`: sortable, and valid in file names everywhere.
fn utc_stamp(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}-{:02}-{:02}Z", rem / 3600, rem / 60 % 60, rem % 60)
}

/// Days since 1970-01-01 to a Gregorian date (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// A recording's name as the routes accept it: what [`utc_stamp`] makes, nothing that leaves the directory.
pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 32 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// A frame file name as the writer makes it.
pub(crate) fn valid_frame(name: &str) -> bool {
    name.ends_with(".jpg") && name[..name.len() - 4].bytes().all(|b| b.is_ascii_digit() || b == b'-' || b == b't')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps_utc_dates() {
        let t = UNIX_EPOCH + Duration::from_secs(1_796_401_800); // 2026-12-04 16:30:00 UTC
        assert_eq!(utc_stamp(t), "2026-12-04T16-30-00Z");
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
    }

    #[test]
    fn names_stay_inside() {
        assert!(valid_name("2026-12-04T16-30-00Z"));
        assert!(!valid_name(".."));
        assert!(!valid_name("a/b"));
        assert!(valid_frame("0000012345-t1.jpg"));
        assert!(!valid_frame("../x.jpg"));
    }
}
