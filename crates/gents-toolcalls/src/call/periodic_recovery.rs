use anyhow::Result;
use defra_node::Node as EmbeddedNode;

use crate::call::lifecycle::{
    BackgroundCompletionSideEffectReport, OrphanedBackgroundToolReport, TerminalParentToolReport,
    ToolCallLifecycle,
};
use gents_inference::admission::{InferenceCall, InferenceCallRecoveryReport};
use gents_loop::tool::BoxFuture;
use gents_session::request::lifecycle::{RequestLifecycle, TerminalRepairReport};

const REQUEST_TERMINAL_REPAIR_SWEEP_IDS: &[&str] = &["request_lifecycle_recover_all_requests"];
const TERMINAL_PARENT_TOOL_SWEEP_IDS: &[&str] =
    &["tool_call_lifecycle_reconcile_terminal_parent_owned_tools"];
const ORPHANED_BACKGROUND_TOOL_SWEEP_IDS: &[&str] =
    &["tool_call_lifecycle_reconcile_orphaned_background_tools"];
const BACKGROUND_COMPLETION_SIDE_EFFECT_SWEEP_IDS: &[&str] =
    &["tool_call_lifecycle_reconcile_background_completion_side_effects"];
const INFERENCE_CALL_SWEEP_IDS: &[&str] = &["inference_call_recover_all_stale_calls"];
const SESSION_MESSAGE_SWEEP_IDS: &[&str] = &["tool_call_lifecycle_recover_session_message_rows"];
const PLUGIN_JOB_SWEEP_IDS: &[&str] = &["tool_call_lifecycle_recover_plugin_job_rows"];
const TASK_HOOK_SWEEP_IDS: &[&str] = &["task_hook_recover_interrupted_cleanup"];
const OWED_DELIVERY_SWEEP_IDS: &[&str] = &["lifecycle_hook_redrive_owed_deliveries"];

pub const SLOW_SWEEP_WARN_THRESHOLD: std::time::Duration = std::time::Duration::from_secs(10);
const SLOW_SWEEP_INFLIGHT_LOG_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

/// Scheduling lane for periodic recovery sweeps (Lean `Recovery.PeriodicRecoveryLane`).
/// Expired-request lease repair runs in its own isolated lane so a slow sibling
/// sweep cannot starve closing expired requests or acknowledging pending interrupts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeriodicRecoveryLane {
    RequestLease,
    SiblingSweeps,
}

