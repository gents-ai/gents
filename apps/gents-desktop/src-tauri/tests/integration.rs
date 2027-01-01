#[cfg(all(target_os = "macos", feature = "native-e2e", debug_assertions))]
#[path = "browser_data.rs"]
mod browser_data;
#[cfg(all(target_os = "macos", feature = "native-e2e", debug_assertions))]
#[path = "frame_ipc.rs"]
mod frame_ipc;

#[cfg(all(target_os = "macos", feature = "native-e2e", debug_assertions))]
fn desktop_binary() -> std::ffi::OsString {
    std::env::var_os("CARGO_BIN_EXE_gents-desktop-tauri")
        .expect("cargo test and nextest set CARGO_BIN_EXE_gents-desktop-tauri")
}
