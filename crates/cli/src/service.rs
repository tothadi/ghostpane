//! `ghostpane service`: runs `ghostpane serve` as the user's background service, a launchd agent on macOS and a
//! systemd user unit on Linux, so agents share one browser (and its logins) through `ghostpane mcp --shared`.
//!
//! Everything lives in the data directory ([`data_dir`]): the profiles, the token (readable by the user only) and,
//! from `serve`, `profiles/ghostpane-serve.json` with the server's address, which `mcp --shared` and `view` read.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

/// launchd label, also the plist's name.
#[cfg(target_os = "macos")]
const LABEL: &str = "io.github.tothadi.ghostpane";
/// systemd user unit.
#[cfg(all(unix, not(target_os = "macos")))]
const UNIT: &str = "ghostpane.service";

pub const DEFAULT_LISTEN: &str = "127.0.0.1:7777";

/// The service's directory: `$GHOSTPANE_HOME`, else `~/Library/Application Support/GhostPane` (macOS) or
/// `$XDG_DATA_HOME/ghostpane` (`~/.local/share/ghostpane`, Linux).
pub fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("GHOSTPANE_HOME").filter(|d| !d.is_empty()) {
        return absolute(PathBuf::from(dir));
    }
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    if cfg!(target_os = "macos") {
        return home.join("Library/Application Support/GhostPane");
    }
    match std::env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()) {
        Some(dir) => PathBuf::from(dir).join("ghostpane"),
        None => home.join(".local/share/ghostpane"),
    }
}

pub fn profiles_dir() -> PathBuf {
    data_dir().join("profiles")
}

fn token_file() -> PathBuf {
    data_dir().join("token")
}

fn absolute(path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        return path;
    }
    std::env::current_dir()
        .map(|cwd| cwd.join(&path))
        .unwrap_or(path)
}

/// Where the service's unit file goes.
fn unit_file() -> PathBuf {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    #[cfg(target_os = "macos")]
    return home
        .join("Library/LaunchAgents")
        .join(format!("{LABEL}.plist"));
    #[cfg(not(target_os = "macos"))]
    {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|d| !d.is_empty())
            .map(PathBuf::from);
        config
            .unwrap_or_else(|| home.join(".config"))
            .join("systemd/user/ghostpane.service")
    }
}

/// Is the service installed (its unit file exists)?
pub fn installed() -> bool {
    unit_file().exists()
}

/// The address and token of the `serve` running on `profiles`, if something answers there.
pub struct Running {
    pub mcp_url: String,
    pub token: Option<String>,
}

/// Reads `profiles/ghostpane-serve.json` and checks that the address answers (the file outlives a server stopped
/// by a signal).
pub fn running(profiles: &Path) -> Option<Running> {
    let content = std::fs::read_to_string(profiles.join("ghostpane-serve.json")).ok()?;
    let info: serde_json::Value = serde_json::from_str(&content).ok()?;
    let view_url = info["url"].as_str()?.to_string();
    let mcp_url = match info["mcp"].as_str() {
        Some(url) => url.to_string(),
        None => format!("{}/mcp", view_url.trim_end_matches("/view")),
    };
    let addr = view_url
        .trim_start_matches("http://")
        .split('/')
        .next()?
        .parse::<std::net::SocketAddr>()
        .ok()?;
    std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(1)).ok()?;
    Some(Running {
        mcp_url,
        token: info["token"].as_str().map(String::from),
    })
}