impl PeriodicRecoveryLane {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RequestLease => "request_lease",
            Self::SiblingSweeps => "sibling_sweeps",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeriodicRecoverySweepMetadata {
    pub sweep_ids: &'static [&'static str],
    pub rust_function: &'static str,
    pub lane: PeriodicRecoveryLane,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PeriodicRecoverySweepOutcome {
    RequestTerminalRepair(TerminalRepairReport),
    TerminalParentTools(TerminalParentToolReport),
    OrphanedBackgroundTools(OrphanedBackgroundToolReport),
    BackgroundCompletionSideEffects(BackgroundCompletionSideEffectReport),
    InferenceCalls(InferenceCallRecoveryReport),
    SessionMessageRows(usize),
    TaskHookRecords(usize),
    OwedDeliveries(gents_session::request::hooks::owed::OwedSweepReport),
}

impl PeriodicRecoverySweepOutcome {
    pub fn is_noop(&self) -> bool {
        match self {
            Self::RequestTerminalRepair(report) => report.is_noop(),
            Self::TerminalParentTools(report) => report.is_noop(),
            Self::OrphanedBackgroundTools(report) => report.is_noop(),
            Self::BackgroundCompletionSideEffects(report) => report.is_noop(),
            Self::InferenceCalls(report) => report.calls_recovered == 0,
            Self::SessionMessageRows(settled) => *settled == 0,
            Self::TaskHookRecords(started) => *started == 0,
            Self::OwedDeliveries(report) => report.is_noop(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct PeriodicRecoverySweepRun {
    pub metadata: PeriodicRecoverySweepMetadata,
    pub outcome: PeriodicRecoverySweepOutcome,
}

impl PeriodicRecoverySweepRun {
    pub fn is_noop(&self) -> bool {
        self.outcome.is_noop()
    }
}

type PeriodicRecoverySweepFn = for<'a> fn(
    &'a std::sync::Arc<EmbeddedNode>,
    &'a str,
    &'a [std::sync::Arc<dyn gents_store::identity::NodeIdentity>],
    &'a crate::call::hook::background_executions::BackgroundExecutionRegistry,
    &'a dyn gents_session::session::message::SessionMessageGoals,
    Option<&'a crate::call::lifecycle::RunningToolCallSnapshot>,
) -> BoxFuture<'a, Result<PeriodicRecoverySweepOutcome>>;

struct PeriodicRecoverySweepExecutor {
    metadata_index: usize,
    run: PeriodicRecoverySweepFn,
}

const PERIODIC_RECOVERY_SWEEP_METADATA: &[PeriodicRecoverySweepMetadata] = &[
    PeriodicRecoverySweepMetadata {
        sweep_ids: REQUEST_TERMINAL_REPAIR_SWEEP_IDS,
        rust_function: "RequestLifecycle::repair_terminal_requests",
        lane: PeriodicRecoveryLane::RequestLease,
    },
    PeriodicRecoverySweepMetadata {
        sweep_ids: TERMINAL_PARENT_TOOL_SWEEP_IDS,
        rust_function: "ToolCallLifecycle::reconcile_terminal_parent_owned_tools",
        lane: PeriodicRecoveryLane::SiblingSweeps,
    },
    PeriodicRecoverySweepMetadata {
        sweep_ids: ORPHANED_BACKGROUND_TOOL_SWEEP_IDS,
        rust_function: "ToolCallLifecycle::reconcile_orphaned_background_tools",
        lane: PeriodicRecoveryLane::SiblingSweeps,
    },
    PeriodicRecoverySweepMetadata {
        sweep_ids: BACKGROUND_COMPLETION_SIDE_EFFECT_SWEEP_IDS,
        rust_function: "ToolCallLifecycle::reconcile_background_completion_side_effects",
        lane: PeriodicRecoveryLane::SiblingSweeps,
    },
    // Parent-gated recovery must observe terminal parents from earlier sweeps,
    // including requests whose execution leases were still live at startup.
    PeriodicRecoverySweepMetadata {
        sweep_ids: INFERENCE_CALL_SWEEP_IDS,
        rust_function: "InferenceCall::recover_all",
        lane: PeriodicRecoveryLane::SiblingSweeps,
    },
    PeriodicRecoverySweepMetadata {
        sweep_ids: SESSION_MESSAGE_SWEEP_IDS,
        rust_function: "background_completion::settle_running_session_message_rows",
        lane: PeriodicRecoveryLane::SiblingSweeps,
    },
    PeriodicRecoverySweepMetadata {
        sweep_ids: TASK_HOOK_SWEEP_IDS,
        rust_function: "task_hooks::recover_task_hook_records",
        lane: PeriodicRecoveryLane::SiblingSweeps,
    },
    // Run by the completion observer, which holds the runtime's job driver;
    // it has no executor in this registry.
    PeriodicRecoverySweepMetadata {
        sweep_ids: PLUGIN_JOB_SWEEP_IDS,
        rust_function: "plugin_job::recovery::redrive_running_jobs",
        lane: PeriodicRecoveryLane::SiblingSweeps,
    },
    PeriodicRecoverySweepMetadata {
        sweep_ids: OWED_DELIVERY_SWEEP_IDS,
        rust_function: "hooks::owed::redrive_pending",
        lane: PeriodicRecoveryLane::SiblingSweeps,
    },
];

const PERIODIC_RECOVERY_SWEEP_EXECUTORS: &[PeriodicRecoverySweepExecutor] = &[
    PeriodicRecoverySweepExecutor {
        metadata_index: 0,
        run: repair_terminal_requests,
    },
    PeriodicRecoverySweepExecutor {
        metadata_index: 1,
        run: reconcile_terminal_parent_owned_tools,
    },
    PeriodicRecoverySweepExecutor {
        metadata_index: 2,
        run: reconcile_orphaned_background_tools,
    },
    PeriodicRecoverySweepExecutor {
        metadata_index: 3,
        run: reconcile_background_completion_side_effects,
    },
    PeriodicRecoverySweepExecutor {
        metadata_index: 4,
        run: recover_inference_calls,
    },
    PeriodicRecoverySweepExecutor {
        metadata_index: 5,
        run: settle_session_message_rows,
    },
    PeriodicRecoverySweepExecutor {
        metadata_index: 6,
        run: recover_task_hook_records,
    },
    PeriodicRecoverySweepExecutor {
        metadata_index: 8,
        run: redrive_owed_deliveries,
    },
];

pub fn periodic_recovery_sweep_metadata() -> &'static [PeriodicRecoverySweepMetadata] {
    PERIODIC_RECOVERY_SWEEP_METADATA
}

/// Runs one named recovery sweep while logging a warning both if the sweep
/// stays in flight past the watchdog interval and if its total duration
/// reaches [`SLOW_SWEEP_WARN_THRESHOLD`].
pub async fn observe_named_recovery_sweep<T, F>(
    sweep_name: &'static str,
    sweep_ids: &'static [&'static str],
    future: F,
) -> (T, std::time::Duration)
where
    F: std::future::Future<Output = T>,
{
    observe_named_recovery_sweep_with_thresholds(
        sweep_name,
        sweep_ids,
        SLOW_SWEEP_WARN_THRESHOLD,
        SLOW_SWEEP_INFLIGHT_LOG_INTERVAL,
        future,
    )
    .await
}

async fn observe_named_recovery_sweep_with_thresholds<T, F>(
    sweep_name: &'static str,
    sweep_ids: &'static [&'static str],
    warn_threshold: std::time::Duration,
    inflight_interval: std::time::Duration,
    future: F,
) -> (T, std::time::Duration)
where
    F: std::future::Future<Output = T>,
{
    let started = std::time::Instant::now();
    let mut future = std::pin::pin!(future);
    let mut watchdog = nuclei::time::interval(inflight_interval);
    watchdog.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Delay);
    watchdog.tick().await;
    let value = loop {
        nuclei::select! {
            biased;
            value = &mut future => break value,
            _ = watchdog.tick() => {
                tracing::warn!(
                    sweep_ids = ?sweep_ids,
                    rust_function = sweep_name,
                    elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    "periodic recovery sweep is still running; holding sweep pass"
                );
            }
        }
    };
    let elapsed = started.elapsed();
    if elapsed >= warn_threshold {
        tracing::warn!(
            sweep_ids = ?sweep_ids,
            rust_function = sweep_name,
            elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
            "periodic recovery sweep took unusually long"
        );
    }
    (value, elapsed)
}

