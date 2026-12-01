//! Client host layer: Tauri desktop and mobile entrypoint wiring `gents-desktop-bridge`.
//!
//! Client shell and lifecycle models live in `crates/gents/proofs/Proofs/Clients/`.

#[cfg(any(target_os = "ios", all(test, target_os = "macos")))]
mod backup_exclusion;
mod bridge;
pub mod browser_data;
#[cfg(all(target_os = "macos", feature = "native-e2e", debug_assertions))]
pub mod frame_probe;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(target_os = "android")]
    android_home();
    bridge::run();
}

/// Android gives an app no home directory. Its private storage stands in, so
/// the data paths the desktop resolves from HOME land under it. The process
/// name is the application id, so this holds for every identifier.
#[cfg(target_os = "android")]
fn android_home() {
    if std::env::var_os("HOME").is_some_and(|home| !home.is_empty() && home != "/") {
        return;
    }
    let Ok(cmdline) = std::fs::read("/proc/self/cmdline") else {
        return;
    };
    let name = cmdline.split(|byte| *byte == 0).next().unwrap_or_default();
    let package = String::from_utf8_lossy(name);
    let package = package.split(':').next().unwrap_or_default();
    if package.is_empty() || package.contains('/') {
        return;
    }
    let files = std::path::Path::new("/data/data").join(package).join("files");
    let data = files.join(".local/share");
    let _ = std::fs::create_dir_all(&data);
    std::env::set_var("HOME", &files);
    std::env::set_var("XDG_DATA_HOME", &data);
}
