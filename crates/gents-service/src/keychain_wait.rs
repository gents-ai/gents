//! Status record of a service that is staying up until the macOS Keychain
//! answers. The record lives beside the runtime error log, outside the home, so
//! it does not appear in the home's inventory; it carries no key material and
//! no home path, since one service per user serves one home.

use std::path::{Path, PathBuf};
use std::time::Duration;

use gents_protocol::operations::install_repair::Blocker;
use serde::{Deserialize, Serialize};

use crate::native_service::runtime_error_log;

pub const RETRY_FIRST_SECS: u64 = 2;
pub const RETRY_CAP_SECS: u64 = 30;
pub const UNANSWERED_RETRY_SECS: u64 = 300;
/// Twice the longest gap between two updates: a lookup that runs to its
/// deadline, followed by the spacing of an unanswered retry.
pub const FRESH_SECS: u64 = 720;

const WAIT_FILE_NAME: &str = "keychain-wait.json";

/// What the waiting service observed on its last attempt. `since_unix` is the
/// first failure, `updated_unix` the last one, so a reader can tell a waiting
/// service from one that stopped.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct KeychainWait {
    pub version: u32,
    pub pid: u32,
    pub code: Option<i32>,
    pub unanswered: bool,
    pub since_unix: u64,
    pub updated_unix: u64,
    pub attempts: u32,
    pub retry_in_secs: u64,
}

impl KeychainWait {
    /// A record describes the service only while that process lives and the
    /// record is recent; either alone can outlast the wait.
    pub fn is_current(&self, now_unix: u64, alive: impl Fn(u32) -> bool) -> bool {
        alive(self.pid) && now_unix.saturating_sub(self.updated_unix) <= FRESH_SECS
    }
}

pub fn wait_file(user_home: &Path) -> PathBuf {
    runtime_error_log(user_home).with_file_name(WAIT_FILE_NAME)
}

pub fn read(path: &Path) -> Option<KeychainWait> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_str(&String::from_utf8(bytes).ok()?).ok()
}

pub fn write(path: &Path, record: &KeychainWait) -> std::io::Result<()> {
    let (Some(parent), Some(file_name)) = (path.parent(), path.file_name()) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "path has no parent directory or file name",
        ));
    };
    std::fs::create_dir_all(parent)?;
    let mut temporary = file_name.to_os_string();
    temporary.push(".tmp");
    let temporary = parent.join(temporary);
    let bytes = serde_json::to_vec(record)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    std::fs::write(&temporary, bytes)?;
    std::fs::rename(&temporary, path)
}

pub fn clear(path: &Path) {
    if let Err(error) = std::fs::remove_file(path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            tracing::debug!(
                path = %path.display(),
                %error,
                "could not remove the keychain wait record"
            );
        }
    }
}

