//! The window's chrome around the page: a tab strip on top and the agent's timeline on the right.
//! Quiet graphite surfaces; the logo's green marks only what is selected or running.

use egui::{Align, Color32, CornerRadius, Frame, Label, Layout, Margin, RichText, ScrollArea, Sense, Stroke, Ui, vec2};
use ghostpane_core::{Action, Control, Question, TabId};
use std::time::{Instant, SystemTime};

/// Height of the tab strip and width of the timeline, in points (CSS pixels).
pub const TOP_BAR: f32 = 36.0;
pub const TIMELINE_WIDTH: f32 = 320.0;

const BG: Color32 = Color32::from_rgb(0x16, 0x19, 0x1d);
const RAISED: Color32 = Color32::from_rgb(0x22, 0x26, 0x2b);
const HAIRLINE: Color32 = Color32::from_rgba_premultiplied(18, 18, 18, 18);
const PRIMARY: Color32 = Color32::from_rgb(0xe6, 0xe8, 0xeb);
const SECONDARY: Color32 = Color32::from_rgb(0xa3, 0xaa, 0xb3);
const MUTED: Color32 = Color32::from_rgb(0x6f, 0x77, 0x81);
const ACCENT: Color32 = Color32::from_rgb(0x10, 0xb9, 0x81);
const ERROR: Color32 = Color32::from_rgb(0xe0, 0x6c, 0x63);
/// A step after which a pair's pages differed.
const DIFFERS: Color32 = Color32::from_rgb(0xe1, 0x1d, 0x48);

/// What the chrome shows.
pub struct Chrome<'a> {
    pub tabs: &'a [(TabId, String)],
    pub shown: Option<TabId>,
    pub timeline: &'a [Action],
    pub control: &'a Control,
    /// Domains waiting for the user's approval, oldest first.
    pub questions: &'a [Question],
}

/// What the user asked for in the chrome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiAction {
    ShowTab(TabId),
    /// The user gives control back to the agent.
    HandBack,
    /// The user's answer about a domain: allow or deny, for this run or always.
    Approve { host: String, allow: bool, always: bool },
}

pub fn style(ctx: &egui::Context) {
    // The chrome is always dark, whatever the system theme.
    ctx.set_theme(egui::Theme::Dark);
    ctx.style_mut_of(egui::Theme::Dark, |style| {
        let v = &mut style.visuals;
        *v = egui::Visuals::dark();
        v.panel_fill = BG;
        v.override_text_color = None;
        v.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
        v.widgets.inactive.fg_stroke = Stroke::new(1.0, SECONDARY);
        v.widgets.hovered.weak_bg_fill = RAISED;
        v.widgets.hovered.fg_stroke = Stroke::new(1.0, PRIMARY);
        v.widgets.hovered.bg_stroke = Stroke::NONE;
        v.widgets.active.weak_bg_fill = RAISED;
        v.widgets.active.bg_stroke = Stroke::NONE;
        v.selection.bg_fill = RAISED;
        v.selection.stroke = Stroke::new(1.0, PRIMARY);
        for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active] {
            w.corner_radius = CornerRadius::same(6);
        }
        style.spacing.button_padding = vec2(10.0, 4.0);
        style.spacing.item_spacing = vec2(4.0, 4.0);
    });
}

/// The colour of a pair's page labels.
pub fn label_color() -> Color32 {
    SECONDARY
}

/// The tab strip. Returns the actions the user took. `compare`: a pair is shown; whether its last step differed and
/// the switch for framing the differences.
pub fn top_bar(
    ui: &mut Ui,
    chrome: &Chrome,
    timeline_open: &mut bool,
    compare: Option<(bool, &mut bool)>,
    actions: &mut Vec<UiAction>,
) {
    let frame = Frame::new().fill(BG).inner_margin(Margin::symmetric(8, 0)).stroke(Stroke::new(1.0, HAIRLINE));
    egui::Panel::top("tabs").exact_size(TOP_BAR).resizable(false).frame(frame).show(ui, |ui| {
        ui.horizontal_centered(|ui| {
            for (id, title) in chrome.tabs {
                let selected = chrome.shown == Some(*id);
                let text = RichText::new(short(title, 32)).size(13.0).color(if selected { PRIMARY } else { SECONDARY });
                let response = ui.selectable_label(selected, text);
                if selected {
                    // The shown tab carries the accent as a short underline.
                    let r = response.rect;
                    ui.painter().hline(r.x_range().shrink(10.0), r.bottom() + 3.0, Stroke::new(2.0, ACCENT));
                }
                if response.clicked() && !selected {
                    actions.push(UiAction::ShowTab(*id));
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let text = RichText::new("Timeline").size(13.0).color(if *timeline_open { PRIMARY } else { SECONDARY });
                if ui.selectable_label(*timeline_open, text).clicked() {
                    *timeline_open = !*timeline_open;
                }
                if let Some((differs, open)) = compare {
                    let color = if *open { PRIMARY } else { SECONDARY };
                    let text = RichText::new("Differences").size(13.0).color(color);
                    if ui.selectable_label(*open, text).clicked() {
                        *open = !*open;
                    }
                    let (word, color) = if differs { ("A and B differ", DIFFERS) } else { ("A and B match", ACCENT) };
                    ui.label(RichText::new(word).size(12.0).color(color));
                }
                if let Some(q) = chrome.questions.first() {
                    // Answers first: a page waits for them. The rightmost is the safe default.
                    ui.add_space(8.0);
                    for (label, allow, always) in [("Deny", false, false), ("Always", true, true), ("Allow", true, false)] {
                        let text = RichText::new(label).size(13.0);
                        let button = if label == "Allow" {
                            egui::Button::new(text.color(Color32::BLACK)).fill(ACCENT)
                        } else {
                            egui::Button::new(text.color(PRIMARY)).fill(RAISED)
                        };
                        if ui.add(button.corner_radius(CornerRadius::same(6))).clicked() {
                            actions.push(UiAction::Approve { host: q.host.clone(), allow, always });
                        }
                    }
                    ui.add_space(4.0);
                    let more = match chrome.questions.len() {
                        1 => String::new(),
                        n => format!(" (+{} more)", n - 1),
                    };
                    let label = ui.add(
                        Label::new(RichText::new(format!("Allow requests to {}?{more}", q.host)).size(13.0).color(PRIMARY))
                            .truncate(),
                    );
                    label.on_hover_text(&q.url);
                } else if let Control::User { request, .. } = chrome.control {
                    ui.add_space(8.0);
                    // The one primary action while the user drives: give control back.
                    let button = egui::Button::new(RichText::new("Hand back to agent").size(13.0).color(Color32::BLACK))
                        .fill(ACCENT)
                        .corner_radius(CornerRadius::same(6));
                    if ui.add(button).clicked() {
                        actions.push(UiAction::HandBack);
                    }
                    ui.add_space(4.0);
                    let (text, color) = match request {
                        Some(r) => (format!("Agent asks: {}", short(r, 90)), PRIMARY),
                        None => ("You have control".to_string(), SECONDARY),
                    };
                    let label = ui.add(Label::new(RichText::new(text).size(13.0).color(color)).truncate());
                    if let Some(r) = request {
                        label.on_hover_text(r.as_str());
                    }
                }
            });
        });
    });
}

