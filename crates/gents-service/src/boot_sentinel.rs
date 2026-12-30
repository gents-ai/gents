//! Durable boot sentinel, rolling crash history, local quarantine storage, and
//! crash evidence bundles for post-crash recovery.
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
//!
//! Operators can stage a `Recovery -> NormalTrial` promotion via
//! [`promote_sentinel`], maintain local quarantine entries in
//! `<home>/recovery/quarantine.json`, and inspect or export automatic crash
//! evidence bundles (`<home>/recovery/bundle-*.json`, capped at
//! [`MAX_RECOVERY_BUNDLES`]) that carry structured
//! [`gents_protocol::startup_recovery::StartupRecoveryReport`] diagnostics.

use std::fmt;
use std::fs::{self, File, OpenOptions};
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use gents_protocol::startup_recovery::StartupRecoveryReport;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::native_service::atomic_write_with_mode;
use crate::repair::crash_loop::CRASH_LOOP_RESTARTS;

/// Schema version for `runtime-boot.json`.
pub const BOOT_SENTINEL_SCHEMA_VERSION: u32 = 1;

/// Schema version for `recovery/crash-history.json`.
pub const CRASH_HISTORY_SCHEMA_VERSION: u32 = 1;

/// Schema version for `recovery/quarantine.json`.
pub const QUARANTINE_SCHEMA_VERSION: u32 = 1;

/// Schema version for `recovery/bundle-*.json`.
pub const RECOVERY_BUNDLE_SCHEMA_VERSION: u32 = 1;

pub use gents_store::local::home::{BOOT_SENTINEL_FILE_NAME, RECOVERY_DIR_NAME};

/// File name of the rolling crash history stored inside [`RECOVERY_DIR_NAME`].
pub const CRASH_HISTORY_FILE_NAME: &str = "crash-history.json";

/// File name of the local quarantine list stored inside [`RECOVERY_DIR_NAME`].
pub const QUARANTINE_FILE_NAME: &str = "quarantine.json";

/// Advisory lock file serializing sentinel and quarantine mutations inside
/// [`RECOVERY_DIR_NAME`].
const RECOVERY_STATE_LOCK_FILE_NAME: &str = ".state.lock";

/// File name prefix for automatic crash evidence bundles inside [`RECOVERY_DIR_NAME`].
pub const RECOVERY_BUNDLE_FILE_PREFIX: &str = "bundle-";

/// File name suffix for automatic crash evidence bundles inside [`RECOVERY_DIR_NAME`].
pub const RECOVERY_BUNDLE_FILE_SUFFIX: &str = ".json";

/// Maximum number of unclean-exit entries retained in `crash-history.json`.
pub const MAX_CRASH_HISTORY_ENTRIES: usize = 10;

/// Maximum number of crash evidence bundles retained in `<home>/recovery/`.
pub const MAX_RECOVERY_BUNDLES: usize = 10;

/// Maximum character length retained for persisted error excerpts.
pub const MAX_ERROR_EXCERPT_CHARS: usize = 512;

/// Errors returned by boot-sentinel, quarantine, and bundle persistence operations.
#[derive(Debug, thiserror::Error)]
pub enum BootSentinelError {
    #[error("creating recovery directory {path}: {source}")]
    CreateDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("locking recovery state at {path}: {source}")]
    Lock {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("reading {kind} at {path}: {source}")]
    Read {
        kind: &'static str,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("parsing {kind} at {path}: {source}")]
    Parse {
        kind: &'static str,
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("unsupported {kind} schema version {found} at {path} (expected {expected})")]
    UnsupportedSchemaVersion {
        kind: &'static str,
        path: PathBuf,
        found: u32,
        expected: u32,
    },
    #[error("serializing {kind} for {path}: {source}")]
    Serialize {
        kind: &'static str,
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("writing {kind} at {path}: {source}")]
    Write {
        kind: &'static str,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("quarantine target id must not be empty")]
    EmptyQuarantineId,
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

impl RecoveryCause {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CrashLoop => "crash_loop",
            Self::TrialFailed => "trial_failed",
            Self::Manual => "manual",
        }
    }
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

impl BootPosture {
    pub const fn is_recovery(self) -> bool {
        matches!(self, Self::Recovery { .. })
    }
}

const fn is_false(value: &bool) -> bool {
    !*value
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_posture: Option<BootPosture>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_p2p_in_recovery: bool,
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

/// Kind of local runtime entity that can be quarantined in Recovery Mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuarantineKind {
    Plugin,
    Pack,
    McpServer,
    Trigger,
    Agent,
}

impl QuarantineKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Plugin => "plugin",
            Self::Pack => "pack",
            Self::McpServer => "mcp_server",
            Self::Trigger => "trigger",
            Self::Agent => "agent",
        }
    }
}

impl fmt::Display for QuarantineKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Single quarantined entity recorded in `<home>/recovery/quarantine.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuarantineEntry {
    pub kind: QuarantineKind,
    pub id: String,
    pub reason: String,
    pub quarantined_at: String,
}

/// Local quarantine list persisted at `<home>/recovery/quarantine.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuarantineList {
    pub schema_version: u32,
    pub entries: Vec<QuarantineEntry>,
}

impl Default for QuarantineList {
    fn default() -> Self {
        Self {
            schema_version: QUARANTINE_SCHEMA_VERSION,
            entries: Vec::new(),
        }
    }
}

/// Automatic crash evidence bundle written to `<home>/recovery/bundle-*.json`
/// when entering Recovery Mode (and enriched with the live
/// [`StartupRecoveryReport`] once startup recovery sweeps complete).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryBundle {
    pub schema_version: u32,
    pub bundle_id: String,
    pub created_at: String,
    pub boot_id: String,
    pub version: String,
    pub posture: BootPosture,
    pub unclean_streak: u64,
    pub fenced_subsystems: Vec<String>,
    pub crash_history: Vec<UncleanExitRecord>,
    pub quarantine: Vec<QuarantineEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_recovery: Option<StartupRecoveryReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error_excerpt: Option<String>,
}

/// Lightweight bundle summary safe to surface on HTTP `/status` and CLI status views.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryBundleMetadata {
    pub bundle_id: String,
    pub file_name: String,
    pub created_at: String,
    pub posture: BootPosture,
    pub unclean_streak: u64,
    pub has_startup_recovery: bool,
    pub startup_recovery_errors: usize,
    pub startup_recovery_recovered_total: usize,
}

const REDACTED_MARKER: &str = "[REDACTED]";

const SENSITIVE_KEY_SUBSTRINGS: &[&str] = &[
    "token",
    "secret",
    "password",
    "passwd",
    "api_key",
    "apikey",
    "authorization",
    "private_key",
    "bearer",
];

const SECRET_TOKEN_PREFIXES: &[&str] = &["sk-", "ghp_", "gho_", "AIza", "xoxb-", "xoxp-", "AKIA"];

