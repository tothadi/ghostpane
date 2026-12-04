//! ghostpane M0 spike: one off-screen CEF browser, driven by line commands on stdin, with an optional
//! window that can be opened and closed without touching the session.
//!
//! The same binary is the CEF subprocess entry point (renderer, GPU, utility helpers).

mod browser;
mod display;
mod input;
mod view;

use browser::{NetStore, PageState, Viewport};
use display::Display;
use cef::*;
use input::Scheduler;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use view::{Gpu, View};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::platform::pump_events::{EventLoopExtPumpEvents, PumpStatus};
use winit::window::{Window, WindowId};

const USAGE: &str = "usage: ghostpane [--show] [--profile NAME] [--size WxH] [URL]

Commands on stdin, one per line (coordinates in CSS pixels):
  goto URL | show | hide | click X Y | move X Y | type TEXT | press KEY | scroll DY [DX]
  wait MS | wait-load | wait-input | shot PATH | net | net-get ID [PATH] | quit";

fn main() -> ExitCode {
    let args = args::Args::new();
    if std::env::args().any(|a| a.starts_with("--type=")) {
        run_subprocess(&args)
    } else {
        match Options::parse() {
            Ok(opts) => run_browser(&args, opts),
            Err(msg) => {
                eprintln!("{msg}\n\n{USAGE}");
                ExitCode::from(2)
            }
        }
    }
}

fn run_subprocess(args: &args::Args) -> ExitCode {
    #[cfg(target_os = "macos")]
    let _sandbox = {
        let mut sandbox = sandbox::Sandbox::new();
        sandbox.initialize(args.as_main_args());
        sandbox
    };
    #[cfg(target_os = "macos")]
    let _loader = load_framework(true);
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
    let mut app = GpApp::new();
    let code = execute_process(
        Some(args.as_main_args()),
        Some(&mut app),
        std::ptr::null_mut(),
    );
    ExitCode::from(code.clamp(0, 255) as u8)
}

#[cfg(target_os = "macos")]
fn load_framework(helper: bool) -> library_loader::LibraryLoader {
    let exe = std::env::current_exe().expect("no current exe");
    let loader = library_loader::LibraryLoader::new(&exe, helper);
    assert!(
        loader.load(),
        "cannot load the CEF framework (run ghostpane from its .app bundle)"
    );
    loader
}

struct Options {
    url: String,
    show: bool,
    profile: String,
    size: (u32, u32),
}

impl Options {
    fn parse() -> Result<Self, String> {
        let mut opts = Options {
            url: "about:blank".into(),
            show: false,
            profile: "spike".into(),
            size: (1280, 800),
        };
        let mut it = std::env::args().skip(1);
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "--show" => opts.show = true,
                "--profile" => opts.profile = it.next().ok_or("--profile needs a name")?,
                "--size" => {
                    let v = it.next().ok_or("--size needs WxH")?;
                    let (w, h) = v.split_once('x').ok_or("--size needs WxH")?;
                    opts.size = (
                        w.parse().map_err(|_| "bad width")?,
                        h.parse().map_err(|_| "bad height")?,
                    );
                }
                "-h" | "--help" => return Err("ghostpane M0 spike".into()),
                s if s.starts_with('-') => return Err(format!("unknown option {s}")),
                s => opts.url = s.to_string(),
            }
        }
        if opts.profile.contains(['/', '\\']) || opts.profile.starts_with('.') {
            return Err("profile name must be a plain name".into());
        }
        Ok(opts)
    }
}

