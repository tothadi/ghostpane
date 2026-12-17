//! Agent input as timed host events: mouse paths, click timing, per-key typing delays.
//!
//! Everything goes through `CefBrowserHost::Send*Event`, so the page sees trusted events.

use crate::browser::PageState;
use cef::*;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const SHIFT_DOWN: u32 = 1 << 1; // EVENTFLAG_SHIFT_DOWN
const LEFT_MOUSE_BUTTON: u32 = 1 << 4; // EVENTFLAG_LEFT_MOUSE_BUTTON

#[derive(Debug)]
pub enum Step {
    MouseMove { x: i32, y: i32, modifiers: u32 },
    MouseDown { x: i32, y: i32 },
    MouseUp { x: i32, y: i32 },
    Wheel { x: i32, y: i32, dx: i32, dy: i32 },
    Key(KeyEvent),
}

impl Step {
    /// Sends the step to the browser; mouse positions are view coordinates of what is drawn
    /// (`page.frame`), mapped onto a moved popup widget where needed.
    pub fn send(&self, host: &BrowserHost, page: &PageState) {
        let at = |x: &i32, y: &i32, modifiers| {
            let (x, y) = page.to_widget(*x, *y);
            mouse(x, y, modifiers)
        };
        match self {
            Step::MouseMove { x, y, modifiers } => {
                host.send_mouse_move_event(Some(&at(x, y, *modifiers)), 0);
            }
            Step::MouseDown { x, y } => {
                host.send_mouse_click_event(Some(&at(x, y, LEFT_MOUSE_BUTTON)), MouseButtonType::LEFT, 0, 1);
            }
            Step::MouseUp { x, y } => {
                host.send_mouse_click_event(Some(&at(x, y, 0)), MouseButtonType::LEFT, 1, 1);
            }
            Step::Wheel { x, y, dx, dy } => {
                host.send_mouse_wheel_event(Some(&at(x, y, 0)), *dx, *dy);
            }
            Step::Key(ev) => host.send_key_event(Some(ev)),
        }
    }
}

fn mouse(x: i32, y: i32, modifiers: u32) -> MouseEvent {
    MouseEvent { x, y, modifiers }
}

/// Queue of timed input steps. New actions start after the previously queued ones.
pub struct Scheduler {
    queue: VecDeque<(Instant, Step)>,
    /// Where the (agent's) mouse is after all queued steps.
    mouse: (i32, i32),
    rng: u64,
    /// Sent presses not yet released (mouse button position, key-down events), so that
    /// [`Scheduler::cancel`] can release them.
    button_down: Option<(i32, i32)>,
    keys_down: Vec<KeyEvent>,
}

