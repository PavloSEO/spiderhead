//! Windows gives the main thread 1 MiB of stack, macOS and Linux 8 MiB. Building the
//! tool list may need more than the first in a debug build.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/STACK:8388608");
    }
}