pub async fn run_request_lease_recovery_sweep_with_identities(
    node: &std::sync::Arc<EmbeddedNode>,
    node_did: &str,
    identities: &[std::sync::Arc<dyn gents_store::identity::NodeIdentity>],
) -> Option<PeriodicRecoverySweepRun> {
    let empty_executions =
        crate::call::hook::background_executions::BackgroundExecutionRegistry::default();
    let no_goals = gents_session::session::message::NoSessionMessageGoals;
    run_periodic_recovery_lane_with_identities(
        node,
        node_did,
        identities,
        &empty_executions,
        &no_goals,
        PeriodicRecoveryLane::RequestLease,
    )
    .await
    .into_iter()
    .next()
}

pub async fn run_periodic_sibling_recovery_sweeps_with_identities(
    node: &std::sync::Arc<EmbeddedNode>,
    node_did: &str,
    identities: &[std::sync::Arc<dyn gents_store::identity::NodeIdentity>],
    background_executions: &crate::call::hook::background_executions::BackgroundExecutionRegistry,
    goals: &dyn gents_session::session::message::SessionMessageGoals,
) -> Vec<PeriodicRecoverySweepRun> {
    run_periodic_recovery_lane_with_identities(
        node,
        node_did,
        identities,
        background_executions,
        goals,
        PeriodicRecoveryLane::SiblingSweeps,
    )
    .await
}