impl Default for Scheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl Scheduler {
    pub fn new() -> Self {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9e37_79b9_7f4a_7c15);
        Self {
            queue: VecDeque::new(),
            mouse: (40, 40),
            rng: seed | 1,
            button_down: None,
            keys_down: Vec::new(),
        }
    }

    pub fn is_idle(&self) -> bool {
        self.queue.is_empty()
    }

    /// Restarts the random source (mouse paths, timing) from `seed`: two schedulers with the same seed
    /// and the same actions move and type alike (compare mode drives two tabs this way).
    pub fn set_seed(&mut self, seed: u64) {
        self.rng = seed | 1;
    }

    /// Steps whose time has come, in order.
    pub fn due(&mut self, now: Instant) -> Vec<Step> {
        let mut out = Vec::new();
        while self.queue.front().is_some_and(|(at, _)| *at <= now) {
            let step = self.queue.pop_front().unwrap().1;
            match &step {
                Step::MouseDown { x, y } => self.button_down = Some((*x, *y)),
                Step::MouseUp { .. } => self.button_down = None,
                Step::Key(ev) if ev.type_ == KeyEventType::RAWKEYDOWN => self.keys_down.push(ev.clone()),
                Step::Key(ev) if ev.type_ == KeyEventType::KEYUP => {
                    self.keys_down.retain(|d| d.windows_key_code != ev.windows_key_code)
                }
                _ => {}
            }
            out.push(step);
        }
        out
    }

    /// Drops all queued steps (the user took over) and releases what is still pressed, so the page
    /// doesn't see a button or key held forever.
    pub fn cancel(&mut self) {
        self.queue.clear();
        let now = Instant::now();
        if let Some((x, y)) = self.button_down.take() {
            self.queue.push_back((now, Step::MouseUp { x, y }));
        }
        for mut ev in std::mem::take(&mut self.keys_down) {
            ev.type_ = KeyEventType::KEYUP;
            self.queue.push_back((now, Step::Key(ev)));
        }
    }

    /// Where the agent's next mouse path starts (CSS pixels).
    pub fn mouse(&self) -> (i32, i32) {
        self.mouse
    }

    /// Mouse position of a user's own input during takeover, so the next agent path starts there.
    pub fn set_mouse(&mut self, x: i32, y: i32) {
        if self.queue.is_empty() {
            self.mouse = (x, y);
        }
    }

    pub fn move_to(&mut self, x: i32, y: i32) {
        let (x0, y0) = (self.mouse.0 as f64, self.mouse.1 as f64);
        let dist = ((x as f64 - x0).powi(2) + (y as f64 - y0).powi(2)).sqrt();
        let steps = (dist / 25.0).clamp(4.0, 40.0) as usize;
        // Slight curve: offset the midpoint perpendicular to the straight line.
        let bend = self.jitter(-0.15, 0.15) * dist;
        let (nx, ny) = if dist > 0.0 {
            (-(y as f64 - y0) / dist, (x as f64 - x0) / dist)
        } else {
            (0.0, 0.0)
        };
        let mut at = self.tail();
        for i in 1..=steps {
            let t = i as f64 / steps as f64;
            let e = t * t * (3.0 - 2.0 * t); // ease in-out
            let arc = 4.0 * t * (1.0 - t) * bend;
            let px = x0 + (x as f64 - x0) * e + nx * arc;
            let py = y0 + (y as f64 - y0) * e + ny * arc;
            at += self.ms(8, 18);
            let (px, py) = if i == steps {
                (x, y)
            } else {
                (px.round() as i32, py.round() as i32)
            };
            self.queue.push_back((
                at,
                Step::MouseMove {
                    x: px,
                    y: py,
                    modifiers: 0,
                },
            ));
        }
        self.mouse = (x, y);
    }

    pub fn click(&mut self, x: i32, y: i32) {
        self.move_to(x, y);
        let down = self.tail() + self.ms(60, 160);
        self.queue.push_back((down, Step::MouseDown { x, y }));
        let up = down + self.ms(50, 120);
        self.queue.push_back((up, Step::MouseUp { x, y }));
    }

    pub fn scroll(&mut self, dx: i32, dy: i32) {
        // Split into wheel notches like a real mouse wheel.
        let notches = ((dx.abs().max(dy.abs()) as f64) / 100.0).ceil().max(1.0) as i32;
        let mut at = self.tail();
        let (x, y) = self.mouse;
        for _ in 0..notches {
            at += self.ms(30, 90);
            self.queue.push_back((
                at,
                Step::Wheel {
                    x,
                    y,
                    dx: dx / notches,
                    dy: dy / notches,
                },
            ));
        }
    }

    pub fn type_text(&mut self, text: &str) {
        for c in text.chars() {
            let gap = self.ms(70, 190);
            self.push_keys(gap, char_key_events(c));
        }
    }

    /// Named key (Enter, Tab, Backspace, Escape, ArrowUp/Down/Left/Right). Returns false if unknown.
    pub fn press(&mut self, name: &str) -> bool {
        let Some(events) = named_key_events(name) else {
            return false;
        };
        let gap = self.ms(80, 160);
        self.push_keys(gap, events);
        true
    }

    /// Key events from the user's own keyboard, sent immediately.
    pub fn now_keys(&mut self, events: Vec<KeyEvent>) {
        let at = Instant::now();
        for ev in events {
            self.queue.push_back((at, Step::Key(ev)));
        }
    }

    fn push_keys(&mut self, gap: Duration, events: Vec<KeyEvent>) {
        let mut at = self.tail() + gap;
        for (i, ev) in events.into_iter().enumerate() {
            if i > 0 && ev.type_ == KeyEventType::KEYUP {
                at += self.ms(40, 110); // key held down
            }
            self.queue.push_back((at, Step::Key(ev)));
        }
    }

    fn tail(&self) -> Instant {
        let now = Instant::now();
        self.queue.back().map_or(now, |(at, _)| (*at).max(now))
    }

    fn ms(&mut self, lo: u64, hi: u64) -> Duration {
        Duration::from_millis(lo + self.next() % (hi - lo + 1))
    }

    fn jitter(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (self.next() % 10_000) as f64 / 10_000.0 * (hi - lo)
    }

    fn next(&mut self) -> u64 {
        // xorshift64
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng
    }
}

