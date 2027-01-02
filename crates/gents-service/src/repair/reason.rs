use gents_protocol::operations::install_repair::Blocker;
use std::io::SeekFrom;
use std::path::Path;

use gents_protocol::operations::install_repair::IncompatibleStoreKind;
use nuclei::io::{AsyncReadExt as _, AsyncSeekExt as _};

use crate::native_service::{runtime_error_log, ServiceExit, ServiceRefusal};

const LOG_TAIL_BYTES: u64 = 64 * 1024;
const PANIC_PREFIX: &str = "gents runtime: panic at ";

/// Returns the last non-indented `Error: <message>` or panic diagnostic in `log`.
pub fn last_error_line(log: &str) -> Option<&str> {
    log.lines().rev().find_map(strip_diagnostic_prefix)
}

/// Matches a bare `Error: <message>` or `gents runtime: panic at <location>`
/// line, or one prefixed by the RFC 3339 UTC stamp written under
/// `--system-log`. Indented continuation lines, prose lines mentioning
/// `Error: `, and blank messages are ignored so nested causes cannot shadow
/// the top-level diagnostic.
fn strip_diagnostic_prefix(line: &str) -> Option<&str> {
    if line.starts_with(char::is_whitespace) {
        return None;
    }
    let body = match line.split_once(' ') {
        Some((head, rest)) if chrono::DateTime::parse_from_rfc3339(head).is_ok() => rest,
        _ => line,
    };
    if let Some(message) = body.strip_prefix("Error: ") {
        let message = message.trim_end();
        return (!message.is_empty()).then_some(message);
    }
    if let Some(location) = body.strip_prefix(PANIC_PREFIX) {
        let location = location.trim_end();
        return (!location.is_empty()).then_some(body.trim_end());
    }
    None
}

pub async fn read_last_error(user_home: &Path, legacy: Option<&Path>) -> Option<String> {
    for log in std::iter::once(runtime_error_log(user_home)).chain(legacy.map(Path::to_path_buf)) {
        if let Some(error) = read_tail(&log).await.as_deref().and_then(last_error_line) {
            return Some(error.to_string());
        }
    }
    None
}

async fn read_tail(path: &Path) -> Option<String> {
    let file = match nuclei::fs::File::open(path).await {
        Ok(file) => file,
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::debug!(path = %path.display(), %error, "failed to open runtime error log");
            }
            return None;
        }
    };
    let length = match file.metadata().await {
        Ok(metadata) => metadata.len(),
        Err(error) => {
            tracing::debug!(path = %path.display(), %error, "failed to stat runtime error log");
            return None;
        }
    };
    read_tail_with_len(file, path, length).await
}

async fn read_tail_with_len(
    mut file: nuclei::fs::File,
    path: &Path,
    observed_length: u64,
) -> Option<String> {
    let mut start = observed_length.saturating_sub(LOG_TAIL_BYTES + 1);
    let max_bytes = usize::try_from(LOG_TAIL_BYTES + 1).ok()?;
    let mut tail = read_bounded_from(&mut file, path, start, max_bytes).await?;
    // If the log was truncated or rotated between `metadata` and `seek`, the
    // seek landed past EOF; rewind once to offset 0 so fresh errors are not lost.
    if start > 0 && tail.is_empty() {
        tracing::debug!(
            path = %path.display(),
            observed_length,
            "runtime error log shrank during tail read; rewinding to start"
        );
        start = 0;
        tail = read_bounded_from(&mut file, path, 0, max_bytes).await?;
    }
    let slice = if start > 0 {
        match tail.iter().position(|&byte| byte == b'\n') {
            Some(newline) => &tail[newline + 1..],
            None => &[],
        }
    } else {
        tail.as_slice()
    };
    Some(String::from_utf8_lossy(slice).into_owned())
}

async fn read_bounded_from(
    file: &mut nuclei::fs::File,
    path: &Path,
    start: u64,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    if let Err(error) = file.seek(SeekFrom::Start(start)).await {
        tracing::debug!(path = %path.display(), start, %error, "failed to seek runtime error log");
        return None;
    }
    let mut tail = Vec::new();
    let mut chunk = [0u8; 8192];
    while tail.len() < max_bytes {
        let limit = chunk.len().min(max_bytes - tail.len());
        let read = match file.read(&mut chunk[..limit]).await {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => {
                tracing::debug!(path = %path.display(), %error, "failed to read runtime error log tail");
                return None;
            }
        };
        tail.extend_from_slice(&chunk[..read]);
    }
    Some(tail)
}