/// The agent's actions, newest at the bottom.
pub fn timeline(ui: &mut Ui, chrome: &Chrome) {
    let frame = Frame::new().fill(BG).inner_margin(Margin::same(12)).stroke(Stroke::new(1.0, HAIRLINE));
    egui::Panel::right("timeline").exact_size(TIMELINE_WIDTH).resizable(false).frame(frame).show(ui, |ui| {
        ui.label(RichText::new("Timeline").size(12.0).color(SECONDARY));
        ui.add_space(8.0);
        if chrome.timeline.is_empty() {
            ui.label(RichText::new("The agent's actions show up here").size(13.0).color(MUTED));
            return;
        }
        let now = (Instant::now(), SystemTime::now());
        ScrollArea::vertical().stick_to_bottom(true).auto_shrink(false).show(ui, |ui| {
            for action in chrome.timeline {
                row(ui, action, chrome.shown, now);
            }
        });
    });
}

fn row(ui: &mut Ui, a: &Action, shown: Option<TabId>, now: (Instant, SystemTime)) {
    let what = format!("{} {}", a.tool, a.detail).trim().to_string();
    let (title, meta) = match &a.reason {
        Some(reason) => (reason.clone(), what),
        None => (what, String::new()),
    };
    let tab = match a.tab {
        Some(t) if Some(t) != shown => format!("tab {t} · "),
        _ => String::new(),
    };
    ui.horizontal_top(|ui| {
        // Status: running is the accent, failed is red, done is quiet.
        let color = match &a.outcome {
            None => ACCENT,
            Some(Ok(())) => MUTED,
            Some(Err(_)) => ERROR,
        };
        let (dot, _) = ui.allocate_exact_size(vec2(10.0, 18.0), Sense::hover());
        ui.painter().circle_filled(dot.center(), 3.0, color);
        ui.vertical(|ui| {
            ui.add(Label::new(RichText::new(title).size(13.0).color(PRIMARY)).wrap());
            let meta = format!("{}  {tab}{meta}", clock(a.at, now));
            ui.add(Label::new(RichText::new(meta).size(11.0).monospace().color(MUTED)).truncate());
            match a.differs {
                Some(true) => {
                    ui.label(RichText::new("A and B differ").size(11.0).color(DIFFERS));
                }
                Some(false) => {
                    ui.label(RichText::new("A and B match").size(11.0).color(MUTED));
                }
                None => {}
            }
            if let Some(Err(e)) = &a.outcome {
                ui.add(Label::new(RichText::new(short(e, 200)).size(11.0).color(ERROR)).wrap());
            }
        });
    });
    ui.add_space(10.0);
}

fn short(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max).collect::<String>())
    }
}

/// Local wall-clock time of `at` as HH:MM:SS.
fn clock(at: Instant, now: (Instant, SystemTime)) -> String {
    let when = now.1 - now.0.duration_since(at);
    let secs = when.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    let (h, m, s) = local_hms(secs);
    format!("{h:02}:{m:02}:{s:02}")
}

#[cfg(unix)]
fn local_hms(secs: i64) -> (i32, i32, i32) {
    let t = secs as libc::time_t;
    // SAFETY: localtime_r only writes the `tm` we pass.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return utc_hms(secs);
    }
    (tm.tm_hour, tm.tm_min, tm.tm_sec)
}

#[cfg(not(unix))]
fn local_hms(secs: i64) -> (i32, i32, i32) {
    utc_hms(secs)
}

fn utc_hms(secs: i64) -> (i32, i32, i32) {
    let day = secs.rem_euclid(86_400) as i32;
    (day / 3600, day / 60 % 60, day % 60)
}
