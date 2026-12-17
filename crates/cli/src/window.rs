//! The optional window: shows one tab's off-screen frames and forwards the user's own mouse and
//! keyboard to it (takeover) through the same host-event path as the agent's input.

use ghostpane_core::{Runtime, TabId};
use ghostpane_engine::browser::Viewport;
use ghostpane_engine::cef::{ImplBrowserHost, PaintElementType};
use ghostpane_engine::input;
use ghostpane_ui::{Chrome, Gpu, Model, PageView, UiAction, View};
use std::sync::Arc;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::window::Window;

#[derive(Default)]
pub struct WindowHost {
    gpu: Option<Gpu>,
    view: Option<View>,
    /// Last position of the user's own mouse over a page (its tab, CSS pixels), `None` outside them.
    user_cursor: Option<(TabId, i32, i32)>,
    /// The title the window shows (the page's title).
    title: String,
    /// What was last drawn, to tell when to redraw.
    marks_seq: u64,
    timeline_seq: u64,
    tab_count: usize,
    policy_seq: u64,
    animating: bool,
    /// What the user asked for in the chrome, applied in [`WindowHost::update`].
    actions: Vec<UiAction>,
    /// The tab the user's last click went to: their keys go there (a pair shows two).
    key_tab: Option<TabId>,
    /// The shown pair's last step, to redraw when another is compared.
    diff_seq: u64,
}

/// The tabs the window shows for `tab`: the tab, or both tabs of its pair (A first).
fn shown_tabs(runtime: &Runtime, tab: Option<TabId>) -> Vec<TabId> {
    let Some(tab) = tab else { return Vec::new() };
    match runtime.pair_of(tab).and_then(|p| runtime.pair(p).ok()) {
        Some(p) => vec![p.a, p.b],
        None => vec![tab],
    }
}

/// Whether the window shows the pages at their own size, scaled down to fit (a pair, or a tab whose size the
/// agent chose), instead of fitting the tab's viewport to the window.
fn fixed_layout(runtime: &Runtime, tab: Option<TabId>) -> bool {
    let shown = shown_tabs(runtime, tab);
    shown.len() == 2 || shown.first().and_then(|t| runtime.tab(*t).ok()).is_some_and(|t| t.fixed_size())
}

/// A tab's page size (CSS pixels).
fn page_size(runtime: &Runtime, tab: TabId) -> (u32, u32) {
    runtime.tab(tab).ok().and_then(|t| t.page().viewport.get()).map_or((1, 1), |vp| (vp.width, vp.height))
}

impl WindowHost {
    /// Opens the window on `tab`: its viewport (or `default_size`) plus the chrome around it.
    pub fn show(
        &mut self,
        event_loop: &ActiveEventLoop,
        runtime: &mut Runtime,
        tab: Option<TabId>,
        default_size: (u32, u32),
    ) -> Result<(), String> {
        if self.view.is_some() {
            self.follow(runtime, tab);
            return Ok(());
        }
        let page = tab
            .and_then(|t| runtime.tab(t).ok())
            .and_then(|t| t.page().viewport.get())
            .map_or(default_size, |vp| (vp.width, vp.height));
        let (width, height) = if shown_tabs(runtime, tab).len() == 2 {
            View::window_size_for_pair(page, true)
        } else if fixed_layout(runtime, tab) {
            View::window_size_for_fixed(page, true)
        } else {
            View::window_size_for(page, true)
        };
        self.title = window_title(runtime, tab);
        platform::set_window_shown(true);
        let attrs = platform::attributes(Window::default_attributes())
            .with_title(&self.title)
            .with_inner_size(LogicalSize::new(width, height));
        let window = Arc::new(event_loop.create_window(attrs).map_err(|e| format!("show: {e}"))?);
        let gpu = self.gpu.get_or_insert_with(Gpu::new);
        self.view = Some(View::new(gpu, window.clone()));
        self.fit(runtime, tab);
        platform::bring_to_front(&window);
        window.request_redraw();
        Ok(())
    }

    pub fn is_shown(&self) -> bool {
        self.view.is_some()
    }

