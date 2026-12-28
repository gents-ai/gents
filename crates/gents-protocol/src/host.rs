//! Minimal host OS helpers (local hostname lookup and system browser launch).

use std::ffi::OsString;
use std::io;
#[cfg(any(unix, windows))]
use std::process::{Command, Stdio};

/// Returns the local machine's configured hostname.
pub fn hostname() -> io::Result<OsString> {
    hostname_impl()
}

#[cfg(unix)]
fn hostname_impl() -> io::Result<OsString> {
    use std::ffi::{c_char, c_int};
    use std::os::unix::ffi::OsStringExt;

    extern "C" {
        fn gethostname(name: *mut c_char, len: usize) -> c_int;
    }

    let mut buf = vec![0u8; 256];
    // SAFETY: `buf` is a valid, writable buffer of length `buf.len()`.
    let rc = unsafe { gethostname(buf.as_mut_ptr().cast::<c_char>(), buf.len()) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    buf.truncate(len);
    Ok(OsString::from_vec(buf))
}

#[cfg(windows)]
fn hostname_impl() -> io::Result<OsString> {
    use std::os::windows::ffi::OsStringExt;
    use std::ptr;

    const COMPUTER_NAME_PHYSICAL_DNS_HOSTNAME: i32 = 5;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetComputerNameExW(name_type: i32, lp_buffer: *mut u16, n_size: *mut u32) -> i32;
    }

    let mut size: u32 = 0;
    // SAFETY: Passing a null buffer queries the required UTF-16 buffer length.
    unsafe {
        GetComputerNameExW(
            COMPUTER_NAME_PHYSICAL_DNS_HOSTNAME,
            ptr::null_mut(),
            &mut size,
        );
    }
    if size == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut buf = vec![0u16; size as usize];
    // SAFETY: `buf` has capacity `size` UTF-16 code units as returned above.
    let rc = unsafe {
        GetComputerNameExW(
            COMPUTER_NAME_PHYSICAL_DNS_HOSTNAME,
            buf.as_mut_ptr(),
            &mut size,
        )
    };
    if rc == 0 {
        return Err(io::Error::last_os_error());
    }
    buf.truncate(size as usize);
    Ok(OsString::from_wide(&buf))
}

#[cfg(not(any(unix, windows)))]
fn hostname_impl() -> io::Result<OsString> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "hostname lookup is not supported on this platform",
    ))
}

/// Validates that `raw` is a safe `http://`, `https://`, or `mailto:` URL
/// without ASCII control characters or a leading option-like `-`, returning
/// the trimmed URL.
pub fn validate_browser_url(raw: &str) -> io::Result<&str> {
    if raw.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid browser URL",
        ));
    }
    let url = raw.trim();
    if url.is_empty() || url.starts_with('-') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid browser URL",
        ));
    }
    let valid_scheme = if let Some((scheme, rest)) = url.split_once("://") {
        (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
            && !rest.is_empty()
    } else if let Some((scheme, rest)) = url.split_once(':') {
        scheme.eq_ignore_ascii_case("mailto") && !rest.is_empty()
    } else {
        false
    };
    if !valid_scheme {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "browser URL must use http, https, or mailto scheme",
        ));
    }
    Ok(url)
}

/// Opens `url` using the host platform's default browser launcher.
pub fn open_browser(url: &str) -> io::Result<()> {
    let url = validate_browser_url(url)?;
    open_browser_impl(url)
}

#[cfg(target_os = "macos")]
fn open_browser_impl(url: &str) -> io::Result<()> {
    let status = Command::new("open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("open exited with {status}")))
    }
}

#[cfg(target_os = "windows")]
fn open_browser_impl(url: &str) -> io::Result<()> {
    let status = Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", url])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "rundll32.exe exited with {status}"
        )))
    }
}

#[cfg(any(all(unix, not(target_os = "macos")), all(unix, test)))]
fn wait_for_launcher(
    mut child: std::process::Child,
    program: &str,
    settle: std::time::Duration,
) -> io::Result<()> {
    use std::sync::mpsc;

    let (tx, rx) = mpsc::channel();
    // Wait on a dedicated thread so we observe quick exit failures without polling
    // and still reap a launcher that stays attached past `settle`.
    std::thread::Builder::new()
        .name("browser-wait".into())
        .spawn(move || {
            let _ = tx.send(child.wait());
        })?;
    match rx.recv_timeout(settle) {
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(Ok(status)) => Err(io::Error::other(format!("{program} exited with {status}"))),
        Ok(Err(error)) => Err(error),
        Err(mpsc::RecvTimeoutError::Timeout | mpsc::RecvTimeoutError::Disconnected) => Ok(()),
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn open_browser_impl(url: &str) -> io::Result<()> {
    use std::time::Duration;

    const SETTLE: Duration = Duration::from_millis(1500);

    let candidates: &[(&str, &[&str])] = &[("xdg-open", &[]), ("gio", &["open"]), ("open", &[])];
    let mut last_error = None;
    for (program, prefix) in candidates {
        let mut command = Command::new(program);
        command
            .args(*prefix)
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        match command.spawn() {
            Ok(child) => match wait_for_launcher(child, program, SETTLE) {
                Ok(()) => return Ok(()),
                Err(error) => last_error = Some(error),
            },
            Err(error) => {
                last_error = Some(error);
            }
        }
    }
    Err(last_error
        .unwrap_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no browser opener available")))
}

#[cfg(not(any(unix, windows)))]
fn open_browser_impl(_url: &str) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "opening a browser is not supported on this platform",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostname_returns_non_empty_name() {
        let name = hostname().expect("local hostname");
        assert!(!name.is_empty());
    }

    #[test]
    fn open_browser_rejects_empty_control_chars_and_disallowed_schemes() {
        for bad in [
            "",
            "   ",
            "-version",
            "https://example.invalid\nrm -rf",
            "https://example.invalid\t--flag",
            "https://example.invalid/\x1b[31m",
            "file:///tmp/sample",
            "javascript:alert(1)",
            "example.invalid/no-scheme",
            "https://",
            "http:no-slashes",
            "mailto:",
            "mailto://invalid",
        ] {
            let err = open_browser(bad).expect_err("invalid URL must fail");
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "input: {bad:?}");
        }
        assert_eq!(
            validate_browser_url("  https://example.invalid/auth?code=1  ").unwrap(),
            "https://example.invalid/auth?code=1"
        );
        assert_eq!(
            validate_browser_url("http://127.0.0.1:8080/callback").unwrap(),
            "http://127.0.0.1:8080/callback"
        );
        assert_eq!(
            validate_browser_url("mailto:someone@example.invalid").unwrap(),
            "mailto:someone@example.invalid"
        );
    }

    #[cfg(unix)]
    #[test]
    fn wait_for_launcher_handles_success_failure_and_long_lived_child() {
        use std::time::Duration;

        let ok_child = Command::new("sh")
            .args(["-c", "exit 0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn ok child");
        wait_for_launcher(ok_child, "sh", Duration::from_secs(5)).expect("zero exit must succeed");

        let fail_child = Command::new("sh")
            .args(["-c", "exit 1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn failing child");
        let err = wait_for_launcher(fail_child, "sh", Duration::from_secs(5))
            .expect_err("non-zero exit must fail");
        assert!(err.to_string().contains("sh exited with"), "{err}");

        let mut held_child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn long-lived child");
        let stdin = held_child.stdin.take().expect("piped stdin");
        wait_for_launcher(held_child, "cat", Duration::from_millis(20))
            .expect("child still running at settle deadline must succeed");
        drop(stdin);
    }
}
