use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::node_readiness::NodeReadinessProcessState;

/// Status response field carrying the latest durable startup recovery report.
pub const STARTUP_RECOVERY_STATUS_FIELD: &str = "startup_recovery";

/// Durable filename under a node home directory storing the latest startup
/// recovery report.
pub const STARTUP_RECOVERY_REPORT_FILE: &str = "startup-recovery.json";

/// Lean `Recovery.CrashAwareness.PreviousRunExit`: classification of how the
/// previous runtime process exited, observed from the prior persisted
/// `NodeReadiness` row before startup overwrites it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviousRunExit {
    FirstStart,
    CleanShutdown,
    Unclean,
    Unknown,
}

impl PreviousRunExit {
    /// Lean `Recovery.CrashAwareness.classifyPreviousExit`.
    pub const fn from_prior_process_state(state: Option<NodeReadinessProcessState>) -> Self {
        match state {
            None => Self::FirstStart,
            Some(NodeReadinessProcessState::Shutdown) => Self::CleanShutdown,
            Some(
                NodeReadinessProcessState::Uninitialized
                | NodeReadinessProcessState::Recovering
                | NodeReadinessProcessState::Ready
                | NodeReadinessProcessState::ShuttingDown,
            ) => Self::Unclean,
        }
    }

    /// Lean `Recovery.CrashAwareness.previousRunUnclean`.
    pub const fn is_unclean(self) -> bool {
        matches!(self, Self::Unclean)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FirstStart => "first_start",
            Self::CleanShutdown => "clean_shutdown",
            Self::Unclean => "unclean",
            Self::Unknown => "unknown",
        }
    }
}

/// Prior-run readiness observation captured before startup overwrites
/// `NodeReadiness`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PriorRunObservation {
    pub exit: PreviousRunExit,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_state: Option<NodeReadinessProcessState>,
}

impl PriorRunObservation {
    pub const fn first_start() -> Self {
        Self {
            exit: PreviousRunExit::FirstStart,
            process_state: None,
        }
    }

    pub const fn unknown() -> Self {
        Self {
            exit: PreviousRunExit::Unknown,
            process_state: None,
        }
    }

    pub const fn from_prior_process_state(state: Option<NodeReadinessProcessState>) -> Self {
        Self {
            exit: PreviousRunExit::from_prior_process_state(state),
            process_state: state,
        }
    }
}

/// Counts of stuck items repaired across the four core recovery layers.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartupRecoveryLayerCounts {
    pub tool_calls_recovered: usize,
    pub requests_recovered: usize,
    pub background_wakes_redriven: usize,
    pub responses_recovered: usize,
    pub inference_calls_recovered: usize,
    pub task_hooks_recovered: usize,
}

impl StartupRecoveryLayerCounts {
    pub const fn total_recovered(&self) -> usize {
        self.tool_calls_recovered
            + self.requests_recovered
            + self.background_wakes_redriven
            + self.responses_recovered
            + self.inference_calls_recovered
            + self.task_hooks_recovered
    }
}

/// Failure recorded by a core or per-agent startup recovery sweep.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartupRecoveryLayerError {
    pub layer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_did: Option<String>,
    pub error: String,
}

/// Structured startup recovery report persisted on every startup and surfaced
/// to operators and the XO when noteworthy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartupRecoveryReport {
    pub node_did: String,
    pub recorded_at: String,
    pub previous_exit: PreviousRunExit,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_process_state: Option<NodeReadinessProcessState>,
    pub previous_run_unclean: bool,
    pub recovered_any: bool,
    pub recovery_failed: bool,
    pub notice_emitted: bool,
    pub counts: StartupRecoveryLayerCounts,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<StartupRecoveryLayerError>,
    pub summary: String,
}

impl StartupRecoveryReport {
    /// Lean `Recovery.CrashAwareness.decideStartupRecovery.emitNotice`:
    /// emit an operator/XO notice iff the prior run ended uncleanly, recovery
    /// repaired stuck work, or a recovery pass failed.
    pub const fn should_notify(&self) -> bool {
        self.previous_run_unclean || self.recovered_any || self.recovery_failed
    }

    /// Whether startup recovery repaired work a predecessor left or failed to
    /// inspect a recovery layer.
    pub const fn stuck_or_failed(&self) -> bool {
        self.recovered_any || self.recovery_failed
    }

    /// Concise single-line summary for operator status and XO notices.
    pub fn format_summary(
        previous_exit: PreviousRunExit,
        previous_process_state: Option<NodeReadinessProcessState>,
        counts: &StartupRecoveryLayerCounts,
        errors: &[StartupRecoveryLayerError],
    ) -> String {
        let exit_phrase = match previous_exit {
            PreviousRunExit::FirstStart => "First start".to_owned(),
            PreviousRunExit::CleanShutdown => "Previous run shut down cleanly".to_owned(),
            PreviousRunExit::Unclean => match previous_process_state {
                Some(state) => format!("Previous run ended uncleanly (state: {})", state.as_str()),
                None => "Previous run ended uncleanly".to_owned(),
            },
            PreviousRunExit::Unknown => "Previous run exit state was unknown".to_owned(),
        };

        let mut parts = Vec::new();
        if counts.requests_recovered > 0 {
            parts.push(plural(counts.requests_recovered, "request", "requests"));
        }
        if counts.background_wakes_redriven > 0 {
            parts.push(plural(
                counts.background_wakes_redriven,
                "background wake",
                "background wakes",
            ));
        }
        if counts.responses_recovered > 0 {
            parts.push(plural(counts.responses_recovered, "response", "responses"));
        }
        if counts.tool_calls_recovered > 0 {
            parts.push(plural(
                counts.tool_calls_recovered,
                "tool call",
                "tool calls",
            ));
        }
        if counts.inference_calls_recovered > 0 {
            parts.push(plural(
                counts.inference_calls_recovered,
                "inference call",
                "inference calls",
            ));
        }
        if counts.task_hooks_recovered > 0 {
            parts.push(plural(
                counts.task_hooks_recovered,
                "task hook",
                "task hooks",
            ));
        }

        let recovery_phrase = if parts.is_empty() {
            "startup recovery found no stuck work".to_owned()
        } else {
            format!("startup recovery repaired {}", parts.join(", "))
        };

        if errors.is_empty() {
            format!("{exit_phrase}; {recovery_phrase}.")
        } else {
            format!(
                "{exit_phrase}; {recovery_phrase}; {} encountered errors.",
                plural(errors.len(), "recovery pass", "recovery passes")
            )
        }
    }
}

