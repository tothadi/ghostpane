# Platforms

macOS and Linux specifics: the app bundle, launching, headless mode, GPUs and the sandbox. Windows is M5.

## macOS: the app bundle

macOS needs an `.app` bundle with `Chromium Embedded Framework.framework` and helper apps (`ghostpane Helper.app`,
`… Helper (GPU)`, `(Renderer)`, `(Plugin)`, `(Alerts)`); the same binary is the subprocess entry point on every OS.

## macOS: started through a symlink

macOS, started through a symlink (Homebrew's `bin/ghostpane`): Chromium takes the app bundle from the path the
browser process was started with, and the helpers' sandbox may only read that bundle, so they couldn't load the
CEF framework ("file system sandbox blocked open()"). `main` re-execs from the canonical path first
(`run_from_bundle`); `load_framework` canonicalizes too.

## macOS: a binary overwritten while it runs

macOS kills (SIGKILL, exit 137, no output) every new launch of a binary that was overwritten in place while an
older copy still runs, e.g. an agent's MCP server. The bundler therefore deletes the old `.app` first; after a
rebuild, reconnect running MCP clients (`/mcp` in Claude Code).

## Linux: headless, GPU and window

Linux (verified 2026-12-04 on CachyOS x86_64, NVIDIA A4000): without `DISPLAY`/`WAYLAND_DISPLAY` CEF fails to
start ("Missing X server"), and so does winit's event loop. GhostPane then switches to `ozone-platform=headless`. With a GPU
(a `/dev/dri/renderD*` node) ANGLE runs on Vulkan (`use-angle=vulkan`, `enable-features=Vulkan`) and WebGL reports
the real GPU; without one (servers, CI) on SwiftShader (`use-angle=swiftshader`; WebGL reports SwiftShader, a strong
bot signal). ANGLE-on-Vulkan without a GPU made the GPU process fail to start in a loop (missing `VK_KHR_surface`
in SwiftShader's Vulkan), which starved the browser and lost DevTools results. `--enable-unsafe-swiftshader` stays
off: Chromium may later drop WebGL on SwiftShader without it. No Xvfb needed; `show` answers `err show: no
display`. With a display (KDE Wayland) the window works. The window's `app_id` / `WM_CLASS` is `ghostpane`
and X11 gets the icon from the window. Wayland shows the icon only from an installed `ghostpane.desktop` (the `.deb` and the
AUR package install it; KDE shows a generic "W" otherwise). The release build's frame rate on Linux is still to be measured
(47 fps in a debug build in the VM).

## Linux: the sandbox

Linux sandbox: Ubuntu 23.10+ restricts unprivileged user namespaces (AppArmor), so Chromium falls back to the SUID
helper `chrome-sandbox`, which must be root-owned with mode 4755, else it aborts at start. CI lifts the restriction
(`kernel.apparmor_restrict_unprivileged_userns=0`); packages must handle it (SUID helper or an AppArmor profile).
Never add `--no-sandbox`.
