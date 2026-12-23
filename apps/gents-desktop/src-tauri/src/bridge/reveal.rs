//! Revealing an existing local file or directory in the operating system's
//! file manager without pulling in `tauri-plugin-opener`.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn validate_reveal_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("path to reveal must be non-empty".into());
    }
    let candidate = Path::new(trimmed);
    if !candidate.is_absolute() {
        return Err("path to reveal must be absolute".into());
    }
    if !candidate.exists() {
        return Err("path to reveal does not exist".into());
    }
    Ok(std::fs::canonicalize(candidate).unwrap_or_else(|_| candidate.to_path_buf()))
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn strip_windows_verbatim_prefix(path: &str) -> Cow<'_, str> {
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        Cow::Owned(format!(r"\\{unc}"))
    } else if let Some(stripped) = path.strip_prefix(r"\\?\") {
        Cow::Borrowed(stripped)
    } else {
        Cow::Borrowed(path)
    }
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn windows_explorer_select_raw_arg(path: &str) -> Result<String, String> {
    let cleaned = strip_windows_verbatim_prefix(path);
    if cleaned.contains('"') {
        return Err("path to reveal cannot contain quotes".into());
    }
    Ok(format!(r#"/select,"{cleaned}""#))
}

#[cfg(target_os = "macos")]
fn reveal_in_os_file_manager(path: &Path) -> Result<(), String> {
    let status = Command::new("open")
        .arg("-R")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|error| format!("could not launch Finder: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("Finder exited with status {status}"))
    }
}

#[cfg(target_os = "windows")]
fn reveal_in_os_file_manager(path: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;

    let display = path.to_string_lossy();
    let raw_select = windows_explorer_select_raw_arg(&display)?;
    // `explorer.exe` delegates to an existing shell process and often exits
    // with status 1 even on success, so only verify that spawning succeeded.
    Command::new("explorer.exe")
        .raw_arg(raw_select)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("could not launch Explorer: {error}"))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn strip_appimage_env(command: &mut Command) {
    if std::env::var_os("APPIMAGE").is_some() || std::env::var_os("APPDIR").is_some() {
        for key in [
            "LD_LIBRARY_PATH",
            "LD_PRELOAD",
            "PYTHONHOME",
            "PYTHONPATH",
            "APPIMAGE",
            "APPDIR",
            "OWD",
        ] {
            command.env_remove(key);
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn reveal_in_os_file_manager(path: &Path) -> Result<(), String> {
    use std::time::{Duration, Instant};

    const SETTLE: Duration = Duration::from_millis(1500);
    const POLL_INTERVAL: Duration = Duration::from_millis(25);

    let folder = if path.is_dir() {
        path
    } else {
        path.parent().unwrap_or(path)
    };
    let mut last_error = None;
    for (program, prefix) in [("xdg-open", &[][..]), ("gio", &["open"][..])] {
        let mut command = Command::new(program);
        command
            .args(prefix)
            .arg(folder)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        strip_appimage_env(&mut command);
        match command.spawn() {
            Ok(mut child) => {
                let deadline = Instant::now() + SETTLE;
                loop {
                    match child.try_wait() {
                        Ok(Some(status)) if status.success() => return Ok(()),
                        Ok(Some(status)) => {
                            last_error = Some(format!("{program} exited with status {status}"));
                            break;
                        }
                        Ok(None) => {
                            if Instant::now() >= deadline {
                                return Ok(());
                            }
                            #[expect(
                                clippy::disallowed_methods,
                                reason = "runs inside spawn_blocking while polling a spawned Linux file manager launcher"
                            )]
                            std::thread::sleep(POLL_INTERVAL);
                        }
                        Err(error) => {
                            last_error = Some(format!("could not wait for {program}: {error}"));
                            break;
                        }
                    }
                }
            }
            Err(error) => {
                last_error = Some(format!("could not launch {program}: {error}"));
            }
        }
    }
    Err(last_error.unwrap_or_else(|| "no file manager launcher is available".into()))
}

#[tauri::command]
pub async fn desktop_reveal_in_folder(path: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let resolved = validate_reveal_path(&path)?;
        reveal_in_os_file_manager(&resolved)
    })
    .await
    .map_err(|error| format!("reveal task failed: {error}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_relative_nul_and_missing_paths() {
        assert!(validate_reveal_path("").is_err());
        assert!(validate_reveal_path("   ").is_err());
        assert!(validate_reveal_path("relative/file.rs").is_err());
        assert!(validate_reveal_path("/tmp/bad\0path").is_err());
        let missing = std::env::temp_dir().join("gents-reveal-definitely-missing-4f9b2");
        assert!(validate_reveal_path(&missing.to_string_lossy()).is_err());
    }

    #[test]
    fn accepts_existing_absolute_file_and_directory() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sample.txt");
        std::fs::write(&file, "ok").unwrap();
        assert!(validate_reveal_path(&dir.path().to_string_lossy()).is_ok());
        assert!(validate_reveal_path(&file.to_string_lossy()).is_ok());
    }

    #[test]
    fn strips_windows_verbatim_and_unc_prefixes() {
        assert_eq!(
            strip_windows_verbatim_prefix(r"\\?\C:\Users\me\file.txt"),
            r"C:\Users\me\file.txt"
        );
        assert_eq!(
            strip_windows_verbatim_prefix(r"\\?\UNC\server\share\dir\file.txt"),
            r"\\server\share\dir\file.txt"
        );
        assert_eq!(
            strip_windows_verbatim_prefix("/Users/me/file.txt"),
            "/Users/me/file.txt"
        );
    }

    #[test]
    fn windows_explorer_select_raw_arg_quotes_spaces_commas_and_unc_paths() {
        assert_eq!(
            windows_explorer_select_raw_arg(r"\\?\C:\Users\First Last\a,b.txt").unwrap(),
            r#"/select,"C:\Users\First Last\a,b.txt""#
        );
        assert_eq!(
            windows_explorer_select_raw_arg(r"\\?\UNC\files\team share\report.pdf").unwrap(),
            r#"/select,"\\files\team share\report.pdf""#
        );
        assert!(windows_explorer_select_raw_arg(r#"C:\bad"quote\file.txt"#).is_err());
    }
}