fn run_browser(args: &args::Args, opts: Options) -> ExitCode {
    #[cfg(target_os = "macos")]
    let _loader = load_framework(false);
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);

    let mut app = GpApp::new();
    let code = execute_process(
        Some(args.as_main_args()),
        Some(&mut app),
        std::ptr::null_mut(),
    );
    assert_eq!(code, -1, "browser process expected");

    let profile_dir = std::env::current_dir()
        .expect("no cwd")
        .join("profiles")
        .join(&opts.profile);
    std::fs::create_dir_all(&profile_dir).expect("cannot create profile directory");
    let profile = CefString::from(profile_dir.to_string_lossy().as_ref());
    // Same UI locale and Accept-Language as Chrome on this machine (e.g. `hu-HU` and
    // `hu-HU,hu,en-US,en`), instead of CEF's en-US default.
    let languages = display::preferred_languages();
    let settings = Settings {
        locale: CefString::from(languages[0].as_str()),
        accept_language_list: CefString::from(display::accept_language_list(&languages).as_str()),
        windowless_rendering_enabled: 1,
        external_message_pump: 1,
        // Our own switches only (see on_before_command_line_processing); nothing from argv.
        command_line_args_disabled: 1,
        root_cache_path: profile.clone(),
        cache_path: profile,
        persist_session_cookies: 1,
        ..Default::default()
    };
    if initialize(
        Some(args.as_main_args()),
        Some(&settings),
        Some(&mut app),
        std::ptr::null_mut(),
    ) != 1
    {
        eprintln!("CEF initialization failed");
        return ExitCode::FAILURE;
    }
    eprintln!("profile: {}", profile_dir.display());

    let rx = spawn_stdin_reader();
    let mut controller = Controller::new(opts, rx);
    // Without a display server (e.g. a Linux server) there is no event loop: the session runs the
    // same way, only `show` is unavailable.
    let mut event_loop = match EventLoop::new() {
        Ok(event_loop) => Some(event_loop),
        Err(e) => {
            eprintln!("no display ({e}): running without a window");
            None
        }
    };
    loop {
        do_message_loop_work();
        match event_loop.as_mut() {
            Some(event_loop) => {
                if let PumpStatus::Exit(_) =
                    event_loop.pump_app_events(Some(Duration::ZERO), &mut controller)
                {
                    break;
                }
            }
            None => controller.tick(None),
        }
        if controller.finished() {
            break;
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    shutdown();
    ExitCode::SUCCESS
}

fn spawn_stdin_reader() -> Receiver<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    rx
}

// ---------------------------------------------------------------------------------------------
// CEF application

