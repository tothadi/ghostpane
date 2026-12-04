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
        let attrs = Window::default_attributes()
            .with_title("ghostpane")
            .with_inner_size(LogicalSize::new(width, height));
        let window = Arc::new(event_loop.create_window(attrs).map_err(|e| format!("show: {e}"))?);
        let gpu = self.gpu.get_or_insert_with(Gpu::new);
        self.view = Some(View::new(gpu, window.clone()));
        if let Some(tab) = tab {
            self.fit(runtime, tab, window.scale_factor() as f32);
        }
        window.focus_window();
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

    /// Asks for a redraw when the tab painted a new frame.
    pub fn redraw_if_needed(&self, runtime: &Runtime, tab: Option<TabId>) {
        let (Some(view), Some(t)) = (&self.view, tab.and_then(|t| runtime.tab(t).ok())) else { return };
        if view.needs_upload(&t.page().frame.borrow()) {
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
                    view.render(gpu, &t.page().frame.borrow());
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