    /// Closes the window; the session keeps running off-screen.
    pub fn hide(&mut self) {
        if self.view.take().is_some() {
            platform::set_window_shown(false);
        }
    }

    /// Switches the window to another tab. Without one (the last tab closed) the window closes like with its close
    /// button, and control goes back to the agent: an empty window has nothing to show or take over, and the next
    /// `show` opens it again.
    pub fn follow(&mut self, runtime: &mut Runtime, tab: Option<TabId>) {
        if tab.is_none() {
            if self.view.is_some() {
                self.hide();
                runtime.hand_back();
            }
            return;
        }
        let Some(view) = self.view.as_mut() else { return };
        view.invalidate();
        self.fit(runtime, tab);
    }

    /// Gives the tab the page area's size and the window's scale, so its frames map 1:1 onto the
    /// window's pixels. A pair's tabs keep their size (both must stay alike), and so does a tab whose size the
    /// agent chose; the window scales them.
    fn fit(&mut self, runtime: &mut Runtime, tab: Option<TabId>) {
        let (Some(view), Some(tab)) = (self.view.as_ref(), tab) else { return };
        if fixed_layout(runtime, Some(tab)) {
            return;
        }
        let rect = view.page_rect();
        let size = (rect.width().round() as u32, rect.height().round() as u32);
        let scale = view.window.scale_factor() as f32;
        let fitted = Viewport { width: size.0, height: size.1, scale };
        let current = runtime.tab(tab).ok().and_then(|t| t.page().viewport.get());
        if size.0 < 1 || size.1 < 1 || current == Some(fitted) {
            return;
        }
        let _ = runtime.set_viewport(tab, fitted);
        if let Ok(t) = runtime.tab(tab)
            && let Some(host) = t.host()
        {
            host.invalidate(PaintElementType::VIEW);
        }
    }

    /// Keeps the window up to date: applies what the user chose in the chrome, follows the page
    /// area's size, sets the title, and redraws when something changed.
    pub fn update(&mut self, runtime: &mut Runtime, tab: &mut Option<TabId>) {
        if self.view.is_none() {
            return;
        }
        for action in std::mem::take(&mut self.actions) {
            match action {
                UiAction::ShowTab(id) if runtime.tab(id).is_ok() => {
                    *tab = Some(id);
                    self.follow(runtime, *tab);
                }
                UiAction::ShowTab(_) => {}
                UiAction::HandBack => runtime.hand_back(),
                UiAction::Approve { host, allow, always } => runtime.answer_domain(&host, allow, always),
            }
        }
        // The timeline was opened or closed: the page area changed.
        self.fit(runtime, *tab);
        let Some(view) = &self.view else { return };
        let title = window_title(runtime, *tab);
        if title != self.title {
            view.window.set_title(&title);
            self.title = title;
        }
        // Covered by other windows or minimized: no redraws until it shows again (`set_occluded` redraws then).
        if view.occluded() {
            return;
        }
        let tab_count = runtime.tabs().count();
        let policy_seq = runtime.policy().map_or(0, |p| p.seq());
        let mut redraw = self.animating
            || runtime.timeline_seq() != self.timeline_seq
            || tab_count != self.tab_count
            || policy_seq != self.policy_seq;
        let mut marks_seq = 0;
        for (i, t) in shown_tabs(runtime, *tab).into_iter().enumerate() {
            if let Ok(t) = runtime.tab(t) {
                marks_seq += t.marks().seq;
                redraw |= view.needs_upload(i, &t.page().frame.borrow());
            }
        }
        let diff_seq = tab.and_then(|t| runtime.pair_of(t)).and_then(|p| runtime.pair(p).ok()?.diff.as_ref().map(|d| d.seq));
        redraw |= marks_seq != self.marks_seq || diff_seq.unwrap_or(0) != self.diff_seq;
        if redraw {
            view.window.request_redraw();
        }
    }

