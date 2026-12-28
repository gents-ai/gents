//! Durable boot sentinel and rolling crash history for post-crash recovery.
//!
//! The runtime writes `<home>/runtime-boot.json` with `clean_exit: false`
//! immediately after acquiring the exclusive home store lock, and flips
//! `clean_exit: true` only after `node_close` finishes on a clean shutdown.
//! If the process dies abruptly (`SIGKILL`, OOM, panic, power loss, or a
//! fatal startup/serving error), the next boot observes the prior sentinel's
//! `clean_exit: false`, appends an [`UncleanExitRecord`] to
//! `<home>/recovery/crash-history.json` (capped at [`MAX_CRASH_HISTORY_ENTRIES`]),
//! and evaluates the recovery posture transition matching the formal model in
//! `Proofs/Runtime/Recovery/Mode.lean`.

use std::fs;
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::native_service::atomic_write;
use crate::repair::crash_loop::CRASH_LOOP_RESTARTS;

/// Schema version for `runtime-boot.json`.
pub const BOOT_SENTINEL_SCHEMA_VERSION: u32 = 1;

/// Schema version for `recovery/crash-history.json`.
pub const CRASH_HISTORY_SCHEMA_VERSION: u32 = 1;

/// File name of the boot sentinel stored in the gents home directory.
pub const BOOT_SENTINEL_FILE_NAME: &str = "runtime-boot.json";

/// Subdirectory under the gents home directory holding recovery state.
pub const RECOVERY_DIR_NAME: &str = "recovery";

/// File name of the rolling crash history stored inside [`RECOVERY_DIR_NAME`].
pub const CRASH_HISTORY_FILE_NAME: &str = "crash-history.json";

/// Maximum number of unclean-exit entries retained in `crash-history.json`.
pub const MAX_CRASH_HISTORY_ENTRIES: usize = 10;

/// Errors returned by boot-sentinel and crash-history persistence operations.
#[derive(Debug, thiserror::Error)]
pub enum BootSentinelError {
    #[error("creating recovery directory {path}: {source}")]
    CreateDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("serializing {kind} for {path}: {source}")]
    Serialize {
        kind: &'static str,
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("writing {kind} at {path}: {message}")]
    Write {
        kind: &'static str,
        path: PathBuf,
        message: String,
    },
}

/// Reason the runtime entered recovery posture.
///
/// Mirrors `Proofs.Runtime.Recovery.Mode.RecoveryCause`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryCause {
    CrashLoop,
    TrialFailed,
    Manual,
}

/// Boot posture of a runtime instance.
///
/// Mirrors `Proofs.Runtime.Recovery.Mode.BootPosture`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum BootPosture {
    #[default]
    Normal,
    Recovery {
        cause: RecoveryCause,
    },
    NormalTrial,
}

/// Observed termination outcome of the previous boot.
///
/// Mirrors `Proofs.Runtime.Recovery.Mode.ExitKind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitKind {
    Clean,
    Unclean,
}

/// Durable sentinel persisted at `<home>/runtime-boot.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootSentinel {
    pub schema_version: u32,
    pub boot_id: String,
    pub pid: u32,
    pub started_at: String,
    pub version: String,
    pub posture: BootPosture,
    pub clean_exit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clean_exit_at: Option<String>,
}

/// Summary of a single prior boot that did not record a clean shutdown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UncleanExitRecord {
    pub boot_id: String,
    pub pid: u32,
    pub started_at: String,
    pub detected_at: String,
    pub version: String,
    pub posture: BootPosture,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error_excerpt: Option<String>,
}

/// Rolling crash history persisted at `<home>/recovery/crash-history.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrashHistory {
    pub schema_version: u32,
    pub unclean_streak: u64,
    pub entries: Vec<UncleanExitRecord>,
}

impl Default for CrashHistory {
    fn default() -> Self {
        Self {
            schema_version: CRASH_HISTORY_SCHEMA_VERSION,
            unclean_streak: 0,
            entries: Vec::new(),
        }
    }
}