/// macOS virtual key code (kVK_*) and Windows VK code for a character on a US layout.
fn key_codes(c: char) -> Option<(i32, i32)> {
    const LETTERS: [i32; 26] = [
        0x00, 0x0B, 0x08, 0x02, 0x0E, 0x03, 0x05, 0x04, 0x22, 0x26, 0x28, 0x25, 0x2E, 0x2D, 0x1F,
        0x23, 0x0C, 0x0F, 0x01, 0x11, 0x20, 0x09, 0x0D, 0x07, 0x10, 0x06,
    ];
    const DIGITS: [i32; 10] = [0x1D, 0x12, 0x13, 0x14, 0x15, 0x17, 0x16, 0x1A, 0x1C, 0x19];
    match c {
        'a'..='z' | 'A'..='Z' => {
            let i = (c.to_ascii_lowercase() as u8 - b'a') as usize;
            Some((LETTERS[i], c.to_ascii_uppercase() as i32))
        }
        '0'..='9' => Some((DIGITS[(c as u8 - b'0') as usize], c as i32)),
        ' ' => Some((0x31, 0x20)),
        _ => None,
    }
}

fn key(type_: KeyEventType, native: i32, windows: i32, character: u16, modifiers: u32) -> KeyEvent {
    KeyEvent {
        type_,
        modifiers,
        windows_key_code: windows,
        native_key_code: native,
        character,
        unmodified_character: character,
        ..Default::default()
    }
}

/// Key down, char and key up for a printable character. Characters without a key on a US layout
/// are sent as char events only.
pub fn char_key_events(c: char) -> Vec<KeyEvent> {
    let mut units = [0u16; 2];
    let units = c.encode_utf16(&mut units);
    match key_codes(c) {
        Some((native, windows)) => {
            let mods = if c.is_ascii_uppercase() {
                SHIFT_DOWN
            } else {
                0
            };
            let ch = units[0];
            vec![
                key(KeyEventType::RAWKEYDOWN, native, windows, ch, mods),
                key(KeyEventType::CHAR, native, windows, ch, mods),
                key(KeyEventType::KEYUP, native, windows, ch, mods),
            ]
        }
        None => units
            .iter()
            .map(|&u| key(KeyEventType::CHAR, 0, u as i32, u, 0))
            .collect(),
    }
}

/// (macOS key code, Windows VK, character, sends a char event)
fn named_key(name: &str) -> Option<(i32, i32, u16, bool)> {
    Some(match name.to_ascii_lowercase().as_str() {
        "enter" | "return" => (0x24, 0x0D, 0x0D, true),
        "tab" => (0x30, 0x09, 0x09, true),
        "backspace" => (0x33, 0x08, 0x7F, false),
        "escape" | "esc" => (0x35, 0x1B, 0x1B, false),
        "arrowleft" | "left" => (0x7B, 0x25, 0xF702, false),
        "arrowright" | "right" => (0x7C, 0x27, 0xF703, false),
        "arrowdown" | "down" => (0x7D, 0x28, 0xF701, false),
        "arrowup" | "up" => (0x7E, 0x26, 0xF700, false),
        _ => return None,
    })
}

pub fn named_key_events(name: &str) -> Option<Vec<KeyEvent>> {
    let (native, windows, ch, sends_char) = named_key(name)?;
    let mut events = vec![key(KeyEventType::RAWKEYDOWN, native, windows, ch, 0)];
    if sends_char {
        events.push(key(KeyEventType::CHAR, native, windows, ch, 0));
    }
    events.push(key(KeyEventType::KEYUP, native, windows, ch, 0));
    Some(events)
}