async fn run_periodic_recovery_lane_with_identities(
    node: &std::sync::Arc<EmbeddedNode>,
    node_did: &str,
    identities: &[std::sync::Arc<dyn gents_store::identity::NodeIdentity>],
    background_executions: &crate::call::hook::background_executions::BackgroundExecutionRegistry,
    goals: &dyn gents_session::session::message::SessionMessageGoals,
    lane: PeriodicRecoveryLane,
) -> Vec<PeriodicRecoverySweepRun> {
    let pass_started = std::time::Instant::now();
    let mut slowest_sweep: Option<(&'static str, std::time::Duration)> = None;
    let mut runs = Vec::with_capacity(PERIODIC_RECOVERY_SWEEP_EXECUTORS.len());
    let mut running_tools_snapshot: Option<crate::call::lifecycle::RunningToolCallSnapshot> = None;
    for executor in PERIODIC_RECOVERY_SWEEP_EXECUTORS {
        let metadata = PERIODIC_RECOVERY_SWEEP_METADATA[executor.metadata_index];
        if metadata.lane != lane {
            continue;
        }
        if executor.metadata_index == 1 && running_tools_snapshot.is_none() {
            let (snapshot_result, snapshot_elapsed) = observe_named_recovery_sweep(
                "ToolCallLifecycle::load_running_tool_call_snapshot",
                metadata.sweep_ids,
                ToolCallLifecycle::load_running_tool_call_snapshot(node, node_did, identities),
            )
            .await;
            if slowest_sweep.is_none_or(|(_, prev)| snapshot_elapsed > prev) {
                slowest_sweep = Some((
                    "ToolCallLifecycle::load_running_tool_call_snapshot",
                    snapshot_elapsed,
                ));
            }
            match snapshot_result {
                Ok(snapshot) => running_tools_snapshot = Some(snapshot),
                Err(error) => {
                    tracing::warn!(
                        sweep_ids = ?metadata.sweep_ids,
                        rust_function = metadata.rust_function,
                        error = %gents_protocol::error_chain::ErrorChain(error.as_ref()),
                        "shared running tool-call snapshot failed; each sweep will query independently"
                    );
                }
            }
        }
        let shared = matches!(executor.metadata_index, 1 | 2)
            .then_some(running_tools_snapshot.as_ref())
            .flatten();
        let (result, elapsed) = observe_named_recovery_sweep(
            metadata.rust_function,
            metadata.sweep_ids,
            (executor.run)(
                node,
                node_did,
                identities,
                background_executions,
                goals,
                shared,
            ),
        )
        .await;
        if slowest_sweep.is_none_or(|(_, prev)| elapsed > prev) {
            slowest_sweep = Some((metadata.rust_function, elapsed));
        }
        match result {
            Ok(outcome) => runs.push(PeriodicRecoverySweepRun { metadata, outcome }),
            Err(error) => {
                tracing::warn!(
                    sweep_ids = ?metadata.sweep_ids,
                    rust_function = metadata.rust_function,
                    error = %gents_protocol::error_chain::ErrorChain(error.as_ref()),
                    "periodic recovery sweep failed; continuing remaining sweeps and retrying next tick"
                );
            }
        }
    }
    let pass_elapsed = pass_started.elapsed();
    if pass_elapsed >= SLOW_SWEEP_WARN_THRESHOLD {
        let (holding_sweep, holding_elapsed_ms) = slowest_sweep.map_or(("none", 0), |(name, d)| {
            (name, u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        });
        tracing::warn!(
            lane = lane.as_str(),
            pass_elapsed_ms = u64::try_from(pass_elapsed.as_millis()).unwrap_or(u64::MAX),
            holding_sweep,
            holding_elapsed_ms,
            "periodic recovery sweep pass took unusually long"
        );
    }
    runs
}

fn reconcile_terminal_parent_owned_tools<'a>(
    node: &'a std::sync::Arc<EmbeddedNode>,
    node_did: &'a str,
    identities: &'a [std::sync::Arc<dyn gents_store::identity::NodeIdentity>],
    background_executions: &'a crate::call::hook::background_executions::BackgroundExecutionRegistry,
    _goals: &'a dyn gents_session::session::message::SessionMessageGoals,
    running_tools: Option<&'a crate::call::lifecycle::RunningToolCallSnapshot>,
) -> BoxFuture<'a, Result<PeriodicRecoverySweepOutcome>> {
    Box::pin(async move {
        let outcome = match running_tools {
            Some(snapshot) => {
                ToolCallLifecycle::reconcile_terminal_parent_owned_tools_from_snapshot(
                    node,
                    node_did,
                    snapshot,
                    background_executions,
                )
                .await
            }
            None => {
                ToolCallLifecycle::reconcile_terminal_parent_owned_tools_with_executions(
                    node,
                    node_did,
                    identities,
                    background_executions,
                )
                .await
            }
        };
        outcome.map(PeriodicRecoverySweepOutcome::TerminalParentTools)
    })
}

