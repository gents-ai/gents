//! Status record of a service that is staying up until the macOS Keychain
//! answers. The record lives beside the runtime error log, outside the home, so
//! it does not appear in the home's inventory; it carries no key material and
//! no home path, since one service per user serves one home.

use std::path::{Path, PathBuf};
use std::time::Duration;

use gents_store::identity::identity_key_unavailable;
use gents_store::local::document_acp::DocumentAcpError;
use gents_store::local::store_key::{store_key_unavailable, StoreKeyUnavailable};
use serde::{Deserialize, Serialize};

use crate::native_service::runtime_error_log;

pub const RETRY_FIRST_SECS: u64 = 2;
pub const RETRY_CAP_SECS: u64 = 30;
pub const UNANSWERED_RETRY_SECS: u64 = 300;
/// Twice the longest gap between two updates: a lookup that runs to its
/// deadline, followed by the spacing of an unanswered retry.
pub const FRESH_SECS: u64 = 720;

const WAIT_FILE_NAME: &str = "keychain-wait.json";
const WAIT_RECORD_VERSION: u32 = 1;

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

pub fn retry_delay(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(u32::BITS - 1);
    Duration::from_secs((RETRY_FIRST_SECS << doublings).min(RETRY_CAP_SECS))
}

pub fn current_message(path: &Path, now_unix: u64, alive: impl Fn(u32) -> bool) -> Option<String> {
    let record = read(path)?;
    record.is_current(now_unix, alive).then(|| message(&record))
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
        "waiting for the macOS Keychain to let Gents read its keys{code}; \
         it retries every few seconds and starts on its own once the Keychain answers"
    )
}

/// A failure the wait can outlast, as the owner that classified it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Waitable {
    Refused(i32),
    Unanswered,
}

/// What the wait can outlast, asked of the errors' owners rather than decided
/// here: a refusal carries the Keychain's code, a lookup that ran out of time
/// behind a dialog carries the deadline instead of a code.
pub fn waitable(error: &(dyn std::error::Error + 'static)) -> Option<Waitable> {
    if let Some(unavailable) = store_key_unavailable(error) {
        return Some(match unavailable {
            StoreKeyUnavailable::Refused { code, .. } => Waitable::Refused(*code),
            StoreKeyUnavailable::Unanswered { .. } => Waitable::Unanswered,
        });
    }
    if let Some(unavailable) = identity_key_unavailable(error) {
        return Some(Waitable::Refused(unavailable.code));
    }
    match DocumentAcpError::in_chain(error) {
        Some(DocumentAcpError::KeysLocked { code }) => Some(Waitable::Refused(*code)),
        _ => None,
    }
}

/// A lookup whose failure the wait can outlast is passed on as an error, so the
/// loop waits over it; anything else becomes a success, so a start that reads
/// the same thing again reports it with the context only that path has.
pub fn waitable_only<E>(result: Result<(), E>) -> anyhow::Result<()>
where
    E: std::error::Error + Send + Sync + 'static,
{
    let error = match result {
        Ok(()) => return Ok(()),
        Err(error) => error,
    };
    if waitable(&error).is_some() {
        return Err(anyhow::Error::new(error));
    }
    tracing::debug!(
        %error,
        "a key lookup failed in a way the wait cannot outlast; leaving it to the start"
    );
    Ok(())
}

/// How a wait ended between two attempts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pause {
    Elapsed,
    Shutdown,
}

/// How the wait over a keychain failure ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitEnd {
    Readable,
    Shutdown,
}