/// Result of recording a runtime boot start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootStartOutcome {
    pub sentinel: BootSentinel,
    pub history: CrashHistory,
    pub recorded_unclean_exit: Option<UncleanExitRecord>,
    pub recommended_posture: BootPosture,
}

/// Path to `<home>/runtime-boot.json`.
pub fn boot_sentinel_path(home_dir: &Path) -> PathBuf {
    home_dir.join(BOOT_SENTINEL_FILE_NAME)
}

/// Path to `<home>/recovery/crash-history.json`.
pub fn crash_history_path(home_dir: &Path) -> PathBuf {
    home_dir
        .join(RECOVERY_DIR_NAME)
        .join(CRASH_HISTORY_FILE_NAME)
}

/// Per-subsystem enablement policy for a given boot posture.
///
/// Mirrors `Proofs.Runtime.Recovery.Mode.SubsystemPolicy`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubsystemPolicy {
    pub store_and_acp: bool,
    pub startup_sweep_only: bool,
    pub control_and_readiness: bool,
    pub observability: bool,
    pub request_claiming: bool,
    pub automation: bool,
    pub packs_plugins_mcp: bool,
    pub p2p_sync: bool,
    pub search_indexer_and_embed: bool,
    pub voice_and_media: bool,
}

/// Pure transition matching `Proofs.Runtime.Recovery.Mode.postureAfterExit`.
///
/// Owns both the resulting posture and the updated `unclean_streak`.
pub const fn posture_after_exit(
    current: BootPosture,
    unclean_streak: u64,
    threshold: u64,
    exit: ExitKind,
) -> (BootPosture, u64) {
    match exit {
        ExitKind::Clean => (current, 0),
        ExitKind::Unclean => {
            let next_streak = unclean_streak.saturating_add(1);
            let next_posture = match current {
                BootPosture::Recovery { cause } => BootPosture::Recovery { cause },
                BootPosture::NormalTrial => BootPosture::Recovery {
                    cause: RecoveryCause::TrialFailed,
                },
                BootPosture::Normal => {
                    if threshold > 0 && next_streak >= threshold {
                        BootPosture::Recovery {
                            cause: RecoveryCause::CrashLoop,
                        }
                    } else {
                        BootPosture::Normal
                    }
                }
            };
            (next_posture, next_streak)
        }
    }
}

/// Pure transition matching `Proofs.Runtime.Recovery.Mode.nextBootPosture`.
pub const fn next_boot_posture(
    persisted: BootPosture,
    unclean_streak: u64,
    threshold: u64,
    manual_recovery: bool,
) -> BootPosture {
    if manual_recovery {
        return BootPosture::Recovery {
            cause: RecoveryCause::Manual,
        };
    }
    match persisted {
        BootPosture::Recovery { cause } => BootPosture::Recovery { cause },
        BootPosture::NormalTrial => BootPosture::NormalTrial,
        BootPosture::Normal => {
            if threshold > 0 && unclean_streak >= threshold {
                BootPosture::Recovery {
                    cause: RecoveryCause::CrashLoop,
                }
            } else {
                BootPosture::Normal
            }
        }
    }
}

/// Pure transition matching `Proofs.Runtime.Recovery.Mode.promoteFromRecovery`.
pub const fn promote_from_recovery(current: BootPosture) -> BootPosture {
    match current {
        BootPosture::Recovery { .. } => BootPosture::NormalTrial,
        other => other,
    }
}

/// Pure transition matching `Proofs.Runtime.Recovery.Mode.postureAfterSoak`.
///
/// Graduating from `NormalTrial` to `Normal` resets `unclean_streak` to `0`.
pub const fn posture_after_soak(
    current: BootPosture,
    unclean_streak: u64,
    soak_passed: bool,
) -> (BootPosture, u64) {
    match (current, soak_passed) {
        (BootPosture::NormalTrial, true) => (BootPosture::Normal, 0),
        (other, _) => (other, unclean_streak),
    }
}