fn reconcile_orphaned_background_tools<'a>(
    node: &'a std::sync::Arc<EmbeddedNode>,
    node_did: &'a str,
    identities: &'a [std::sync::Arc<dyn gents_store::identity::NodeIdentity>],
    background_executions: &'a crate::call::hook::background_executions::BackgroundExecutionRegistry,
    _goals: &'a dyn gents_session::session::message::SessionMessageGoals,
    running_tools: Option<&'a crate::call::lifecycle::RunningToolCallSnapshot>,
) -> BoxFuture<'a, Result<PeriodicRecoverySweepOutcome>> {
    Box::pin(async move {
        let outcome = match running_tools {
            Some(snapshot) => {
                ToolCallLifecycle::reconcile_orphaned_background_tools_from_snapshot(
                    node,
                    node_did,
                    snapshot,
                    background_executions,
                )
                .await
            }
            None => {
                ToolCallLifecycle::reconcile_orphaned_background_tools(
                    node,
                    node_did,
                    identities,
                    background_executions,
                )
                .await
            }
        };
        outcome.map(PeriodicRecoverySweepOutcome::OrphanedBackgroundTools)
    })
}

fn reconcile_background_completion_side_effects<'a>(
    node: &'a std::sync::Arc<EmbeddedNode>,
    node_did: &'a str,
    identities: &'a [std::sync::Arc<dyn gents_store::identity::NodeIdentity>],
    _background_executions: &'a crate::call::hook::background_executions::BackgroundExecutionRegistry,
    _goals: &'a dyn gents_session::session::message::SessionMessageGoals,
    _running_tools: Option<&'a crate::call::lifecycle::RunningToolCallSnapshot>,
) -> BoxFuture<'a, Result<PeriodicRecoverySweepOutcome>> {
    Box::pin(async move {
        ToolCallLifecycle::reconcile_background_completion_side_effects(node, node_did, identities)
            .await
            .map(PeriodicRecoverySweepOutcome::BackgroundCompletionSideEffects)
    })
}

fn repair_terminal_requests<'a>(
    node: &'a std::sync::Arc<EmbeddedNode>,
    node_did: &'a str,
    identities: &'a [std::sync::Arc<dyn gents_store::identity::NodeIdentity>],
    _background_executions: &'a crate::call::hook::background_executions::BackgroundExecutionRegistry,
    _goals: &'a dyn gents_session::session::message::SessionMessageGoals,
    _running_tools: Option<&'a crate::call::lifecycle::RunningToolCallSnapshot>,
) -> BoxFuture<'a, Result<PeriodicRecoverySweepOutcome>> {
    Box::pin(async move {
        RequestLifecycle::repair_terminal_requests_with_identities(node, node_did, identities)
            .await
            .map(PeriodicRecoverySweepOutcome::RequestTerminalRepair)
    })
}

fn recover_inference_calls<'a>(
    node: &'a std::sync::Arc<EmbeddedNode>,
    node_did: &'a str,
    identities: &'a [std::sync::Arc<dyn gents_store::identity::NodeIdentity>],
    _background_executions: &'a crate::call::hook::background_executions::BackgroundExecutionRegistry,
    _goals: &'a dyn gents_session::session::message::SessionMessageGoals,
    _running_tools: Option<&'a crate::call::lifecycle::RunningToolCallSnapshot>,
) -> BoxFuture<'a, Result<PeriodicRecoverySweepOutcome>> {
    Box::pin(async move {
        InferenceCall::recover_all_with_identities(node, node_did, identities)
            .await
            .map(PeriodicRecoverySweepOutcome::InferenceCalls)
    })
}