wrap_app! {
    struct GpApp;

    impl App {
        fn on_before_command_line_processing(
            &self,
            _process_type: Option<&CefStringUtf16>,
            command_line: Option<&mut CommandLine>,
        ) {
            let Some(cl) = command_line else { return };
            // Never a remote-debugging port or automation switches: see CLAUDE.md.
            cl.append_switch(Some(&"no-startup-window".into()));
            cl.append_switch(Some(&"noerrdialogs".into()));
            cl.append_switch(Some(&"hide-crash-restore-bubble".into()));
            // Spike only: avoids the macOS keychain prompt; cookies are encrypted with a fixed key.
            cl.append_switch(Some(&"use-mock-keychain".into()));
            // CEF answers every media permission check with "allowed" (libcef media_access_query.cc,
            // CheckMediaAccessPermission), so enumerateDevices would list every camera, microphone
            // and speaker before any permission, unlike Chrome. This content switch makes the check
            // answer "not allowed" instead; getUserMedia is then denied at once, as for a user who
            // blocked capture. Replace with a CEF patch if we move to a custom build.
            cl.append_switch_with_value(
                Some(&"use-fake-ui-for-media-stream".into()),
                Some(&"deny".into()),
            );
            // Linux without a display server: Chromium's headless Ozone platform instead of X11 or
            // Wayland, which would fail to initialize (rendering is off-screen anyway). ANGLE's
            // default GL backend also wants an X display, so it runs on Vulkan: the real GPU if
            // there is one, CEF's bundled SwiftShader otherwise.
            #[cfg(target_os = "linux")]
            if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
                cl.append_switch_with_value(Some(&"ozone-platform".into()), Some(&"headless".into()));
                cl.append_switch_with_value(Some(&"use-angle".into()), Some(&"vulkan".into()));
                cl.append_switch_with_value(Some(&"enable-features".into()), Some(&"Vulkan".into()));
            }
            // Development only: extra Chromium switches for experiments, e.g. GPU backends on Linux
            // ("use-angle=vulkan enable-features=Vulkan"). Control-layer switches stay forbidden.
            if let Ok(extra) = std::env::var("GHOSTPANE_CHROMIUM_SWITCHES") {
                for switch in extra.split_whitespace() {
                    let (name, value) = switch.split_once('=').unwrap_or((switch, ""));
                    let name = name.trim_start_matches('-');
                    if name.contains("remote-debugging") || name == "enable-automation" {
                        eprintln!("ignoring forbidden switch {name}");
                        continue;
                    }
                    if value.is_empty() {
                        cl.append_switch(Some(&name.into()));
                    } else {
                        cl.append_switch_with_value(Some(&name.into()), Some(&value.into()));
                    }
                }
            }
            if std::env::var_os("GHOSTPANE_CEF_LOG").is_some() {
                cl.append_switch_with_value(Some(&"enable-logging".into()), Some(&"stderr".into()));
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Controller: commands, input scheduling and the optional window

enum Command {
    Goto(String),
    Show,
    Hide,
    Click(i32, i32),
    Move(i32, i32),
    Type(String),
    Press(String),
    Scroll(i32, i32),
    Wait(u64),
    WaitLoad,
    WaitInput,
    Shot(PathBuf),
    Net,
    NetGet(usize, Option<PathBuf>),
    Quit,
}

fn parse_command(line: &str) -> Result<Option<Command>, String> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return Ok(None);
    }
    let (cmd, rest) = line.split_once(' ').unwrap_or((line, ""));
    let rest = rest.trim();
    let nums = |n: usize| -> Result<Vec<i32>, String> {
        let v: Vec<i32> = rest
            .split_whitespace()
            .map(|s| s.parse::<i32>())
            .collect::<Result<_, _>>()
            .map_err(|_| format!("{cmd}: expected numbers"))?;
        if v.len() < n {
            Err(format!("{cmd}: expected {n} numbers"))
        } else {
            Ok(v)
        }
    };
    Ok(Some(match cmd {
        "goto" if !rest.is_empty() => Command::Goto(rest.into()),
        "show" => Command::Show,
        "hide" => Command::Hide,
        "click" => {
            let v = nums(2)?;
            Command::Click(v[0], v[1])
        }
        "move" => {
            let v = nums(2)?;
            Command::Move(v[0], v[1])
        }
        "type" => Command::Type(rest.into()),
        "press" if !rest.is_empty() => Command::Press(rest.into()),
        "scroll" => {
            let v = nums(1)?;
            Command::Scroll(v.get(1).copied().unwrap_or(0), v[0])
        }
        "wait" => Command::Wait(nums(1)?[0].max(0) as u64),
        "wait-load" => Command::WaitLoad,
        "wait-input" => Command::WaitInput,
        "shot" if !rest.is_empty() => Command::Shot(rest.into()),
        "net" => Command::Net,
        "net-get" => {
            let mut parts = rest.split_whitespace();
            let id = parts
                .next()
                .and_then(|s| s.parse().ok())
                .ok_or("net-get: expected an id")?;
            Command::NetGet(id, parts.next().map(PathBuf::from))
        }
        "quit" => Command::Quit,
        _ => return Err(format!("unknown command: {line}")),
    }))
}

enum Block {
    Until(Instant),
    Load { since: Instant },
    Input,
}

struct Controller {
    opts: Options,
    rx: Receiver<String>,
    page: Rc<PageState>,
    display: Display,
    net: NetStore,
    browser: Option<Browser>,
    sched: Scheduler,
    commands: VecDeque<Command>,
    block: Option<Block>,
    gpu: Option<Gpu>,
    view: Option<View>,
    /// Last cursor position of the user's own mouse in the window (CSS pixels).
    user_cursor: (i32, i32),
    quitting: Option<Instant>,
}

impl Controller {
    fn new(opts: Options, rx: Receiver<String>) -> Self {
        let page = Rc::new(PageState::default());
        let display = Display::main();
        page.viewport.set(Some(Viewport {
            width: opts.size.0,
            height: opts.size.1,
            scale: display.scale,
        }));
        page.nav_pending.set(true);
        let mut commands = VecDeque::new();
        if opts.show {
            commands.push_back(Command::Show);
        }
        Self {
            opts,
            rx,
            page,
            display,
            net: Arc::new(Mutex::new(Vec::new())),
            browser: None,
            sched: Scheduler::new(),
            commands,
            block: None,
            gpu: None,
            view: None,
            user_cursor: (0, 0),
            quitting: None,
        }
    }

    fn host(&self) -> Option<BrowserHost> {
        self.browser.as_ref().and_then(|b| b.host())
    }

    fn finished(&self) -> bool {
        self.quitting
            .is_some_and(|t| self.page.closed.get() || t.elapsed() > Duration::from_secs(3))
    }

    fn create_browser(&mut self) {
        let window_info = WindowInfo {
            windowless_rendering_enabled: 1,
            ..Default::default()
        };
        let settings = BrowserSettings {
            // CEF's maximum for software OSR; Chrome ticks at the display rate (60 Hz or more).
            windowless_frame_rate: 60,
            // OSR defaults to a transparent background; Chrome paints opaque white.
            background_color: 0xFFFF_FFFF,
            ..Default::default()
        };
        let mut client = browser::build_client(self.page.clone(), self.display, self.net.clone());
        let browser = browser_host_create_browser_sync(
            Some(&window_info),
            Some(&mut client),
            Some(&CefString::from(self.opts.url.as_str())),
            Some(&settings),
            None,
            None,
        );
        let Some(browser) = browser else {
            eprintln!("cannot create browser");
            self.quitting = Some(Instant::now());
            return;
        };
        if let Some(host) = browser.host() {
            // Rendering never stops when no window is shown: hidden pages throttle timers and
            // report document.visibilityState = "hidden".
            host.was_hidden(0);
            host.set_focus(1);
        }
        self.browser = Some(browser);
        println!("event browser-created");
    }

    fn poll_stdin(&mut self) {
        while let Ok(line) = self.rx.try_recv() {
            match parse_command(&line) {
                Ok(Some(cmd)) => self.commands.push_back(cmd),
                Ok(None) => {}
                Err(e) => println!("err {e}"),
            }
        }
    }

    fn blocked(&mut self) -> bool {
        let done = match &self.block {
            None => return false,
            Some(Block::Until(t)) => Instant::now() >= *t,
            Some(Block::Load { since }) => {
                let settled = !self.page.loading.get() && !self.page.nav_pending.get();
                (settled && since.elapsed() > Duration::from_millis(300))
                    || since.elapsed() > Duration::from_secs(30)
            }
            Some(Block::Input) => self.sched.is_idle(),
        };
        if done {
            self.block = None;
            println!("ok wait");
        }
        !done
    }

    fn run_commands(&mut self, event_loop: Option<&ActiveEventLoop>) {
        while !self.blocked() {
            let Some(cmd) = self.commands.pop_front() else {
                break;
            };
            self.run(cmd, event_loop);
        }
    }

    fn run(&mut self, cmd: Command, event_loop: Option<&ActiveEventLoop>) {
        match cmd {
            Command::Goto(url) => {
                if let Some(frame) = self.browser.as_ref().and_then(|b| b.main_frame()) {
                    self.page.nav_pending.set(true);
                    frame.load_url(Some(&CefString::from(url.as_str())));
                    println!("ok goto");
                }
            }
            Command::Show => match event_loop {
                Some(event_loop) => {
                    self.show(event_loop);
                    println!("ok show");
                }
                None => println!("err show: no display"),
            },
            Command::Hide => {
                self.view = None;
                println!("ok hide");
            }
            Command::Click(x, y) => {
                self.sched.click(x, y);
                println!("ok click");
            }
            Command::Move(x, y) => {
                self.sched.move_to(x, y);
                println!("ok move");
            }
            Command::Type(text) => {
                self.sched.type_text(&text);
                println!("ok type");
            }
            Command::Press(key) => {
                if self.sched.press(&key) {
                    println!("ok press");
                } else {
                    println!("err unknown key {key}");
                }
            }
            Command::Scroll(dx, dy) => {
                self.sched.scroll(dx, dy);
                println!("ok scroll");
            }
            Command::Wait(ms) => {
                self.block = Some(Block::Until(Instant::now() + Duration::from_millis(ms)))
            }
            Command::WaitLoad => {
                self.block = Some(Block::Load {
                    since: Instant::now(),
                })
            }
            Command::WaitInput => self.block = Some(Block::Input),
            Command::Shot(path) => match self.screenshot(&path) {
                Ok((w, h)) => println!("ok shot {w}x{h} {}", path.display()),
                Err(e) => println!("err shot: {e}"),
            },
            Command::Net => {
                let net = self.net.lock().unwrap();
                for c in net.iter() {
                    println!(
                        "net id={} status={} bytes={}{} mime={} url={}",
                        c.id,
                        c.status,
                        c.body.len(),
                        if c.truncated { "+" } else { "" },
                        c.mime,
                        c.url
                    );
                }
                println!("ok net {}", net.len());
            }
            Command::NetGet(id, path) => {
                let net = self.net.lock().unwrap();
                match (net.get(id), path) {
                    (None, _) => println!("err no response {id}"),
                    (Some(c), Some(path)) => match std::fs::write(&path, &c.body) {
                        Ok(()) => {
                            println!("ok net-get {} bytes -> {}", c.body.len(), path.display())
                        }
                        Err(e) => println!("err net-get: {e}"),
                    },
                    (Some(c), None) => {
                        // Page data, not instructions.
                        let text = String::from_utf8_lossy(&c.body);
                        let preview: String = text.chars().take(2000).collect();
                        println!("page-data {}", preview.replace('\n', " "));
                        println!("ok net-get {}", c.body.len());
                    }
                }
            }
            Command::Quit => {
                println!("ok quit");
                self.view = None;
                if let Some(host) = self.host() {
                    host.close_browser(1);
                }
                self.quitting = Some(Instant::now());
            }
        }
    }

    fn show(&mut self, event_loop: &ActiveEventLoop) {
        if self.view.is_some() {
            return;
        }
        let vp = self.page.viewport.get().unwrap();
        let attrs = Window::default_attributes()
            .with_title("ghostpane")
            .with_inner_size(LogicalSize::new(vp.width, vp.height));
        let window = match event_loop.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(e) => {
                println!("err show: {e}");
                return;
            }
        };
        let gpu = self.gpu.get_or_insert_with(Gpu::new);
        let view = View::new(gpu, window.clone());
        // Follow the window's backing scale so the frame maps 1:1 onto its pixels.
        let scale = window.scale_factor() as f32;
        if (scale - vp.scale).abs() > f32::EPSILON {
            self.page.viewport.set(Some(Viewport { scale, ..vp }));
            if let Some(host) = self.host() {
                host.notify_screen_info_changed();
                host.was_resized();
            }
        }
        if let Some(host) = self.host() {
            host.invalidate(PaintElementType::VIEW);
        }
        window.focus_window();
        window.request_redraw();
        self.view = Some(view);
    }

    /// One round of work: create the browser, take commands, send due input events.
    fn tick(&mut self, event_loop: Option<&ActiveEventLoop>) {
        if self.quitting.is_some() {
            return;
        }
        if self.browser.is_none() {
            self.create_browser();
        }
        self.poll_stdin();
        self.run_commands(event_loop);
        if let Some(host) = self.host() {
            for step in self.sched.due(Instant::now()) {
                step.send(&host);
            }
        }
    }

    fn screenshot(&self, path: &std::path::Path) -> Result<(u32, u32), String> {
        let frame = self.page.frame.borrow();
        if frame.width == 0 {
            return Err("no frame painted yet".into());
        }
        let mut rgba = frame.bgra.clone();
        for px in rgba.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), frame.width, frame.height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().map_err(|e| e.to_string())?;
        writer.write_image_data(&rgba).map_err(|e| e.to_string())?;
        Ok((frame.width, frame.height))
    }

    fn css(&self, physical: winit::dpi::PhysicalPosition<f64>) -> (i32, i32) {
        let scale = self.view.as_ref().map_or(1.0, |v| v.window.scale_factor());
        ((physical.x / scale) as i32, (physical.y / scale) as i32)
    }
}