/// Pure fencing policy matching `Proofs.Runtime.Recovery.Mode.subsystemPolicy`.
pub const fn subsystem_policy(
    posture: BootPosture,
    allow_p2p_in_recovery: bool,
) -> SubsystemPolicy {
    match posture {
        BootPosture::Recovery { .. } => SubsystemPolicy {
            store_and_acp: true,
            startup_sweep_only: true,
            control_and_readiness: true,
            observability: true,
            request_claiming: false,
            automation: false,
            packs_plugins_mcp: false,
            p2p_sync: allow_p2p_in_recovery,
            search_indexer_and_embed: false,
            voice_and_media: false,
        },
        BootPosture::Normal | BootPosture::NormalTrial => SubsystemPolicy {
            store_and_acp: true,
            startup_sweep_only: true,
            control_and_readiness: true,
            observability: true,
            request_claiming: true,
            automation: true,
            packs_plugins_mcp: true,
            p2p_sync: true,
            search_indexer_and_embed: true,
            voice_and_media: true,
        },
    }
}

/// Reads `<home>/runtime-boot.json`, returning `None` if absent, unreadable,
/// corrupt, or of an unsupported schema version.
pub fn read_boot_sentinel(home_dir: &Path) -> Option<BootSentinel> {
    let path = boot_sentinel_path(home_dir);
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "could not read boot sentinel");
            return None;
        }
    };
    match serde_json::from_str::<BootSentinel>(&raw) {
        Ok(sentinel) if sentinel.schema_version == BOOT_SENTINEL_SCHEMA_VERSION => Some(sentinel),
        Ok(sentinel) => {
            tracing::warn!(
                path = %path.display(),
                schema_version = sentinel.schema_version,
                expected = BOOT_SENTINEL_SCHEMA_VERSION,
                "ignoring boot sentinel with unsupported schema version"
            );
            None
        }
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "ignoring corrupt boot sentinel");
            None
        }
    }
}

/// Reads `<home>/recovery/crash-history.json`, returning an empty
/// [`CrashHistory`] if absent, unreadable, corrupt, or of an unsupported
/// schema version.
pub fn read_crash_history(home_dir: &Path) -> CrashHistory {
    let path = crash_history_path(home_dir);
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return CrashHistory::default();
        }
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "could not read crash history");
            return CrashHistory::default();
        }
    };
    match serde_json::from_str::<CrashHistory>(&raw) {
        Ok(history) if history.schema_version == CRASH_HISTORY_SCHEMA_VERSION => history,
        Ok(history) => {
            tracing::warn!(
                path = %path.display(),
                schema_version = history.schema_version,
                expected = CRASH_HISTORY_SCHEMA_VERSION,
                "ignoring crash history with unsupported schema version"
            );
            CrashHistory::default()
        }
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "ignoring corrupt crash history");
            CrashHistory::default()
        }
    }
}

