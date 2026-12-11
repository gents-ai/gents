use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};
use std::sync::Arc;

use anyhow::{Context, Result};
use nuclei::sync::{mpsc, watch, Mutex};
use nuclei::task::{JoinError, JoinSet};
use tracing::Instrument;

use crate::runtime::agent::retry::RetryPolicy;
use crate::runtime::agent::worker_capacity::WorkerCapacity;
use crate::runtime::status::RuntimeStatusHandle;
use gents_automation::triggers::request_queue::RequestReceiver;
use gents_automation::triggers::runtime_snapshot::ActiveRuntimeSnapshot;
use gents_automation::triggers::runtime_snapshot::ResolvedRuntimeSnapshot;
use gents_automation::triggers::snapshot_observer::RuntimeSnapshotObserver;
use gents_inference::admission::AdmissionRegistry;
use gents_protocol::node_readiness::ReconcilePhase;
use gents_tools::surface::AgentWithTools;
use gents_tools::surface::ToolSurface;

mod diff;
mod proposal_outcome;
mod slot;

use diff::diff_counts;
use gents_store::config_client::placement_fence::PlacementFence;
use proposal_outcome::{proposal_outcome, ProposalOutcome};
pub(crate) use slot::SlotFailurePolicy;
use slot::{spawn_slot_with_layout, spawn_slots, AgentSlot, SlotConfig, WorkerLayout};

#[derive(Debug, thiserror::Error)]
enum ActivationError {
    #[error("active runtime snapshot receiver closed")]
    ReceiverClosed,
    #[error(fmt = gents_protocol::error_chain::held)]
    Other(#[from] anyhow::Error),
}

impl ActivationError {
    fn into_anyhow(self) -> anyhow::Error {
        match self {
            Self::Other(error) => error,
            closed @ Self::ReceiverClosed => anyhow::Error::new(closed),
        }
    }
}

/// The generation a successfully applied proposal publishes.
pub(crate) fn next_generation(current: u64) -> u64 {
    current + 1
}

#[cfg(test)]
use slot::{retire_slot, spawn_slot};

pub(super) struct GenerationSupervisor<F> {
    current_snapshot: Arc<ActiveRuntimeSnapshot>,
    active_slots: RapidHashMap<String, AgentSlot>,
    admission_registry: AdmissionRegistry,
    retry_policy: RetryPolicy,
    wait_cap: Option<usize>,
    runner: F,
    runtime_status: RuntimeStatusHandle,
    slot_failure_policy: Option<Arc<dyn SlotFailurePolicy>>,
    retiring_slots: JoinSet<Result<()>>,
    retired_slot_error: Option<anyhow::Error>,
    observer: Option<Arc<dyn RuntimeSnapshotObserver>>,
    placement: Arc<PlacementFence>,
}

fn slot_join_result(
    joined: std::result::Result<Result<()>, JoinError>,
    context: &str,
) -> Result<()> {
    match joined {
        Ok(result) => result.with_context(|| context.to_owned()),
        Err(error) => Err(anyhow::anyhow!("{context}: {error}")),
    }
}

struct StagedSlots {
    slots: RapidHashMap<String, AgentSlot>,
    registered: RapidHashSet<(String, u64)>,
    failure_policy: Option<Arc<dyn SlotFailurePolicy>>,
}

impl StagedSlots {
    fn new(failure_policy: Option<Arc<dyn SlotFailurePolicy>>) -> Self {
        Self {
            slots: RapidHashMap::new(),
            registered: RapidHashSet::new(),
            failure_policy,
        }
    }

    fn record_registration(&mut self, agent_did: String, generation: u64) {
        self.registered.insert((agent_did, generation));
    }

    fn insert(&mut self, agent_did: String, slot: AgentSlot) {
        self.slots.insert(agent_did, slot);
    }

    fn get(&self, agent_did: &str) -> Option<&AgentSlot> {
        self.slots.get(agent_did)
    }

    fn into_slots(self) -> RapidHashMap<String, AgentSlot> {
        self.slots
    }