/// Probe with signal 0. A pid that is not a positive `i32` is never probed,
/// because `kill` would address a process group.
#[cfg(unix)]
pub fn process_exists(pid: u32) -> bool {
    let Some(pid) = i32::try_from(pid).ok().filter(|pid| *pid > 0) else {
        return false;
    };
    // SAFETY: signal 0 only probes for existence.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
pub fn process_exists(_pid: u32) -> bool {
    true
}

pub fn retry_delay(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(u32::BITS - 1);
    Duration::from_secs((RETRY_FIRST_SECS << doublings).min(RETRY_CAP_SECS))
}

pub fn current_blocker(path: &Path, now_unix: u64, alive: impl Fn(u32) -> bool) -> Option<Blocker> {
    let record = read(path)?;
    record
        .is_current(now_unix, alive)
        .then_some(Blocker::KeychainUnavailable)
}

pub fn message(record: &KeychainWait) -> String {
    if record.unanswered {
        return "the macOS Keychain did not answer within 60 seconds (a dialog may be waiting on the screen); it retries every 5 minutes".to_string();
    }
    let code = match record.code {
        Some(code) => format!(" (error {code})"),
        None => String::new(),
    };
    format!(
        "waiting for the macOS Keychain to let Gents read the store key{code}; \
         it retries every few seconds and starts on its own once the Keychain answers"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(updated_unix: u64) -> KeychainWait {
        KeychainWait {
            version: 1,
            pid: 4242,
            code: Some(-25320),
            unanswered: false,
            since_unix: updated_unix.saturating_sub(60),
            updated_unix,
            attempts: 3,
            retry_in_secs: 8,
        }
    }

    fn path_in(root: &Path) -> PathBuf {
        root.join("Logs").join("gents").join("keychain-wait.json")
    }

    #[test]
    fn retry_delay_doubles_from_two_up_to_thirty() {
        let ladder: Vec<(u32, u64)> = (1..=6)
            .map(|failures| (failures, retry_delay(failures).as_secs()))
            .collect();
        assert_eq!(
            ladder,
            vec![(1, 2), (2, 4), (3, 8), (4, 16), (5, 30), (6, 30)]
        );
        assert_eq!(retry_delay(u32::MAX), Duration::from_secs(RETRY_CAP_SECS));
    }

    #[test]
    fn a_record_round_trips_through_its_file() {
        let root = tempfile::tempdir().expect("tempdir");
        let path = path_in(root.path());
        let written = record(1_700_000_000);
        write(&path, &written).expect("write");
        assert_eq!(read(&path), Some(written));
        let stored: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read back"))
                .expect("json");
        assert!(stored.get("home").is_none());
    }

    #[test]
    fn a_write_creates_the_missing_parent_directory() {
        let root = tempfile::tempdir().expect("tempdir");
        let path = path_in(root.path());
        assert!(!path.parent().expect("parent").exists());
        write(&path, &record(10)).expect("write");
        assert!(path.parent().expect("parent").is_dir());
        assert_eq!(read(&path), Some(record(10)));
        assert!(!path.with_extension("json.tmp").exists());
    }

    #[test]
    fn a_missing_or_garbled_record_reads_as_none() {
        let root = tempfile::tempdir().expect("tempdir");
        let path = path_in(root.path());
        assert_eq!(read(&path), None);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("parents");
        std::fs::write(&path, b"{\"version\": 1, \"pid\": ").expect("garbled");
        assert_eq!(read(&path), None);
        std::fs::write(&path, "[]").expect("wrong shape");
        assert_eq!(read(&path), None);
    }

    #[test]
    fn a_record_older_than_the_freshness_window_is_not_current() {
        let updated = 1_700_000_000;
        let record = record(updated);
        assert!(record.is_current(updated, |_| true));
        assert!(record.is_current(updated + FRESH_SECS, |_| true));
        assert!(!record.is_current(updated + FRESH_SECS + 1, |_| true));
    }

    #[test]
    fn a_record_whose_pid_is_gone_is_not_current() {
        let updated = 1_700_000_000;
        let record = record(updated);
        assert!(!record.is_current(updated, |_| false));
        assert!(record.is_current(updated, |pid| pid == 4242));

        let mut own = record.clone();
        own.pid = std::process::id();
        assert!(own.is_current(updated, process_exists));

        let mut gone = record;
        gone.pid = u32::MAX;
        assert!(!process_exists(u32::MAX));
        assert!(!gone.is_current(updated, process_exists));
    }

    #[test]
    fn a_current_record_blocks_as_keychain_unavailable_and_none_otherwise() {
        let root = tempfile::tempdir().expect("tempdir");
        let path = path_in(root.path());
        let updated = 1_700_000_000;

        assert_eq!(current_blocker(&path, updated, |_| true), None);

        write(&path, &record(updated)).expect("write");
        assert_eq!(
            current_blocker(&path, updated, |_| true),
            Some(Blocker::KeychainUnavailable)
        );
        assert_eq!(
            current_blocker(&path, updated + FRESH_SECS + 1, |_| true),
            None
        );
        assert_eq!(current_blocker(&path, updated, |_| false), None);
    }

    #[test]
    fn clear_removes_the_file_and_is_idempotent() {
        let root = tempfile::tempdir().expect("tempdir");
        let path = path_in(root.path());
        write(&path, &record(10)).expect("write");
        assert!(path.exists());
        clear(&path);
        assert!(!path.exists());
        clear(&path);
        assert!(!path.exists());
    }

    #[test]
    fn the_refusal_message_never_says_unlock() {
        let record = record(1_700_000_000);
        let text = message(&record);
        assert!(!text.to_lowercase().contains("unlock"));
        assert!(text.contains("-25320"));
        assert!(text.contains("Keychain"));
    }

    #[test]
    fn the_unanswered_message_mentions_a_dialog() {
        let mut record = record(1_700_000_000);
        record.unanswered = true;
        record.code = None;
        let text = message(&record);
        assert!(text.contains("dialog"));
        assert!(!text.to_lowercase().contains("unlock"));
        assert!(text.contains("5 minutes"));
    }
}