/// Retries `read` until it succeeds, recording each waitable failure so a
/// reader can tell a waiting service from one that stopped. A lookup that ran
/// out of time behind a dialog already waited; the next attempt after it is
/// spaced `UNANSWERED_RETRY_SECS` apart instead of doubling from
/// `RETRY_FIRST_SECS`. The record is cleared when the read succeeds, when the
/// shutdown signal arrives and when the error will not pass on its own. Time
/// and pausing come from the caller, so the loop owns no clock and no sleep.
pub async fn wait_until_readable<R, RFut, P, PFut, N>(
    record_path: &Path,
    mut read: R,
    mut pause: P,
    mut now: N,
) -> anyhow::Result<WaitEnd>
where
    R: FnMut() -> RFut,
    RFut: std::future::Future<Output = anyhow::Result<()>>,
    P: FnMut(Duration) -> PFut,
    PFut: std::future::Future<Output = Pause>,
    N: FnMut() -> u64,
{
    let mut previous: Option<KeychainWait> = None;
    loop {
        let failure = match read().await {
            Ok(()) => {
                clear(record_path);
                return Ok(WaitEnd::Readable);
            }
            Err(error) => error,
        };
        let Some(kind) = waitable(failure.as_ref()) else {
            clear(record_path);
            return Err(failure);
        };
        let (record, delay) = record_attempt(record_path, previous.as_ref(), kind, now());
        match pause(delay).await {
            Pause::Elapsed => previous = Some(record),
            Pause::Shutdown => {
                clear(record_path);
                return Ok(WaitEnd::Shutdown);
            }
        }
    }
}