    fn redraw(&mut self, runtime: &Runtime, tab: Option<TabId>) {
        let (Some(view), Some(gpu)) = (self.view.as_mut(), self.gpu.as_mut()) else { return };
        let shown: Vec<&ghostpane_core::Tab> =
            shown_tabs(runtime, tab).into_iter().filter_map(|t| runtime.tab(t).ok()).collect();
        let pair = shown.len() == 2;
        let fixed = fixed_layout(runtime, tab);
        let tabs: Vec<(TabId, String)> = runtime
            .tabs()
            .map(|t| {
                let title = t.title();
                (t.id, if title.is_empty() { t.url() } else { title })
            })
            .collect();
        let frames: Vec<_> = shown.iter().map(|t| t.page().frame.borrow()).collect();
        let pages = shown
            .iter()
            .zip(&frames)
            .zip(["A", "B"])
            .map(|((t, frame), side)| PageView {
                frame: Some(&**frame),
                marks: Some(t.marks()),
                size: page_size(runtime, t.id),
                label: if pair {
                    Some(format!("{side} · {}", t.url()))
                } else if fixed {
                    let (w, h) = page_size(runtime, t.id);
                    Some(format!("{w}×{h}"))
                } else {
                    None
                },
            })
            .collect();
        let diff = tab.and_then(|t| runtime.pair_of(t)).and_then(|p| runtime.pair(p).ok()).and_then(|p| p.diff.as_ref());
        let questions = runtime.policy().map(|p| p.questions()).unwrap_or_default();
        let model = Model {
            pages,
            fixed,
            differences: if pair { Some(diff.map_or((false, &[][..]), |d| (d.differs, &d.regions[..]))) } else { None },
            chrome: Chrome {
                tabs: &tabs,
                shown: tab,
                timeline: runtime.timeline(),
                control: runtime.control(),
                questions: &questions,
            },
        };
        let rendered = view.render(gpu, &model);

        self.animating = rendered.animating;
        self.actions.extend(rendered.actions);
        self.marks_seq = shown.iter().map(|t| t.marks().seq).sum();
        self.diff_seq = diff.map_or(0, |d| d.seq);
        self.timeline_seq = runtime.timeline_seq();
        self.tab_count = tabs.len();
        self.policy_seq = runtime.policy().map_or(0, |p| p.seq());
    }

    /// Handles a window event for `tab`. Returns true when the user closed the window.
    pub fn handle_event(&mut self, runtime: &mut Runtime, tab: Option<TabId>, event: WindowEvent) -> bool {
        // The chrome sees every event first. Mouse input goes to the page when it is over the page
        // (egui's own verdict uses the pointer position of its last frame, which lags behind).
        let for_chrome = self.view.as_mut().is_some_and(|v| v.on_event(&event));

        match event {
            WindowEvent::CloseRequested => {
                // Closing the window only hides the session, and gives control back to the agent.
                self.view = None;
                platform::set_window_shown(false);
                runtime.hand_back();
                return true;
            }
            WindowEvent::RedrawRequested => self.redraw(runtime, tab),
            WindowEvent::Occluded(occluded) => {
                if let Some(view) = self.view.as_mut() {
                    view.set_occluded(occluded);
                }
            }
            WindowEvent::Resized(size) => {
                let (Some(view), Some(gpu)) = (self.view.as_mut(), self.gpu.as_ref()) else { return false };
                view.resize(gpu, size.width, size.height);
                self.fit(runtime, tab);
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                self.fit(runtime, tab);
            }
            // User takeover: the user's own input travels the same host-event path.
            WindowEvent::CursorMoved { position, .. } => {
                self.user_cursor = self.page_point(runtime, tab, position.x, position.y);
                if let Some((t, x, y)) = self.user_cursor {
                    Self::user_step(runtime, Some(t), input::Step::MouseMove { x, y, modifiers: 0 });
                }
            }
            WindowEvent::CursorLeft { .. } => self.user_cursor = None,
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                let Some((t, x, y)) = self.user_cursor else { return false };
                // Acting on the page takes control from the agent.
                runtime.user_takes_control();
                if state == ElementState::Pressed {
                    self.key_tab = Some(t);
                }
                let step = match state {
                    ElementState::Pressed => input::Step::MouseDown { x, y },
                    ElementState::Released => input::Step::MouseUp { x, y },
                };
                Self::user_step(runtime, Some(t), step);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let Some((t, x, y)) = self.user_cursor else { return false };
                runtime.user_takes_control();
                let zoom = self.slot_scale(runtime, tab, t) as f64;
                let (dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => ((x * 40.0) as i32, (y * 40.0) as i32),
                    MouseScrollDelta::PixelDelta(p) => {
                        let scale = self.scale() * zoom;
                        ((p.x / scale) as i32, (p.y / scale) as i32)
                    }
                };
                Self::user_step(runtime, Some(t), input::Step::Wheel { x, y, dx, dy });
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed && !for_chrome => {
                use winit::keyboard::{Key, NamedKey};
                let events = match &event.logical_key {
                    Key::Named(NamedKey::Enter) => input::named_key_events("enter"),
                    Key::Named(NamedKey::Tab) => input::named_key_events("tab"),
                    Key::Named(NamedKey::Backspace) => input::named_key_events("backspace"),
                    Key::Named(NamedKey::Escape) => input::named_key_events("escape"),
                    Key::Named(NamedKey::ArrowLeft) => input::named_key_events("left"),
                    Key::Named(NamedKey::ArrowRight) => input::named_key_events("right"),
                    Key::Named(NamedKey::ArrowUp) => input::named_key_events("up"),
                    Key::Named(NamedKey::ArrowDown) => input::named_key_events("down"),
                    _ => event.text.as_ref().map(|t| t.chars().flat_map(input::char_key_events).collect()),
                };
                // Keys go where the user last clicked; on a pair, page A until then.
                let shown = shown_tabs(runtime, tab);
                let target = self.key_tab.filter(|t| shown.contains(t)).or(shown.first().copied());
                if let (Some(events), Some(target)) = (events, target) {
                    runtime.user_takes_control();
                    let _ = runtime.send_keys_now(target, events);
                }
            }
            _ => {}
        }
        false
    }