pub fn blocker_for_exit(exit: &ServiceExit, last_error: Option<String>) -> Blocker {
    match exit.refusal() {
        Some(ServiceRefusal::StoreKeyUnavailable) => Blocker::KeychainUnavailable,
        // Refused, not crashing: the served binary lacks a type the store
        // needs, and only another program opens it.
        Some(ServiceRefusal::UnregisteredStoredCrdt) => Blocker::KeepsExiting {
            code: exit.code,
            last_error,
        },
        Some(ServiceRefusal::Store(kind)) if kind != IncompatibleStoreKind::MissingStoreKey => {
            Blocker::StoreRefused {
                kind,
                message: last_error.unwrap_or_else(|| exit.reason.clone()),
            }
        }
        _ => Blocker::KeepsExiting {
            code: exit.code,
            last_error,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_service::{INCOMPATIBLE_STORE_EXIT_CODE, STORE_KEY_UNAVAILABLE_EXIT_CODE};

    fn exit_with(code: i32) -> ServiceExit {
        ServiceExit {
            reason: format!("exited with code {code}"),
            restarts: 2,
            clean: code == 0,
            code: Some(code),
        }
    }

    #[test]
    fn a_key_refusal_exit_blocks_as_keychain_unavailable() {
        assert_eq!(
            blocker_for_exit(&exit_with(STORE_KEY_UNAVAILABLE_EXIT_CODE), None),
            Blocker::KeychainUnavailable
        );
        assert_eq!(
            blocker_for_exit(
                &exit_with(STORE_KEY_UNAVAILABLE_EXIT_CODE),
                Some("the Keychain refused the read".into())
            ),
            Blocker::KeychainUnavailable
        );
        assert_eq!(
            blocker_for_exit(&exit_with(1), Some("the Keychain refused the read".into())),
            Blocker::KeepsExiting {
                code: Some(1),
                last_error: Some("the Keychain refused the read".into()),
            }
        );
    }

    #[test]
    fn last_error_line_matches_bare_timestamped_and_panic_diagnostics() {
        assert_eq!(
            last_error_line("starting runtime\nError: store key unavailable\n"),
            Some("store key unavailable")
        );
        assert_eq!(
            last_error_line(
                "2026-12-17T10:15:30Z INFO starting\n2026-12-17T10:15:31Z Error: first failure\n2026-12-17T10:15:32.123Z Error: the Keychain refused the read   \n"
            ),
            Some("the Keychain refused the read")
        );
        assert_eq!(
            last_error_line(
                "2026-11-17T01:30:00.250Z Error: first failure\nError: bare later failure\n"
            ),
            Some("bare later failure")
        );
        assert_eq!(
            last_error_line(
                "2026-11-17T01:30:00.250Z Error: refused\n  caused by: Error: busy\n    Error: nested\n"
            ),
            Some("refused")
        );
        // A newer panic diagnostic must override an earlier Error: line.
        assert_eq!(
            last_error_line(
                "2026-11-17T01:30:00.250Z Error: stale earlier failure\n2026-11-17T01:31:00.000Z gents runtime: panic at src/lib.rs:1:1\n"
            ),
            Some("gents runtime: panic at src/lib.rs:1:1")
        );
        assert_eq!(
            last_error_line("gents runtime: panic at src/main.rs:42:9   \n"),
            Some("gents runtime: panic at src/main.rs:42:9")
        );
        assert_eq!(
            last_error_line("2026-12-17T10:15:31Z MyError: not a top-level error\n"),
            None
        );
        assert_eq!(
            last_error_line("  Error: indented only\n  caused by: Error: nested\n"),
            None
        );
        assert_eq!(
            last_error_line(
                "2026-12-17T10:15:31Z INFO startup ok: saw Error: bogus\nruntime Error: prose\nfailed while shutting down worker[12]: Error: restarted\n2026-12-17 10:15:32.123-0800 gents[1234]: Error: non-rfc3339 header\n"
            ),
            None
        );
        assert_eq!(
            last_error_line(
                "Error: \n2026-11-17T01:30:00.250Z Error:   \n2026-11-17T01:30:00.250Z gents runtime: panic at   \n"
            ),
            None
        );
        assert_eq!(
            last_error_line("7T10:15:31Z Error: truncated timestamp\n"),
            None
        );
        assert_eq!(
            blocker_for_exit(
                &exit_with(INCOMPATIBLE_STORE_EXIT_CODE),
                last_error_line("2026-11-17T01:30:00.250Z Error: \n").map(str::to_owned),
            ),
            Blocker::StoreRefused {
                kind: IncompatibleStoreKind::UnknownLineage,
                message: format!("exited with code {INCOMPATIBLE_STORE_EXIT_CODE}"),
            }
        );
    }

    #[nuclei::test]
    async fn system_log_stderr_output_reaches_blocker_and_ignores_nested_causes() {
        let stamped_text = "2026-11-17T01:30:00.250Z Error: refused\n  caused by: Error: busy\n";
        assert_eq!(last_error_line(stamped_text), Some("refused"));

        let bare_text = "Error: refused\n  caused by: Error: busy\n";
        assert_eq!(last_error_line(bare_text), Some("refused"));

        let home = tempfile::tempdir().unwrap();
        let log_path = runtime_error_log(home.path());
        std::fs::create_dir_all(log_path.parent().unwrap()).unwrap();
        std::fs::write(&log_path, stamped_text).unwrap();

        let last_error = read_last_error(home.path(), None).await;
        assert_eq!(last_error.as_deref(), Some("refused"));
        assert_eq!(
            blocker_for_exit(&exit_with(1), last_error),
            Blocker::KeepsExiting {
                code: Some(1),
                last_error: Some("refused".into()),
            }
        );

        let panic_after_error = "2026-11-17T01:30:00.250Z Error: old error\n2026-11-17T01:31:00.000Z gents runtime: panic at src/lib.rs:1:1\n";
        std::fs::write(&log_path, panic_after_error).unwrap();
        let panic_error = read_last_error(home.path(), None).await;
        assert_eq!(
            panic_error.as_deref(),
            Some("gents runtime: panic at src/lib.rs:1:1")
        );
        assert_eq!(
            blocker_for_exit(&exit_with(101), panic_error),
            Blocker::KeepsExiting {
                code: Some(101),
                last_error: Some("gents runtime: panic at src/lib.rs:1:1".into()),
            }
        );
    }

    #[nuclei::test]
    async fn read_last_error_handles_tail_boundaries_corrupt_bytes_and_legacy_fallback() {
        let home = tempfile::tempdir().unwrap();
        let log_path = runtime_error_log(home.path());
        std::fs::create_dir_all(log_path.parent().unwrap()).unwrap();
        let tail_bytes = usize::try_from(LOG_TAIL_BYTES).unwrap();

        // A 64 KiB seek landing inside an indented continuation line must drop
        // the truncated fragment rather than mistaking its suffix for a bare `Error: `.
        let mut cut_contents = Vec::new();
        let indent_prefix = b"  caused by: ";
        let fragment_suffix = b"Error: truncated continuation\n";
        let padding_len = tail_bytes - fragment_suffix.len();
        cut_contents.extend_from_slice(indent_prefix);
        cut_contents.extend_from_slice(fragment_suffix);
        cut_contents.resize(cut_contents.len() + padding_len, b'x');
        std::fs::write(&log_path, cut_contents).unwrap();
        assert_eq!(read_last_error(home.path(), None).await, None);

        // A complete line beginning at the exact tail boundary is kept.
        let mut aligned_contents = Vec::new();
        let earlier = b"earlier line\n";
        let boundary_line = b"2026-11-17T01:30:00.250Z Error: exact boundary\n";
        let aligned_padding = tail_bytes - boundary_line.len();
        aligned_contents.extend_from_slice(earlier);
        aligned_contents.extend_from_slice(boundary_line);
        aligned_contents.resize(aligned_contents.len() + aligned_padding, b'y');
        std::fs::write(&log_path, aligned_contents).unwrap();
        assert_eq!(
            read_last_error(home.path(), None).await.as_deref(),
            Some("exact boundary")
        );

        // Invalid UTF-8 bytes and a torn final line without a trailing newline
        // still yield the stamped error message.
        std::fs::write(
            &log_path,
            b"\xff\xfe\n2026-11-17T01:30:00.250Z Error: torn without newline",
        )
        .unwrap();
        assert_eq!(
            read_last_error(home.path(), None).await.as_deref(),
            Some("torn without newline")
        );

        // Primary log with no diagnostic falls back to legacy; primary panic or
        // error wins over legacy.
        let legacy_dir = tempfile::tempdir().unwrap();
        let legacy_path = legacy_dir.path().join("legacy-errors.log");
        std::fs::write(
            &legacy_path,
            "2026-11-17T01:20:00.000Z Error: from legacy log\n",
        )
        .unwrap();
        std::fs::write(
            &log_path,
            "2026-11-17T01:30:00.250Z gents runtime: starting\n",
        )
        .unwrap();
        assert_eq!(
            read_last_error(home.path(), Some(legacy_path.as_path()))
                .await
                .as_deref(),
            Some("from legacy log")
        );

        std::fs::write(
            &log_path,
            "2026-11-17T01:30:30.000Z gents runtime: panic at src/lib.rs:1:1\n",
        )
        .unwrap();
        assert_eq!(
            read_last_error(home.path(), Some(legacy_path.as_path()))
                .await
                .as_deref(),
            Some("gents runtime: panic at src/lib.rs:1:1")
        );

        std::fs::write(
            &log_path,
            "2026-11-17T01:31:00.000Z Error: from primary log\n",
        )
        .unwrap();
        assert_eq!(
            read_last_error(home.path(), Some(legacy_path.as_path()))
                .await
                .as_deref(),
            Some("from primary log")
        );

        std::fs::remove_file(&log_path).unwrap();
        assert_eq!(
            read_last_error(home.path(), Some(legacy_path.as_path()))
                .await
                .as_deref(),
            Some("from legacy log")
        );
    }

    #[nuclei::test]
    async fn read_tail_recovers_after_truncation_and_handles_unreadable_paths() {
        let home = tempfile::tempdir().unwrap();
        let log_path = runtime_error_log(home.path());
        std::fs::create_dir_all(log_path.parent().unwrap()).unwrap();

        // Simulate the log shrinking/truncating between `metadata` and `seek`:
        // `observed_length` is > LOG_TAIL_BYTES while the file on disk is tiny.
        std::fs::write(
            &log_path,
            "2026-11-17T01:30:00.250Z Error: after rotation\n",
        )
        .unwrap();
        let file = nuclei::fs::File::open(&log_path).await.unwrap();
        let recovered = read_tail_with_len(file, &log_path, LOG_TAIL_BYTES * 2).await;
        assert_eq!(
            recovered.as_deref().and_then(last_error_line),
            Some("after rotation")
        );

        // Unreadable file (chmod 000 on Unix) returns None without panicking.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&log_path, std::fs::Permissions::from_mode(0o000)).unwrap();
            assert_eq!(read_last_error(home.path(), None).await, None);
            std::fs::set_permissions(&log_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        }

        // A directory at the error log path returns None without panicking.
        std::fs::remove_file(&log_path).unwrap();
        std::fs::create_dir(&log_path).unwrap();
        assert_eq!(read_last_error(home.path(), None).await, None);
    }

    #[nuclei::test]
    async fn read_last_error_enforces_exact_tail_window_boundaries() {
        let home = tempfile::tempdir().unwrap();
        let log_path = runtime_error_log(home.path());
        std::fs::create_dir_all(log_path.parent().unwrap()).unwrap();
        let tail_bytes = usize::try_from(LOG_TAIL_BYTES).unwrap();

        let exact_line = b"2026-11-17T01:30:00.250Z Error: fits exact window\n";
        let mut exact_window = exact_line.to_vec();
        exact_window.resize(tail_bytes, b'a');
        std::fs::write(&log_path, exact_window).unwrap();
        assert_eq!(
            read_last_error(home.path(), None).await.as_deref(),
            Some("fits exact window")
        );

        let one_over_line = b"2026-11-17T01:30:00.250Z Error: intact at offset zero\n";
        let mut one_over_window = one_over_line.to_vec();
        one_over_window.resize(tail_bytes + 1, b'b');
        std::fs::write(&log_path, one_over_window).unwrap();
        assert_eq!(
            read_last_error(home.path(), None).await.as_deref(),
            Some("intact at offset zero")
        );

        let mut outside_window =
            b"2026-11-17T01:30:00.250Z Error: older than tail window\n".to_vec();
        outside_window.resize(outside_window.len() + tail_bytes + 16, b'c');
        std::fs::write(&log_path, outside_window).unwrap();
        assert_eq!(read_last_error(home.path(), None).await, None);

        let mut single_oversize_line = b"2026-11-17T01:30:00.250Z Error: ".to_vec();
        single_oversize_line.resize(tail_bytes + 16, b'z');
        std::fs::write(&log_path, single_oversize_line).unwrap();
        assert_eq!(read_last_error(home.path(), None).await, None);

        std::fs::write(
            &log_path,
            "2026-11-17T01:29:00.000Z Error: prior failure\n2026-11-17T01:30:00.250Z Err",
        )
        .unwrap();
        assert_eq!(
            read_last_error(home.path(), None).await.as_deref(),
            Some("prior failure")
        );
    }
}