/// Inspects the prior boot sentinel (if any), updates the rolling crash
/// history if the prior boot exited uncleanly, computes the recommended
/// posture, and atomically writes the new sentinel with `clean_exit: false`.
///
/// Callers must hold the home's exclusive store lock before calling this
/// function so concurrent runtimes cannot race on sentinel updates.
pub fn record_boot_start(
    home_dir: &Path,
    version: &str,
    manual_recovery: bool,
    last_error_excerpt: Option<String>,
) -> Result<BootStartOutcome, BootSentinelError> {
    let previous = read_boot_sentinel(home_dir);
    let mut history = read_crash_history(home_dir);
    let now = Utc::now().to_rfc3339();

    let (recorded_unclean_exit, recommended_posture) = match previous {
        Some(prior) if !prior.clean_exit => {
            let (posture_from_exit, next_streak) = posture_after_exit(
                prior.posture,
                history.unclean_streak,
                CRASH_LOOP_RESTARTS,
                ExitKind::Unclean,
            );
            history.unclean_streak = next_streak;
            let record = UncleanExitRecord {
                boot_id: prior.boot_id,
                pid: prior.pid,
                started_at: prior.started_at,
                detected_at: now.clone(),
                version: prior.version,
                posture: prior.posture,
                last_error_excerpt,
            };
            history.entries.push(record.clone());
            if history.entries.len() > MAX_CRASH_HISTORY_ENTRIES {
                let excess = history.entries.len() - MAX_CRASH_HISTORY_ENTRIES;
                history.entries.drain(0..excess);
            }
            write_crash_history(home_dir, &history)?;
            let posture = next_boot_posture(
                posture_from_exit,
                history.unclean_streak,
                CRASH_LOOP_RESTARTS,
                manual_recovery,
            );
            (Some(record), posture)
        }
        prior => {
            let prev_posture = prior
                .as_ref()
                .map_or(BootPosture::Normal, |sentinel| sentinel.posture);
            let (posture_from_exit, next_streak) = posture_after_exit(
                prev_posture,
                history.unclean_streak,
                CRASH_LOOP_RESTARTS,
                ExitKind::Clean,
            );
            if history.unclean_streak != next_streak {
                history.unclean_streak = next_streak;
                write_crash_history(home_dir, &history)?;
            }
            let posture = next_boot_posture(
                posture_from_exit,
                history.unclean_streak,
                CRASH_LOOP_RESTARTS,
                manual_recovery,
            );
            (None, posture)
        }
    };

    let sentinel = BootSentinel {
        schema_version: BOOT_SENTINEL_SCHEMA_VERSION,
        boot_id: Uuid::new_v4().to_string(),
        pid: std::process::id(),
        started_at: now,
        version: version.to_owned(),
        posture: recommended_posture,
        clean_exit: false,
        clean_exit_at: None,
    };
    write_boot_sentinel(home_dir, &sentinel)?;

    Ok(BootStartOutcome {
        sentinel,
        history,
        recorded_unclean_exit,
        recommended_posture,
    })
}

/// Marks the current boot sentinel as cleanly shut down and resets the
/// consecutive unclean streak while preserving historical crash entries.
pub fn record_clean_shutdown(home_dir: &Path, boot_id: &str) -> Result<(), BootSentinelError> {
    let Some(mut sentinel) = read_boot_sentinel(home_dir) else {
        tracing::warn!(
            boot_id,
            "boot sentinel missing during clean shutdown; skipping clean-exit update"
        );
        return Ok(());
    };
    if sentinel.boot_id != boot_id {
        tracing::warn!(
            expected_boot_id = boot_id,
            actual_boot_id = %sentinel.boot_id,
            "boot sentinel belongs to another boot; skipping clean-exit update"
        );
        return Ok(());
    }

    sentinel.clean_exit = true;
    sentinel.clean_exit_at = Some(Utc::now().to_rfc3339());
    write_boot_sentinel(home_dir, &sentinel)?;

    let mut history = read_crash_history(home_dir);
    if history.unclean_streak != 0 {
        history.unclean_streak = 0;
        write_crash_history(home_dir, &history)?;
    }
    Ok(())
}

fn write_boot_sentinel(home_dir: &Path, sentinel: &BootSentinel) -> Result<(), BootSentinelError> {
    let path = boot_sentinel_path(home_dir);
    write_json_atomic(&path, "boot sentinel", sentinel)
}

fn write_crash_history(home_dir: &Path, history: &CrashHistory) -> Result<(), BootSentinelError> {
    let recovery_dir = home_dir.join(RECOVERY_DIR_NAME);
    fs::create_dir_all(&recovery_dir).map_err(|source| BootSentinelError::CreateDir {
        path: recovery_dir,
        source,
    })?;
    let path = crash_history_path(home_dir);
    write_json_atomic(&path, "crash history", history)
}