    /// A window position (physical pixels) as a point on a shown page (its tab, CSS pixels), if it is over one.
    fn page_point(&self, runtime: &Runtime, tab: Option<TabId>, x: f64, y: f64) -> Option<(TabId, i32, i32)> {
        let view = self.view.as_ref()?;
        let scale = view.window.scale_factor();
        let p = egui_pos(x / scale, y / scale);
        let tabs = shown_tabs(runtime, tab);
        let sizes: Vec<(u32, u32)> = tabs.iter().map(|t| page_size(runtime, *t)).collect();
        let slots = view.slots(&sizes, fixed_layout(runtime, tab));
        tabs.iter().zip(slots).find(|(_, slot)| slot.rect.contains(p)).map(|(t, slot)| {
            let (px, py) = ((p.x - slot.rect.min.x) / slot.scale, (p.y - slot.rect.min.y) / slot.scale);
            (*t, px as i32, py as i32)
        })
    }

    /// How much a shown page is scaled down in the window (1 for a page that fills it).
    fn slot_scale(&self, runtime: &Runtime, tab: Option<TabId>, page: TabId) -> f32 {
        let Some(view) = self.view.as_ref() else { return 1.0 };
        let tabs = shown_tabs(runtime, tab);
        let sizes: Vec<(u32, u32)> = tabs.iter().map(|t| page_size(runtime, *t)).collect();
        tabs.iter()
            .zip(view.slots(&sizes, fixed_layout(runtime, tab)))
            .find(|(t, _)| **t == page)
            .map_or(1.0, |(_, s)| s.scale)
    }

    fn scale(&self) -> f64 {
        self.view.as_ref().map_or(1.0, |v| v.window.scale_factor())
    }

    fn user_step(runtime: &mut Runtime, tab: Option<TabId>, step: input::Step) {
        if let Some(tab) = tab {
            let _ = runtime.send_user_step(tab, step);
        }
    }
}

fn egui_pos(x: f64, y: f64) -> ghostpane_ui::Pos2 {
    ghostpane_ui::Pos2::new(x as f32, y as f32)
}

