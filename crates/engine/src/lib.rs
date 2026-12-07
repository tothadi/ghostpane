//! CEF integration: the CEF application and its switches, process start-up and shutdown, browser
//! handlers (off-screen rendering, page state, network capture), host input and what the page is
//! told about the machine.
//!
//! The same executable is the browser process and every CEF subprocess (renderer, GPU, utility):
//! call [`is_subprocess`] first and hand over to [`run_subprocess`] when it returns true.

pub mod browser;
pub mod devtools;
pub mod display;
pub mod input;
pub mod policy;

pub use cef;

use cef::*;
use std::path::{Path, PathBuf};

/// True when this process was started by CEF as one of its subprocesses.
pub fn is_subprocess() -> bool {
    std::env::args().any(|a| a.starts_with("--type="))
}

/// Runs a CEF subprocess (renderer, GPU, utility) and returns its exit code.
pub fn run_subprocess() -> i32 {
    let args = args::Args::new();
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
    execute_process(Some(args.as_main_args()), Some(&mut app), std::ptr::null_mut())
}

#[cfg(target_os = "macos")]
fn load_framework(helper: bool) -> library_loader::LibraryLoader {
    // The real path: package managers put a symlink on the PATH (Homebrew: bin/ghostpane -> the
    // binary inside GhostPane.app), and the framework is found relative to the bundle.
    let exe = std::env::current_exe().expect("no current exe");
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    let loader = library_loader::LibraryLoader::new(&exe, helper);
    assert!(
        loader.load(),
        "cannot load the CEF framework (run GhostPane from its .app bundle)"
    );
    loader
}

/// The initialized browser process. Keep it alive while CEF runs; call [`Engine::shutdown`] after
/// every browser has closed.
pub struct Engine {
    #[cfg(target_os = "macos")]
    _loader: library_loader::LibraryLoader,
    _args: args::Args,
    profiles_dir: PathBuf,
}

impl Engine {
    /// Initializes CEF for the browser process. Profiles (one request context each, see
    /// [`browser::create_request_context`]) live in subdirectories of `profiles_dir`; the global
    /// context keeps its data in `profiles_dir/default`.
    pub fn start(profiles_dir: &Path) -> Result<Engine, String> {
        // Chromium lets one process use a root cache directory; a second one hands over to it
        // ("Opening in existing browser session", printed on stdout) and exits.
        #[cfg(unix)]
        if let Some(owner) = singleton_owner(profiles_dir) {
            return Err(format!(
                "{} is in use by another GhostPane (pid {owner}); give this one its own directory with --profiles",
                profiles_dir.display()
            ));
        }
        #[cfg(target_os = "macos")]
        let loader = load_framework(false);
        let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
        let args = args::Args::new();

        let mut app = GpApp::new();
        let code = execute_process(Some(args.as_main_args()), Some(&mut app), std::ptr::null_mut());
        if code != -1 {
            return Err(format!("expected the browser process, CEF returned {code}"));
        }

        let default_profile = profiles_dir.join("default");
        std::fs::create_dir_all(&default_profile)
            .map_err(|e| format!("cannot create profile directory: {e}"))?;
        let root = CefString::from(profiles_dir.to_string_lossy().as_ref());
        let default_profile = CefString::from(default_profile.to_string_lossy().as_ref());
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
            root_cache_path: root,
            cache_path: default_profile,
            persist_session_cookies: 1,
            ..Default::default()
        };
        if initialize(Some(args.as_main_args()), Some(&settings), Some(&mut app), std::ptr::null_mut()) != 1 {
            return Err("CEF initialization failed".into());
        }
        Ok(Engine {
            #[cfg(target_os = "macos")]
            _loader: loader,
            _args: args,
            profiles_dir: profiles_dir.to_path_buf(),
        })
    }

    pub fn profiles_dir(&self) -> &Path {
        &self.profiles_dir
    }

    /// Runs one round of CEF's message loop (external message pump, on the main thread).
    pub fn do_work(&self) {
        do_message_loop_work();
    }

    pub fn shutdown(self) {
        shutdown();
    }
}

/// The live process holding Chromium's singleton lock on `dir` (a `SingletonLock` symlink to
/// `host-pid`), if any.
#[cfg(unix)]
fn singleton_owner(dir: &Path) -> Option<i32> {
    let target = std::fs::read_link(dir.join("SingletonLock")).ok()?;
    let pid: i32 = target.to_string_lossy().rsplit('-').next()?.parse().ok()?;
    // Signal 0 only checks that the process exists.
    // SAFETY: kill with signal 0 has no effect on the target.
    let alive = unsafe { libc::kill(pid, 0) } == 0
        || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
    (alive && pid != std::process::id() as i32).then_some(pid)
}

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
            // default GL backend also wants an X display. With a GPU it runs on Vulkan (the real
            // GPU); without one (servers, CI) on SwiftShader: ANGLE's Vulkan backend there needs
            // surface extensions SwiftShader's Vulkan doesn't offer, and the GPU process would fail
            // to start over and over (thousands of times a minute, starving the browser).
            #[cfg(target_os = "linux")]
            if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
                cl.append_switch_with_value(Some(&"ozone-platform".into()), Some(&"headless".into()));
                if has_gpu_render_node() {
                    cl.append_switch_with_value(Some(&"use-angle".into()), Some(&"vulkan".into()));
                    cl.append_switch_with_value(Some(&"enable-features".into()), Some(&"Vulkan".into()));
                } else {
                    cl.append_switch_with_value(Some(&"use-angle".into()), Some(&"swiftshader".into()));
                }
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

/// A GPU the browser can render on: a DRM render node (`/dev/dri/renderD128`, ...).
#[cfg(target_os = "linux")]
fn has_gpu_render_node() -> bool {
    std::fs::read_dir("/dev/dri")
        .map(|entries| entries.flatten().any(|e| e.file_name().to_string_lossy().starts_with("renderD")))
        .unwrap_or(false)
}