fn settle_session_message_rows<'a>(
    node: &'a std::sync::Arc<EmbeddedNode>,
    node_did: &'a str,
    identities: &'a [std::sync::Arc<dyn gents_store::identity::NodeIdentity>],
    _background_executions: &'a crate::call::hook::background_executions::BackgroundExecutionRegistry,
    goals: &'a dyn gents_session::session::message::SessionMessageGoals,
    _running_tools: Option<&'a crate::call::lifecycle::RunningToolCallSnapshot>,
) -> BoxFuture<'a, Result<PeriodicRecoverySweepOutcome>> {
    Box::pin(async move {
        let mut settled = 0;
        for identity in identities {
            if identity.did() == node_did {
                anyhow::bail!("runtime identity cannot settle agent work");
            }
            let actor = identity::Did::new(identity.did())?;
            let access = match gents_store::config_client::ConfigAccess::local_managed_agent(
                node.clone(),
                actor,
                identity.as_ref(),
            ) {
                Ok(access) => access,
                Err(error) => {
                    tracing::warn!(agent_did = identity.did(), %error, "session-message recovery signing capability unavailable");
                    continue;
                }
            };
            match crate::background::completion::settle_running_session_message_rows_with_access(
                node, &access, goals, node_did,
            )
            .await
            {
                Ok(count) => settled += count,
                Err(error) => {
                    tracing::warn!(agent_did = identity.did(), %error, "session-message recovery failed; will retry")
                }
            }
        }
        Ok(PeriodicRecoverySweepOutcome::SessionMessageRows(settled))
    })
}

fn recover_task_hook_records<'a>(
    node: &'a std::sync::Arc<EmbeddedNode>,
    node_did: &'a str,
    identities: &'a [std::sync::Arc<dyn gents_store::identity::NodeIdentity>],
    background_executions: &'a crate::call::hook::background_executions::BackgroundExecutionRegistry,
    _goals: &'a dyn gents_session::session::message::SessionMessageGoals,
    _running_tools: Option<&'a crate::call::lifecycle::RunningToolCallSnapshot>,
) -> BoxFuture<'a, Result<PeriodicRecoverySweepOutcome>> {
    Box::pin(async move {
        gents_tools::task_hooks::recover_task_hook_records(
            node,
            node_did,
            identities,
            background_executions.task_hook_records(),
        )
        .await
        .map(PeriodicRecoverySweepOutcome::TaskHookRecords)
    })
}

