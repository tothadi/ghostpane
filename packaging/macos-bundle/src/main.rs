//! Builds the `ghostpane` binary and wraps it into `target/bundle/GhostPane.app`: CEF framework plus
//! the helper apps (`ghostpane Helper.app`, `(GPU)`, `(Renderer)`, `(Plugin)`, `(Alerts)`), each running
//! a copy of the same binary. The executable keeps its command name; the app is called GhostPane
//! (bundle directory, `CFBundleName`, `CFBundleDisplayName`), which is what the Dock and menus show.
//!
//! With `--release` it builds the release binary into `target/package/GhostPane.app`, strips it, signs
//! the whole app ad hoc (no Apple Developer ID: see the README) and zips it for the Homebrew cask into
//! `target/package/ghostpane-<version>-macos-<arch>.zip`.
//!
//! Usage: `cargo run -p ghostpane-macos-bundle [-- [--release] [<output dir>]]`

#[cfg(target_os = "macos")]
fn main() {
    use cef::build_util::mac::{BundleInfo, build_bundle, bundle};
    use std::path::PathBuf;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let release = args.iter().any(|a| a == "--release");
    let output = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .map(PathBuf::from)
        // A release app goes next to its zip, so it never replaces the development bundle (an agent's MCP
        // server may run from it).
        .unwrap_or_else(|| PathBuf::from(if release { "target/package" } else { "target/bundle" }));
    std::fs::create_dir_all(&output).expect("cannot create output directory");
    // Start from a fresh .app: overwriting a binary in place while an older copy still runs (e.g. an
    // MCP server started by an agent) makes macOS kill every new launch of it (SIGKILL, exit 137),
    // because the cached code signature no longer matches the file. New files avoid that.
    let app = output.join("GhostPane.app");
    for old in [app.clone(), output.join("ghostpane.app")] {
        if old.exists() {
            std::fs::remove_dir_all(&old).expect("cannot remove the previous bundle");
        }
    }

    let version = env!("CARGO_PKG_VERSION");
    let info = BundleInfo::new(
        "GhostPane",
        "io.github.tothadi.ghostpane",
        "GhostPane",
        "English",
        version.parse().expect("invalid package version"),
    );
    let built = if release {
        run("cargo", &["build", "--release", "-p", "ghostpane-cli"]);
        let resources = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources");
        bundle(&output, &PathBuf::from("target/release"), "ghostpane", "ghostpane", Some(resources), info)
    } else {
        build_bundle(&output, "ghostpane", info)
    };
    // cef-rs names the bundle after the executable (`ghostpane.app`); rename it to the app's name.
    if let Err(err) = built.and_then(|built| Ok(std::fs::rename(&built, &app)?)) {
        eprintln!("bundling failed: {err}");
        std::process::exit(1);
    }
    println!("bundle: {}", app.display());
    if !release {
        return;
    }

    // The main binary and its helper copies, without debug info; then one ad-hoc signature over the
    // app (stripping invalidates the linker's signature).
    let mut binaries = vec![app.join("Contents/MacOS/ghostpane")];
    for entry in std::fs::read_dir(app.join("Contents/Frameworks")).expect("no Frameworks") {
        let helper = entry.expect("unreadable Frameworks").path();
        if helper.extension().is_some_and(|e| e == "app") {
            let name = helper.file_stem().unwrap().to_string_lossy().to_string();
            binaries.push(helper.join("Contents/MacOS").join(name));
        }
    }
    for binary in &binaries {
        run("strip", &["-x", &binary.to_string_lossy()]);
    }
    run("codesign", &["--force", "--deep", "--sign", "-", &app.to_string_lossy()]);

    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        other => other,
    };
    let package = PathBuf::from("target/package");
    std::fs::create_dir_all(&package).expect("cannot create target/package");
    let zip = package.join(format!("ghostpane-{version}-macos-{arch}.zip"));
    let _ = std::fs::remove_file(&zip);
    // ditto keeps the framework's symlinks, which zip(1) would turn into copies.
    run("ditto", &["-c", "-k", "--keepParent", &app.to_string_lossy(), &zip.to_string_lossy()]);
    println!("zip: {}", zip.display());
}

#[cfg(target_os = "macos")]
fn run(program: &str, args: &[&str]) {
    let status = std::process::Command::new(program).args(args).status();
    if !status.is_ok_and(|s| s.success()) {
        eprintln!("{program} {} failed", args.join(" "));
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("ghostpane-macos-bundle only runs on macOS");
    std::process::exit(1);
}
