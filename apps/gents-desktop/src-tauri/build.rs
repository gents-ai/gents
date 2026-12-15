use std::env;

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos")
        && env::var("PROFILE").as_deref() == Ok("release")
    {
        println!("cargo:rustc-link-arg-bin=gents-desktop-tauri=-Wl,-no_exported_symbols");
    }
    tauri_build::build()
}