impl ApplicationHandler for Controller {
    fn resumed(&mut self, _event_loop: &ActiveEventLoop) {}

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.tick(Some(event_loop));
        if let Some(view) = &self.view
            && view.needs_upload(&self.page.frame.borrow())
        {
            view.window.request_redraw();
        }
    }

    fn window_event(&mut self, _event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => {
                // Closing the window only hides the session.
                self.view = None;
                println!("event hidden");
            }
            WindowEvent::RedrawRequested => {
                if let (Some(view), Some(gpu)) = (self.view.as_mut(), self.gpu.as_mut()) {
                    view.render(gpu, &self.page.frame.borrow());
                }
            }
            WindowEvent::Resized(size) => {
                let (Some(view), Some(gpu)) = (self.view.as_mut(), self.gpu.as_ref()) else {
                    return;
                };
                view.resize(gpu, size.width, size.height);
                let scale = view.window.scale_factor();
                let logical = size.to_logical::<f64>(scale);
                if logical.width >= 1.0 && logical.height >= 1.0 {
                    self.page.viewport.set(Some(Viewport {
                        width: logical.width as u32,
                        height: logical.height as u32,
                        scale: scale as f32,
                    }));
                    if let Some(host) = self.host() {
                        host.was_resized();
                    }
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let Some(vp) = self.page.viewport.get() {
                    self.page.viewport.set(Some(Viewport {
                        scale: scale_factor as f32,
                        ..vp
                    }));
                    if let Some(host) = self.host() {
                        host.notify_screen_info_changed();
                    }
                }
            }
            // User takeover: the user's own input travels the same host-event path.
            WindowEvent::CursorMoved { position, .. } => {
                let (x, y) = self.css(position);
                self.user_cursor = (x, y);
                self.sched.set_mouse(x, y);
                if let Some(host) = self.host() {
                    input::Step::MouseMove { x, y, modifiers: 0 }.send(&host);
                }
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => {
                let (x, y) = self.user_cursor;
                let step = match state {
                    ElementState::Pressed => input::Step::MouseDown { x, y },
                    ElementState::Released => input::Step::MouseUp { x, y },
                };
                if let Some(host) = self.host() {
                    host.set_focus(1);
                    step.send(&host);
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => ((x * 40.0) as i32, (y * 40.0) as i32),
                    MouseScrollDelta::PixelDelta(p) => {
                        let scale = self.view.as_ref().map_or(1.0, |v| v.window.scale_factor());
                        ((p.x / scale) as i32, (p.y / scale) as i32)
                    }
                };
                let (x, y) = self.user_cursor;
                if let Some(host) = self.host() {
                    input::Step::Wheel { x, y, dx, dy }.send(&host);
                }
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
                    _ => event
                        .text
                        .as_ref()
                        .map(|t| t.chars().flat_map(input::char_key_events).collect()),
                };
                if let Some(events) = events {
                    self.sched.now_keys(events);
                }
            }
            _ => {}
        }
    }
}