/// Waits up to `limit` for the service to answer.
pub fn wait_running(profiles: &Path, limit: Duration) -> Option<Running> {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(running) = running(profiles) {
            return Some(running);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

const USAGE: &str = "usage: ghostpane service install [--listen ADDR] [serve options]
       ghostpane service uninstall | status | restart [--if-installed]

Runs `ghostpane serve` in the background as your user (a launchd agent on macOS, a systemd user unit on Linux),
started at login and restarted when it stops. Agents share it through `ghostpane mcp --shared`, e.g.
  claude mcp add ghostpane -- ghostpane mcp --shared
--listen defaults to 127.0.0.1:7777. The service restarts itself when a package upgrade replaces the binary;
uninstall it before removing the package. Other serve options (--approve-new, --deny DOMAIN, --record DIR, ...) are
passed to `ghostpane serve`; --profiles and --token-file are set by the service. Data: $GHOSTPANE_HOME, else
~/Library/Application Support/GhostPane (macOS) or ~/.local/share/ghostpane (Linux). Uninstall keeps the data.";

/// `ghostpane service ...`; `args` come after `service`. `check_serve` validates serve options (the same parser as
/// `ghostpane serve`).
pub fn run(args: Vec<String>, check_serve: impl Fn(&[String]) -> Result<(), String>) -> ExitCode {
    let Some((command, rest)) = args.split_first() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let result = match (command.as_str(), rest) {
        ("install", rest) => install(rest, check_serve),
        ("uninstall", []) => uninstall(),
        ("status", []) => return status(),
        ("restart", []) => restart(false),
        ("restart", [flag]) if flag == "--if-installed" => restart(true),
        ("-h" | "--help", _) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        _ => Err(format!("unknown service command: {}", args.join(" "))),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn install(
    args: &[String],
    check_serve: impl Fn(&[String]) -> Result<(), String>,
) -> Result<(), String> {
    let mut listen = DEFAULT_LISTEN.to_string();
    let mut serve = Vec::new();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--listen" => {
                listen = it
                    .next()
                    .ok_or("--listen needs an address like 127.0.0.1:7777")?
                    .clone()
            }
            "--profiles" | "--token-file" | "--profile" => {
                return Err(format!(
                    "{arg} is set by the service (data: {})",
                    data_dir().display()
                ));
            }
            _ => serve.push(arg.clone()),
        }
    }
    listen
        .parse::<std::net::SocketAddr>()
        .map_err(|_| format!("bad address {listen}"))?;
    let dir = data_dir();
    let profiles = profiles_dir();
    std::fs::create_dir_all(&profiles)
        .map_err(|e| format!("cannot create {}: {e}", profiles.display()))?;
    ensure_token(&token_file())?;
    let mut serve_args: Vec<String> = vec!["serve".into(), "--service".into(), "--listen".into(), listen];
    serve_args.extend([
        "--profiles".into(),
        path_arg(&profiles)?,
        "--token-file".into(),
        path_arg(&token_file())?,
    ]);
    serve_args.extend(serve);
    check_serve(&serve_args)?;
    let exe = service_exe()?;
    let mut command = vec![path_arg(&exe)?];
    command.extend(serve_args);

    let unit = unit_file();
    if let Some(parent) = unit.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let content = unit_content(&command, &dir)?;
    std::fs::write(&unit, content).map_err(|e| format!("cannot write {}: {e}", unit.display()))?;
    println!("service file: {}", unit.display());
    load()?;
    println!("data: {}", dir.display());
    // CEF takes a few seconds to start.
    match wait_running(&profiles, Duration::from_secs(60)) {
        Some(running) => {
            println!(
                "GhostPane runs at {} (viewer: `ghostpane view`)",
                running.mcp_url
            );
            println!(
                "Register it with your agent, e.g.: claude mcp add ghostpane -- ghostpane mcp --shared"
            );
            linger_hint();
            Ok(())
        }
        None => Err(format!(
            "the service doesn't answer after 60 s; see `ghostpane service status`{}",
            log_hint()
        )),
    }
}

fn uninstall() -> Result<(), String> {
    let unit = unit_file();
    if !unit.exists() {
        return Err("the service isn't installed".into());
    }
    unload();
    std::fs::remove_file(&unit).map_err(|e| format!("cannot remove {}: {e}", unit.display()))?;
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = systemctl(&["daemon-reload"]);
    println!(
        "removed {}; the data stays in {}",
        unit.display(),
        data_dir().display()
    );
    Ok(())
}

fn restart(if_installed: bool) -> Result<(), String> {
    if !installed() {
        return if if_installed {
            Ok(())
        } else {
            Err("the service isn't installed".into())
        };
    }
    #[cfg(target_os = "macos")]
    {
        // `kickstart -k` restarts a loaded agent; after `bootout` (or a reboot without login) load it again.
        if launchctl(&["kickstart", "-k", &target()]).is_err() {
            load()?;
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    systemctl(&["restart", UNIT])?;
    #[cfg(not(unix))]
    return Err("the service runs on macOS and Linux only".into());
    #[cfg(unix)]
    match wait_running(&profiles_dir(), Duration::from_secs(60)) {
        Some(running) => {
            println!("GhostPane runs at {}", running.mcp_url);
            Ok(())
        }
        None => Err(format!(
            "the service doesn't answer after 60 s{}",
            log_hint()
        )),
    }
}

fn status() -> ExitCode {
    if !installed() {
        println!("not installed (ghostpane service install)");
        return ExitCode::FAILURE;
    }
    println!("installed: {}", unit_file().display());
    #[cfg(target_os = "macos")]
    match Command::new("launchctl")
        .args(["print", &target()])
        .output()
    {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout);
            let field = |name: &str| {
                text.lines().find_map(|l| {
                    l.trim()
                        .strip_prefix(name)
                        .map(|v| v.trim_start_matches(" = ").to_string())
                })
            };
            let state = field("state").unwrap_or_else(|| "unknown".into());
            match field("pid") {
                Some(pid) => println!("launchd: {state}, pid {pid}"),
                None => println!(
                    "launchd: {state}, last exit {}",
                    field("last exit code").unwrap_or_default()
                ),
            }
        }
        _ => println!("launchd: not loaded (ghostpane service restart loads it)"),
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let state = Command::new("systemctl")
            .args(["--user", "is-active", UNIT])
            .output();
        let state = state
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        println!(
            "systemd: {}",
            if state.is_empty() { "unknown" } else { &state }
        );
    }
    match running(&profiles_dir()) {
        Some(running) => {
            println!("answers at {} (viewer: `ghostpane view`)", running.mcp_url);
            println!("data: {}", data_dir().display());
            ExitCode::SUCCESS
        }
        None => {
            println!("doesn't answer{}", log_hint());
            ExitCode::FAILURE
        }
    }
}

/// Creates the token file (64 hex digits, readable by the user only) unless it exists.
fn ensure_token(path: &Path) -> Result<(), String> {
    if path.exists() {
        return Ok(());
    }
    let mut bytes = [0u8; 32];
    std::io::Read::read_exact(
        &mut std::fs::File::open("/dev/urandom")
            .map_err(|e| format!("cannot read /dev/urandom: {e}"))?,
        &mut bytes,
    )
    .map_err(|e| format!("cannot read /dev/urandom: {e}"))?;
    let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .open(path)
        .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    std::io::Write::write_all(&mut file, format!("{token}\n").as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

fn path_arg(path: &Path) -> Result<String, String> {
    path.to_str()
        .map(String::from)
        .ok_or_else(|| format!("{} is not UTF-8", path.display()))
}

/// The binary the service runs: a path that survives upgrades. macOS: the binary inside the app (Homebrew's
/// `bin/ghostpane` points there, and `main` runs from there already). Linux: the path it was started by, symlinks
/// kept (Homebrew's Cellar path changes with every version, its `bin/ghostpane` doesn't).
fn service_exe() -> Result<PathBuf, String> {
    #[cfg(target_os = "macos")]
    return std::env::current_exe().map_err(|e| format!("cannot find the ghostpane binary: {e}"));
    #[cfg(not(target_os = "macos"))]
    {
        let arg0 = PathBuf::from(std::env::args_os().next().unwrap_or_default());
        if arg0.components().count() > 1 {
            return Ok(absolute(arg0));
        }
        let found = std::env::var_os("PATH")
            .into_iter()
            .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
            .map(|dir| dir.join(&arg0))
            .find(|p| p.is_file());
        match found {
            Some(path) => Ok(absolute(path)),
            None => std::env::current_exe()
                .map_err(|e| format!("cannot find the ghostpane binary: {e}")),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// macOS: launchd agent

#[cfg(target_os = "macos")]
fn target() -> String {
    // SAFETY: getuid has no preconditions.
    format!("gui/{}/{LABEL}", unsafe { libc::getuid() })
}

#[cfg(target_os = "macos")]
fn launchctl(args: &[&str]) -> Result<(), String> {
    let out = Command::new("launchctl")
        .args(args)
        .output()
        .map_err(|e| format!("cannot run launchctl: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!(
        "launchctl {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr).trim()
    ))
}

#[cfg(target_os = "macos")]
fn log_file() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
        .join("Library/Logs/GhostPane/service.log")
}

#[cfg(target_os = "macos")]
fn log_hint() -> String {
    format!("; log: {}", log_file().display())
}

#[cfg(target_os = "macos")]
fn linger_hint() {}

/// A LaunchAgent in the user's GUI session, so `show` can open a window. `KeepAlive` restarts it when it fails or
/// its binary was replaced (it stays stopped after a clean exit: the package was removed);
/// `Interactive` keeps macOS from throttling it like a background job (pages render off-screen all the time).
#[cfg(target_os = "macos")]
fn unit_content(command: &[String], dir: &Path) -> Result<String, String> {
    let log = log_file();
    if let Some(parent) = log.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let args: String = command
        .iter()
        .map(|a| format!("\n    <string>{}</string>", xml(a)))
        .collect();
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array>{args}
  </array>
  <key>WorkingDirectory</key>
  <string>{dir}</string>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>
    <false/>
  </dict>
  <key>ThrottleInterval</key>
  <integer>10</integer>
  <key>ProcessType</key>
  <string>Interactive</string>
  <key>StandardOutPath</key>
  <string>{log}</string>
  <key>StandardErrorPath</key>
  <string>{log}</string>
</dict>
</plist>
"#,
        dir = xml(&path_arg(dir)?),
        log = xml(&path_arg(&log)?),
    ))
}

#[cfg(target_os = "macos")]
fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Loads the agent, replacing a loaded one (an earlier install).
#[cfg(target_os = "macos")]
fn load() -> Result<(), String> {
    unload();
    // SAFETY: getuid has no preconditions.
    let domain = format!("gui/{}", unsafe { libc::getuid() });
    launchctl(&["bootstrap", &domain, &path_arg(&unit_file())?])
}

#[cfg(target_os = "macos")]
fn unload() {
    let _ = launchctl(&["bootout", &target()]);
    // bootout returns before the process is gone; the next start needs Chromium's profile lock.
    let deadline = Instant::now() + Duration::from_secs(15);
    while launchctl(&["print", &target()]).is_ok() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
    }
}

// ---------------------------------------------------------------------------------------------
// Linux: systemd user unit

#[cfg(all(unix, not(target_os = "macos")))]
fn systemctl(args: &[&str]) -> Result<(), String> {
    let out = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .map_err(|e| format!("cannot run systemctl: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!(
        "systemctl --user {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr).trim()
    ))
}

/// The service's log. `-u ghostpane` alone misses GhostPane's own lines: Chromium moves the browser process into a
/// scope of its own (`app-org.chromium.Chromium-PID.scope`, for the XDG desktop portal) right after it starts, and
/// journald files its later lines under that scope. They keep their identifier, so the log matches the unit's
/// lines from systemd, the lines from the unit, and every line from `ghostpane`.
#[cfg(all(unix, not(target_os = "macos")))]
const JOURNAL_MATCH: &str =
    "USER_UNIT=ghostpane.service + _SYSTEMD_USER_UNIT=ghostpane.service + SYSLOG_IDENTIFIER=ghostpane";

#[cfg(all(unix, not(target_os = "macos")))]
fn log_hint() -> String {
    format!("; log: journalctl --user {JOURNAL_MATCH}")
}

/// Without a display the service runs at boot only if the user lingers (else it stops at logout).
#[cfg(all(unix, not(target_os = "macos")))]
fn linger_hint() {
    if has_display() {
        return;
    }
    let user = std::env::var("USER").unwrap_or_default();
    let linger = Command::new("loginctl")
        .args(["show-user", &user, "--property=Linger"])
        .output();
    if linger.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "Linger=no") {
        println!("To keep it running without a login session: loginctl enable-linger {user}");
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn has_display() -> bool {
    ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|v| std::env::var_os(v).is_some_and(|d| !d.is_empty()))
}

/// Installed from a desktop session, the unit belongs to the graphical session (it gets the session's display, so
/// `show` works); otherwise it starts with the user's manager and runs headless.
#[cfg(all(unix, not(target_os = "macos")))]
fn unit_content(command: &[String], dir: &Path) -> Result<String, String> {
    let exec: Vec<String> = command.iter().map(|a| systemd_quote(a)).collect();
    let target = if has_display() {
        "graphical-session.target"
    } else {
        "default.target"
    };
    let session = if has_display() {
        "After=graphical-session.target\nPartOf=graphical-session.target\n"
    } else {
        ""
    };
    Ok(format!(
        "# The log: journalctl --user {JOURNAL_MATCH}
# (Chromium moves the browser process into a scope of its own, so -u ghostpane alone misses most of it.)
[Unit]
Description=GhostPane, a browser for agents (MCP over HTTP)
{session}
[Service]
ExecStart={exec}
WorkingDirectory={dir}
Restart=on-failure
RestartSec=10

[Install]
WantedBy={target}
",
        exec = exec.join(" "),
        // A path setting takes the rest of the line as it is (no quotes); only specifiers need escaping.
        dir = path_arg(dir)?.replace('%', "%%"),
    ))
}

/// One ExecStart word: double-quoted, with systemd's specifiers (`%`) and variables (`$`) escaped.
#[cfg(all(unix, not(target_os = "macos")))]
fn systemd_quote(s: &str) -> String {
    let escaped = s
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$");
    format!("\"{escaped}\"")
}

#[cfg(all(unix, not(target_os = "macos")))]
fn load() -> Result<(), String> {
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", UNIT])?;
    systemctl(&["restart", UNIT])
}

#[cfg(all(unix, not(target_os = "macos")))]
fn unload() {
    let _ = systemctl(&["disable", "--now", UNIT]);
}

// ---------------------------------------------------------------------------------------------
// Windows: not yet (M5)

#[cfg(not(unix))]
fn unit_content(_: &[String], _: &Path) -> Result<String, String> {
    Err("the service runs on macOS and Linux only".into())
}

#[cfg(not(unix))]
fn load() -> Result<(), String> {
    Err("the service runs on macOS and Linux only".into())
}

#[cfg(not(unix))]
fn unload() {}

#[cfg(not(unix))]
fn log_hint() -> String {
    String::new()
}

#[cfg(not(unix))]
fn linger_hint() {}

// ---------------------------------------------------------------------------------------------
// Upgrades

/// What [`ExeWatch::check`] found.
#[derive(Debug, PartialEq, Eq)]
pub enum ExeChange {
    /// A new binary is in place (a package upgrade): exit with [`EXIT_REPLACED`] so the service manager starts it.
    Replaced,
    /// The binary is gone for good (the package was removed): exit with success, so the service stays stopped.
    Removed,
}

/// Exit code of a service whose binary was replaced; launchd and systemd restart it (the unit restarts on failure).
pub const EXIT_REPLACED: u8 = 75;

/// Watches the service's binary. A package upgrade replaces it while the old process runs, and the old process
/// can't start its helpers from the new files: the service exits and its manager starts the new binary.
///
/// Before it reports [`ExeChange::Replaced`], the new binary runs once (`--version`, [`first_run`]): on macOS the
/// first launch of a newly downloaded, ad hoc signed binary by launchd was refused (AMFI "Launch Constraint
/// Violation", 2026-12-08) and the next one, after launchd's throttle, ran. Its first launch is then ours, retried
/// when refused, and launchd's start of the service succeeds.
pub struct ExeWatch {
    path: PathBuf,
    id: Option<(u64, u64)>,
    /// A different binary seen once: it must still be there at the next check (an upgrade in progress settles).
    pending: Option<(u64, u64)>,
    missing_since: Option<Instant>,
    next: Instant,
    /// The new binary's first run, in a thread; it says when it's done.
    first_run: Option<std::sync::mpsc::Receiver<()>>,
}

const EXE_CHECK: Duration = Duration::from_secs(10);
const EXE_GONE: Duration = Duration::from_secs(120);
/// Runs of the new binary before the service exits anyway, the pause between them, and the time one may take.
const FIRST_RUN_TRIES: u32 = 4;
const FIRST_RUN_PAUSE: Duration = Duration::from_secs(5);
const FIRST_RUN_LIMIT: Duration = Duration::from_secs(10);

impl ExeWatch {
    /// The path the process was started by (the unit's; macOS: the binary inside the app).
    pub fn new() -> Self {
        let arg0 = absolute(PathBuf::from(std::env::args_os().next().unwrap_or_default()));
        let path = if arg0.is_file() { arg0 } else { std::env::current_exe().unwrap_or(arg0) };
        let id = identity(&path);
        ExeWatch { path, id, pending: None, missing_since: None, next: Instant::now() + EXE_CHECK, first_run: None }
    }

    pub fn check(&mut self) -> Option<ExeChange> {
        if let Some(done) = &self.first_run {
            return match done.try_recv() {
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                _ => Some(ExeChange::Replaced),
            };
        }
        if Instant::now() < self.next || self.id.is_none() {
            return None;
        }
        self.next = Instant::now() + EXE_CHECK;
        let Some(id) = identity(&self.path) else {
            let since = *self.missing_since.get_or_insert_with(Instant::now);
            return (since.elapsed() > EXE_GONE).then_some(ExeChange::Removed);
        };
        self.missing_since = None;
        if Some(id) == self.id {
            self.pending = None;
            return None;
        }
        if self.pending == Some(id) {
            eprintln!("the ghostpane binary was replaced (an upgrade): running the new one once before exiting");
            let (tx, rx) = std::sync::mpsc::channel();
            let path = self.path.clone();
            std::thread::spawn(move || {
                match first_run(&path, FIRST_RUN_TRIES, FIRST_RUN_PAUSE, FIRST_RUN_LIMIT) {
                    Ok(version) => eprintln!("the new binary runs: {version}"),
                    Err(e) => eprintln!("the new binary didn't run ({e}); exiting anyway"),
                }
                let _ = tx.send(());
            });
            self.first_run = Some(rx);
            return None;
        }
        self.pending = Some(id);
        None
    }
}

/// Runs `path --version` until it answers, up to `tries` times with `pause` between them, each run cut off after
/// `limit`. Returns the version line, or what went wrong the last time.
pub fn first_run(path: &Path, tries: u32, pause: Duration, limit: Duration) -> Result<String, String> {
    let mut last = String::new();
    for attempt in 1..=tries {
        if attempt > 1 {
            std::thread::sleep(pause);
        }
        match run_version(path, limit) {
            Ok(version) => return Ok(version),
            Err(e) => {
                eprintln!("first run of the new binary, try {attempt} of {tries}: {e}");
                last = e;
            }
        }
    }
    Err(last)
}

fn run_version(path: &Path, limit: Duration) -> Result<String, String> {
    use std::io::Read;
    let mut child = Command::new(path)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot start it: {e}"))?;
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("no answer within {limit:?}"));
            }
            Err(e) => return Err(format!("cannot wait for it: {e}")),
        }
    };
    let mut out = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_string(&mut out);
    }
    let line = out.lines().next().unwrap_or("").trim().to_string();
    if status.success() && line.starts_with("ghostpane ") {
        Ok(line)
    } else if status.success() {
        Err(format!("unexpected output {line:?}"))
    } else {
        Err(exit_text(status))
    }
}