fn write_json_atomic<T>(path: &Path, kind: &'static str, value: &T) -> Result<(), BootSentinelError>
where
    T: Serialize,
{
    let bytes =
        serde_json::to_vec_pretty(value).map_err(|source| BootSentinelError::Serialize {
            kind,
            path: path.to_path_buf(),
            source,
        })?;
    atomic_write(path, &bytes).map_err(|error| BootSentinelError::Write {
        kind,
        path: path.to_path_buf(),
        message: format!("{error:#}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_boot_and_shutdown_stay_normal() {
        let temp = tempfile::tempdir().expect("tempdir");
        let outcome = record_boot_start(temp.path(), "0.1.0", false, None).expect("boot start");
        assert_eq!(outcome.recommended_posture, BootPosture::Normal);
        assert!(outcome.recorded_unclean_exit.is_none());
        assert_eq!(outcome.history.unclean_streak, 0);
        assert!(!outcome.sentinel.clean_exit);

        record_clean_shutdown(temp.path(), &outcome.sentinel.boot_id).expect("clean shutdown");
        let saved = read_boot_sentinel(temp.path()).expect("sentinel exists");
        assert!(saved.clean_exit);
        assert!(saved.clean_exit_at.is_some());

        let second = record_boot_start(temp.path(), "0.1.0", false, None).expect("second boot");
        assert_eq!(second.recommended_posture, BootPosture::Normal);
        assert!(second.recorded_unclean_exit.is_none());
        assert_eq!(second.history.unclean_streak, 0);
        assert!(second.history.entries.is_empty());
    }

    #[test]
    fn consecutive_unclean_exits_trigger_crash_loop_recovery() {
        let temp = tempfile::tempdir().expect("tempdir");

        // Boot 1 starts and dies uncleanly (no record_clean_shutdown).
        let boot1 = record_boot_start(temp.path(), "0.1.0", false, None).expect("boot 1");
        assert_eq!(boot1.recommended_posture, BootPosture::Normal);

        // Boot 2 observes unclean exit #1 (below threshold 2), still Normal, then dies uncleanly.
        let boot2 = record_boot_start(
            temp.path(),
            "0.1.0",
            false,
            Some("panic: index out of bounds".to_owned()),
        )
        .expect("boot 2");
        assert_eq!(boot2.history.unclean_streak, 1);
        assert_eq!(boot2.recommended_posture, BootPosture::Normal);
        assert_eq!(
            boot2
                .recorded_unclean_exit
                .as_ref()
                .and_then(|record| record.last_error_excerpt.as_deref()),
            Some("panic: index out of bounds")
        );

        // Boot 3 observes unclean exit #2 (reaches CRASH_LOOP_RESTARTS = 2) -> Recovery(CrashLoop).
        let boot3 = record_boot_start(temp.path(), "0.1.0", false, None).expect("boot 3");
        assert_eq!(boot3.history.unclean_streak, CRASH_LOOP_RESTARTS);
        assert_eq!(
            boot3.recommended_posture,
            BootPosture::Recovery {
                cause: RecoveryCause::CrashLoop,
            }
        );
        assert_eq!(boot3.history.entries.len(), 2);
    }

    #[test]
    fn normal_trial_single_unclean_exit_returns_to_trial_failed_recovery() {
        let temp = tempfile::tempdir().expect("tempdir");
        let trial_sentinel = BootSentinel {
            schema_version: BOOT_SENTINEL_SCHEMA_VERSION,
            boot_id: "trial-boot-1".to_owned(),
            pid: 4242,
            started_at: "2026-01-01T00:00:00Z".to_owned(),
            version: "0.1.0".to_owned(),
            posture: BootPosture::NormalTrial,
            clean_exit: false,
            clean_exit_at: None,
        };
        write_boot_sentinel(temp.path(), &trial_sentinel).expect("write trial sentinel");

        let next = record_boot_start(temp.path(), "0.1.0", false, None).expect("post-trial boot");
        assert_eq!(next.history.unclean_streak, 1);
        assert_eq!(
            next.recommended_posture,
            BootPosture::Recovery {
                cause: RecoveryCause::TrialFailed,
            }
        );
    }

    #[test]
    fn manual_recovery_overrides_clean_boot() {
        let temp = tempfile::tempdir().expect("tempdir");
        let boot = record_boot_start(temp.path(), "0.1.0", true, None).expect("manual recovery");
        assert_eq!(
            boot.recommended_posture,
            BootPosture::Recovery {
                cause: RecoveryCause::Manual,
            }
        );
    }

    #[test]
    fn rolling_crash_history_is_capped_at_max_entries() {
        let temp = tempfile::tempdir().expect("tempdir");
        let total_crashes = MAX_CRASH_HISTORY_ENTRIES + 4;
        let _ = record_boot_start(temp.path(), "0.1.0", false, None).expect("initial boot");

        let mut last = None;
        for idx in 1..=total_crashes {
            let outcome =
                record_boot_start(temp.path(), "0.1.0", false, Some(format!("crash #{idx}")))
                    .expect("crash boot");
            last = Some(outcome);
        }
        let final_outcome = last.expect("at least one crash boot");
        assert_eq!(
            final_outcome.history.entries.len(),
            MAX_CRASH_HISTORY_ENTRIES
        );
        assert_eq!(
            final_outcome
                .history
                .entries
                .first()
                .and_then(|entry| entry.last_error_excerpt.as_deref()),
            Some("crash #5")
        );
        assert_eq!(
            final_outcome
                .history
                .entries
                .last()
                .and_then(|entry| entry.last_error_excerpt.as_deref()),
            Some("crash #14")
        );
    }

    #[test]
    fn clean_shutdown_resets_streak_but_preserves_history_entries() {
        let temp = tempfile::tempdir().expect("tempdir");
        let _ = record_boot_start(temp.path(), "0.1.0", false, None).expect("boot 1");
        let boot2 = record_boot_start(temp.path(), "0.1.0", false, None).expect("boot 2");
        assert_eq!(boot2.history.unclean_streak, 1);
        assert_eq!(boot2.history.entries.len(), 1);

        record_clean_shutdown(temp.path(), &boot2.sentinel.boot_id).expect("clean shutdown");
        let history = read_crash_history(temp.path());
        assert_eq!(history.unclean_streak, 0);
        assert_eq!(history.entries.len(), 1);
    }

    #[test]
    fn corrupt_sentinel_and_history_do_not_fail_boot_start() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(boot_sentinel_path(temp.path()), b"{not valid json").expect("corrupt sentinel");
        fs::create_dir_all(temp.path().join(RECOVERY_DIR_NAME)).expect("recovery dir");
        fs::write(crash_history_path(temp.path()), b"truncated").expect("corrupt history");

        let outcome = record_boot_start(temp.path(), "0.1.0", false, None).expect("boot recovers");
        assert_eq!(outcome.recommended_posture, BootPosture::Normal);
        assert!(outcome.recorded_unclean_exit.is_none());
        assert_eq!(outcome.history.unclean_streak, 0);
    }

    #[test]
    fn pure_promotion_and_soak_helpers_match_formal_model() {
        let recovery = BootPosture::Recovery {
            cause: RecoveryCause::CrashLoop,
        };
        assert_eq!(promote_from_recovery(recovery), BootPosture::NormalTrial);
        assert_eq!(
            promote_from_recovery(BootPosture::Normal),
            BootPosture::Normal
        );
        assert_eq!(
            posture_after_soak(BootPosture::NormalTrial, 2, true),
            (BootPosture::Normal, 0)
        );
        assert_eq!(
            posture_after_soak(BootPosture::NormalTrial, 2, false),
            (BootPosture::NormalTrial, 2)
        );
        assert_eq!(posture_after_soak(recovery, 2, true), (recovery, 2));
    }

    fn posture_from_wire(kind: &str) -> BootPosture {
        match kind {
            "normal" => BootPosture::Normal,
            "recovery_crash_loop" => BootPosture::Recovery {
                cause: RecoveryCause::CrashLoop,
            },
            "recovery_trial_failed" => BootPosture::Recovery {
                cause: RecoveryCause::TrialFailed,
            },
            "recovery_manual" => BootPosture::Recovery {
                cause: RecoveryCause::Manual,
            },
            "normal_trial" => BootPosture::NormalTrial,
            other => panic!("unknown PostureKind wire value: {other}"),
        }
    }

    fn posture_to_wire(posture: BootPosture) -> &'static str {
        match posture {
            BootPosture::Normal => "normal",
            BootPosture::Recovery {
                cause: RecoveryCause::CrashLoop,
            } => "recovery_crash_loop",
            BootPosture::Recovery {
                cause: RecoveryCause::TrialFailed,
            } => "recovery_trial_failed",
            BootPosture::Recovery {
                cause: RecoveryCause::Manual,
            } => "recovery_manual",
            BootPosture::NormalTrial => "normal_trial",
        }
    }

    #[test]
    fn recovery_mode_lean_conformance_replay() {
        use gents_lean_vocab::families::{
            recovery_mode_next_boot_posture, recovery_mode_posture_after_exit,
            recovery_mode_posture_after_soak, recovery_mode_promote_from_recovery,
            recovery_mode_subsystem_policy,
        };

        recovery_mode_posture_after_exit::replay::<String, String>(|input| {
            let exit = match input.exit.as_str() {
                "clean" => ExitKind::Clean,
                "unclean" => ExitKind::Unclean,
                other => panic!("unknown ExitKind wire value: {other}"),
            };
            let (posture, unclean_streak) = posture_after_exit(
                posture_from_wire(&input.posture),
                input.unclean_streak,
                input.threshold,
                exit,
            );
            recovery_mode_posture_after_exit::PostureStreakOutput {
                posture: posture_to_wire(posture).to_owned(),
                unclean_streak,
            }
        });

        recovery_mode_next_boot_posture::replay::<String>(|input| {
            let posture = next_boot_posture(
                posture_from_wire(&input.persisted),
                input.unclean_streak,
                input.threshold,
                input.manual_recovery_requested,
            );
            posture_to_wire(posture).to_owned()
        });

        recovery_mode_promote_from_recovery::replay::<String>(|input| {
            let posture = promote_from_recovery(posture_from_wire(&input.posture));
            posture_to_wire(posture).to_owned()
        });

        recovery_mode_posture_after_soak::replay::<String>(|input| {
            let (posture, unclean_streak) = posture_after_soak(
                posture_from_wire(&input.posture),
                input.unclean_streak,
                input.soak_passed,
            );
            recovery_mode_posture_after_soak::PostureStreakOutput {
                posture: posture_to_wire(posture).to_owned(),
                unclean_streak,
            }
        });

        recovery_mode_subsystem_policy::replay::<String>(|input| {
            let policy = subsystem_policy(
                posture_from_wire(&input.posture),
                input.allow_p2p_in_recovery,
            );
            recovery_mode_subsystem_policy::SubsystemPolicy {
                store_and_acp: policy.store_and_acp,
                startup_sweep_only: policy.startup_sweep_only,
                control_and_readiness: policy.control_and_readiness,
                observability: policy.observability,
                request_claiming: policy.request_claiming,
                automation: policy.automation,
                packs_plugins_mcp: policy.packs_plugins_mcp,
                p2p_sync: policy.p2p_sync,
                search_indexer_and_embed: policy.search_indexer_and_embed,
                voice_and_media: policy.voice_and_media,
            }
        });
    }
}