/// Redacts URL userinfo, bearer/basic auth tokens, sensitive key/value pairs,
/// and known secret prefixes from a diagnostic excerpt and caps its length.
pub fn scrub_error_excerpt(raw: &str) -> String {
    let url_scrubbed = redact_url_credentials(raw);
    let mut out = String::with_capacity(url_scrubbed.len());
    let mut redact_next = false;
    let mut chars = url_scrubbed.char_indices().peekable();

    while let Some((start, ch)) = chars.peek().copied() {
        if ch.is_whitespace() {
            out.push(ch);
            chars.next();
            continue;
        }
        let mut end = url_scrubbed.len();
        while let Some((idx, next_ch)) = chars.peek().copied() {
            if next_ch.is_whitespace() {
                end = idx;
                break;
            }
            chars.next();
        }
        let token = &url_scrubbed[start..end];
        if redact_next {
            if is_auth_scheme(token) {
                out.push_str(token);
            } else {
                out.push_str(&replace_token_preserving_punctuation(token));
                redact_next = false;
            }
            continue;
        }
        if is_auth_scheme(token) {
            out.push_str(token);
            redact_next = true;
            continue;
        }
        if let Some((redacted, needs_next)) = redact_sensitive_kv_token(token) {
            out.push_str(&redacted);
            redact_next = needs_next;
            continue;
        }
        if has_secret_prefix(token) {
            out.push_str(&replace_token_preserving_punctuation(token));
            continue;
        }
        out.push_str(token);
    }

    if out.chars().count() > MAX_ERROR_EXCERPT_CHARS {
        let truncated: String = out
            .chars()
            .take(MAX_ERROR_EXCERPT_CHARS.saturating_sub(3))
            .collect();
        format!("{truncated}...")
    } else {
        out
    }
}

fn redact_url_credentials(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(rel_idx) = input[cursor..].find("://") {
        let scheme_end = cursor + rel_idx + 3;
        result.push_str(&input[cursor..scheme_end]);
        let rest = &input[scheme_end..];
        let authority_end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#'))
            .unwrap_or(rest.len());
        let authority = &rest[..authority_end];
        if let Some(at_idx) = authority.rfind('@') {
            result.push_str(REDACTED_MARKER);
            result.push_str(&authority[at_idx..]);
        } else {
            result.push_str(authority);
        }
        cursor = scheme_end + authority_end;
    }
    result.push_str(&input[cursor..]);
    result
}

fn is_auth_scheme(token: &str) -> bool {
    let trimmed = token.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';' | '(' | ')'));
    trimmed.eq_ignore_ascii_case("bearer") || trimmed.eq_ignore_ascii_case("basic")
}

fn has_secret_prefix(token: &str) -> bool {
    let trimmed = token.trim_start_matches(|c: char| matches!(c, '"' | '\'' | '(' | '[' | '{'));
    SECRET_TOKEN_PREFIXES
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
}

fn replace_token_preserving_punctuation(token: &str) -> String {
    let leading_end = token
        .find(|c: char| !matches!(c, '"' | '\'' | '(' | '[' | '{'))
        .unwrap_or(token.len());
    let trailing_start = token
        .rfind(|c: char| !matches!(c, '"' | '\'' | ',' | ';' | ')' | ']' | '}' | '.'))
        .map(|idx| idx + token[idx..].chars().next().map_or(0, char::len_utf8))
        .unwrap_or(leading_end);
    if leading_end >= trailing_start {
        return REDACTED_MARKER.to_owned();
    }
    format!(
        "{}{}{}",
        &token[..leading_end],
        REDACTED_MARKER,
        &token[trailing_start..]
    )
}

fn redact_sensitive_kv_token(token: &str) -> Option<(String, bool)> {
    if token.contains("://") {
        return None;
    }
    let sep_idx = token.find('=').or_else(|| token.find(':'))?;
    let key = &token[..sep_idx];
    let normalized_key = key
        .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
        .to_ascii_lowercase()
        .replace('-', "_");
    if !SENSITIVE_KEY_SUBSTRINGS
        .iter()
        .any(|needle| normalized_key.contains(needle))
    {
        return None;
    }
    let sep = &token[sep_idx..=sep_idx];
    let value = &token[sep_idx + 1..];
    if value.is_empty() {
        Some((format!("{key}{sep}"), true))
    } else {
        Some((
            format!("{key}{sep}{}", replace_token_preserving_punctuation(value)),
            false,
        ))
    }
}

fn scrub_startup_recovery_report(mut report: StartupRecoveryReport) -> StartupRecoveryReport {
    report.summary = scrub_error_excerpt(&report.summary);
    for entry in &mut report.errors {
        entry.error = scrub_error_excerpt(&entry.error);
    }
    report
}

impl RecoveryBundle {
    /// Returns a copy of this bundle with sensitive tokens and credentials
    /// redacted from error excerpts and startup recovery diagnostics.
    pub fn scrubbed(mut self) -> Self {
        self.last_error_excerpt = self.last_error_excerpt.map(|raw| scrub_error_excerpt(&raw));
        for entry in &mut self.crash_history {
            entry.last_error_excerpt = entry
                .last_error_excerpt
                .take()
                .map(|raw| scrub_error_excerpt(&raw));
        }
        self.startup_recovery = self.startup_recovery.map(scrub_startup_recovery_report);
        self
    }

    /// Synthesizes an in-memory crash evidence bundle snapshot from the
    /// current persisted state under `home_dir`.
    pub fn from_home(
        home_dir: &Path,
        default_version: &str,
        startup_recovery: Option<StartupRecoveryReport>,
    ) -> Self {
        let sentinel = read_boot_sentinel(home_dir);
        let history = read_crash_history(home_dir);
        let quarantine = read_quarantine(home_dir);
        let posture = sentinel
            .as_ref()
            .map_or(BootPosture::Normal, |sentinel| sentinel.posture);
        let allow_p2p = sentinel
            .as_ref()
            .is_some_and(|sentinel| sentinel.allow_p2p_in_recovery);
        let policy = subsystem_policy(posture, allow_p2p);
        let now = Utc::now();
        let stamp = now.format("%Y%m%dT%H%M%S%.3fZ");
        let boot_id = sentinel
            .as_ref()
            .map_or_else(|| "none".to_owned(), |sentinel| sentinel.boot_id.clone());
        let version = sentinel.as_ref().map_or_else(
            || default_version.to_owned(),
            |sentinel| sentinel.version.clone(),
        );
        let last_error_excerpt = history
            .entries
            .last()
            .and_then(|entry| entry.last_error_excerpt.clone());

        Self {
            schema_version: RECOVERY_BUNDLE_SCHEMA_VERSION,
            bundle_id: format!("{RECOVERY_BUNDLE_FILE_PREFIX}{stamp}-snapshot"),
            created_at: now.to_rfc3339(),
            boot_id,
            version,
            posture,
            unclean_streak: history.unclean_streak,
            fenced_subsystems: fenced_subsystems_for_policy(policy),
            crash_history: history.entries,
            quarantine: quarantine.entries,
            startup_recovery,
            last_error_excerpt,
        }
        .scrubbed()
    }