/// Writes the attempt and returns it with the pause that follows, so the next
/// attempt extends this one instead of starting a new wait.
fn record_attempt(
    record_path: &Path,
    previous: Option<&KeychainWait>,
    kind: Waitable,
    now_unix: u64,
) -> (KeychainWait, Duration) {
    let attempts = previous.map_or(1, |record| record.attempts.saturating_add(1));
    let delay = match kind {
        Waitable::Refused(_) => retry_delay(attempts),
        Waitable::Unanswered => Duration::from_secs(UNANSWERED_RETRY_SECS),
    };
    let record = KeychainWait {
        version: WAIT_RECORD_VERSION,
        pid: std::process::id(),
        code: match kind {
            Waitable::Refused(code) => Some(code),
            Waitable::Unanswered => None,
        },
        unanswered: kind == Waitable::Unanswered,
        since_unix: previous.map_or(now_unix, |record| record.since_unix),
        updated_unix: now_unix,
        attempts,
        retry_in_secs: delay.as_secs(),
    };
    if let Err(error) = write(record_path, &record) {
        tracing::debug!(
            path = %record_path.display(),
            %error,
            "could not write the keychain wait record"
        );
    }
    match kind {
        Waitable::Refused(code) => tracing::warn!(
            code,
            attempts,
            retry_in_secs = delay.as_secs(),
            "the macOS Keychain has not let Gents read its keys; waiting and retrying"
        ),
        Waitable::Unanswered => tracing::warn!(
            attempts,
            retry_in_secs = delay.as_secs(),
            "the macOS Keychain did not answer the store key lookup; waiting and retrying"
        ),
    }
    (record, delay)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_service::process_exists;
    use gents_store::identity::{IdentityError, IdentityKeyUnavailable};
    use gents_store::local::store_key::StoreKeyError;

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
    fn a_current_record_gives_its_message_and_none_otherwise() {
        let root = tempfile::tempdir().expect("tempdir");
        let path = path_in(root.path());
        let updated = 1_700_000_000;

        assert_eq!(current_message(&path, updated, |_| true), None);

        write(&path, &record(updated)).expect("write");
        assert_eq!(
            current_message(&path, updated, |_| true),
            Some(message(&record(updated)))
        );
        assert_eq!(
            current_message(&path, updated + FRESH_SECS + 1, |_| true),
            None
        );
        assert_eq!(current_message(&path, updated, |_| false), None);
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
        assert!(!text.to_lowercase().contains("store key"));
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

    fn refused_failure(code: i32) -> anyhow::Error {
        anyhow::Error::new(StoreKeyError::from(StoreKeyUnavailable::Refused {
            data_path: PathBuf::from("/tmp/home/data"),
            code,
        }))
    }

    fn unanswered_failure() -> anyhow::Error {
        anyhow::Error::new(StoreKeyError::from(StoreKeyUnavailable::Unanswered {
            data_path: PathBuf::from("/tmp/home/data"),
            service: "com.source-inc.gents.store-key",
            keychain_label: "home".to_owned(),
            waited: Duration::from_secs(60),
        }))
    }

    fn scripted(
        answers: Vec<anyhow::Result<()>>,
    ) -> impl FnMut() -> std::future::Ready<anyhow::Result<()>> {
        let mut answers = answers.into_iter();
        move || {
            std::future::ready(
                answers
                    .next()
                    .expect("the wait asked more often than scripted"),
            )
        }
    }

    #[test]
    fn waitable_classifies_refused_unanswered_and_other_errors() {
        let refused = refused_failure(-25320);
        assert_eq!(waitable(refused.as_ref()), Some(Waitable::Refused(-25320)));

        let unanswered = unanswered_failure();
        assert_eq!(waitable(unanswered.as_ref()), Some(Waitable::Unanswered));

        let identity = anyhow::Error::new(IdentityError::KeychainReadFailed {
            label: "home".to_owned(),
            source: IdentityKeyUnavailable {
                label: "home".to_owned(),
                code: -25293,
            },
        });
        assert_eq!(waitable(identity.as_ref()), Some(Waitable::Refused(-25293)));

        let unrelated = anyhow::Error::new(std::io::Error::other("disk full"));
        assert_eq!(waitable(unrelated.as_ref()), None);
    }

    #[test]
    fn waitable_classifies_locked_signing_keys() {
        let locked = anyhow::Error::new(DocumentAcpError::KeysLocked { code: -25320 })
            .context("opening the home");
        assert_eq!(
            waitable(locked.as_ref()),
            Some(Waitable::Refused(-25320)),
            "a refusal to read the signing keys is waited over"
        );

        let missing = anyhow::Error::new(DocumentAcpError::KeysMissing);
        assert_eq!(waitable(missing.as_ref()), None);
    }

    #[test]
    fn waitable_only_passes_a_refusal_through() {
        assert!(waitable_only::<std::io::Error>(Ok(())).is_ok());

        let passed = waitable_only(Err(StoreKeyError::from(StoreKeyUnavailable::Refused {
            data_path: PathBuf::from("/tmp/home/data"),
            code: -25320,
        })))
        .expect_err("a refusal is passed on so the wait outlasts it");
        assert_eq!(
            waitable(passed.as_ref()),
            Some(Waitable::Refused(-25320)),
            "the passed error is the one the wait classifies"
        );

        let locked = waitable_only(Err(DocumentAcpError::KeysLocked { code: -25293 }))
            .expect_err("a refusal to read the signing keys is passed on");
        assert_eq!(waitable(locked.as_ref()), Some(Waitable::Refused(-25293)));
    }

    #[test]
    fn waitable_only_tolerates_an_error_that_cannot_be_waited_over() {
        assert!(waitable_only::<std::io::Error>(Ok(())).is_ok());
        assert!(
            waitable_only(Err(DocumentAcpError::KeysLocked { code: -25320 })).is_err(),
            "a refusal is not tolerated"
        );
        assert!(
            waitable_only(Err(DocumentAcpError::KeysMissing)).is_ok(),
            "the start reports keys that are missing, with its own context"
        );
        assert!(
            waitable_only(Err(std::io::Error::other("disk full"))).is_ok(),
            "an unrelated failure is left to the start"
        );
    }

    #[nuclei::test]
    async fn waiting_retries_until_readable_and_records_each_attempt() {
        let root = tempfile::tempdir().expect("tempdir");
        let path = path_in(root.path());
        let reader = scripted(vec![
            Err(refused_failure(-25320)),
            Err(refused_failure(-25320)),
            Err(refused_failure(-25320)),
            Ok(()),
        ]);
        let mut delays: Vec<u64> = Vec::new();
        let mut recorded: Vec<u64> = Vec::new();
        let pauser = |delay: Duration| {
            delays.push(delay.as_secs());
            recorded.push(
                read(&path)
                    .expect("a record before the pause")
                    .retry_in_secs,
            );
            std::future::ready(Pause::Elapsed)
        };

        let ended = wait_until_readable(&path, reader, pauser, || 1_700_000_000)
            .await
            .expect("the wait ends when the read succeeds");

        assert_eq!(ended, WaitEnd::Readable);
        assert_eq!(delays, vec![2, 4, 8]);
        assert_eq!(recorded, delays);
        assert!(!path.exists());
    }

    #[nuclei::test]
    async fn an_unanswered_attempt_waits_the_long_delay_and_marks_the_record() {
        let root = tempfile::tempdir().expect("tempdir");
        let path = path_in(root.path());
        let reader = scripted(vec![Err(unanswered_failure()), Ok(())]);
        let mut delays: Vec<u64> = Vec::new();
        let mut written: Vec<KeychainWait> = Vec::new();
        let pauser = |delay: Duration| {
            delays.push(delay.as_secs());
            written.push(read(&path).expect("a record before the pause"));
            std::future::ready(Pause::Elapsed)
        };

        let ended = wait_until_readable(&path, reader, pauser, || 1_700_000_000)
            .await
            .expect("the wait ends when the read succeeds");

        assert_eq!(ended, WaitEnd::Readable);
        assert_eq!(delays, vec![UNANSWERED_RETRY_SECS]);
        assert_eq!(written.len(), 1);
        assert!(written[0].unanswered);
        assert_eq!(written[0].code, None);
        assert_eq!(written[0].retry_in_secs, UNANSWERED_RETRY_SECS);
        assert_eq!(written[0].attempts, 1);
        assert!(!path.exists());
    }

    #[nuclei::test]
    async fn since_stays_fixed_while_updated_and_attempts_advance() {
        let root = tempfile::tempdir().expect("tempdir");
        let path = path_in(root.path());
        let reader = scripted(vec![
            Err(refused_failure(-25320)),
            Err(refused_failure(-25320)),
            Err(refused_failure(-25320)),
            Ok(()),
        ]);
        let mut written: Vec<KeychainWait> = Vec::new();
        let pauser = |_delay: Duration| {
            written.push(read(&path).expect("a record before the pause"));
            std::future::ready(Pause::Elapsed)
        };
        let mut ticks = [100u64, 160, 220].into_iter();
        let mut clock = move || ticks.next().expect("one stamp per attempt");

        let ended = wait_until_readable(&path, reader, pauser, &mut clock)
            .await
            .expect("the wait ends when the read succeeds");

        assert_eq!(ended, WaitEnd::Readable);
        assert_eq!(
            written
                .iter()
                .map(|record| record.since_unix)
                .collect::<Vec<_>>(),
            vec![100, 100, 100]
        );
        assert_eq!(
            written
                .iter()
                .map(|record| record.updated_unix)
                .collect::<Vec<_>>(),
            vec![100, 160, 220]
        );
        assert_eq!(
            written
                .iter()
                .map(|record| record.attempts)
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert_eq!(
            written
                .iter()
                .map(|record| record.retry_in_secs)
                .collect::<Vec<_>>(),
            vec![2, 4, 8]
        );
        for record in &written {
            assert_eq!(record.pid, std::process::id());
            assert_eq!(record.code, Some(-25320));
            assert!(!record.unanswered);
            assert_eq!(record.version, WAIT_RECORD_VERSION);
        }
    }

    #[nuclei::test]
    async fn a_shutdown_during_a_pause_clears_the_record_and_stops() {
        let root = tempfile::tempdir().expect("tempdir");
        let path = path_in(root.path());
        let reader = scripted(vec![Err(refused_failure(-25320))]);
        let pauses = std::cell::Cell::new(0u32);
        let pauser = |_delay: Duration| {
            pauses.set(pauses.get() + 1);
            assert!(path.exists(), "the record is written before the pause");
            std::future::ready(Pause::Shutdown)
        };

        let ended = wait_until_readable(&path, reader, pauser, || 1_700_000_000)
            .await
            .expect("a shutdown is not an error");

        assert_eq!(ended, WaitEnd::Shutdown);
        assert_eq!(pauses.get(), 1);
        assert!(!path.exists());
    }

    #[nuclei::test]
    async fn an_error_that_is_not_waitable_is_returned_at_once_and_leaves_no_record() {
        let root = tempfile::tempdir().expect("tempdir");
        let path = path_in(root.path());
        let reader = scripted(vec![Err(anyhow::Error::msg("opening the home failed"))]);
        let pauser = |_delay: Duration| -> std::future::Ready<Pause> {
            panic!("a failure that will not pass is not waited over")
        };

        let error = wait_until_readable(&path, reader, pauser, || 1_700_000_000)
            .await
            .expect_err("the failure is returned");

        assert!(format!("{error:#}").contains("opening the home failed"));
        assert!(!path.exists());
    }
}