fn redrive_owed_deliveries<'a>(
    node: &'a std::sync::Arc<EmbeddedNode>,
    node_did: &'a str,
    identities: &'a [std::sync::Arc<dyn gents_store::identity::NodeIdentity>],
    _background_executions: &'a crate::call::hook::background_executions::BackgroundExecutionRegistry,
    _goals: &'a dyn gents_session::session::message::SessionMessageGoals,
    _running_tools: Option<&'a crate::call::lifecycle::RunningToolCallSnapshot>,
) -> BoxFuture<'a, Result<PeriodicRecoverySweepOutcome>> {
    Box::pin(async move {
        gents_session::request::hooks::owed::redrive_pending(node, node_did, identities)
            .await
            .map(PeriodicRecoverySweepOutcome::OwedDeliveries)
            .map_err(anyhow::Error::from)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_lean_vocab::families::periodic_recovery_registry::{SweepInput, SweepOutput};

    #[test]
    fn periodic_registry_matches_the_lean_tick_order() {
        let lean_sweep_ids = std::cell::RefCell::new(Vec::new());
        gents_lean_vocab::families::periodic_recovery_registry::replay(|input: &SweepInput| {
            lean_sweep_ids.borrow_mut().push(input.sweep_id.clone());
            let metadata = periodic_recovery_sweep_metadata();
            let position_of = |sweep_id: &str| {
                metadata
                    .iter()
                    .position(|entry| entry.sweep_ids.contains(&sweep_id))
            };
            let position = position_of(&input.sweep_id);
            SweepOutput {
                position: position.map(|index| index as u64),
                rust_function: position.map(|index| metadata[index].rust_function.to_owned()),
                runs_after_session_message: matches!(
                    (position, position_of("tool_call_lifecycle_recover_session_message_rows")),
                    (Some(index), Some(session)) if index > session
                ),
                lane: position.map(|index| metadata[index].lane.as_str().to_owned()),
            }
        });
        let lean_sweep_ids = lean_sweep_ids.into_inner();
        for metadata in periodic_recovery_sweep_metadata() {
            for sweep_id in metadata.sweep_ids {
                assert!(
                    lean_sweep_ids.iter().any(|lean| lean == sweep_id),
                    "periodic recovery sweep {sweep_id} is not a registered Lean sweep"
                );
            }
        }
    }

    #[test]
    fn periodic_sweep_lane_replays_the_lean_owner() {
        gents_lean_vocab::families::recovery_periodic_sweep_lane::replay::<String, String>(
            |input| {
                let sweep_id = match input.periodic_sweep_kind.as_str() {
                    "request_lease" => "request_lifecycle_recover_all_requests",
                    "terminal_parent_tool" => {
                        "tool_call_lifecycle_reconcile_terminal_parent_owned_tools"
                    }
                    "orphaned_background_tool" => {
                        "tool_call_lifecycle_reconcile_orphaned_background_tools"
                    }
                    "background_completion_side_effect" => {
                        "tool_call_lifecycle_reconcile_background_completion_side_effects"
                    }
                    "inference_call" => "inference_call_recover_all_stale_calls",
                    "session_message" => "tool_call_lifecycle_recover_session_message_rows",
                    "task_hook" => "task_hook_recover_interrupted_cleanup",
                    "plugin_job" => "tool_call_lifecycle_recover_plugin_job_rows",
                    "owed_delivery" => "lifecycle_hook_redrive_owed_deliveries",
                    other => panic!("unexpected periodic sweep kind: {other}"),
                };
                periodic_recovery_sweep_metadata()
                    .iter()
                    .find(|entry| entry.sweep_ids.contains(&sweep_id))
                    .unwrap_or_else(|| panic!("missing metadata for sweep {sweep_id}"))
                    .lane
                    .as_str()
                    .to_owned()
            },
        );
    }

    #[nuclei::test]
    async fn periodic_recovery_shares_single_running_tool_call_query_across_sweeps() {
        let db = gents_session::test_support::AgentHome::start("periodic-shared-tools").await;
        let agent: std::sync::Arc<dyn gents_store::identity::NodeIdentity> =
            db.agent_identity.clone();
        let executions =
            crate::call::hook::background_executions::BackgroundExecutionRegistry::default();
        let goals = gents_session::session::message::NoSessionMessageGoals;
        let (runs, counts) = gents_store::config_client::count_statements(
            run_periodic_sibling_recovery_sweeps_with_identities(
                &db.node,
                db.node_did(),
                std::slice::from_ref(&agent),
                &executions,
                &goals,
            ),
        )
        .await;
        assert!(runs.iter().any(|run| matches!(
            run.outcome,
            PeriodicRecoverySweepOutcome::TerminalParentTools(_)
        )));
        assert!(runs.iter().any(|run| matches!(
            run.outcome,
            PeriodicRecoverySweepOutcome::OrphanedBackgroundTools(_)
        )));
        let running_tool_snapshot_queries = counts
            .statements()
            .filter(|(_, doc)| {
                doc.contains("AgentToolCall")
                    && doc.contains(r#"lifecycle_state: { _eq: "running" }"#)
                    && doc.contains("plugin_parent_tool_call_doc_id")
            })
            .count();
        assert_eq!(
            running_tool_snapshot_queries, 1,
            "terminal-parent and orphaned-background sweeps must share one running tool-call query"
        );
        db.node.shutdown().await.expect("shut down test node");
    }

    #[nuclei::test]
    async fn observe_named_recovery_sweep_returns_value_and_elapsed() {
        let (value, _elapsed) = observe_named_recovery_sweep_with_thresholds(
            "ToolCallLifecycle::reconcile_background_completion_side_effects",
            BACKGROUND_COMPLETION_SIDE_EFFECT_SWEEP_IDS,
            std::time::Duration::ZERO,
            std::time::Duration::from_secs(60),
            async { 42usize },
        )
        .await;
        assert_eq!(value, 42);
    }
}
