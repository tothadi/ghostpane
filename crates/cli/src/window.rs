//! The optional window: shows one tab's off-screen frames and forwards the user's own mouse and
//! keyboard to it (takeover) through the same host-event path as the agent's input.

use ghostpane_core::{Runtime, TabId};
use ghostpane_engine::browser::Viewport;
use ghostpane_engine::cef::{ImplBrowserHost, PaintElementType};
use ghostpane_engine::input;
use ghostpane_ui::{Gpu, View};
use std::sync::Arc;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::window::Window;

#[derive(Default)]
pub struct WindowHost {
    gpu: Option<Gpu>,
    view: Option<View>,
    /// Last cursor position of the user's own mouse in the window (CSS pixels).
    user_cursor: (i32, i32),
    /// The title the window shows (the page's title).
    title: String,
    /// The agent marks last drawn, and whether they were still animating.
    marks_seq: u64,
    animating: bool,
}

impl WindowHost {
    /// Opens the window on `tab`, sized like the tab's viewport (or `default_size`).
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
        let (width, height) = tab
            .and_then(|t| runtime.tab(t).ok())
            .and_then(|t| t.page().viewport.get())
            .map_or(default_size, |vp| (vp.width, vp.height));
        self.title = window_title(runtime, tab);
        let attrs = platform::attributes(Window::default_attributes())
            .with_title(&self.title)
            .with_inner_size(LogicalSize::new(width, height));
        let window = Arc::new(event_loop.create_window(attrs).map_err(|e| format!("show: {e}"))?);
        let gpu = self.gpu.get_or_insert_with(Gpu::new);
        self.view = Some(View::new(gpu, window.clone()));
        if let Some(tab) = tab {
            self.fit(runtime, tab, window.scale_factor() as f32);
        }
        platform::bring_to_front(&window);
        window.request_redraw();
        Ok(())
    }

    /// Closes the window; the session keeps running off-screen.
    pub fn hide(&mut self) {
        self.view = None;
    }

    /// Switches the window to another tab.
    pub fn follow(&mut self, runtime: &mut Runtime, tab: Option<TabId>) {
        let Some(view) = self.view.as_mut() else { return };
        view.invalidate();
        let scale = view.window.scale_factor() as f32;
        if let Some(tab) = tab {
            self.fit(runtime, tab, scale);
        }
    }

    /// Gives the tab the window's size and scale, so its frames map 1:1 onto the window's pixels.
    fn fit(&mut self, runtime: &mut Runtime, tab: TabId, scale: f32) {
        let Some(view) = self.view.as_ref() else { return };
        let logical = view.window.inner_size().to_logical::<f64>(scale as f64);
        if logical.width >= 1.0 && logical.height >= 1.0 {
            let vp = Viewport { width: logical.width as u32, height: logical.height as u32, scale };
            let _ = runtime.set_viewport(tab, vp);
        }
        if let Ok(t) = runtime.tab(tab)
            && let Some(host) = t.host()
        {
            host.invalidate(PaintElementType::VIEW);
        }
    }

    /// Keeps the window up to date with the tab: title, and a redraw when it painted a new frame.
    pub fn update(&mut self, runtime: &Runtime, tab: Option<TabId>) {
        let Some(view) = &self.view else { return };
        let title = window_title(runtime, tab);
        if title != self.title {
            view.window.set_title(&title);
            self.title = title;
        }
        let Some(t) = tab.and_then(|t| runtime.tab(t).ok()) else { return };
        if self.animating || t.marks().seq != self.marks_seq || view.needs_upload(&t.page().frame.borrow()) {
            view.window.request_redraw();
        }
    }

    /// Handles a window event for `tab`. Returns true when the user closed the window.
    pub fn handle_event(&mut self, runtime: &mut Runtime, tab: Option<TabId>, event: WindowEvent) -> bool {
        match event {
            WindowEvent::CloseRequested => {
                // Closing the window only hides the session.
                self.view = None;
                return true;
            }
            WindowEvent::RedrawRequested => {
                let Some(t) = tab.and_then(|t| runtime.tab(t).ok()) else { return false };
                if let (Some(view), Some(gpu)) = (self.view.as_mut(), self.gpu.as_mut()) {
                    self.animating = view.render(gpu, &t.page().frame.borrow(), Some(t.marks()));
                    self.marks_seq = t.marks().seq;
                }
            }
            WindowEvent::Resized(size) => {
                let (Some(view), Some(gpu)) = (self.view.as_mut(), self.gpu.as_ref()) else { return false };
                view.resize(gpu, size.width, size.height);
                let scale = view.window.scale_factor() as f32;
                if let Some(tab) = tab {
                    self.fit(runtime, tab, scale);
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let Some(tab) = tab {
                    self.fit(runtime, tab, scale_factor as f32);
                }
            }
            // User takeover: the user's own input travels the same host-event path.
            WindowEvent::CursorMoved { position, .. } => {
                let scale = self.scale();
                let (x, y) = ((position.x / scale) as i32, (position.y / scale) as i32);
                self.user_cursor = (x, y);
                Self::user_step(runtime, tab, input::Step::MouseMove { x, y, modifiers: 0 });
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                let (x, y) = self.user_cursor;
                let step = match state {
                    ElementState::Pressed => input::Step::MouseDown { x, y },
                    ElementState::Released => input::Step::MouseUp { x, y },
                };
                Self::user_step(runtime, tab, step);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => ((x * 40.0) as i32, (y * 40.0) as i32),
                    MouseScrollDelta::PixelDelta(p) => {
                        let scale = self.scale();
                        ((p.x / scale) as i32, (p.y / scale) as i32)
                    }
                };
                let (x, y) = self.user_cursor;
                Self::user_step(runtime, tab, input::Step::Wheel { x, y, dx, dy });
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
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
                if let (Some(events), Some(tab)) = (events, tab) {
                    let _ = runtime.send_keys_now(tab, events);
                }
            }
            _ => {}
        }
        false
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

/// "Page title – ghostpane", like Chrome's "Page title - Google Chrome"; the URL until the page has
/// a title.
fn window_title(runtime: &Runtime, tab: Option<TabId>) -> String {
    let page = tab.and_then(|t| runtime.tab(t).ok()).map(|t| {
        let title = t.title();
        if title.is_empty() { t.url() } else { title }
    });
    match page {
        Some(page) if !page.is_empty() => format!("{page} – ghostpane"),
        _ => "ghostpane".into(),
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use objc2_app_kit::{NSApplication, NSView};
    use objc2_foundation::MainThreadMarker;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::{Window, WindowAttributes};

    pub fn attributes(attrs: WindowAttributes) -> WindowAttributes {
        attrs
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
}