fn plural(count: usize, singular: &str, plural: &str) -> String {
    if count == 1 {
        format!("{count} {singular}")
    } else {
        format!("{count} {plural}")
    }
}

pub fn startup_recovery_report_path(home_dir: &Path) -> PathBuf {
    home_dir.join(STARTUP_RECOVERY_REPORT_FILE)
}

/// Atomically persist the latest startup recovery report under `home_dir`.
pub fn write_startup_recovery_report(
    home_dir: &Path,
    report: &StartupRecoveryReport,
) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(home_dir)?;
    let path = startup_recovery_report_path(home_dir);
    let tmp = home_dir.join(format!(
        ".{STARTUP_RECOVERY_REPORT_FILE}.{}.tmp",
        std::process::id()
    ));
    let payload = serde_json::to_vec_pretty(report)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    std::fs::write(&tmp, payload)?;
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}

/// Read the latest persisted startup recovery report under `home_dir`, if any.
pub fn read_startup_recovery_report(
    home_dir: &Path,
) -> std::io::Result<Option<StartupRecoveryReport>> {
    let path = startup_recovery_report_path(home_dir);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let report = serde_json::from_slice(&bytes)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    Ok(Some(report))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, Copy, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum LeanPriorProcessState {
        Uninitialized,
        Recovering,
        Ready,
        ShuttingDown,
        Shutdown,
    }

    impl LeanPriorProcessState {
        const fn into_process_state(self) -> NodeReadinessProcessState {
            match self {
                Self::Uninitialized => NodeReadinessProcessState::Uninitialized,
                Self::Recovering => NodeReadinessProcessState::Recovering,
                Self::Ready => NodeReadinessProcessState::Ready,
                Self::ShuttingDown => NodeReadinessProcessState::ShuttingDown,
                Self::Shutdown => NodeReadinessProcessState::Shutdown,
            }
        }
    }

    #[test]
    fn previous_run_exit_matches_lean_crash_awareness() {
        use gents_lean_vocab::families::recovery_crash_awareness_classify_previous_exit_cases::{
            self as family, PriorExitInput,
        };
        family::replay(|case: &PriorExitInput<LeanPriorProcessState>| {
            let exit = PreviousRunExit::from_prior_process_state(
                case.prior_state
                    .map(LeanPriorProcessState::into_process_state),
            );
            assert_eq!(exit.is_unclean(), matches!(exit, PreviousRunExit::Unclean));
            exit
        });
    }

    #[test]
    fn should_notify_matches_lean_crash_awareness() {
        use gents_lean_vocab::families::recovery_crash_awareness_decide_startup_recovery_case::{
            self as family, Input, StartupRecoveryDecision,
        };
        family::replay(|case: &Input<PreviousRunExit>| {
            let report = StartupRecoveryReport {
                node_did: "did:key:node".to_owned(),
                recorded_at: "2026-12-20T00:00:00Z".to_owned(),
                previous_exit: case.previous_exit,
                previous_process_state: None,
                previous_run_unclean: case.previous_exit.is_unclean(),
                recovered_any: case.recovered_any,
                recovery_failed: case.recovery_failed,
                notice_emitted: false,
                counts: StartupRecoveryLayerCounts::default(),
                errors: Vec::new(),
                summary: String::new(),
            };
            StartupRecoveryDecision {
                persist_report: true,
                emit_notice: report.should_notify(),
            }
        });
    }

    #[test]
    fn report_round_trips_atomically_on_disk() {
        let dir = std::env::temp_dir().join(format!(
            "gents-startup-recovery-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(read_startup_recovery_report(&dir).unwrap(), None);

        let counts = StartupRecoveryLayerCounts {
            requests_recovered: 2,
            tool_calls_recovered: 1,
            ..Default::default()
        };
        let summary = StartupRecoveryReport::format_summary(
            PreviousRunExit::Unclean,
            Some(NodeReadinessProcessState::Ready),
            &counts,
            &[],
        );
        assert_eq!(
            summary,
            "Previous run ended uncleanly (state: ready); startup recovery repaired 2 requests, 1 tool call."
        );

        let report = StartupRecoveryReport {
            node_did: "did:key:node".to_owned(),
            recorded_at: "2026-12-20T00:00:00Z".to_owned(),
            previous_exit: PreviousRunExit::Unclean,
            previous_process_state: Some(NodeReadinessProcessState::Ready),
            previous_run_unclean: true,
            recovered_any: true,
            recovery_failed: false,
            notice_emitted: true,
            counts,
            errors: Vec::new(),
            summary,
        };
        write_startup_recovery_report(&dir, &report).unwrap();
        let loaded = read_startup_recovery_report(&dir).unwrap().unwrap();
        assert_eq!(loaded, report);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
