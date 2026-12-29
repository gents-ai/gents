//! Lean-owned lifecycle decisions for pack-owned native services (`PluginService`).

use serde::{Deserialize, Serialize};

/// Lean: `ToolPolicy.PluginServiceLifecycle.RuntimePhase`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimePhase {
    Active,
    ShuttingDown,
}

/// Lean: `ToolPolicy.PluginServiceLifecycle.CachedEntry`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CachedEntry {
    Absent,
    Live,
    Exited,
}

/// Lean: `ToolPolicy.PluginServiceLifecycle.PrepareAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrepareAction {
    RejectShuttingDown,
    Reuse,
    ReportExited,
    Start,
    RejectCapacity,
}

/// Lean: `ToolPolicy.PluginServiceLifecycle.InstalledState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstalledState {
    Missing,
    Unauthorized,
    Changed,
    Current,
}

/// Lean: `ToolPolicy.PluginServiceLifecycle.ReconcileAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReconcileAction {
    Keep,
    Retire,
}

/// Lean: `ToolPolicy.PluginServiceLifecycle.PublishAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublishAction {
    Publish,
    DiscardAndTerminate,
}

/// Lean: `ToolPolicy.PluginServiceLifecycle.StateDirDisposition`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateDirDisposition {
    Remove,
    RetainForDiagnostics,
}

/// Lean: `ToolPolicy.PluginServiceLifecycle.StaleRunDirAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StaleRunDirAction {
    SkipLocked,
    SkipUnsafeProcess,
    TerminateProcessAndRemove,
    RemoveOnly,
}

/// Lean: `ToolPolicy.PluginServiceLifecycle.diagnosticRunDirLimit`.
pub const DIAGNOSTIC_RUN_DIR_LIMIT: usize = 4;

/// Lean: `ToolPolicy.PluginServiceLifecycle.prepareDecision`.
pub fn prepare_decision(
    phase: RuntimePhase,
    cached: CachedEntry,
    spec_matches: bool,
    has_capacity: bool,
) -> PrepareAction {
    match phase {
        RuntimePhase::ShuttingDown => PrepareAction::RejectShuttingDown,
        RuntimePhase::Active => match (cached, spec_matches) {
            (CachedEntry::Live, true) => PrepareAction::Reuse,
            (CachedEntry::Exited, true) => PrepareAction::ReportExited,
            _ if has_capacity => PrepareAction::Start,
            _ => PrepareAction::RejectCapacity,
        },
    }
}

/// Lean: `ToolPolicy.PluginServiceLifecycle.reconcileDecision`.
pub fn reconcile_decision(phase: RuntimePhase, installed: InstalledState) -> ReconcileAction {
    match (phase, installed) {
        (RuntimePhase::ShuttingDown, _) => ReconcileAction::Retire,
        (RuntimePhase::Active, InstalledState::Current) => ReconcileAction::Keep,
        (
            RuntimePhase::Active,
            InstalledState::Missing | InstalledState::Unauthorized | InstalledState::Changed,
        ) => ReconcileAction::Retire,
    }
}

/// Lean: `ToolPolicy.PluginServiceLifecycle.publishDecision`.
pub fn publish_decision(phase: RuntimePhase, reservation_valid: bool) -> PublishAction {
    if phase == RuntimePhase::Active && reservation_valid {
        PublishAction::Publish
    } else {
        PublishAction::DiscardAndTerminate
    }
}

/// Lean: `ToolPolicy.PluginServiceLifecycle.stateDirDisposition`.
pub fn state_dir_disposition(clean_retirement: bool) -> StateDirDisposition {
    if clean_retirement {
        StateDirDisposition::Remove
    } else {
        StateDirDisposition::RetainForDiagnostics
    }
}

/// Lean: `ToolPolicy.PluginServiceLifecycle.staleRunDirAction`.
pub fn stale_run_dir_action(
    lock_acquired: bool,
    has_recorded_process: bool,
    process_matches_identity: bool,
    safe_own_group: bool,
) -> StaleRunDirAction {
    if !lock_acquired {
        StaleRunDirAction::SkipLocked
    } else if has_recorded_process && process_matches_identity {
        if safe_own_group {
            StaleRunDirAction::TerminateProcessAndRemove
        } else {
            StaleRunDirAction::SkipUnsafeProcess
        }
    } else {
        StaleRunDirAction::RemoveOnly
    }
}

/// Lean: `ToolPolicy.PluginServiceLifecycle.retainedDiagnosticRunDirs`.
pub fn retained_diagnostic_run_dirs<T>(newest_first: &[T]) -> &[T] {
    &newest_first[..newest_first.len().min(DIAGNOSTIC_RUN_DIR_LIMIT)]
}

#[cfg(test)]
mod conformance {
    use super::*;

    #[test]
    fn prepare_decision_conforms_to_lean() {
        gents_lean_vocab::families::tool_policy_plugin_service_lifecycle_prepare_decision::replay::<
            CachedEntry,
            PrepareAction,
            RuntimePhase,
        >(|i| prepare_decision(i.phase, i.cached, i.spec_matches, i.has_capacity));
    }

    #[test]
    fn reconcile_decision_conforms_to_lean() {
        gents_lean_vocab::families::tool_policy_plugin_service_lifecycle_reconcile_decision::replay::<
            InstalledState,
            ReconcileAction,
            RuntimePhase,
        >(|i| reconcile_decision(i.phase, i.installed));
    }

    #[test]
    fn publish_decision_conforms_to_lean() {
        gents_lean_vocab::families::tool_policy_plugin_service_lifecycle_publish_decision::replay::<
            PublishAction,
            RuntimePhase,
        >(|i| publish_decision(i.phase, i.reservation_valid));
    }

    #[test]
    fn state_dir_disposition_conforms_to_lean() {
        gents_lean_vocab::families::tool_policy_plugin_service_lifecycle_state_dir_disposition::replay::<
            StateDirDisposition,
        >(|i| state_dir_disposition(i.clean_retirement));
    }

    #[test]
    fn stale_run_dir_action_conforms_to_lean() {
        gents_lean_vocab::families::tool_policy_plugin_service_lifecycle_stale_run_dir_action::replay::<
            StaleRunDirAction,
        >(|i| {
            stale_run_dir_action(
                i.lock_acquired,
                i.has_recorded_process,
                i.process_matches_identity,
                i.safe_own_group,
            )
        });
    }

    #[test]
    fn retained_diagnostic_run_dirs_conforms_to_lean() {
        gents_lean_vocab::families::tool_policy_plugin_service_lifecycle_retained_diagnostic_run_dirs_cases::replay(|i| {
            retained_diagnostic_run_dirs(&i.newest_first).to_vec()
        });
    }
}