fn exit_text(status: std::process::ExitStatus) -> String {
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return format!("killed by signal {signal}");
    }
    format!("exited with {status}")
}

/// Device and inode of the file `path` leads to (symlinks followed): a new package's binary is a new file.
#[cfg(unix)]
fn identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

#[cfg(not(unix))]
fn identity(_: &Path) -> Option<(u64, u64)> {
    None
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ghostpane-first-run-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const SHORT: Duration = Duration::from_millis(10);

    // One test: tests run in threads, and a script that one thread is writing can't be started while another
    // thread forks (the child holds the file open for writing: "Text file busy" on Linux).
    #[test]
    fn first_run() {
        let dir = scratch("tests");
        let limit = Duration::from_secs(5);

        let answers = script(&dir, "answers", "echo \"ghostpane 9.9.9\"");
        assert_eq!(super::first_run(&answers, 1, SHORT, limit), Ok("ghostpane 9.9.9".to_string()));

        // Killed the first time (like AMFI's refusal), runs the second time.
        let mark = dir.join("ran");
        let body = format!(
            "if [ -e '{0}' ]; then echo 'ghostpane 9.9.9'; else touch '{0}'; kill -9 $$; fi",
            mark.display()
        );
        let refused_once = script(&dir, "refused-once", &body);
        assert_eq!(super::first_run(&refused_once, 2, SHORT, limit), Ok("ghostpane 9.9.9".to_string()));

        let killed = script(&dir, "killed", "kill -9 $$");
        assert_eq!(super::first_run(&killed, 2, SHORT, limit), Err("killed by signal 9".to_string()));
        let hangs = script(&dir, "hangs", "exec sleep 30");
        assert_eq!(
            super::first_run(&hangs, 1, SHORT, Duration::from_millis(200)),
            Err("no answer within 200ms".to_string())
        );
        let other = script(&dir, "other", "echo hello");
        assert_eq!(super::first_run(&other, 1, SHORT, limit), Err("unexpected output \"hello\"".to_string()));
        assert!(super::first_run(&dir.join("missing"), 1, SHORT, SHORT).unwrap_err().starts_with("cannot start it"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
