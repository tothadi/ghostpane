//! Builds the `ghostpane` binary and wraps it into `target/bundle/ghostpane.app`: CEF framework plus
//! the helper apps (`ghostpane Helper.app`, `(GPU)`, `(Renderer)`, `(Plugin)`, `(Alerts)`), each running
//! a copy of the same binary.
//!
//! Usage: `cargo run -p ghostpane-macos-bundle [-- <output dir>]`

#[cfg(target_os = "macos")]
fn main() {
    use cef::build_util::mac::{BundleInfo, build_bundle};
    use std::path::PathBuf;

    let output = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("target/bundle"));
    std::fs::create_dir_all(&output).expect("cannot create output directory");
    // Start from a fresh .app: overwriting a binary in place while an older copy still runs (e.g. an
    // MCP server started by an agent) makes macOS kill every new launch of it (SIGKILL, exit 137),
    // because the cached code signature no longer matches the file. New files avoid that.
    let app = output.join("ghostpane.app");
    if app.exists() {
        std::fs::remove_dir_all(&app).expect("cannot remove the previous bundle");
    }

    let version = env!("CARGO_PKG_VERSION")
        .parse()
        .expect("invalid package version");
    let info = BundleInfo::new(
        "ghostpane",
        "io.github.tothadi.ghostpane",
        "ghostpane",
        "English",
        version,
    );
    match build_bundle(&output, "ghostpane", info) {
        Ok(path) => println!("bundle: {}", path.display()),
        Err(err) => {
            eprintln!("bundling failed: {err}");
            std::process::exit(1);
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("ghostpane-macos-bundle only runs on macOS");
    std::process::exit(1);
}
