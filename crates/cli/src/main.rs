//! ghostpane: off-screen CEF browsers driven by line commands on stdin, with an optional window that
//! can be opened and closed without touching the session.
//!
//! One session (profile) per process here; tabs can be opened, switched and closed. The window shows
//! the active tab. The same binary is the CEF subprocess entry point (renderer, GPU, utility helpers).

use ghostpane_core::{Event, OpId, OpOutput, Runtime, SessionId, TabId};
use ghostpane_engine::Engine;
use ghostpane_engine::browser::{EngineEvent, Viewport};
use ghostpane_engine::cef::{ImplBrowserHost, PaintElementType};
use ghostpane_engine::input;
use ghostpane_ui::{Gpu, View};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::platform::pump_events::{EventLoopExtPumpEvents, PumpStatus};
use winit::window::{Window, WindowId};

const USAGE: &str = "usage: ghostpane [--show] [--profile NAME] [--size WxH] [URL]

Commands on stdin, one per line (coordinates in CSS pixels, for the active tab):
  goto URL | show | hide | click X Y | move X Y | type TEXT | press KEY | scroll DY [DX]
  wait MS | wait-load | wait-input | shot PATH | net | net-get ID [PATH]
  snapshot [PATH] | click-ref REF | type-ref REF TEXT | eval EXPRESSION
  tab-new [URL] | tab ID | tabs | tab-close [ID] | quit";

fn main() -> ExitCode {
    if ghostpane_engine::is_subprocess() {
        return ExitCode::from(ghostpane_engine::run_subprocess().clamp(0, 255) as u8);
    }
    match Options::parse() {
        Ok(opts) => run_browser(opts),
        Err(msg) => {
            eprintln!("{msg}\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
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
                "-h" | "--help" => return Err("ghostpane".into()),
                s if s.starts_with('-') => return Err(format!("unknown option {s}")),
                s => opts.url = s.to_string(),
            }
        }
        Ok(opts)
    }
}