    async fn abort(self) {
        let mut registered = self.registered;
        for (agent_did, slot) in self.slots {
            let generation = slot.generation;
            slot.retire();
            drop(slot.dispatcher);
            if let Err(error) = slot_join_result(
                slot.handle.join().await,
                "staged agent slot failed during rollback",
            ) {
                tracing::error!(agent_did, generation, error = %error, "staged agent slot failed during rollback");
            }
            if let Some(policy) = &self.failure_policy {
                policy.on_slot_retired(&agent_did, generation, true).await;
            }
            registered.remove(&(agent_did, generation));
        }
        if let Some(policy) = &self.failure_policy {
            for (agent_did, generation) in registered {
                policy.on_slot_retired(&agent_did, generation, true).await;
            }
        }
    }
}

impl<F, Fut> GenerationSupervisor<F>
where
    F: Fn(
            AgentWithTools,
            Arc<ToolSurface>,
            Arc<Mutex<RequestReceiver>>,
            Arc<WorkerCapacity>,
            u64,
            watch::Receiver<bool>,
        ) -> Fut
        + Send
        + Sync
        + Clone
        + 'static,
    Fut: std::future::Future<Output = Result<()>> + Send + 'static,
{
    #[expect(
        clippy::too_many_arguments,
        reason = "one argument per dependency the supervisor wires"
    )]
    pub(super) async fn bootstrap(
        resolved_snapshot: ResolvedRuntimeSnapshot,
        admission_registry: AdmissionRegistry,
        retry_policy: RetryPolicy,
        wait_cap: Option<usize>,
        runner: F,
        runtime_status: RuntimeStatusHandle,
        shutdown: watch::Receiver<bool>,
        slot_failure_policy: Option<Arc<dyn SlotFailurePolicy>>,
    ) -> Result<Self> {
        resolved_snapshot.validate_node_readiness_source()?;
        if let Some(policy) = &slot_failure_policy {
            let mut registered = Vec::new();
            for agent_did in resolved_snapshot.agents.keys() {
                if let Err(error) = policy.on_slot_created(agent_did, 1).await {
                    for registered_agent_did in registered {
                        policy.on_slot_retired(registered_agent_did, 1, true).await;
                    }
                    return Err(error);
                }
                registered.push(agent_did);
            }
        }
        admission_registry.reconcile(1, &resolved_snapshot.backend_admission_configs);
        let active_slots = spawn_slots(
            &resolved_snapshot,
            1,
            retry_policy.clone(),
            wait_cap,
            runner.clone(),
            shutdown,
            slot_failure_policy.clone(),
        );
        let dispatchers = active_slots
            .iter()
            .map(|(agent_did, slot)| (agent_did.clone(), slot.dispatcher.clone()))
            .collect();
        let executor_capacities = active_slots
            .iter()
            .map(|(agent_did, slot)| (agent_did.clone(), slot.executor_capacity))
            .collect();
        let current_snapshot = Arc::new(resolved_snapshot.activate_with_executor_metadata(
            1,
            dispatchers,
            executor_capacities,
        ));
        let placement = Arc::new(PlacementFence::new(
            &current_snapshot.placement_basis,
            &current_snapshot.agents.keys().cloned().collect::<Vec<_>>(),
        ));

        Ok(Self {
            current_snapshot,
            active_slots,
            admission_registry,
            retry_policy,
            wait_cap,
            runner,
            runtime_status,
            slot_failure_policy,
            retiring_slots: JoinSet::new(),
            retired_slot_error: None,
            observer: None,
            placement,
        })
    }

    pub(super) fn with_observer(
        mut self,
        observer: Option<Arc<dyn RuntimeSnapshotObserver>>,
    ) -> Self {
        self.observer = observer;
        self
    }

    pub(super) fn current_snapshot(&self) -> Arc<ActiveRuntimeSnapshot> {
        self.current_snapshot.clone()
    }

    pub(super) fn placement(&self) -> Arc<PlacementFence> {
        self.placement.clone()
    }

    pub(super) async fn run(
        mut self,
        active_snapshot_tx: watch::Sender<Arc<ActiveRuntimeSnapshot>>,
        mut proposals_rx: mpsc::Receiver<ResolvedRuntimeSnapshot>,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<()> {
        let mut fatal_error = None;
        loop {
            nuclei::select! {
                _ = shutdown.changed() => break,
                proposal = proposals_rx.recv() => {
                    let Some(proposal) = proposal else {
                        break;
                    };
                    let current_generation = self.current_snapshot.generation;
                    let next_generation = next_generation(current_generation);
                    let proposed_agent_count = proposal.agents.len();
                    let proposed_unavailable_agent_count = proposal.unavailable_agents.len();
                    let proposed_default_agent_did = proposal.default_agent_did.clone();

                    if let Err(error) = self.handle_proposal(proposal, &active_snapshot_tx, shutdown.clone())
                        .instrument(tracing::info_span!(
                            "runtime.reconcile",
                            current_generation,
                            next_generation,
                            proposed_agent_count,
                            proposed_unavailable_agent_count,
                            proposed_default_agent_did = %proposed_default_agent_did,
                        ))
                        .await
                    {
                        fatal_error = Some(error);
                        break;
                    }
                }
            }
        }

        let shutdown_result = self.shutdown_slots().await;
        match (fatal_error, shutdown_result) {
            (Some(error), Err(shutdown_error)) => Err(error.context(format!(
                "agent slot shutdown also failed: {shutdown_error:#}"
            ))),
            (Some(error), Ok(())) => Err(error),
            (None, result) => result,
        }
    }

    async fn handle_proposal(
        &mut self,
        proposal: ResolvedRuntimeSnapshot,
        active_snapshot_tx: &watch::Sender<Arc<ActiveRuntimeSnapshot>>,
        shutdown: watch::Receiver<bool>,
    ) -> Result<()> {
        self.runtime_status
            .set_reconcile_phase(ReconcilePhase::Diffing)
            .await;
        match proposal_outcome(
            self.placement.admits(&proposal.placement_basis),
            proposal.configuration_fingerprint()
                != self.current_snapshot.configuration_fingerprint(),
            self.active_slots.values().any(AgentSlot::parked),
        ) {
            ProposalOutcome::Drop => {
                tracing::debug!(
                    generation = self.current_snapshot.generation,
                    "runtime reconcile dropped a proposal read before a placement floor"
                );
                self.placement.request_resolve();
                self.runtime_status
                    .publish_noop(self.current_snapshot.as_ref())
                    .await;
                return Ok(());
            }
            ProposalOutcome::AdvanceBasis => {
                tracing::debug!(
                    generation = self.current_snapshot.generation,
                    "runtime reconcile noop: resolved snapshot matches active generation"
                );
                self.placement.advance_basis(&proposal.placement_basis);
                self.runtime_status
                    .publish_noop(self.current_snapshot.as_ref())
                    .await;
                return Ok(());
            }
            ProposalOutcome::Apply => {}
        }

        let diff = diff_counts(&self.current_snapshot, &proposal);
        let next_generation = next_generation(self.current_snapshot.generation);
        self.runtime_status
            .set_reconcile_phase(ReconcilePhase::Applying)
            .await;
        match self
            .apply_snapshot(proposal, next_generation, active_snapshot_tx, shutdown)
            .await
        {
            Ok(()) => {
                tracing::info!(
                    generation = next_generation,
                    added_agents = diff.added,
                    removed_agents = diff.removed,
                    updated_agents = diff.updated,
                    default_changed = diff.default_changed,
                    unavailable_changed = diff.unavailable_changed,
                    "runtime reconcile applied"
                );
                if diff.unavailable_changed {
                    for (agent_did, reason) in &self.current_snapshot.unavailable_agents {
                        tracing::warn!(
                            agent_did = %agent_did,
                            public_reason = ?reason.public_reason,
                            diagnostic = %reason.diagnostic,
                            "agent unavailable after runtime reconcile"
                        );
                    }
                }
                self.runtime_status
                    .publish_applied(self.current_snapshot.as_ref())
                    .await;
            }
            Err(error) => {
                let receiver_closed = matches!(error, ActivationError::ReceiverClosed);
                let error = error.into_anyhow();
                tracing::error!(
                    generation = next_generation,
                    added_agents = diff.added,
                    removed_agents = diff.removed,
                    updated_agents = diff.updated,
                    default_changed = diff.default_changed,
                    unavailable_changed = diff.unavailable_changed,
                    error = %error,
                    "runtime reconcile apply failed; keeping previous active generation"
                );
                self.runtime_status
                    .publish_error(&format!("{error:#}"))
                    .await;
                if receiver_closed {
                    return Err(error).context(
                        "runtime reconcile cannot continue without active snapshot owner",
                    );
                }
            }
        }
        Ok(())
    }

    async fn apply_snapshot(
        &mut self,
        resolved_snapshot: ResolvedRuntimeSnapshot,
        generation: u64,
        active_snapshot_tx: &watch::Sender<Arc<ActiveRuntimeSnapshot>>,
        shutdown: watch::Receiver<bool>,
    ) -> std::result::Result<(), ActivationError> {
        resolved_snapshot.validate_node_readiness_source()?;

        let mut recreated_agent_dids = Vec::new();
        for agent_did in resolved_snapshot.agents.keys() {
            let tool_surface = resolved_snapshot
                .tool_surfaces
                .get(agent_did)
                .expect("validated runnable/tool-surface keyset parity");
            let agent = resolved_snapshot
                .agent_with_tools(agent_did)
                .expect("validated runnable/tool-configuration keyset parity");
            if self
                .active_slots
                .get(agent_did)
                .is_none_or(|slot| recreate_slot(slot.matches(&agent, tool_surface), slot.parked()))
            {
                recreated_agent_dids.push(agent_did.clone());
            }
        }

        let mut staged = StagedSlots::new(self.slot_failure_policy.clone());
        if let Some(policy) = &self.slot_failure_policy {
            for agent_did in &recreated_agent_dids {
                if let Err(error) = policy.on_slot_created(agent_did, generation).await {
                    staged.abort().await;
                    return Err(error
                        .context(format!(
                            "register staged agent slot {agent_did} generation {generation}"
                        ))
                        .into());
                }
                staged.record_registration(agent_did.clone(), generation);
            }
        }

        for agent_did in &recreated_agent_dids {
            let tool_surface = resolved_snapshot
                .tool_surfaces
                .get(agent_did)
                .cloned()
                .expect("validated runnable/tool-surface keyset parity");
            staged.insert(
                agent_did.clone(),
                spawn_slot_with_layout(
                    SlotConfig {
                        agent_config: resolved_snapshot
                            .agent_with_tools(agent_did)
                            .expect("validated runnable/tool-configuration keyset parity"),
                        tool_surface,
                        generation,
                        retry_policy: self.retry_policy.clone(),
                        failure_policy: self.slot_failure_policy.clone(),
                    },
                    WorkerLayout::for_agent(
                        resolved_snapshot
                            .agent_with_tools(agent_did)
                            .expect("validated runnable/tool-configuration keyset parity")
                            .agent
                            .request_workers,
                        self.wait_cap,
                    ),
                    self.runner.clone(),
                    shutdown.clone(),
                ),
            );
        }

        let runnable_agent_dids = resolved_snapshot.agents.keys().cloned().collect::<Vec<_>>();
        let mut dispatchers = RapidHashMap::new();
        let mut executor_capacities = RapidHashMap::new();
        for agent_did in &runnable_agent_dids {
            let slot = staged
                .get(agent_did)
                .or_else(|| self.active_slots.get(agent_did))
                .expect("validated recreation plan owns every runnable slot");
            dispatchers.insert(agent_did.clone(), slot.dispatcher.clone());
            executor_capacities.insert(agent_did.clone(), slot.executor_capacity);
        }
        let next_snapshot = Arc::new(resolved_snapshot.activate_with_executor_metadata(
            generation,
            dispatchers,
            executor_capacities,
        ));
        if active_snapshot_tx.is_closed() {
            drop(next_snapshot);
            staged.abort().await;
            return Err(ActivationError::ReceiverClosed);
        }
        // Publish the new source before changing the active dispatcher set: the
        // router stops dequeuing until the snapshot watch catches up, closing
        // the old/new slot handoff gap.
        if let Err(error) = self
            .runtime_status
            .readiness()
            .publish_snapshot(next_snapshot.as_ref())
            .await
        {
            drop(next_snapshot);
            staged.abort().await;
            return Err(error
                .context("publish node readiness before active generation")
                .into());
        }

        // Admission runs while the router is fenced by source skew; if the sole
        // watch owner disappears, restore the prior admission registry and
        // terminate reconcile so the runtime lifecycle closes admission.
        self.admission_registry
            .reconcile(generation, &next_snapshot.backend_admission_configs);
        if active_snapshot_tx.send(next_snapshot.clone()).is_err() {
            self.admission_registry.reconcile(
                self.current_snapshot.generation,
                &self.current_snapshot.backend_admission_configs,
            );
            drop(next_snapshot);
            staged.abort().await;
            return Err(ActivationError::ReceiverClosed);
        }

        let mut next_slots = RapidHashMap::new();
        let mut retired_slots = Vec::new();
        let mut retired_agents: Vec<(String, u64, bool)> = Vec::new();
        let mut staged_slots = staged.into_slots();
        for agent_did in &runnable_agent_dids {
            if let Some(slot) = staged_slots.remove(agent_did) {
                if let Some(existing) = self.active_slots.remove(agent_did) {
                    let old_generation = existing.generation;
                    retired_slots.push((agent_did.clone(), existing));
                    retired_agents.push((agent_did.clone(), old_generation, true));
                }
                next_slots.insert(agent_did.clone(), slot);
            } else {
                let existing = self
                    .active_slots
                    .remove(agent_did)
                    .expect("reused slot disappeared before transaction commit");
                next_slots.insert(agent_did.clone(), existing);
            }
        }
        debug_assert!(staged_slots.is_empty());
        for (agent_did, slot) in self.active_slots.drain() {
            retired_agents.push((agent_did.clone(), slot.generation, false));
            retired_slots.push((agent_did, slot));
        }

        self.placement.publish_generation(
            &next_snapshot.placement_basis,
            &runnable_agent_dids,
            &retired_slots
                .iter()
                .map(|(agent_did, slot)| (agent_did.clone(), slot.generation))
                .collect::<Vec<_>>(),
        );
        self.current_snapshot = next_snapshot.clone();
        self.active_slots = next_slots;
        for (agent_did, slot) in retired_slots {
            slot.retire();
            drop(slot.dispatcher);
            let generation = slot.generation;
            let observer = self.observer.clone();
            let placement = self.placement.clone();
            self.retiring_slots.spawn(async move {
                let joined =
                    slot_join_result(slot.handle.join().await, "retired agent slot failed");
                tracing::info!(agent_did = %agent_did, generation, "retired agent slot joined");
                placement.joined(&agent_did, generation);
                if let Some(observer) = observer {
                    observer.on_retired_slot_joined(&agent_did, generation);
                }
                joined
            });
        }
        while let Some(joined) = self.retiring_slots.try_join_next() {
            if let Err(error) = slot_join_result(joined, "retired agent slot owner join failed") {
                tracing::error!(error = %error, "retired agent slot owner failed");
                if self.retired_slot_error.is_none() {
                    self.retired_slot_error = Some(error);
                }
            }
        }
        if let Some(policy) = self.slot_failure_policy.clone() {
            for (agent_did, old_generation, recreated) in retired_agents {
                policy
                    .on_slot_retired(&agent_did, old_generation, recreated)
                    .await;
            }
        }

        Ok(())
    }

    pub(super) async fn shutdown_slots(mut self) -> Result<()> {
        let failure_policy = self.slot_failure_policy.clone();
        let mut first_error = self.retired_slot_error.take();
        for (agent_did, slot) in self.active_slots {
            let generation = slot.generation;
            slot.retire();
            drop(slot.dispatcher);
            if let Err(error) = slot_join_result(
                slot.handle.join().await,
                "agent slot failed during shutdown",
            ) {
                tracing::error!(agent_did, generation, error = %error, "agent slot failed during shutdown");
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
            if let Some(policy) = &failure_policy {
                policy.on_slot_retired(&agent_did, generation, false).await;
            }
        }
        while let Some(joined) = self.retiring_slots.join_next().await {
            if let Err(error) =
                slot_join_result(joined, "retired agent slot owner failed during shutdown")
            {
                tracing::error!(error = %error, "retired agent slot owner failed during shutdown");
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

#[cfg(test)]
mod tests;

/// Lean `RuntimeReconcile.SurfacePublication.recreateSlot`.
fn recreate_slot(configuration_matches: bool, parked: bool) -> bool {
    !configuration_matches || parked
}

#[cfg(test)]
#[test]
fn parked_slot_recreation_replays_the_lean_owner() {
    gents_lean_vocab::families::runtime_reconcile_surface_publication_recreate_slot::replay(|i| {
        recreate_slot(i.configuration_matches, i.parked)
    });
}
