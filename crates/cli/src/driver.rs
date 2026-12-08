//! Runs CEF and the app together.
//!
//! With a display, winit owns the event loop (`run_app`) and wakes the app every [`TICK`]. On macOS
//! CEF's work runs from a run-loop timer instead of the app's callbacks: `CefDoMessageLoopWork`
//! also dequeues native events and dispatches them to our window, and winit drops events that arrive
//! while its handler isn't installed (in pump mode that lost mouse presses and releases). Without a
//! display (Linux servers), a plain loop drives CEF and the app.

use ghostpane_engine::Engine;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::platform::run_on_demand::EventLoopExtRunOnDemand;
use winit::window::WindowId;

const TICK: Duration = Duration::from_millis(8);

pub trait App: ApplicationHandler {
    /// One round of work without a display.
    fn tick_headless(&mut self);
    /// The app is done; the driver returns.
    fn finished(&self) -> bool;
}

/// Runs until the app is finished, then drops it and shuts CEF down. The event loop lives until
/// after the shutdown: CEF still dispatches native events while it shuts down, and winit's
/// application object needs its delegate for them.
pub fn run<A: App>(engine: Engine, mut app: A) {
    let mut event_loop = match new_event_loop() {
        Ok(event_loop) => event_loop,
        Err(e) => {
            eprintln!("no display ({e}): running without a window");
            while !app.finished() {
                engine.do_work();
                app.tick_headless();
                std::thread::sleep(TICK);
            }
            drop(app);
            engine.shutdown();
            return;
        }
    };
    {
        #[cfg(target_os = "macos")]
        let _cef = mac::CefTimer::start(TICK);
        if let Err(e) = event_loop.run_app_on_demand(&mut Runner { app: &mut app }) {
            eprintln!("event loop: {e}");
        }
    }
    drop(app);
    engine.shutdown();
    drop(event_loop);
}

/// macOS: GhostPane starts as an accessory app, without a Dock icon or a menu bar: it runs in the background (the
/// service runs all day), and the window turns it into a regular app while it is shown (`window::platform`).
#[cfg(target_os = "macos")]
fn new_event_loop() -> Result<EventLoop<()>, winit::error::EventLoopError> {
    use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
    EventLoop::builder().with_activation_policy(ActivationPolicy::Accessory).build()
}

#[cfg(not(target_os = "macos"))]
fn new_event_loop() -> Result<EventLoop<()>, winit::error::EventLoopError> {
    EventLoop::new()
}

struct Runner<'a, A> {
    app: &'a mut A,
}

impl<A: App> ApplicationHandler for Runner<'_, A> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        self.app.resumed(event_loop);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        self.app.window_event(event_loop, id, event);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(not(target_os = "macos"))]
        ghostpane_engine::cef::do_message_loop_work();
        self.app.about_to_wait(event_loop);
        if self.app.finished() {
            event_loop.exit();
        } else {
            event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + TICK));
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2_foundation::{NSRunLoop, NSRunLoopCommonModes, NSTimer};
    use std::ptr::NonNull;
    use std::time::Duration;

    /// Calls `CefDoMessageLoopWork` from the main run loop, in every mode (also while a window is
    /// being resized), until dropped.
    pub struct CefTimer(Retained<NSTimer>);

    impl CefTimer {
        pub fn start(interval: Duration) -> Self {
            let block = RcBlock::new(|_: NonNull<NSTimer>| ghostpane_engine::cef::do_message_loop_work());
            // SAFETY: on the main thread; the run loop retains the timer until it is invalidated.
            unsafe {
                let timer = NSTimer::timerWithTimeInterval_repeats_block(interval.as_secs_f64(), true, &block);
                NSRunLoop::currentRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
                CefTimer(timer)
            }
        }
    }

    impl Drop for CefTimer {
        fn drop(&mut self) {
            // SAFETY: invalidating a timer we own, on the main thread.
            unsafe { self.0.invalidate() };
        }
    }
}
