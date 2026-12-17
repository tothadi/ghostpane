//! GhostPane: off-screen CEF browsers, with an optional window that can be opened and closed without
//! touching the session. Two front ends:
//!
//! - `ghostpane mcp`: an MCP server on stdin/stdout for agents (see `ghostpane-mcp`); with `--shared`, a bridge to
//!   the background service (`ghostpane service`, see `service.rs` and `shared.rs`);
//! - `ghostpane [URL]`: line commands on stdin, one session, for development and scripts.
//!
//! The same binary is the CEF subprocess entry point (renderer, GPU, utility helpers).

mod driver;
mod memguard;
mod notify;
mod service;
mod shared;
mod window;

use ghostpane_core::{Event, OpId, OpOutput, Runtime, SessionId, TabId};
use ghostpane_engine::Engine;
use ghostpane_engine::browser::EngineEvent;
use ghostpane_mcp::HttpOptions;
use ghostpane_viewer as viewer;
use ghostpane_engine::policy::{Policy, PolicyOptions};
use std::io::Write as _;
use std::sync::Arc;
use ghostpane_mcp::bridge::{self, Call, Request};
use ghostpane_mcp::{Handled, Host};
use serde_json::Value;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};
use window::WindowHost;
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::WindowId;

const USAGE: &str = "usage: ghostpane mcp [--shared] [--show] [--profile NAME] [--profiles DIR] [--size WxH]
       ghostpane serve [--listen ADDR] [--token-file PATH] [--show] [--profile NAME] [--profiles DIR] [--size WxH]
       ghostpane view [--profiles DIR]
       ghostpane service install [--listen ADDR] [serve options] | uninstall | status | restart
       (serve, mcp --viewer: [--public-url URL] [--notify-webhook URL [--notify-template JSON]])
       (serve, mcp: [--record DIR] [--allow DOMAIN]... [--deny DOMAIN]... [--approve-new]
                     [--domain-rules FILE] [--request-log FILE] [--tab-idle-timeout MIN] [--memory-limit MB])
       ghostpane [--show] [--profile NAME] [--profiles DIR] [--size WxH] [URL]
       ghostpane --version

