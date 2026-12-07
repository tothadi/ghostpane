//! Linux: the binary finds `libcef.so` next to itself (`rpath $ORIGIN`), so it runs from its directory
//! (`/opt/ghostpane`, an unpacked tarball) without `LD_LIBRARY_PATH`.

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-arg-bin=ghostpane=-Wl,-rpath,$ORIGIN");
    }
}