/// "Page title – GhostPane", like Chrome's "Page title - Google Chrome"; the URL until the page has
/// a title.
fn window_title(runtime: &Runtime, tab: Option<TabId>) -> String {
    let page = tab.and_then(|t| runtime.tab(t).ok()).map(|t| {
        let title = t.title();
        if title.is_empty() { t.url() } else { title }
    });
    match page {
        Some(page) if !page.is_empty() => format!("{page} – GhostPane"),
        _ => "GhostPane".into(),
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSView};
    use objc2_foundation::MainThreadMarker;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::{Window, WindowAttributes};

    pub fn attributes(attrs: WindowAttributes) -> WindowAttributes {
        attrs
    }

    /// GhostPane runs as an accessory app (no Dock icon, no menu bar; see `driver::new_event_loop`) and becomes a
    /// regular one while its window is shown, so the window has a Dock icon and is in the app switcher.
    pub fn set_window_shown(shown: bool) {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let policy = if shown { NSApplicationActivationPolicy::Regular } else { NSApplicationActivationPolicy::Accessory };
        NSApplication::sharedApplication(mtm).setActivationPolicy(policy);
    }

    /// `show` is a request from the agent while the user works in another app (the terminal, the
    /// editor). macOS no longer lets an app take the focus (`activateIgnoringOtherApps` is ignored
    /// since macOS 14), so the window is put in front of the other apps' windows without taking the
    /// keyboard; one click focuses it.
    pub fn bring_to_front(window: &Window) {
        window.focus_window();
        let Some(mtm) = MainThreadMarker::new() else { return };
        // SAFETY: on the main thread; the AppKit handle's view belongs to this window and lives as
        // long as `window`.
        unsafe {
            NSApplication::sharedApplication(mtm).activate();
            if let Ok(handle) = window.window_handle()
                && let RawWindowHandle::AppKit(h) = handle.as_raw()
                && let Some(ns_window) = h.ns_view.cast::<NSView>().as_ref().window()
            {
                ns_window.orderFrontRegardless();
            }
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod platform {
    use winit::platform::wayland::WindowAttributesExtWayland;
    use winit::platform::x11::WindowAttributesExtX11;
    use winit::window::{Icon, Window, WindowAttributes};

    /// The desktop matches windows to their `.desktop` file (and icon) by this name: the Wayland
    /// `app_id` and the X11 `WM_CLASS`.
    const APP_ID: &str = "ghostpane";

    pub fn attributes(attrs: WindowAttributes) -> WindowAttributes {
        let attrs = WindowAttributesExtWayland::with_name(attrs, APP_ID, APP_ID);
        let attrs = WindowAttributesExtX11::with_name(attrs, APP_ID, APP_ID);
        // X11 takes the icon from the window; Wayland only through the `.desktop` file.
        attrs.with_window_icon(icon())
    }

    pub fn bring_to_front(window: &Window) {
        window.focus_window();
    }

    pub fn set_window_shown(_shown: bool) {}

    /// The app icon at 256 px, from the 1024 px brand PNG.
    fn icon() -> Option<Icon> {
        const PNG: &[u8] = include_bytes!("../../../assets/brand/app-icon-1024.png");
        const FACTOR: u32 = 4;
        let mut decoder = png::Decoder::new(std::io::Cursor::new(PNG));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
        let mut reader = decoder.read_info().ok()?;
        let mut rgba = vec![0; reader.output_buffer_size()?];
        let info = reader.next_frame(&mut rgba).ok()?;
        if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
            return None;
        }
        let (w, h) = (info.width / FACTOR, info.height / FACTOR);
        let mut small = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                for c in 0..4 {
                    let mut acc = 0u32;
                    for dy in 0..FACTOR {
                        for dx in 0..FACTOR {
                            acc += rgba[(((y * FACTOR + dy) * info.width + x * FACTOR + dx) * 4 + c) as usize] as u32;
                        }
                    }
                    small[((y * w + x) * 4 + c) as usize] = (acc / (FACTOR * FACTOR)) as u8;
                }
            }
        }
        Icon::from_rgba(small, w, h).ok()
    }
}

#[cfg(not(unix))]
mod platform {
    use winit::window::{Window, WindowAttributes};

    pub fn attributes(attrs: WindowAttributes) -> WindowAttributes {
        attrs
    }

    pub fn bring_to_front(window: &Window) {
        window.focus_window();
    }

    pub fn set_window_shown(_shown: bool) {}
}