`ghostpane mcp` serves the browser tools over MCP on stdin/stdout (profile default: mcp).
`ghostpane serve` serves them over HTTP at http://ADDR/mcp (default 127.0.0.1:7777) until Ctrl-C. Clients send
`Authorization: Bearer TOKEN`; the token comes from --token-file or $GHOSTPANE_TOKEN and is required unless ADDR is
a loopback address. The same server has the remote viewer at http://ADDR/view (token as ?token=...).
`ghostpane mcp --viewer ADDR` adds the viewer to the stdio server. `ghostpane view` opens the viewer of the
`ghostpane serve` running on DIR (default: ./profiles, else the service's) in the default browser.
`ghostpane service install` runs `ghostpane serve` in the background (launchd or systemd, as your user), and
`ghostpane mcp --shared` connects an agent to it over stdio, so agents share one browser and its logins; without the
service it runs a browser of its own on the service's profiles (or --profiles). `ghostpane service --help` for more.
On `handoff`, GhostPane POSTs JSON to --notify-webhook (event, message, url, tab), or --notify-template with
{message}, {url} and {tab} filled in (e.g. a Telegram sendMessage body). The link is --public-url (the viewer's
address as the user's devices reach it) or the listen address.
--record DIR records the agent's steps, the pages (frames when they change) and the responses into a new directory
under DIR; the viewer replays them at /recordings.
Domain rules: --deny blocks a domain and its subdomains; with --allow only allowed domains load; --approve-new asks
the user (window or viewer, and the webhook as `approval`) about any other domain, and requests wait up to 2 minutes
for the answer. --domain-rules FILE keeps the lists (JSON with allow and deny arrays) and gets the Always answers.
--request-log FILE logs every request as a JSON line (with --record, by default into the recording).
Tabs belong to the MCP client (session) that opened them and close when it goes away, or after
--tab-idle-timeout minutes without use (default 15, 0: never; not while the user has control or a domain waits).
--memory-limit MB: above it the browser process exits (the service restarts it), above two thirds of it the window
closes and the webhook gets a `memory` event (default 40% of the machine's memory, 2 to 8 GB; 0: off).
Profiles live in DIR (default: $GHOSTPANE_PROFILES, else ./profiles).

Commands on stdin, one per line (coordinates in CSS pixels, for the active tab):
  goto URL | show | hide | click X Y | move X Y | type TEXT | press KEY | scroll DY [DX]
  wait MS | wait-load | wait-input | shot PATH | net | net-get ID [PATH]
  snapshot [PATH] | click-ref REF | type-ref REF TEXT | eval EXPRESSION
  tab-new [URL] | tab ID | tabs | tab-close [ID] | quit";

fn main() -> ExitCode {
    if ghostpane_engine::is_subprocess() {
        return ExitCode::from(ghostpane_engine::run_subprocess().clamp(0, 255) as u8);
    }
    if matches!(std::env::args().nth(1).as_deref(), Some("-V" | "--version")) {
        println!("ghostpane {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    #[cfg(target_os = "macos")]
    run_from_bundle();
    if std::env::args().nth(1).as_deref() == Some("service") {
        let check = |serve: &[String]| Options::parse_from(serve.iter().cloned()).map(|_| ());
        return service::run(std::env::args().skip(2).collect(), check);
    }
    match Options::parse() {
        Ok(opts) => run_browser(opts),
        Err(msg) => {
            eprintln!("{msg}\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Development commands on stdin.
    Commands,
    /// MCP on stdin/stdout.
    Mcp,
    /// MCP over HTTP.
    Serve,
    /// Open the viewer of a running `serve`.
    View,
}

struct Options {
    mode: Mode,
    listen: std::net::SocketAddr,
    token_file: Option<PathBuf>,
    /// `mcp --viewer ADDR`: the viewer next to the stdio server.
    viewer: Option<std::net::SocketAddr>,
    public_url: Option<String>,
    notify_webhook: Option<String>,
    notify_template: Option<String>,
    record: Option<PathBuf>,
    allow: Vec<String>,
    deny: Vec<String>,
    approve_new: bool,
    domain_rules: Option<PathBuf>,
    request_log: Option<PathBuf>,
    /// `--tab-idle-timeout MIN`: agents' tabs close after this long without use (`None`: never).
    tab_idle_timeout: Option<Duration>,
    /// `mcp --shared`: connect to the service if it runs.
    shared: bool,
    /// `serve --service` (set by `ghostpane service install`): exit when the binary is replaced or removed.
    service: bool,
    /// `--memory-limit MB` (`None`: from the machine's memory, `Some(0)`: off).
    memory_limit: Option<u64>,
    profiles: Option<PathBuf>,
    url: String,
    show: bool,
    profile: String,
    size: (u32, u32),
}

impl Options {
    fn parse() -> Result<Self, String> {
        Self::parse_from(std::env::args().skip(1))
    }

    fn parse_from(args: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut opts = Options {
            mode: Mode::Commands,
            listen: ([127, 0, 0, 1], 7777).into(),
            token_file: None,
            viewer: None,
            public_url: None,
            notify_webhook: None,
            notify_template: None,
            record: None,
            allow: Vec::new(),
            deny: Vec::new(),
            approve_new: false,
            domain_rules: None,
            request_log: None,
            tab_idle_timeout: Some(Duration::from_secs(15 * 60)),
            shared: false,
            service: false,
            memory_limit: None,
            profiles: std::env::var_os("GHOSTPANE_PROFILES").map(PathBuf::from),
            url: "about:blank".into(),
            show: false,
            profile: String::new(),
            size: (1280, 800),
        };
        let mut it = args.peekable();
        match it.peek().map(String::as_str) {
            Some("mcp") => opts.mode = Mode::Mcp,
            Some("serve") => opts.mode = Mode::Serve,
            Some("view") => opts.mode = Mode::View,
            _ => {}
        }
        if opts.mode != Mode::Commands {
            it.next();
        }
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "--show" => opts.show = true,
                "--shared" if opts.mode == Mode::Mcp => opts.shared = true,
                "--service" if opts.mode == Mode::Serve => opts.service = true,
                "--listen" => {
                    let v = it.next().ok_or("--listen needs an address like 127.0.0.1:7777")?;
                    opts.listen = v.parse().map_err(|_| format!("bad address {v}"))?;
                }
                "--token-file" => opts.token_file = Some(it.next().ok_or("--token-file needs a path")?.into()),
                "--record" => opts.record = Some(it.next().ok_or("--record needs a directory")?.into()),
                "--allow" => opts.allow.push(it.next().ok_or("--allow needs a domain")?),
                "--deny" => opts.deny.push(it.next().ok_or("--deny needs a domain")?),
                "--approve-new" => opts.approve_new = true,
                "--domain-rules" => opts.domain_rules = Some(it.next().ok_or("--domain-rules needs a file")?.into()),
                "--request-log" => opts.request_log = Some(it.next().ok_or("--request-log needs a file")?.into()),
                "--tab-idle-timeout" => {
                    let v = it.next().ok_or("--tab-idle-timeout needs minutes (0: never)")?;
                    // Minutes, or seconds with an `s` (for tests).
                    let secs = match v.strip_suffix('s') {
                        Some(secs) => secs.parse::<u64>().ok(),
                        None => v.parse::<u64>().ok().map(|m| m * 60),
                    };
                    let secs = secs.ok_or_else(|| format!("bad --tab-idle-timeout {v}"))?;
                    opts.tab_idle_timeout = (secs > 0).then(|| Duration::from_secs(secs));
                }
                "--memory-limit" => {
                    let v = it.next().ok_or("--memory-limit needs megabytes (0: off)")?;
                    opts.memory_limit = Some(v.parse().map_err(|_| format!("bad --memory-limit {v}"))?);
                }
                "--public-url" => opts.public_url = Some(it.next().ok_or("--public-url needs a URL")?),
                "--notify-webhook" => opts.notify_webhook = Some(it.next().ok_or("--notify-webhook needs a URL")?),
                "--notify-template" => {
                    let t = it.next().ok_or("--notify-template needs a JSON body")?;
                    serde_json::from_str::<serde_json::Value>(&t.replace("{tab}", "0"))
                        .map_err(|e| format!("--notify-template is not JSON: {e}"))?;
                    opts.notify_template = Some(t);
                }
                "--viewer" => {
                    let v = it.next().ok_or("--viewer needs an address like 127.0.0.1:7777")?;
                    opts.viewer = Some(v.parse().map_err(|_| format!("bad address {v}"))?);
                }
                "--profile" => opts.profile = it.next().ok_or("--profile needs a name")?,
                "--profiles" => opts.profiles = Some(it.next().ok_or("--profiles needs a directory")?.into()),
                "--size" => {
                    let v = it.next().ok_or("--size needs WxH")?;
                    let (w, h) = v.split_once('x').ok_or("--size needs WxH")?;
                    opts.size = (
                        w.parse().map_err(|_| "bad width")?,
                        h.parse().map_err(|_| "bad height")?,
                    );
                }
                "-h" | "--help" => return Err("GhostPane".into()),
                s if s.starts_with('-') => return Err(format!("unknown option {s}")),
                s => opts.url = s.to_string(),
            }
        }
        if opts.profile.is_empty() {
            opts.profile = if opts.mode == Mode::Commands { "spike" } else { "mcp" }.into();
        }
        Ok(opts)
    }
}

/// macOS: when started through a symlink (Homebrew puts `bin/ghostpane` on the PATH), runs again from
/// the real path inside GhostPane.app. Chromium takes the app bundle from the path the browser process
/// was started with, and the helpers' sandbox only lets them read that bundle: through a symlink they
/// couldn't load the CEF framework. `exec` keeps stdin and stdout (an MCP client's pipes).
#[cfg(target_os = "macos")]
fn run_from_bundle() {
    use std::os::unix::process::CommandExt;
    let Ok(exe) = std::env::current_exe() else { return };
    let Ok(real) = std::fs::canonicalize(&exe) else { return };
    if real != exe {
        let err = std::process::Command::new(&real).args(std::env::args_os().skip(1)).exec();
        eprintln!("cannot run {}: {err}", real.display());
    }
}

fn profiles_dir(opts: &Options) -> PathBuf {
    let cwd = std::env::current_dir().expect("no cwd");
    match &opts.profiles {
        Some(dir) => cwd.join(dir),
        None => cwd.join("profiles"),
    }
}

/// Where `ghostpane serve` tells `ghostpane view` how to reach it.
fn serve_file(profiles_dir: &std::path::Path) -> PathBuf {
    profiles_dir.join("ghostpane-serve.json")
}

/// Writes the viewer's address and token for `ghostpane view` (readable by the owner only).
fn write_serve_file(profiles_dir: &std::path::Path, addr: std::net::SocketAddr, token: Option<&str>) {
    let host = if addr.ip().is_unspecified() { std::net::IpAddr::from([127, 0, 0, 1]) } else { addr.ip() };
    let base = format!("http://{}", std::net::SocketAddr::new(host, addr.port()));
    let content = serde_json::json!({ "url": format!("{base}/view"), "mcp": format!("{base}/mcp"), "token": token });
    let content = content.to_string();
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options.open(serve_file(profiles_dir)).and_then(|mut f| std::io::Write::write_all(&mut f, content.as_bytes()));
    if let Err(e) = written {
        eprintln!("cannot write {}: {e}", serve_file(profiles_dir).display());
    }
}

/// `ghostpane view`: opens the viewer of the `serve` running on the profiles directory.
fn open_viewer(opts: &Options) -> ExitCode {
    let mut path = serve_file(&profiles_dir(opts));
    if opts.profiles.is_none() && !path.exists() {
        path = serve_file(&service::profiles_dir());
    }
    let Ok(content) = std::fs::read_to_string(&path) else {
        eprintln!("no ghostpane serve is running on this profiles directory ({} is missing)", path.display());
        return ExitCode::FAILURE;
    };
    let info: serde_json::Value = serde_json::from_str(&content).unwrap_or_default();
    let mut url = info["url"].as_str().unwrap_or_default().to_string();
    // The file outlives a server stopped by a signal (Chromium's handler ends the process): check
    // that something listens there.
    let addr = url.trim_start_matches("http://").split('/').next().and_then(|a| a.parse::<std::net::SocketAddr>().ok());
    if addr.is_none_or(|a| std::net::TcpStream::connect_timeout(&a, Duration::from_secs(1)).is_err()) {
        eprintln!("no ghostpane serve is running on this profiles directory ({} is stale)", path.display());
        return ExitCode::FAILURE;
    }
    if let Some(token) = info["token"].as_str() {
        url = format!("{url}?token={token}");
    }
    #[cfg(target_os = "macos")]
    let opened = std::process::Command::new("open").arg(&url).status();
    #[cfg(all(unix, not(target_os = "macos")))]
    let opened = std::process::Command::new("xdg-open").arg(&url).status();
    #[cfg(windows)]
    let opened = std::process::Command::new("cmd").args(["/C", "start", "", &url]).status();
    match opened {
        Ok(status) if status.success() => ExitCode::SUCCESS,
        _ => {
            eprintln!("cannot open a browser; the viewer is at {url}");
            ExitCode::FAILURE
        }
    }
}

fn run_browser(mut opts: Options) -> ExitCode {
    if opts.mode == Mode::View {
        return open_viewer(&opts);
    }
    if opts.shared {
        // At login the service may still be starting: wait for it a little when it's installed.
        let wait = if service::installed() { Duration::from_secs(20) } else { Duration::ZERO };
        if let Some(running) = service::wait_running(&service::profiles_dir(), wait) {
            return shared::run(running.mcp_url, running.token);
        }
        if opts.profiles.is_none() {
            opts.profiles = Some(service::profiles_dir());
        }
        eprintln!("GhostPane MCP: the service isn't running (`ghostpane service install` shares one browser between agents); starting a browser of its own");
    }
    // MCP: stdout belongs to the protocol. Keep a copy for it and point stdout at stderr before CEF
    // starts, so nothing else (Chromium messages, subprocesses) can write into the protocol stream.
    let protocol_out = if opts.mode == Mode::Mcp {
        match protocol_stdout() {
            Ok(out) => out,
            Err(e) => {
                eprintln!("cannot set up stdout for MCP: {e}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };
    // Check the HTTP token before starting CEF, so a bad setup fails at once.
    let http_listen = match opts.mode {
        Mode::Serve => Some(opts.listen),
        _ => opts.viewer,
    };
    let mut token = None;
    if let Some(listen) = http_listen {
        match read_token(opts.token_file.as_deref()) {
            Ok(None) if !listen.ip().is_loopback() => {
                eprintln!("{listen} is not a loopback address: set a token (--token-file or $GHOSTPANE_TOKEN)");
                return ExitCode::FAILURE;
            }
            Ok(t) => token = t,
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::FAILURE;
            }
        }
    }
    let profiles_dir = profiles_dir(&opts);
    let engine = match Engine::start(&profiles_dir) {
        Ok(engine) => engine,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let mut runtime = Runtime::new(engine.profiles_dir());
    match opts.mode {
        Mode::Mcp => return run_mcp(engine, runtime, opts, Transport::Stdio(protocol_out), token, &profiles_dir),
        Mode::Serve => return run_mcp(engine, runtime, opts, Transport::Http, token, &profiles_dir),
        Mode::Commands | Mode::View => {}
    }
    let session = match runtime.open_session(&opts.profile) {
        Ok(session) => session,
        Err(e) => {
            eprintln!("{e}");
            engine.shutdown();
            return ExitCode::FAILURE;
        }
    };
    eprintln!("profile: {}", engine.profiles_dir().join(&opts.profile).display());

    let controller = Controller::new(opts, runtime, session, spawn_stdin_reader());
    // Without a display server (e.g. a Linux server) the session runs the same way, only `show` is
    // unavailable.
    driver::run(engine, controller);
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
// MCP front end

#[cfg(unix)]
fn protocol_stdout() -> std::io::Result<Option<std::fs::File>> {
    use std::os::fd::AsFd;
    let protocol = std::io::stdout().as_fd().try_clone_to_owned()?;
    // SAFETY: dup2 on the process's own standard descriptors.
    if unsafe { libc::dup2(2, 1) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(Some(std::fs::File::from(protocol)))
}

#[cfg(not(unix))]
fn protocol_stdout() -> std::io::Result<Option<std::fs::File>> {
    Ok(None)
}

enum Transport {
    /// stdin and this copy of stdout.
    Stdio(Option<std::fs::File>),
    /// HTTP on `opts.listen`.
    Http,
}

/// The HTTP token from `path` or `$GHOSTPANE_TOKEN` (trimmed; empty counts as none).
fn read_token(path: Option<&std::path::Path>) -> Result<Option<String>, String> {
    let token = match path {
        Some(path) => {
            Some(std::fs::read_to_string(path).map_err(|e| format!("cannot read token file {}: {e}", path.display()))?)
        }
        None => std::env::var("GHOSTPANE_TOKEN").ok(),
    };
    Ok(token.map(|t| t.trim().to_string()).filter(|t| !t.is_empty()))
}

/// Appends lines to `path` from a thread of its own.
fn spawn_line_writer(path: &std::path::Path) -> std::io::Result<std::sync::mpsc::Sender<String>> {
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in rx {
            let written = writeln!(file, "{line}").and_then(|_| file.flush());
            if let Err(e) = written {
                eprintln!("request log: {e}");
                break;
            }
        }
    });
    Ok(tx)
}

/// Domain rules and the request log from the options, if any is asked for.
fn build_policy(opts: &Options, recording: Option<&std::path::Path>) -> Result<Option<Policy>, String> {
    let log_path = opts.request_log.clone().or_else(|| recording.map(|d| d.join("requests.jsonl")));
    let restricts = !opts.allow.is_empty() || !opts.deny.is_empty() || opts.approve_new || opts.domain_rules.is_some();
    if !restricts && log_path.is_none() {
        return Ok(None);
    }
    let log = match &log_path {
        Some(path) => Some(spawn_line_writer(path).map_err(|e| format!("cannot write {}: {e}", path.display()))?),
        None => None,
    };
    let options = PolicyOptions {
        allow: opts.allow.clone(),
        deny: opts.deny.clone(),
        approve_new: opts.approve_new,
        file: opts.domain_rules.clone(),
    };
    let policy = Policy::new(options, log)?;
    if let Some(path) = &log_path {
        eprintln!("request log: {}", path.display());
    }
    Ok(Some(policy))
}

fn run_mcp(
    engine: Engine,
    mut runtime: Runtime,
    opts: Options,
    transport: Transport,
    token: Option<String>,
    profiles_dir: &std::path::Path,
) -> ExitCode {
    let (bridge, calls) = bridge::channel();
    let hub = viewer::Hub::new();
    let record_dir = opts.record.as_ref().map(|d| std::env::current_dir().map(|cwd| cwd.join(d)).unwrap_or(d.clone()));
    let recorder = match &record_dir {
        Some(dir) => match viewer::Recorder::start(dir, &opts.profile) {
            Ok(recorder) => {
                eprintln!("recording into {}", recorder.dir().display());
                Some(recorder)
            }
            Err(e) => {
                eprintln!("cannot record into {}: {e}", dir.display());
                drop(runtime);
                engine.shutdown();
                return ExitCode::FAILURE;
            }
        },
        None => None,
    };
    match build_policy(&opts, recorder.as_ref().map(|r| r.dir())) {
        Ok(Some(policy)) => runtime.set_policy(Arc::new(policy)),
        Ok(None) => {}
        Err(e) => {
            eprintln!("{e}");
            drop(runtime);
            engine.shutdown();
            return ExitCode::FAILURE;
        }
    }
    let auth = if token.is_some() { "token required" } else { "no token" };
    let mut serving = None;
    let mut viewer_link = None;
    let http = match transport {
        Transport::Stdio(out) => {
            ghostpane_mcp::spawn_stdio_server(bridge.clone(), out);
            eprintln!("GhostPane MCP server on stdio, profile {}", opts.profile);
            opts.viewer.map(|listen| HttpOptions {
                listen,
                token: token.clone(),
                mcp: false,
                extra: None,
                tab_idle_timeout: opts.tab_idle_timeout,
            })
        }
        Transport::Http => Some(HttpOptions {
            listen: opts.listen,
            token: token.clone(),
            mcp: true,
            extra: None,
            tab_idle_timeout: opts.tab_idle_timeout,
        }),
    };
    if let Some(mut http) = http {
        let mcp = http.mcp;
        http.extra = Some(viewer::router(hub.clone(), record_dir.clone()));
        match ghostpane_mcp::spawn_http_server(bridge, http) {
            Ok(addr) => {
                if mcp {
                    eprintln!("GhostPane MCP server at http://{addr}/mcp ({auth}), profile {}", opts.profile);
                    write_serve_file(profiles_dir, addr, token.as_deref());
                    serving = Some(serve_file(profiles_dir));
                }
                eprintln!("viewer at http://{addr}/view{}", if token.is_some() { "?token=TOKEN" } else { "" });
                let host = if addr.ip().is_unspecified() { std::net::IpAddr::from([127, 0, 0, 1]) } else { addr.ip() };
                viewer_link = Some(match &opts.public_url {
                    Some(base) => format!("{}/view", base.trim_end_matches('/').trim_end_matches("/view")),
                    None => format!("http://{}/view", std::net::SocketAddr::new(host, addr.port())),
                });
            }
            Err(e) => {
                eprintln!("{e}");
                drop(runtime);
                engine.shutdown();
                return ExitCode::FAILURE;
            }
        }
    }
    let notifier = opts.notify_webhook.clone().map(|webhook| notify::Notifier {
        webhook,
        template: opts.notify_template.clone(),
        link: viewer_link.clone().unwrap_or_default(),
    });
    let exit = Arc::new(std::sync::atomic::AtomicU8::new(0));
    let memory = memguard::MemoryGuard::new(opts.memory_limit);
    match &memory {
        Some(guard) => eprintln!("memory limit: {} MB", guard.limit_mb()),
        None => eprintln!("memory limit: off"),
    }
    let app = McpApp {
        exe_watch: opts.service.then(service::ExeWatch::new),
        memory,
        exit: exit.clone(),
        host: {
            let mut host = Host::new(runtime, &opts.profile, opts.size, opts.tab_idle_timeout);
            // Compare reports: into the recording, or next to the profiles directory (the service's data
            // directory), where only the newest stay.
            match recorder.as_ref() {
                Some(r) => host.set_compare_root(r.dir().join("compare"), false),
                None => {
                    let beside = profiles_dir.parent().unwrap_or(profiles_dir);
                    host.set_compare_root(beside.join("compare-reports"), true)
                }
            }
            host
        },
        calls,
        window: WindowHost::default(),
        viewer: viewer::Publisher::new(hub),
        has_viewer: viewer_link.is_some(),
        notifier,
        recorder,
        asked: std::collections::HashSet::new(),
        shown_tab: None,
        show_requested: opts.show,
        size: opts.size,
        quitting: None,
    };
    driver::run(engine, app);
    // Only on a regular exit: on SIGTERM Chromium's handler ends the process first, and
    // `ghostpane view` checks that the server is alive.
    if let Some(path) = serving {
        let _ = std::fs::remove_file(path);
    }
    let code = exit.load(std::sync::atomic::Ordering::Relaxed);
    // Exiting to be restarted (an upgrade, the memory limit): the new process starts once the helpers are gone.
    if code != 0 {
        memguard::wait_for_children(Duration::from_secs(10));
    }
    ExitCode::from(code)
}

struct McpApp {
    /// `serve --service`: the binary, to exit when an upgrade replaces it.
    exe_watch: Option<service::ExeWatch>,
    /// The browser process's memory (`--memory-limit`).
    memory: Option<memguard::MemoryGuard>,
    /// The process's exit code.
    exit: Arc<std::sync::atomic::AtomicU8>,
    host: Host,
    calls: Receiver<Call>,
    window: WindowHost,
    /// Feeds the remote viewer (when one is watching) and takes the user's input from it.
    viewer: viewer::Publisher,
    /// The remote viewer is served: a handoff works without a display.
    has_viewer: bool,
    notifier: Option<notify::Notifier>,
    /// `--record`: the agent's steps, frames and responses on disk.
    recorder: Option<viewer::Recorder>,
    /// Domains the user was already notified about.
    asked: std::collections::HashSet<String>,
    /// The tab the window shows.
    shown_tab: Option<TabId>,
    /// `--show`: open the window with the first tab.
    show_requested: bool,
    size: (u32, u32),
    quitting: Option<Instant>,
}

impl McpApp {
    fn quit(&mut self) {
        self.window.hide();
        self.host.runtime.close_all();
        self.quitting = Some(Instant::now());
    }

    fn finished(&self) -> bool {
        self.quitting
            .is_some_and(|t| self.host.runtime.all_closed() || t.elapsed() > Duration::from_secs(3))
    }

    fn tick(&mut self, event_loop: Option<&ActiveEventLoop>) {
        self.host.tick();
        if self.quitting.is_some() {
            return;
        }
        if let Some(change) = self.exe_watch.as_mut().and_then(service::ExeWatch::check) {
            let code = match change {
                service::ExeChange::Replaced => {
                    eprintln!("exiting: the service starts the new ghostpane binary");
                    service::EXIT_REPLACED
                }
                service::ExeChange::Removed => {
                    eprintln!("the ghostpane binary was removed: the service stops");
                    0
                }
            };
            self.exit.store(code, std::sync::atomic::Ordering::Relaxed);
            self.quit();
            return;
        }
        if let Some(event) = self.memory.as_mut().and_then(memguard::MemoryGuard::check) {
            let message = event.describe();
            eprintln!("{message}");
            if let Some(notifier) = &self.notifier {
                notifier.send("memory", &message, None);
            }
            match event {
                memguard::MemoryEvent::Warning { .. } => self.window.hide(),
                memguard::MemoryEvent::Limit { .. } => {
                    self.exit.store(memguard::EXIT_MEMORY, std::sync::atomic::Ordering::Relaxed);
                    self.quit();
                    return;
                }
            }
        }
        self.viewer.publish(&self.host.runtime, self.shown_tab);
        self.apply_viewer_events();
        self.ask_about_domains(event_loop);
        if let Some(recorder) = self.recorder.as_mut() {
            recorder.record(&self.host.runtime);
        }
        // The shown tab went away: follow the newest one.
        if self.shown_tab.is_some_and(|t| self.host.runtime.tab(t).is_err()) {
            self.shown_tab = self.host.runtime.tabs().last().map(|t| t.id);
            self.window.follow(&mut self.host.runtime, self.shown_tab);
        }
        if self.show_requested
            && let (Some(event_loop), Some(tab)) = (event_loop, self.host.runtime.tabs().last().map(|t| t.id))
        {
            self.show_requested = false;
            self.shown_tab = Some(tab);
            if let Err(e) = self.window.show(event_loop, &mut self.host.runtime, Some(tab), self.size) {
                eprintln!("{e}");
            }
        }
        while let Ok(Call { client, request, reply }) = self.calls.try_recv() {
            let answer = match self.host.handle(client, request) {
                Handled::Reply(r) => r,
                Handled::Window(Request::Show { tab }) => self.show(event_loop, tab),
                Handled::Window(Request::Handoff { tab, message }) => self.handoff(event_loop, tab, message),
                Handled::Window(_) => {
                    // Without the window the user can't act: control goes back to the agent.
                    self.window.hide();
                    self.host.runtime.hand_back();
                    Ok(Value::Null)
                }
                Handled::Shutdown => {
                    self.quit();
                    Ok(Value::Null)
                }
            };
            let _ = reply.send(answer);
        }
    }

    /// The agent hands over: the window (if there is a display) and the viewer show the tab with the
    /// request, and the user is notified.
    fn handoff(&mut self, event_loop: Option<&ActiveEventLoop>, tab: Option<TabId>, message: String) -> Result<Value, String> {
        let tab = tab.or_else(|| self.host.runtime.tabs().last().map(|t| t.id));
        if let Err(e) = self.show(event_loop, tab)
            && !self.has_viewer
        {
            return Err(format!("{e}, and no remote viewer (ghostpane serve, or mcp --viewer ADDR)"));
        }
        if let Some(tab) = tab {
            self.viewer.select(tab);
        }
        if let Some(notifier) = &self.notifier {
            notifier.send("handoff", &message, tab);
        }
        self.host.runtime.hand_over(message);
        Ok(Value::Null)
    }

    /// Domains waiting for approval: expire old ones, and for new ones notify the user and show the
    /// window (with a display), where they can answer.
    fn ask_about_domains(&mut self, event_loop: Option<&ActiveEventLoop>) {
        self.host.runtime.expire_questions();
        let Some(policy) = self.host.runtime.policy() else { return };
        let questions = policy.questions();
        self.asked.retain(|h| questions.iter().any(|q| &q.host == h));
        for q in questions {
            if !self.asked.insert(q.host.clone()) {
                continue;
            }
            if let Some(notifier) = &self.notifier {
                notifier.send("approval", &format!("Allow requests to {}? ({})", q.host, q.url), q.tab);
            }
            if event_loop.is_some() && !self.window.is_shown() {
                let _ = self.show(event_loop, q.tab.or(self.shown_tab));
            }
        }
    }

    /// The user's input in the remote viewer, through the same host-event path as the window's.
    fn apply_viewer_events(&mut self) {
        use ghostpane_engine::input::{self, Step};
        use viewer::ViewerEvent as E;
        let rt = &mut self.host.runtime;
        for event in self.viewer.events() {
            match event {
                E::PointerMove { tab, x, y } => {
                    let _ = rt.send_user_step(tab, Step::MouseMove { x, y, modifiers: 0 });
                }
                E::PointerDown { tab, x, y } => {
                    rt.user_takes_control();
                    let _ = rt.send_user_step(tab, Step::MouseDown { x, y });
                }
                E::PointerUp { tab, x, y } => {
                    let _ = rt.send_user_step(tab, Step::MouseUp { x, y });
                }
                // The browser's positive dy scrolls down, CEF's scrolls up.
                E::Wheel { tab, x, y, dx, dy } => {
                    rt.user_takes_control();
                    let _ = rt.send_user_step(tab, Step::Wheel { x, y, dx: -dx, dy: -dy });
                }
                E::Key { tab, key } => {
                    if let Some(events) = input::named_key_events(&key) {
                        rt.user_takes_control();
                        let _ = rt.send_keys_now(tab, events);
                    }
                }
                E::Text { tab, text } => {
                    rt.user_takes_control();
                    let _ = rt.send_keys_now(tab, text.chars().flat_map(input::char_key_events).collect());
                }
                E::HandBack => rt.hand_back(),
                E::Approve { host, allow, always } => rt.answer_domain(&host, allow, always),
            }
        }
    }

    fn show(&mut self, event_loop: Option<&ActiveEventLoop>, tab: Option<TabId>) -> Result<Value, String> {
        let event_loop = event_loop.ok_or("no display: the window is unavailable")?;
        let tab = match tab {
            Some(tab) => tab,
            None => self.host.runtime.tabs().last().map(|t| t.id).ok_or("no open tab")?,
        };
        self.host.runtime.tab(tab)?;
        self.shown_tab = Some(tab);
        self.window.show(event_loop, &mut self.host.runtime, Some(tab), self.size)?;
        Ok(Value::Null)
    }
}

impl driver::App for McpApp {
    fn tick_headless(&mut self) {
        self.tick(None);
    }

    fn finished(&self) -> bool {
        McpApp::finished(self)
    }
}

impl ApplicationHandler for McpApp {
    fn resumed(&mut self, _event_loop: &ActiveEventLoop) {}

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.tick(Some(event_loop));
        self.window.update(&mut self.host.runtime, &mut self.shown_tab);
    }

    fn window_event(&mut self, _event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        self.window.handle_event(&mut self.host.runtime, self.shown_tab, event);
    }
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
        EngineEvent::DevToolsResult { .. } | EngineEvent::DevToolsEvent { .. } => {}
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
    window: WindowHost,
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
            window: WindowHost::default(),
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
        self.window.follow(&mut self.runtime, tab);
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
                    self.window.show(event_loop, &mut self.runtime, self.active, self.opts.size)?;
                    println!("ok show");
                }
                None => return Err("show: no display".into()),
            },
            Command::Hide => {
                self.window.hide();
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
                let (png, w, h) = self.runtime.screenshot_png(self.active_tab()?, false)?;
                std::fs::write(&path, png).map_err(|e| format!("shot: {e}"))?;
                println!("ok shot {w}x{h} {}", path.display());
            }
            Command::Net => {
                let net = self.runtime.net(self.session)?.lock().unwrap();
                for c in net.iter() {
                    println!(
                        "net id={} tab={} {} type={} status={} bytes={}{} received={} mime={} url={}",
                        c.id,
                        c.tab,
                        c.method,
                        c.resource_type.replace(' ', "-"),
                        c.status,
                        c.body.len(),
                        if c.truncated { "+" } else { "" },
                        c.received,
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
                self.window.hide();
                self.runtime.close_all();
                self.quitting = Some(Instant::now());
            }
        }
        Ok(())
    }

    /// One round of work: create the first tab, take commands, send due input, report events.
    fn tick(&mut self, event_loop: Option<&ActiveEventLoop>) {
        if !self.started {
            let url = self.opts.url.clone();
            match self.open_tab(&url) {
                Ok(_) => {
                    self.started = true;
                    println!("event browser-created");
                }
                // The profile starts asynchronously: try again next round.
                Err(e) if e == ghostpane_core::NOT_READY => {}
                Err(e) => {
                    self.started = true;
                    eprintln!("cannot open the first tab: {e}");
                    self.quitting = Some(Instant::now());
                }
            }
        }
        // Commands act on the first tab: wait until it exists.
        if self.quitting.is_none() && self.started {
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

}

impl driver::App for Controller {
    fn tick_headless(&mut self) {
        self.tick(None);
    }

    fn finished(&self) -> bool {
        Controller::finished(self)
    }
}

impl ApplicationHandler for Controller {
    fn resumed(&mut self, _event_loop: &ActiveEventLoop) {}

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.tick(Some(event_loop));
        self.window.update(&mut self.runtime, &mut self.active);
    }

    fn window_event(&mut self, _event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        if self.window.handle_event(&mut self.runtime, self.active, event) {
            println!("event hidden");
        }
    }
}