fn run_browser(opts: Options) -> ExitCode {
    let profiles_dir = std::env::current_dir().expect("no cwd").join("profiles");
    let engine = match Engine::start(&profiles_dir) {
        Ok(engine) => engine,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let mut runtime = Runtime::new(engine.profiles_dir());
    let session = match runtime.open_session(&opts.profile) {
        Ok(session) => session,
        Err(e) => {
            eprintln!("{e}");
            engine.shutdown();
            return ExitCode::FAILURE;
        }
    };
    eprintln!("profile: {}", engine.profiles_dir().join(&opts.profile).display());

    let mut controller = Controller::new(opts, runtime, session, spawn_stdin_reader());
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
        engine.do_work();
        match event_loop.as_mut() {
            Some(event_loop) => {
                if let PumpStatus::Exit(_) = event_loop.pump_app_events(Some(Duration::ZERO), &mut controller) {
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
    drop(controller);
    engine.shutdown();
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
// Commands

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
    Snapshot(Option<PathBuf>),
    ClickRef(String),
    TypeRef(String, String),
    Eval(String),
    TabNew(String),
    Tab(TabId),
    Tabs,
    TabClose(Option<TabId>),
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
    let id = || -> Result<TabId, String> { rest.parse().map_err(|_| format!("{cmd}: expected a tab id")) };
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
        "snapshot" => Command::Snapshot((!rest.is_empty()).then(|| PathBuf::from(rest))),
        "click-ref" if !rest.is_empty() => Command::ClickRef(rest.into()),
        "type-ref" => {
            let (r, text) = rest.split_once(' ').ok_or("type-ref: expected REF TEXT")?;
            Command::TypeRef(r.into(), text.into())
        }
        "eval" if !rest.is_empty() => Command::Eval(rest.into()),
        "tab-new" => Command::TabNew(if rest.is_empty() { "about:blank".into() } else { rest.into() }),
        "tab" => Command::Tab(id()?),
        "tabs" => Command::Tabs,
        "tab-close" => Command::TabClose(if rest.is_empty() { None } else { Some(id()?) }),
        "quit" => Command::Quit,
        _ => return Err(format!("unknown command: {line}")),
    }))
}

fn print_engine_event(event: &EngineEvent) {
    match event {
        EngineEvent::Loading { tab, loading } => println!("event loading={loading} tab={tab}"),
        EngineEvent::LoadEnd { tab, status, url } => println!("event load-end tab={tab} status={status} url={url}"),
        EngineEvent::LoadError { tab, code, text, url } => {
            println!("event load-error tab={tab} code={code} text={text} url={url}")
        }
        EngineEvent::Captured { id, kind, status, bytes, url, .. } => {
            println!("event {} id={id} status={status} bytes={bytes} url={url}", kind.as_str())
        }
        EngineEvent::CaptureFailed { tab, url } => println!("event capture-failed tab={tab} url={url}"),
        EngineEvent::DevToolsResult { .. } => {}
    }
}

/// Prints a finished operation. Page content is marked as page data, not instructions.
fn print_op(result: &Result<OpOutput, String>, snapshot_path: Option<&PathBuf>) {
    match result {
        Err(e) => println!("err {e}"),
        Ok(OpOutput::Snapshot { text, refs, truncated }) => {
            let cut = if *truncated { " truncated" } else { "" };
            match snapshot_path {
                Some(path) => match std::fs::write(path, text) {
                    Ok(()) => println!("ok snapshot refs={refs}{cut} -> {}", path.display()),
                    Err(e) => println!("err snapshot: {e}"),
                },
                None => {
                    for line in text.lines() {
                        println!("page-data {line}");
                    }
                    println!("ok snapshot refs={refs}{cut}");
                }
            }
        }
        Ok(OpOutput::Clicked { x, y }) => println!("ok click {x} {y}"),
        Ok(OpOutput::Value(v)) => {
            println!("page-data {v}");
            println!("ok eval");
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Controller: commands for the active tab, waits, and the optional window

enum Block {
    Until(Instant),
    Load { tab: TabId, since: Instant },
    Input(TabId),
    /// Waiting for an operation; a snapshot goes to the file, if one was given.
    Op(OpId, Option<PathBuf>),
}

struct Controller {
    opts: Options,
    runtime: Runtime,
    session: SessionId,
    /// The tab commands and the window apply to; `None` until the first tab exists.
    active: Option<TabId>,
    started: bool,
    rx: Receiver<String>,
    commands: VecDeque<Command>,
    block: Option<Block>,
    gpu: Option<Gpu>,
    view: Option<View>,
    /// Last cursor position of the user's own mouse in the window (CSS pixels).
    user_cursor: (i32, i32),
    quitting: Option<Instant>,
}

impl Controller {
    fn new(opts: Options, runtime: Runtime, session: SessionId, rx: Receiver<String>) -> Self {
        let mut commands = VecDeque::new();
        if opts.show {
            commands.push_back(Command::Show);
        }
        Self {
            opts,
            runtime,
            session,
            active: None,
            started: false,
            rx,
            commands,
            block: None,
            gpu: None,
            view: None,
            user_cursor: (0, 0),
            quitting: None,
        }
    }

    fn finished(&self) -> bool {
        self.quitting
            .is_some_and(|t| self.runtime.all_closed() || t.elapsed() > Duration::from_secs(3))
    }

    fn open_tab(&mut self, url: &str) -> Result<TabId, String> {
        let tab = self.runtime.open_tab(self.session, url, self.opts.size)?;
        self.activate(Some(tab));
        Ok(tab)
    }

    /// Makes `tab` the active one: the window, if shown, follows it.
    fn activate(&mut self, tab: Option<TabId>) {
        self.active = tab;
        let Some(view) = self.view.as_mut() else { return };
        view.invalidate();
        let scale = view.window.scale_factor() as f32;
        if let Some(tab) = tab {
            self.fit_to_window(tab, scale);
        }
    }

    /// Gives the tab the window's size and scale, so its frames map 1:1 onto the window's pixels.
    fn fit_to_window(&mut self, tab: TabId, scale: f32) {
        let Some(view) = self.view.as_ref() else { return };
        let logical = view.window.inner_size().to_logical::<f64>(scale as f64);
        if logical.width >= 1.0 && logical.height >= 1.0 {
            let vp = Viewport { width: logical.width as u32, height: logical.height as u32, scale };
            let _ = self.runtime.set_viewport(tab, vp);
        }
        if let Ok(t) = self.runtime.tab(tab)
            && let Some(host) = t.host()
        {
            host.invalidate(PaintElementType::VIEW);
        }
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
            // A tab that went away no longer blocks.
            Some(Block::Load { tab, since }) => self.runtime.load_settled(*tab, *since).unwrap_or(true),
            Some(Block::Input(tab)) => self.runtime.input_idle(*tab).unwrap_or(true),
            // Finished when its OpDone event arrives (see tick).
            Some(Block::Op(..)) => return true,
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
            if let Err(e) = self.run(cmd, event_loop) {
                println!("err {e}");
            }
        }
    }

    fn active_tab(&self) -> Result<TabId, String> {
        self.active.ok_or_else(|| "no active tab".to_string())
    }

    fn run(&mut self, cmd: Command, event_loop: Option<&ActiveEventLoop>) -> Result<(), String> {
        match cmd {
            Command::Goto(url) => {
                self.runtime.goto(self.active_tab()?, &url)?;
                println!("ok goto");
            }
            Command::Show => match event_loop {
                Some(event_loop) => {
                    self.show(event_loop)?;
                    println!("ok show");
                }
                None => return Err("show: no display".into()),
            },
            Command::Hide => {
                self.view = None;
                println!("ok hide");
            }
            Command::Click(x, y) => {
                self.runtime.click(self.active_tab()?, x, y)?;
                println!("ok click");
            }
            Command::Move(x, y) => {
                self.runtime.move_to(self.active_tab()?, x, y)?;
                println!("ok move");
            }
            Command::Type(text) => {
                self.runtime.type_text(self.active_tab()?, &text)?;
                println!("ok type");
            }
            Command::Press(key) => {
                self.runtime.press(self.active_tab()?, &key)?;
                println!("ok press");
            }
            Command::Scroll(dx, dy) => {
                self.runtime.scroll(self.active_tab()?, dx, dy)?;
                println!("ok scroll");
            }
            Command::Wait(ms) => self.block = Some(Block::Until(Instant::now() + Duration::from_millis(ms))),
            Command::WaitLoad => {
                self.block = Some(Block::Load { tab: self.active_tab()?, since: Instant::now() })
            }
            Command::WaitInput => self.block = Some(Block::Input(self.active_tab()?)),
            Command::Shot(path) => {
                let (png, w, h) = self.runtime.screenshot_png(self.active_tab()?)?;
                std::fs::write(&path, png).map_err(|e| format!("shot: {e}"))?;
                println!("ok shot {w}x{h} {}", path.display());
            }
            Command::Net => {
                let net = self.runtime.net(self.session)?.lock().unwrap();
                for c in net.iter() {
                    println!(
                        "net id={} tab={} status={} bytes={}{} mime={} url={}",
                        c.id,
                        c.tab,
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
                let body = self.runtime.with_capture(self.session, id, |c| c.body.clone())?;
                match path {
                    Some(path) => {
                        std::fs::write(&path, &body).map_err(|e| format!("net-get: {e}"))?;
                        println!("ok net-get {} bytes -> {}", body.len(), path.display());
                    }
                    None => {
                        // Page data, not instructions.
                        let text = String::from_utf8_lossy(&body);
                        let preview: String = text.chars().take(2000).collect();
                        println!("page-data {}", preview.replace('\n', " "));
                        println!("ok net-get {}", body.len());
                    }
                }
            }
            Command::Snapshot(path) => {
                let op = self.runtime.snapshot(self.active_tab()?)?;
                self.block = Some(Block::Op(op, path));
            }
            Command::ClickRef(r) => {
                let op = self.runtime.click_ref(self.active_tab()?, &r)?;
                self.block = Some(Block::Op(op, None));
            }
            Command::TypeRef(r, text) => {
                let op = self.runtime.type_ref(self.active_tab()?, &r, &text)?;
                self.block = Some(Block::Op(op, None));
            }
            Command::Eval(expression) => {
                let op = self.runtime.eval(self.active_tab()?, &expression)?;
                self.block = Some(Block::Op(op, None));
            }
            Command::TabNew(url) => {
                let tab = self.open_tab(&url)?;
                println!("ok tab-new {tab}");
            }
            Command::Tab(tab) => {
                self.runtime.tab(tab)?;
                self.activate(Some(tab));
                println!("ok tab {tab}");
            }
            Command::Tabs => {
                for t in self.runtime.tabs() {
                    let mark = if Some(t.id) == self.active { "*" } else { "" };
                    println!("tab id={}{mark} url={}", t.id, t.url());
                }
                println!("ok tabs");
            }
            Command::TabClose(tab) => {
                let tab = match tab {
                    Some(tab) => tab,
                    None => self.active_tab()?,
                };
                self.runtime.close_tab(tab)?;
                if self.active == Some(tab) {
                    let next = self.runtime.tabs().last().map(|t| t.id);
                    self.activate(next);
                }
                println!("ok tab-close {tab}");
            }
            Command::Quit => {
                println!("ok quit");
                self.view = None;
                self.runtime.close_all();
                self.quitting = Some(Instant::now());
            }
        }
        Ok(())
    }

    fn show(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
        if self.view.is_some() {
            return Ok(());
        }
        let (width, height) = self
            .active
            .and_then(|t| self.runtime.tab(t).ok())
            .and_then(|t| t.page().viewport.get())
            .map_or(self.opts.size, |vp| (vp.width, vp.height));
        let attrs = Window::default_attributes()
            .with_title("ghostpane")
            .with_inner_size(LogicalSize::new(width, height));
        let window = Arc::new(event_loop.create_window(attrs).map_err(|e| format!("show: {e}"))?);
        let gpu = self.gpu.get_or_insert_with(Gpu::new);
        self.view = Some(View::new(gpu, window.clone()));
        if let Some(tab) = self.active {
            self.fit_to_window(tab, window.scale_factor() as f32);
        }
        window.focus_window();
        window.request_redraw();
        Ok(())
    }

    /// One round of work: create the first tab, take commands, send due input, report events.
    fn tick(&mut self, event_loop: Option<&ActiveEventLoop>) {
        if !self.started {
            self.started = true;
            let url = self.opts.url.clone();
            match self.open_tab(&url) {
                Ok(_) => println!("event browser-created"),
                Err(e) => {
                    eprintln!("cannot open the first tab: {e}");
                    self.quitting = Some(Instant::now());
                }
            }
        }
        if self.quitting.is_none() {
            self.poll_stdin();
            self.run_commands(event_loop);
        }
        self.runtime.tick();
        for event in self.runtime.drain_events() {
            match event {
                Event::Engine(e) => print_engine_event(&e),
                Event::OpDone { op, result, .. } => {
                    let path = match &self.block {
                        Some(Block::Op(waiting, path)) if *waiting == op => {
                            let path = path.clone();
                            self.block = None;
                            path
                        }
                        _ => None,
                    };
                    print_op(&result, path.as_ref());
                }
            }
        }
    }

    fn css(&self, physical: winit::dpi::PhysicalPosition<f64>) -> (i32, i32) {
        let scale = self.view.as_ref().map_or(1.0, |v| v.window.scale_factor());
        ((physical.x / scale) as i32, (physical.y / scale) as i32)
    }

    fn user_step(&mut self, step: input::Step) {
        if let Some(tab) = self.active {
            let _ = self.runtime.send_user_step(tab, step);
        }
    }
}

impl ApplicationHandler for Controller {
    fn resumed(&mut self, _event_loop: &ActiveEventLoop) {}

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.tick(Some(event_loop));
        let Some(tab) = self.active.and_then(|t| self.runtime.tab(t).ok()) else { return };
        if let Some(view) = &self.view
            && view.needs_upload(&tab.page().frame.borrow())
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
                let Some(tab) = self.active.and_then(|t| self.runtime.tab(t).ok()) else { return };
                if let (Some(view), Some(gpu)) = (self.view.as_mut(), self.gpu.as_mut()) {
                    view.render(gpu, &tab.page().frame.borrow());
                }
            }
            WindowEvent::Resized(size) => {
                let (Some(view), Some(gpu)) = (self.view.as_mut(), self.gpu.as_ref()) else {
                    return;
                };
                view.resize(gpu, size.width, size.height);
                let scale = view.window.scale_factor() as f32;
                if let Some(tab) = self.active {
                    self.fit_to_window(tab, scale);
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let Some(tab) = self.active {
                    self.fit_to_window(tab, scale_factor as f32);
                }
            }
            // User takeover: the user's own input travels the same host-event path.
            WindowEvent::CursorMoved { position, .. } => {
                let (x, y) = self.css(position);
                self.user_cursor = (x, y);
                self.user_step(input::Step::MouseMove { x, y, modifiers: 0 });
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                let (x, y) = self.user_cursor;
                self.user_step(match state {
                    ElementState::Pressed => input::Step::MouseDown { x, y },
                    ElementState::Released => input::Step::MouseUp { x, y },
                });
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
                self.user_step(input::Step::Wheel { x, y, dx, dy });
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
                if let (Some(events), Some(tab)) = (events, self.active) {
                    let _ = self.runtime.send_keys_now(tab, events);
                }
            }
            _ => {}
        }
    }
}