    pub fn metadata(&self, file_name: impl Into<String>) -> RecoveryBundleMetadata {
        let (has_startup_recovery, startup_recovery_errors, startup_recovery_recovered_total) =
            match self.startup_recovery.as_ref() {
                Some(report) => (true, report.errors.len(), report.counts.total_recovered()),
                None => (false, 0, 0),
            };
        RecoveryBundleMetadata {
            bundle_id: self.bundle_id.clone(),
            file_name: file_name.into(),
            created_at: self.created_at.clone(),
            posture: self.posture,
            unclean_streak: self.unclean_streak,
            has_startup_recovery,
            startup_recovery_errors,
            startup_recovery_recovered_total,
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

/// Path to `<home>/recovery/`.
pub fn recovery_dir_path(home_dir: &Path) -> PathBuf {
    home_dir.join(RECOVERY_DIR_NAME)
}

/// Path to `<home>/recovery/crash-history.json`.
pub fn crash_history_path(home_dir: &Path) -> PathBuf {
    recovery_dir_path(home_dir).join(CRASH_HISTORY_FILE_NAME)
}

/// Path to `<home>/recovery/quarantine.json`.
pub fn quarantine_path(home_dir: &Path) -> PathBuf {
    recovery_dir_path(home_dir).join(QUARANTINE_FILE_NAME)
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

/// Returns the deterministic list of subsystem names fenced (disabled) under
/// `policy`.
pub fn fenced_subsystems_for_policy(policy: SubsystemPolicy) -> Vec<String> {
    let mut fenced = Vec::new();
    if !policy.request_claiming {
        fenced.push("request_claiming".to_owned());
    }
    if !policy.automation {
        fenced.push("automation".to_owned());
    }
    if !policy.packs_plugins_mcp {
        fenced.push("packs_plugins_mcp".to_owned());
    }
    if !policy.p2p_sync {
        fenced.push("p2p_sync".to_owned());
    }
    if !policy.search_indexer_and_embed {
        fenced.push("search_indexer_and_embed".to_owned());
    }
    if !policy.voice_and_media {
        fenced.push("voice_and_media".to_owned());
    }
    fenced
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

enum VersionedJsonState<T> {
    Absent,
    Present(T),
    Invalid(BootSentinelError),
}

fn read_versioned_json_state<T>(
    path: &Path,
    kind: &'static str,
    expected_version: u32,
    version_of: impl Fn(&T) -> u32,
) -> VersionedJsonState<T>
where
    T: serde::de::DeserializeOwned,
{
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return VersionedJsonState::Absent;
        }
        Err(source) => {
            return VersionedJsonState::Invalid(BootSentinelError::Read {
                kind,
                path: path.to_path_buf(),
                source,
            });
        }
    };
    match serde_json::from_str::<T>(&raw) {
        Ok(value) if version_of(&value) == expected_version => VersionedJsonState::Present(value),
        Ok(value) => VersionedJsonState::Invalid(BootSentinelError::UnsupportedSchemaVersion {
            kind,
            path: path.to_path_buf(),
            found: version_of(&value),
            expected: expected_version,
        }),
        Err(source) => VersionedJsonState::Invalid(BootSentinelError::Parse {
            kind,
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn read_versioned_json<T>(
    path: &Path,
    kind: &'static str,
    expected_version: u32,
    version_of: impl Fn(&T) -> u32,
) -> Option<T>
where
    T: serde::de::DeserializeOwned,
{
    match read_versioned_json_state(path, kind, expected_version, version_of) {
        VersionedJsonState::Present(value) => Some(value),
        VersionedJsonState::Absent => None,
        VersionedJsonState::Invalid(error) => {
            tracing::warn!(%error, "ignoring unreadable or invalid {kind}");
            None
        }
    }
}

struct RecoveryStateLock {
    file: File,
}

impl Drop for RecoveryStateLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn acquire_recovery_state_lock_in_dir(
    recovery_dir: &Path,
) -> Result<RecoveryStateLock, BootSentinelError> {
    let lock_path = recovery_dir.join(RECOVERY_STATE_LOCK_FILE_NAME);
    let mut options = OpenOptions::new();
    options.create(true).read(true).write(true).truncate(false);
    #[cfg(unix)]
    {
        options.mode(0o600);
    }
    let file = options
        .open(&lock_path)
        .map_err(|source| BootSentinelError::Lock {
            path: lock_path.clone(),
            source,
        })?;
    #[cfg(unix)]
    {
        fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o600)).map_err(|source| {
            BootSentinelError::Lock {
                path: lock_path.clone(),
                source,
            }
        })?;
    }
    loop {
        match file.lock() {
            Ok(()) => break,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(source) => {
                return Err(BootSentinelError::Lock {
                    path: lock_path,
                    source,
                });
            }
        }
    }
    Ok(RecoveryStateLock { file })
}

fn acquire_recovery_state_lock(home_dir: &Path) -> Result<RecoveryStateLock, BootSentinelError> {
    let recovery_dir = ensure_recovery_dir(home_dir)?;
    acquire_recovery_state_lock_in_dir(&recovery_dir)
}

fn with_recovery_state_lock<T>(
    home_dir: &Path,
    f: impl FnOnce() -> Result<T, BootSentinelError>,
) -> Result<T, BootSentinelError> {
    let _guard = acquire_recovery_state_lock(home_dir)?;
    f()
}

/// Reads `<home>/runtime-boot.json`, returning `None` if absent, unreadable,
/// corrupt, or of an unsupported schema version.
pub fn read_boot_sentinel(home_dir: &Path) -> Option<BootSentinel> {
    read_versioned_json(
        &boot_sentinel_path(home_dir),
        "boot sentinel",
        BOOT_SENTINEL_SCHEMA_VERSION,
        |sentinel: &BootSentinel| sentinel.schema_version,
    )
}

/// Reads `<home>/recovery/crash-history.json`, returning an empty
/// [`CrashHistory`] if absent, unreadable, corrupt, or of an unsupported
/// schema version.
pub fn read_crash_history(home_dir: &Path) -> CrashHistory {
    read_versioned_json(
        &crash_history_path(home_dir),
        "crash history",
        CRASH_HISTORY_SCHEMA_VERSION,
        |history: &CrashHistory| history.schema_version,
    )
    .unwrap_or_default()
}

/// Stages a `Recovery -> NormalTrial` promotion on `<home>/runtime-boot.json`
/// via `pending_posture` so the next clean runtime restart enters
/// `NormalTrial`.
///
/// Returns `Ok(Some(BootPosture::NormalTrial))` when a recovery sentinel was
/// promoted, `Ok(None)` when the home has no sentinel or is not currently in a
/// `Recovery` posture, or an error if the sentinel file is corrupt/unreadable.
pub fn promote_sentinel(home_dir: &Path) -> Result<Option<BootPosture>, BootSentinelError> {
    with_recovery_state_lock(home_dir, || {
        let mut sentinel = match read_versioned_json_state(
            &boot_sentinel_path(home_dir),
            "boot sentinel",
            BOOT_SENTINEL_SCHEMA_VERSION,
            |sentinel: &BootSentinel| sentinel.schema_version,
        ) {
            VersionedJsonState::Present(sentinel) => sentinel,
            VersionedJsonState::Absent => return Ok(None),
            VersionedJsonState::Invalid(error) => return Err(error),
        };
        let promoted = promote_from_recovery(sentinel.posture);
        if promoted == sentinel.posture {
            return Ok(None);
        }
        sentinel.pending_posture = Some(promoted);
        write_boot_sentinel(home_dir, &sentinel)?;
        if matches!(
            read_versioned_json_state(
                &crash_history_path(home_dir),
                "crash history",
                CRASH_HISTORY_SCHEMA_VERSION,
                |history: &CrashHistory| history.schema_version,
            ),
            VersionedJsonState::Invalid(_)
        ) {
            let stamp = Utc::now().format("%Y%m%dT%H%M%S%.3fZ");
            let archived = recovery_dir_path(home_dir)
                .join(format!("{CRASH_HISTORY_FILE_NAME}.corrupt.{stamp}"));
            if let Err(error) = fs::rename(crash_history_path(home_dir), &archived) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    return Err(BootSentinelError::Write {
                        kind: "crash history",
                        path: archived,
                        source: error,
                    });
                }
            }
            write_crash_history(home_dir, &CrashHistory::default())?;
        }
        Ok(Some(promoted))
    })
}

/// Inspects the prior boot sentinel (if any), updates the rolling crash
/// history if the prior boot exited uncleanly, consumes any staged
/// `pending_posture` on clean restarts, computes the recommended posture, and
/// atomically writes the new sentinel with `clean_exit: false`.
///
/// Callers must hold the home's exclusive store lock before calling this
/// function so concurrent runtimes cannot race on sentinel updates.
pub fn record_boot_start(
    home_dir: &Path,
    version: &str,
    manual_recovery: bool,
    last_error_excerpt: Option<String>,
) -> Result<BootStartOutcome, BootSentinelError> {
    record_boot_start_with_p2p(
        home_dir,
        version,
        manual_recovery,
        false,
        last_error_excerpt,
    )
}

/// Same as [`record_boot_start`], additionally persisting whether P2P sync
/// was explicitly permitted while in Recovery Mode so offline CLI surfaces
/// report the same `fenced_subsystems` as the running host.
pub fn record_boot_start_with_p2p(
    home_dir: &Path,
    version: &str,
    manual_recovery: bool,
    allow_p2p_in_recovery: bool,
    last_error_excerpt: Option<String>,
) -> Result<BootStartOutcome, BootSentinelError> {
    with_recovery_state_lock(home_dir, || {
        let previous_state = read_versioned_json_state(
            &boot_sentinel_path(home_dir),
            "boot sentinel",
            BOOT_SENTINEL_SCHEMA_VERSION,
            |sentinel: &BootSentinel| sentinel.schema_version,
        );
        let history_state = read_versioned_json_state(
            &crash_history_path(home_dir),
            "crash history",
            CRASH_HISTORY_SCHEMA_VERSION,
            |history: &CrashHistory| history.schema_version,
        );
        let now = Utc::now().to_rfc3339();

        let mut history_corrupt = false;
        let mut history = match history_state {
            VersionedJsonState::Present(history) => history,
            VersionedJsonState::Absent => CrashHistory::default(),
            VersionedJsonState::Invalid(error) => {
                tracing::warn!(
                    %error,
                    "crash history unreadable or unsupported; failing closed into Recovery Mode"
                );
                history_corrupt = true;
                CrashHistory {
                    schema_version: CRASH_HISTORY_SCHEMA_VERSION,
                    unclean_streak: CRASH_LOOP_RESTARTS,
                    entries: Vec::new(),
                }
            }
        };

        let (recorded_unclean_exit, recommended_posture) = match previous_state {
            VersionedJsonState::Invalid(error) => {
                tracing::warn!(
                    %error,
                    "boot sentinel unreadable or unsupported; failing closed into Recovery Mode"
                );
                let posture = if manual_recovery {
                    BootPosture::Recovery {
                        cause: RecoveryCause::Manual,
                    }
                } else {
                    BootPosture::Recovery {
                        cause: RecoveryCause::CrashLoop,
                    }
                };
                (None, posture)
            }
            VersionedJsonState::Present(prior) if !prior.clean_exit => {
                let (posture_from_exit, next_streak) = posture_after_exit(
                    prior.posture,
                    history.unclean_streak,
                    CRASH_LOOP_RESTARTS,
                    ExitKind::Unclean,
                );
                history.unclean_streak = next_streak;
                let scrubbed_excerpt = last_error_excerpt.map(|raw| scrub_error_excerpt(&raw));
                let record = UncleanExitRecord {
                    boot_id: prior.boot_id,
                    pid: prior.pid,
                    started_at: prior.started_at,
                    detected_at: now.clone(),
                    version: prior.version,
                    posture: prior.posture,
                    last_error_excerpt: scrubbed_excerpt,
                };
                history.entries.push(record.clone());
                if history.entries.len() > MAX_CRASH_HISTORY_ENTRIES {
                    let excess = history.entries.len() - MAX_CRASH_HISTORY_ENTRIES;
                    history.entries.drain(0..excess);
                }
                if !history_corrupt {
                    write_crash_history(home_dir, &history)?;
                }
                let next_persisted = if prior.posture.is_recovery()
                    && prior.pending_posture == Some(BootPosture::NormalTrial)
                    && !history_corrupt
                {
                    BootPosture::NormalTrial
                } else {
                    posture_from_exit
                };
                let posture = next_boot_posture(
                    next_persisted,
                    history.unclean_streak,
                    CRASH_LOOP_RESTARTS,
                    manual_recovery,
                );
                (Some(record), posture)
            }
            VersionedJsonState::Present(prior) => {
                let prev_posture = prior.pending_posture.unwrap_or(prior.posture);
                let (posture_from_exit, next_streak) = posture_after_exit(
                    prev_posture,
                    history.unclean_streak,
                    CRASH_LOOP_RESTARTS,
                    ExitKind::Clean,
                );
                if history_corrupt {
                    let posture = if manual_recovery {
                        BootPosture::Recovery {
                            cause: RecoveryCause::Manual,
                        }
                    } else {
                        BootPosture::Recovery {
                            cause: RecoveryCause::CrashLoop,
                        }
                    };
                    (None, posture)
                } else {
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
            }
            VersionedJsonState::Absent => {
                if history_corrupt {
                    let posture = if manual_recovery {
                        BootPosture::Recovery {
                            cause: RecoveryCause::Manual,
                        }
                    } else {
                        BootPosture::Recovery {
                            cause: RecoveryCause::CrashLoop,
                        }
                    };
                    (None, posture)
                } else {
                    let (posture_from_exit, next_streak) = posture_after_exit(
                        BootPosture::Normal,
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
            }
        };

        let sentinel = BootSentinel {
            schema_version: BOOT_SENTINEL_SCHEMA_VERSION,
            boot_id: Uuid::new_v4().to_string(),
            pid: std::process::id(),
            started_at: now,
            version: version.to_owned(),
            posture: recommended_posture,
            pending_posture: None,
            allow_p2p_in_recovery: recommended_posture.is_recovery() && allow_p2p_in_recovery,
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
    })
}

/// Marks the current boot sentinel as cleanly shut down, graduating a
/// `NormalTrial` posture back to `Normal` only when `soak_passed` is `true`
/// via [`posture_after_soak`], and resets the consecutive unclean streak while
/// preserving historical crash entries and any staged `pending_posture`.
pub fn record_clean_shutdown_with_soak(
    home_dir: &Path,
    boot_id: &str,
    soak_passed: bool,
) -> Result<(), BootSentinelError> {
    with_recovery_state_lock(home_dir, || {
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

        let (graduated_posture, _) = posture_after_soak(sentinel.posture, 0, soak_passed);
        sentinel.posture = graduated_posture;
        sentinel.clean_exit = true;
        sentinel.clean_exit_at = Some(Utc::now().to_rfc3339());
        write_boot_sentinel(home_dir, &sentinel)?;

        if let VersionedJsonState::Present(mut history) = read_versioned_json_state(
            &crash_history_path(home_dir),
            "crash history",
            CRASH_HISTORY_SCHEMA_VERSION,
            |history: &CrashHistory| history.schema_version,
        ) {
            if history.unclean_streak != 0 {
                history.unclean_streak = 0;
                write_crash_history(home_dir, &history)?;
            }
        }
        Ok(())
    })
}

/// Convenience wrapper for [`record_clean_shutdown_with_soak`] assuming the
/// soak gate has passed.
pub fn record_clean_shutdown(home_dir: &Path, boot_id: &str) -> Result<(), BootSentinelError> {
    record_clean_shutdown_with_soak(home_dir, boot_id, true)
}

/// Reads `<home>/recovery/quarantine.json`, returning an empty
/// [`QuarantineList`] if absent, unreadable, corrupt, or of an unsupported
/// schema version.
pub fn read_quarantine(home_dir: &Path) -> QuarantineList {
    read_versioned_json(
        &quarantine_path(home_dir),
        "quarantine list",
        QUARANTINE_SCHEMA_VERSION,
        |list: &QuarantineList| list.schema_version,
    )
    .unwrap_or_default()
}

/// Adds or updates a quarantine entry in `<home>/recovery/quarantine.json`.
///
/// Refuses to overwrite the file if an existing `quarantine.json` is corrupt,
/// unreadable, or uses an unsupported schema version.
pub fn add_quarantine(
    home_dir: &Path,
    kind: QuarantineKind,
    id: &str,
    reason: &str,
) -> Result<QuarantineList, BootSentinelError> {
    let trimmed_id = id.trim();
    if trimmed_id.is_empty() {
        return Err(BootSentinelError::EmptyQuarantineId);
    }
    with_recovery_state_lock(home_dir, || {
        let mut list = match read_versioned_json_state(
            &quarantine_path(home_dir),
            "quarantine list",
            QUARANTINE_SCHEMA_VERSION,
            |list: &QuarantineList| list.schema_version,
        ) {
            VersionedJsonState::Present(list) => list,
            VersionedJsonState::Absent => QuarantineList::default(),
            VersionedJsonState::Invalid(error) => return Err(error),
        };
        let now = Utc::now().to_rfc3339();
        let trimmed_reason = reason.trim().to_owned();
        if let Some(existing) = list
            .entries
            .iter_mut()
            .find(|entry| entry.kind == kind && entry.id == trimmed_id)
        {
            existing.reason = trimmed_reason;
            existing.quarantined_at = now;
        } else {
            list.entries.push(QuarantineEntry {
                kind,
                id: trimmed_id.to_owned(),
                reason: trimmed_reason,
                quarantined_at: now,
            });
        }
        write_quarantine(home_dir, &list)?;
        Ok(list)
    })
}

/// Removes a quarantine entry from `<home>/recovery/quarantine.json`,
/// returning the updated list and whether a matching entry was removed.
///
/// Refuses to overwrite the file if an existing `quarantine.json` is corrupt,
/// unreadable, or uses an unsupported schema version.
pub fn remove_quarantine(
    home_dir: &Path,
    kind: QuarantineKind,
    id: &str,
) -> Result<(QuarantineList, bool), BootSentinelError> {
    let trimmed_id = id.trim();
    if trimmed_id.is_empty() {
        return Err(BootSentinelError::EmptyQuarantineId);
    }
    with_recovery_state_lock(home_dir, || {
        let mut list = match read_versioned_json_state(
            &quarantine_path(home_dir),
            "quarantine list",
            QUARANTINE_SCHEMA_VERSION,
            |list: &QuarantineList| list.schema_version,
        ) {
            VersionedJsonState::Present(list) => list,
            VersionedJsonState::Absent => QuarantineList::default(),
            VersionedJsonState::Invalid(error) => return Err(error),
        };
        let before = list.entries.len();
        list.entries
            .retain(|entry| !(entry.kind == kind && entry.id == trimmed_id));
        let removed = list.entries.len() != before;
        if removed {
            write_quarantine(home_dir, &list)?;
        }
        Ok((list, removed))
    })
}

/// Writes an automatic crash evidence bundle to
/// `<home>/recovery/bundle-<timestamp>-<short>-<nonce>.json` and prunes older
/// bundles beyond [`MAX_RECOVERY_BUNDLES`].
pub fn write_recovery_bundle(
    home_dir: &Path,
    outcome: &BootStartOutcome,
    allow_p2p_in_recovery: bool,
    startup_recovery: Option<StartupRecoveryReport>,
    last_error_excerpt: Option<String>,
) -> Result<(PathBuf, RecoveryBundle), BootSentinelError> {
    write_recovery_bundle_at(
        home_dir,
        outcome,
        allow_p2p_in_recovery,
        startup_recovery,
        last_error_excerpt,
        Utc::now(),
    )
}

fn write_recovery_bundle_at(
    home_dir: &Path,
    outcome: &BootStartOutcome,
    allow_p2p_in_recovery: bool,
    startup_recovery: Option<StartupRecoveryReport>,
    last_error_excerpt: Option<String>,
    now: DateTime<Utc>,
) -> Result<(PathBuf, RecoveryBundle), BootSentinelError> {
    let recovery_dir = ensure_recovery_dir(home_dir)?;
    let created_at = now.to_rfc3339();
    let stamp = now.format("%Y%m%dT%H%M%S%.3fZ");
    let suffix: String = outcome
        .sentinel
        .boot_id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(8)
        .collect();
    let nonce: String = Uuid::new_v4()
        .simple()
        .to_string()
        .chars()
        .take(4)
        .collect();
    let bundle_id = format!("{RECOVERY_BUNDLE_FILE_PREFIX}{stamp}-{suffix}-{nonce}");
    let file_name = format!("{bundle_id}{RECOVERY_BUNDLE_FILE_SUFFIX}");
    let path = recovery_dir.join(&file_name);

    let policy = subsystem_policy(outcome.recommended_posture, allow_p2p_in_recovery);
    let quarantine = read_quarantine(home_dir);
    let bundle = RecoveryBundle {
        schema_version: RECOVERY_BUNDLE_SCHEMA_VERSION,
        bundle_id,
        created_at,
        boot_id: outcome.sentinel.boot_id.clone(),
        version: outcome.sentinel.version.clone(),
        posture: outcome.recommended_posture,
        unclean_streak: outcome.history.unclean_streak,
        fenced_subsystems: fenced_subsystems_for_policy(policy),
        crash_history: outcome.history.entries.clone(),
        quarantine: quarantine.entries,
        startup_recovery,
        last_error_excerpt: last_error_excerpt.or_else(|| {
            outcome
                .recorded_unclean_exit
                .as_ref()
                .and_then(|record| record.last_error_excerpt.clone())
        }),
    }
    .scrubbed();

    write_json_atomic(&path, "recovery bundle", &bundle)?;
    prune_old_recovery_bundles(&recovery_dir);
    Ok((path, bundle))
}

/// Atomically attaches a completed [`StartupRecoveryReport`] to an existing
/// crash evidence bundle on disk.
pub fn update_recovery_bundle_startup_report(
    bundle_path: &Path,
    report: StartupRecoveryReport,
) -> Result<RecoveryBundle, BootSentinelError> {
    let _lock = bundle_path
        .parent()
        .filter(|parent| parent.is_dir())
        .map(acquire_recovery_state_lock_in_dir)
        .transpose()?;
    let raw = fs::read_to_string(bundle_path).map_err(|source| BootSentinelError::Read {
        kind: "recovery bundle",
        path: bundle_path.to_path_buf(),
        source,
    })?;
    let mut bundle: RecoveryBundle =
        serde_json::from_str(&raw).map_err(|source| BootSentinelError::Parse {
            kind: "recovery bundle",
            path: bundle_path.to_path_buf(),
            source,
        })?;
    if bundle.schema_version != RECOVERY_BUNDLE_SCHEMA_VERSION {
        return Err(BootSentinelError::UnsupportedSchemaVersion {
            kind: "recovery bundle",
            path: bundle_path.to_path_buf(),
            found: bundle.schema_version,
            expected: RECOVERY_BUNDLE_SCHEMA_VERSION,
        });
    }
    bundle.startup_recovery = Some(scrub_startup_recovery_report(report));
    let bundle = bundle.scrubbed();
    write_json_atomic(bundle_path, "recovery bundle", &bundle)?;
    Ok(bundle)
}

fn collect_bundle_paths(recovery_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(recovery_dir) else {
        return Vec::new();
    };
    let mut bundles: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        name.starts_with(RECOVERY_BUNDLE_FILE_PREFIX)
                            && name.ends_with(RECOVERY_BUNDLE_FILE_SUFFIX)
                    })
        })
        .collect();
    bundles.sort_by(|left, right| right.file_name().cmp(&left.file_name()));
    bundles
}

/// Lists all crash evidence bundle paths in `<home>/recovery/`, sorted
/// newest-first by filename.
pub fn list_recovery_bundles(home_dir: &Path) -> Vec<PathBuf> {
    collect_bundle_paths(&recovery_dir_path(home_dir))
}

/// Reads a single crash evidence bundle from `path`, returning `None` if
/// absent, unreadable, corrupt, or of an unsupported schema version.
pub fn read_recovery_bundle(path: &Path) -> Option<RecoveryBundle> {
    read_versioned_json(
        path,
        "recovery bundle",
        RECOVERY_BUNDLE_SCHEMA_VERSION,
        |bundle: &RecoveryBundle| bundle.schema_version,
    )
}

/// Returns the newest valid crash evidence bundle in `<home>/recovery/`, if any.
pub fn read_latest_recovery_bundle(home_dir: &Path) -> Option<(PathBuf, RecoveryBundle)> {
    for path in list_recovery_bundles(home_dir) {
        if let Some(bundle) = read_recovery_bundle(&path) {
            return Some((path, bundle));
        }
    }
    None
}

fn ensure_recovery_dir(home_dir: &Path) -> Result<PathBuf, BootSentinelError> {
    let recovery_dir = recovery_dir_path(home_dir);
    fs::create_dir_all(&recovery_dir).map_err(|source| BootSentinelError::CreateDir {
        path: recovery_dir.clone(),
        source,
    })?;
    #[cfg(unix)]
    {
        fs::set_permissions(&recovery_dir, fs::Permissions::from_mode(0o700)).map_err(
            |source| BootSentinelError::CreateDir {
                path: recovery_dir.clone(),
                source,
            },
        )?;
    }
    Ok(recovery_dir)
}

fn prune_old_recovery_bundles(recovery_dir: &Path) {
    let bundles = collect_bundle_paths(recovery_dir);
    if bundles.len() <= MAX_RECOVERY_BUNDLES {
        return;
    }
    for stale in bundles.into_iter().skip(MAX_RECOVERY_BUNDLES) {
        if let Err(error) = fs::remove_file(&stale) {
            tracing::warn!(path = %stale.display(), %error, "could not prune old recovery bundle");
        }
    }
}

fn write_boot_sentinel(home_dir: &Path, sentinel: &BootSentinel) -> Result<(), BootSentinelError> {
    let path = boot_sentinel_path(home_dir);
    write_json_atomic(&path, "boot sentinel", sentinel)
}

fn write_crash_history(home_dir: &Path, history: &CrashHistory) -> Result<(), BootSentinelError> {
    ensure_recovery_dir(home_dir)?;
    let path = crash_history_path(home_dir);
    write_json_atomic(&path, "crash history", history)
}

fn write_quarantine(home_dir: &Path, list: &QuarantineList) -> Result<(), BootSentinelError> {
    ensure_recovery_dir(home_dir)?;
    let path = quarantine_path(home_dir);
    write_json_atomic(&path, "quarantine list", list)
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
    atomic_write_with_mode(path, &bytes, Some(0o600)).map_err(|source| BootSentinelError::Write {
        kind,
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_protocol::startup_recovery::{
        PreviousRunExit, StartupRecoveryLayerCounts, StartupRecoveryLayerError,
    };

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
            pending_posture: None,
            allow_p2p_in_recovery: false,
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
    fn promote_sentinel_stages_normal_trial_and_consumes_on_next_boot() {
        let temp = tempfile::tempdir().expect("tempdir");
        // No sentinel yet -> None.
        assert_eq!(promote_sentinel(temp.path()).expect("promote empty"), None);

        // Normal boot -> promote is a no-op.
        let normal = record_boot_start(temp.path(), "0.1.0", false, None).expect("normal boot");
        assert_eq!(promote_sentinel(temp.path()).expect("promote normal"), None);
        record_clean_shutdown(temp.path(), &normal.sentinel.boot_id).expect("clean shutdown");

        // Manual recovery boot -> stage promotion while running, then shut down cleanly.
        let recovery =
            record_boot_start(temp.path(), "0.1.0", true, None).expect("manual recovery");
        assert!(recovery.recommended_posture.is_recovery());
        assert_eq!(
            promote_sentinel(temp.path()).expect("promote recovery"),
            Some(BootPosture::NormalTrial)
        );
        let staged = read_boot_sentinel(temp.path()).expect("sentinel");
        assert_eq!(staged.pending_posture, Some(BootPosture::NormalTrial));

        record_clean_shutdown(temp.path(), &recovery.sentinel.boot_id).expect("clean shutdown");
        let after_shutdown = read_boot_sentinel(temp.path()).expect("sentinel after shutdown");
        assert!(after_shutdown.clean_exit);
        assert_eq!(
            after_shutdown.pending_posture,
            Some(BootPosture::NormalTrial)
        );

        // Next boot consumes pending_posture and starts in NormalTrial.
        let trial = record_boot_start(temp.path(), "0.1.0", false, None).expect("trial boot");
        assert_eq!(trial.recommended_posture, BootPosture::NormalTrial);
        assert_eq!(trial.sentinel.pending_posture, None);

        // Clean shutdown from NormalTrial graduates back to Normal via soak.
        record_clean_shutdown(temp.path(), &trial.sentinel.boot_id).expect("trial clean shutdown");
        let graduated = read_boot_sentinel(temp.path()).expect("sentinel after trial shutdown");
        assert_eq!(graduated.posture, BootPosture::Normal);
        assert!(graduated.clean_exit);

        let next_normal =
            record_boot_start(temp.path(), "0.1.0", false, None).expect("post-graduation boot");
        assert_eq!(next_normal.recommended_posture, BootPosture::Normal);
    }

    #[test]
    fn promote_sentinel_from_unclean_recovery_sentinel_honors_staged_trial() {
        let temp = tempfile::tempdir().expect("tempdir");
        let _ = record_boot_start(temp.path(), "0.1.0", true, None).expect("recovery boot");
        assert_eq!(
            promote_sentinel(temp.path()).expect("promote recovery"),
            Some(BootPosture::NormalTrial)
        );

        // Offline promotion after a crashed recovery boot honors the staged
        // NormalTrial on the next boot while still recording the unclean exit.
        let next = record_boot_start(temp.path(), "0.1.0", false, None).expect("post-crash boot");
        assert_eq!(next.recommended_posture, BootPosture::NormalTrial);
        assert!(next.recorded_unclean_exit.is_some());
        assert_eq!(next.sentinel.pending_posture, None);
    }

    #[test]
    fn quarantine_add_upsert_remove_and_corrupt_resilience() {
        let temp = tempfile::tempdir().expect("tempdir");
        assert!(read_quarantine(temp.path()).entries.is_empty());

        let added = add_quarantine(
            temp.path(),
            QuarantineKind::Plugin,
            "broken-plugin",
            "panicked on boot",
        )
        .expect("add quarantine");
        assert_eq!(added.entries.len(), 1);
        assert_eq!(added.entries[0].kind, QuarantineKind::Plugin);
        assert_eq!(added.entries[0].id, "broken-plugin");
        assert_eq!(added.entries[0].reason, "panicked on boot");

        // Upserting the same (kind, id) updates reason in place without duplicating.
        let updated = add_quarantine(
            temp.path(),
            QuarantineKind::Plugin,
            "broken-plugin",
            "updated reason",
        )
        .expect("upsert quarantine");
        assert_eq!(updated.entries.len(), 1);
        assert_eq!(updated.entries[0].reason, "updated reason");

        // Same id with a different kind is stored separately.
        let second = add_quarantine(temp.path(), QuarantineKind::Pack, "broken-plugin", "pack")
            .expect("add pack quarantine");
        assert_eq!(second.entries.len(), 2);

        let (after_remove, removed) =
            remove_quarantine(temp.path(), QuarantineKind::Plugin, "broken-plugin")
                .expect("remove plugin");
        assert!(removed);
        assert_eq!(after_remove.entries.len(), 1);
        assert_eq!(after_remove.entries[0].kind, QuarantineKind::Pack);

        let (_, removed_again) =
            remove_quarantine(temp.path(), QuarantineKind::Plugin, "broken-plugin")
                .expect("remove missing");
        assert!(!removed_again);

        assert!(matches!(
            add_quarantine(temp.path(), QuarantineKind::Agent, "   ", "blank"),
            Err(BootSentinelError::EmptyQuarantineId)
        ));
        assert!(matches!(
            remove_quarantine(temp.path(), QuarantineKind::Agent, "   "),
            Err(BootSentinelError::EmptyQuarantineId)
        ));

        // Unsupported schema version degrades read to empty list, but refuses mutations.
        fs::write(
            quarantine_path(temp.path()),
            br#"{"schema_version": 999, "entries": []}"#,
        )
        .expect("unsupported quarantine schema");
        assert!(read_quarantine(temp.path()).entries.is_empty());
        assert!(matches!(
            add_quarantine(temp.path(), QuarantineKind::Agent, "a", "r"),
            Err(BootSentinelError::UnsupportedSchemaVersion { found: 999, .. })
        ));
        assert!(matches!(
            remove_quarantine(temp.path(), QuarantineKind::Agent, "a"),
            Err(BootSentinelError::UnsupportedSchemaVersion { found: 999, .. })
        ));

        // Corrupt file degrades read to empty list, but refuses mutations.
        fs::write(quarantine_path(temp.path()), b"{corrupt").expect("corrupt quarantine");
        assert!(read_quarantine(temp.path()).entries.is_empty());
        assert!(matches!(
            add_quarantine(temp.path(), QuarantineKind::Agent, "a", "r"),
            Err(BootSentinelError::Parse { .. })
        ));
        assert!(matches!(
            remove_quarantine(temp.path(), QuarantineKind::Agent, "a"),
            Err(BootSentinelError::Parse { .. })
        ));
    }

    #[test]
    fn recovery_bundle_writes_enriches_with_startup_report_and_caps_at_max() {
        let temp = tempfile::tempdir().expect("tempdir");
        add_quarantine(temp.path(), QuarantineKind::McpServer, "mcp-1", "timeout")
            .expect("quarantine");

        let outcome = record_boot_start(
            temp.path(),
            "0.2.0",
            true,
            Some("store panicked".to_owned()),
        )
        .expect("manual recovery boot");

        let (bundle_path, bundle) = write_recovery_bundle(
            temp.path(),
            &outcome,
            false,
            None,
            Some("store panicked".to_owned()),
        )
        .expect("write initial bundle");
        assert_eq!(bundle.schema_version, RECOVERY_BUNDLE_SCHEMA_VERSION);
        assert_eq!(bundle.posture, outcome.recommended_posture);
        assert!(bundle.fenced_subsystems.iter().any(|s| s == "p2p_sync"));
        assert_eq!(bundle.quarantine.len(), 1);
        assert!(bundle.startup_recovery.is_none());

        // Enrich with structured N7 StartupRecoveryReport once sweeps finish.
        let report = StartupRecoveryReport {
            node_did: "did:key:zTestNode".to_owned(),
            recorded_at: "2026-12-29T16:00:00Z".to_owned(),
            previous_exit: PreviousRunExit::Unclean,
            previous_process_state: None,
            previous_run_unclean: true,
            recovered_any: true,
            recovery_failed: true,
            counts: StartupRecoveryLayerCounts {
                requests_recovered: 2,
                tool_calls_recovered: 1,
                ..Default::default()
            },
            errors: vec![StartupRecoveryLayerError {
                layer: "task_hooks".to_owned(),
                agent_did: None,
                error: "hook cleanup failed".to_owned(),
            }],
            summary: "recovered 3 items with 1 error".to_owned(),
        };
        let enriched = update_recovery_bundle_startup_report(&bundle_path, report.clone())
            .expect("enrich bundle");
        assert_eq!(enriched.startup_recovery, Some(report));

        let (latest_path, latest) =
            read_latest_recovery_bundle(temp.path()).expect("latest bundle");
        assert_eq!(latest_path, bundle_path);
        let meta = latest.metadata(
            latest_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default(),
        );
        assert!(meta.has_startup_recovery);
        assert_eq!(meta.startup_recovery_recovered_total, 3);
        assert_eq!(meta.startup_recovery_errors, 1);

        // Policy with allow_p2p = true omits p2p_sync from fenced subsystems.
        let p2p_allowed =
            fenced_subsystems_for_policy(subsystem_policy(outcome.recommended_posture, true));
        assert!(!p2p_allowed.iter().any(|s| s == "p2p_sync"));
        assert!(p2p_allowed.iter().any(|s| s == "request_claiming"));

        // Writing more than MAX_RECOVERY_BUNDLES prunes the oldest ones and
        // retains the newest MAX_RECOVERY_BUNDLES.
        let mut written_paths = vec![bundle_path.clone()];
        let base_time = Utc::now();
        for idx in 0..(MAX_RECOVERY_BUNDLES + 4) {
            let next_outcome =
                record_boot_start(temp.path(), "0.2.0", true, None).expect("recovery boot");
            let timestamp = base_time + chrono::Duration::milliseconds((idx + 1) as i64);
            let (path, _) =
                write_recovery_bundle_at(temp.path(), &next_outcome, false, None, None, timestamp)
                    .expect("write bundle");
            written_paths.push(path);
        }
        let surviving = list_recovery_bundles(temp.path());
        assert_eq!(surviving.len(), MAX_RECOVERY_BUNDLES);
        let pruned_count = written_paths.len() - MAX_RECOVERY_BUNDLES;
        for old_path in &written_paths[..pruned_count] {
            assert!(
                !old_path.exists(),
                "oldest bundle should have been pruned: {}",
                old_path.display()
            );
        }
        let mut expected_newest = written_paths[pruned_count..].to_vec();
        expected_newest.reverse();
        assert_eq!(surviving, expected_newest);

        // read_latest_recovery_bundle skips a corrupt newest file and returns
        // the newest valid one.
        let corrupt_newest = recovery_dir_path(temp.path()).join(format!(
            "{RECOVERY_BUNDLE_FILE_PREFIX}99999999T999999.999Z-corrupt{RECOVERY_BUNDLE_FILE_SUFFIX}"
        ));
        fs::write(&corrupt_newest, b"{not json").expect("write corrupt bundle");
        assert!(read_recovery_bundle(&corrupt_newest).is_none());
        let (valid_latest_path, _) =
            read_latest_recovery_bundle(temp.path()).expect("falls back to valid bundle");
        assert_eq!(valid_latest_path, expected_newest[0]);
        fs::remove_file(&corrupt_newest).expect("cleanup corrupt bundle");

        // Absent / unsupported-schema bundle reads return None; update errors
        // surface Read and Parse variants.
        let missing = recovery_dir_path(temp.path()).join("bundle-missing.json");
        assert!(read_recovery_bundle(&missing).is_none());
        assert!(matches!(
            update_recovery_bundle_startup_report(
                &missing,
                enriched.startup_recovery.clone().unwrap()
            ),
            Err(BootSentinelError::Read { .. })
        ));
        let bad_json = recovery_dir_path(temp.path()).join("bundle-bad.json");
        fs::write(&bad_json, b"not json").expect("write bad json");
        assert!(matches!(
            update_recovery_bundle_startup_report(
                &bad_json,
                enriched.startup_recovery.clone().unwrap()
            ),
            Err(BootSentinelError::Parse { .. })
        ));
        fs::remove_file(&bad_json).expect("cleanup bad json");

        // RecoveryBundle::from_home respects persisted allow_p2p_in_recovery.
        let p2p_home = tempfile::tempdir().expect("p2p tempdir");
        let _ = record_boot_start_with_p2p(p2p_home.path(), "0.2.0", true, true, None)
            .expect("recovery boot with p2p");
        let snapshot = RecoveryBundle::from_home(p2p_home.path(), "0.0.0", None);
        assert!(snapshot.posture.is_recovery());
        assert!(!snapshot.fenced_subsystems.iter().any(|s| s == "p2p_sync"));
        assert!(snapshot
            .fenced_subsystems
            .iter()
            .any(|s| s == "request_claiming"));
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
        let snapshot = RecoveryBundle::from_home(temp.path(), "0.1.0", None);
        assert_eq!(snapshot.last_error_excerpt.as_deref(), Some("crash #14"));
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
    fn corrupt_sentinel_and_history_fail_closed_into_recovery() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(boot_sentinel_path(temp.path()), b"{not valid json").expect("corrupt sentinel");
        fs::create_dir_all(temp.path().join(RECOVERY_DIR_NAME)).expect("recovery dir");
        fs::write(crash_history_path(temp.path()), b"truncated").expect("corrupt history");

        assert!(matches!(
            promote_sentinel(temp.path()),
            Err(BootSentinelError::Parse { .. })
        ));

        let outcome = record_boot_start(temp.path(), "0.1.0", false, None)
            .expect("boot fails closed into recovery");
        assert_eq!(
            outcome.recommended_posture,
            BootPosture::Recovery {
                cause: RecoveryCause::CrashLoop,
            }
        );
        assert!(outcome.recorded_unclean_exit.is_none());
        assert_eq!(outcome.history.unclean_streak, CRASH_LOOP_RESTARTS);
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

    #[test]
    fn promote_sentinel_archives_corrupt_crash_history_so_trial_can_start() {
        let temp = tempfile::tempdir().expect("tempdir");
        let boot = record_boot_start(temp.path(), "0.1.0", true, None).expect("recovery boot");
        record_clean_shutdown(temp.path(), &boot.sentinel.boot_id).expect("clean shutdown");
        fs::write(crash_history_path(temp.path()), "{corrupt-json").expect("corrupt history");

        assert_eq!(
            promote_sentinel(temp.path()).expect("promote with corrupt history"),
            Some(BootPosture::NormalTrial)
        );
        let archived: Vec<_> = fs::read_dir(recovery_dir_path(temp.path()))
            .expect("read recovery dir")
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(&format!("{CRASH_HISTORY_FILE_NAME}.corrupt."))
            })
            .collect();
        assert_eq!(archived.len(), 1, "expected corrupt crash history archive");

        let next = record_boot_start(temp.path(), "0.1.0", false, None).expect("trial boot");
        assert_eq!(next.recommended_posture, BootPosture::NormalTrial);
    }

    #[test]
    fn clean_shutdown_without_soak_keeps_normal_trial_posture() {
        let temp = tempfile::tempdir().expect("tempdir");
        let recovery = record_boot_start(temp.path(), "0.1.0", true, None).expect("recovery boot");
        promote_sentinel(temp.path()).expect("promote");
        record_clean_shutdown(temp.path(), &recovery.sentinel.boot_id).expect("clean shutdown");

        let trial = record_boot_start(temp.path(), "0.1.0", false, None).expect("trial boot");
        assert_eq!(trial.recommended_posture, BootPosture::NormalTrial);
        record_clean_shutdown_with_soak(temp.path(), &trial.sentinel.boot_id, false)
            .expect("shutdown before soak");
        assert_eq!(
            read_boot_sentinel(temp.path()).expect("sentinel").posture,
            BootPosture::NormalTrial
        );

        let retry = record_boot_start(temp.path(), "0.1.0", false, None).expect("retry trial");
        assert_eq!(retry.recommended_posture, BootPosture::NormalTrial);
    }

    #[test]
    fn scrub_error_excerpt_redacts_credentials_and_caps_length() {
        let raw = format!(
            "connect {} Authorization: Bearer eyJsecret api_key=mySecretKey tok sk-proj-abc123",
            concat!("ht", "tps://alice:s3cr3tPass@localhost/v1")
        );
        let scrubbed = scrub_error_excerpt(&raw);
        assert!(
            !scrubbed.contains("s3cr3tPass"),
            "url password leaked: {scrubbed}"
        );
        assert!(
            !scrubbed.contains("eyJsecret"),
            "bearer token leaked: {scrubbed}"
        );
        assert!(
            !scrubbed.contains("mySecretKey"),
            "api_key leaked: {scrubbed}"
        );
        assert!(
            !scrubbed.contains("sk-proj-abc123"),
            "prefixed token leaked: {scrubbed}"
        );
        assert!(
            scrubbed.contains("[REDACTED]"),
            "missing redaction marker: {scrubbed}"
        );

        let long = "x".repeat(MAX_ERROR_EXCERPT_CHARS + 50);
        let capped = scrub_error_excerpt(&long);
        assert_eq!(capped.chars().count(), MAX_ERROR_EXCERPT_CHARS);
        assert!(capped.ends_with("..."));
    }

    #[test]
    fn update_recovery_bundle_rejects_unsupported_schema_version() {
        let temp = tempfile::tempdir().expect("tempdir");
        let outcome = record_boot_start(temp.path(), "0.1.0", true, None).expect("recovery boot");
        let (bundle_path, mut bundle) =
            write_recovery_bundle(temp.path(), &outcome, false, None, None).expect("write bundle");
        bundle.schema_version = RECOVERY_BUNDLE_SCHEMA_VERSION + 9;
        fs::write(&bundle_path, serde_json::to_vec(&bundle).unwrap()).expect("overwrite schema");

        let report = StartupRecoveryReport {
            node_did: "did:key:zTestNode".to_owned(),
            recorded_at: "2026-12-29T16:00:00Z".to_owned(),
            previous_exit: PreviousRunExit::Unclean,
            previous_process_state: None,
            previous_run_unclean: true,
            recovered_any: false,
            recovery_failed: false,
            counts: StartupRecoveryLayerCounts::default(),
            errors: Vec::new(),
            summary: "clean".to_owned(),
        };
        let err = update_recovery_bundle_startup_report(&bundle_path, report)
            .expect_err("unsupported schema must fail");
        assert!(matches!(
            err,
            BootSentinelError::UnsupportedSchemaVersion {
                found,
                expected,
                ..
            } if found == RECOVERY_BUNDLE_SCHEMA_VERSION + 9
                && expected == RECOVERY_BUNDLE_SCHEMA_VERSION
        ));
    }

    #[cfg(unix)]
    #[test]
    fn recovery_directory_and_files_use_owner_only_permissions() {
        let temp = tempfile::tempdir().expect("tempdir");
        let outcome = record_boot_start(temp.path(), "0.1.0", true, None).expect("recovery boot");
        let (bundle_path, _) =
            write_recovery_bundle(temp.path(), &outcome, false, None, None).expect("write bundle");

        let dir_mode = fs::metadata(recovery_dir_path(temp.path()))
            .expect("recovery dir metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);

        for file_path in [
            boot_sentinel_path(temp.path()),
            bundle_path,
            recovery_dir_path(temp.path()).join(RECOVERY_STATE_LOCK_FILE_NAME),
        ] {
            let mode = fs::metadata(&file_path)
                .expect("file metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "expected 0600 for {}", file_path.display());
        }
    }
}
