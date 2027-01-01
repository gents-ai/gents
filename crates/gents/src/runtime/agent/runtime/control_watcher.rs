use rapidhash::{RapidHashMap, RapidHashSet};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use nuclei::sync::{mpsc, watch};

use crate::runtime::status::RuntimeStatusHandle;
use gents_automation::triggers::runtime_snapshot::ResolvedRuntimeSnapshot;
use gents_protocol::node_readiness::ReconcilePhase;
use gents_tools::surface::ToolRuntimeContext;

use super::super::document_view;
use super::super::DocumentResolveContext;
use super::surface_publication::{
    epoch_deadline, reconcile, send_proposal, watch_store, Disposition, StoreWatch,
};
use super::tool_surface_failure::retry_reconcile_resolve;
use gents_pack::plugin::store::{PublishedPluginReadError, ReadOutcome, StoreReadPin};
use gents_protocol::error_chain::ErrorChain;
use gents_store::config_client::placement_fence::PlacementBasis;

pub(in crate::runtime::agent) const CONTROL_RECONCILE_DEBOUNCE: Duration = Duration::from_secs(5);
pub(super) const CONTROL_RECONCILE_LOCAL_DEBOUNCE: Duration = Duration::from_millis(250);
pub(super) const CONTROL_RECONCILE_SETTLE_RETRY: Duration = Duration::from_secs(1);
const CONTROL_RECONCILE_SETTLE_WINDOW: Duration = Duration::from_secs(60);
const CONTROL_WATCHER_IDLE_SLEEP: Duration = Duration::from_secs(60 * 60 * 24 * 365);

#[derive(Clone, Copy)]
pub(super) struct ControlWatcherTiming {
    /// How long contention for the plugin store may hold back a reconciled
    /// configuration (Lean `SurfacePublication.epochDeadline`).
    pub(super) publication_wait: Duration,
    /// Also the longest a pending change waits for its reconcile after its
    /// first wake (`ControlDebounce.due`).
    pub(super) debounce: Duration,
    pub(super) local_debounce: Duration,
    pub(super) settle_retry: Duration,
    pub(super) settle_window: Duration,
    pub(super) idle_sleep: Duration,
}

const CONTROL_WATCHER_TIMING: ControlWatcherTiming = ControlWatcherTiming {
    publication_wait: gents_tools::surface::PUBLICATION_WAIT,
    debounce: CONTROL_RECONCILE_DEBOUNCE,
    local_debounce: CONTROL_RECONCILE_LOCAL_DEBOUNCE,
    settle_retry: CONTROL_RECONCILE_SETTLE_RETRY,
    settle_window: CONTROL_RECONCILE_SETTLE_WINDOW,
    idle_sleep: CONTROL_WATCHER_IDLE_SLEEP,
};

/// Changes to a collection that also holds fields the configuration never reads.
#[derive(Default)]
struct FilteredChanges {
    doc_ids: RapidHashSet<String>,
    has_remote: bool,
    force_reload: bool,
}

impl FilteredChanges {
    fn note(&mut self, doc_id: &str, has_local_write: bool) {
        if doc_id.is_empty() {
            self.force_reload = true;
        } else {
            self.doc_ids.insert(doc_id.to_owned());
        }
        self.has_remote |= !has_local_write;
    }

    fn is_empty(&self) -> bool {
        !self.force_reload && self.doc_ids.is_empty()
    }
}

/// Coalesced changes to the control collections, with each subscribed
/// collection id mapped back to its name.
pub(super) struct ControlSubscription {
    changes: gents_store::subscription_source::ChangeSubscription,
    names_by_id: RapidHashMap<String, &'static str>,
}

pub(super) fn subscribe_control_changes(node: &defra_node::Node) -> Result<ControlSubscription> {
    let names = document_view::control_collection_names().collect::<Vec<_>>();
    let ids = gents_store::subscription_source::collection_ids(node, names.iter().copied())?;
    Ok(ControlSubscription {
        changes: gents_store::subscription_source::subscribe(node, ids.clone()),
        names_by_id: ids.into_iter().zip(names).collect(),
    })
}

/// [`subscribe_control_changes`] with the access changes `access` delivers,
/// as on a home whose access settles after its rows commit.
#[cfg(test)]
pub(super) fn subscribe_control_changes_with_access(
    node: &defra_node::Node,
    access: events::Subscription,
) -> Result<ControlSubscription> {
    let names = document_view::control_collection_names().collect::<Vec<_>>();
    let ids = gents_store::subscription_source::collection_ids(node, names.iter().copied())?;
    Ok(ControlSubscription {
        changes: gents_store::subscription_source::ChangeSubscription::new(
            node.subscribe_collection_changes(ids.clone()),
            Some(access),
        ),
        names_by_id: ids.into_iter().zip(names).collect(),
    })
}

pub(super) struct ControlWatcherInputs {
    pub(super) node: Arc<defra_node::Node>,
    pub(super) backend_admission: gents_store::local::backend_protection::BackendAdmission,
    pub(super) subscription: ControlSubscription,
    pub(super) node_did: String,
    pub(super) resolve_context: DocumentResolveContext,
    pub(super) tool_runtime: ToolRuntimeContext,
    pub(super) system_log: bool,
    pub(super) proposals_tx: mpsc::Sender<ResolvedRuntimeSnapshot>,
    pub(super) runtime_status: RuntimeStatusHandle,
    pub(super) health_events_rx: nuclei::sync::mpsc::Receiver<()>,
    /// Changes when the supervisor's placement fence asks for a fresh view.
    pub(super) placement_resolves: nuclei::sync::watch::Receiver<u64>,
    pub(super) shutdown: watch::Receiver<bool>,
    pub(super) surface_failures: super::startup::surface_failure_log::SurfaceFailureLog,
}

/// `ControlDebounce.due`: `delay` after the latest wake, but no later than
/// `ceiling` after the first wake the reconcile has not answered.
pub(super) fn due(
    first: nuclei::time::Instant,
    now: nuclei::time::Instant,
    delay: Duration,
    ceiling: Duration,
) -> nuclei::time::Instant {
    (now + delay).min(first + ceiling)
}

/// When the reconcile a wake at `now` schedules runs, remembering the first
/// wake of the pending burst in `pending_since`.
fn after_wake(
    pending_since: &mut Option<nuclei::time::Instant>,
    delay: Duration,
    ceiling: Duration,
) -> nuclei::time::Instant {
    let now = nuclei::time::Instant::now();
    due(*pending_since.get_or_insert(now), now, delay, ceiling)
}

async fn retry_startup_read_until_shutdown<T, F, Fut>(
    node_did: &str,
    stage: &'static str,
    retry_delay: Duration,
    shutdown: &mut nuclei::sync::watch::Receiver<bool>,
    mut read: F,
) -> Result<Option<T>>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    loop {
        match read().await {
            Ok(value) => return Ok(Some(value)),
            Err(error)
                if gents_store::config_client::is_transient_store_failure_in(error.as_ref()) =>
            {
                tracing::warn!(
                    node_did = %node_did,
                    stage,
                    delay_ms = retry_delay.as_millis() as u64,
                    error = %gents_protocol::error_chain::ErrorChain(error.as_ref()),
                    "transient store failure during control watcher initialization; retrying"
                );
                if *shutdown.borrow() {
                    return Ok(None);
                }
                nuclei::select! {
                    _ = shutdown.changed() => return Ok(None),
                    _ = nuclei::time::sleep(retry_delay) => {}
                }
            }
            Err(error) => return Err(error),
        }
    }
}

pub(super) async fn run_control_watcher(inputs: ControlWatcherInputs) -> Result<()> {
    run_control_watcher_with_timing(inputs, CONTROL_WATCHER_TIMING).await
}

pub(super) async fn run_control_watcher_with_timing(
    inputs: ControlWatcherInputs,
    timing: ControlWatcherTiming,
) -> Result<()> {
    let ControlWatcherInputs {
        node,
        backend_admission,
        subscription,
        node_did,
        resolve_context,
        tool_runtime,
        system_log,
        proposals_tx,
        runtime_status,
        mut health_events_rx,
        mut placement_resolves,
        mut shutdown,
        mut surface_failures,
    } = inputs;
    backend_admission.validate(&node).await?;
    let Some(mut document_view) = retry_startup_read_until_shutdown(
        &node_did,
        "load_document_runtime_view",
        timing.settle_retry,
        &mut shutdown,
        || {
            document_view::load_document_runtime_view_as(
                &node,
                &node_did,
                resolve_context.identity.did(),
            )
        },
    )
    .await?
    else {
        return Ok(());
    };
    let mut sleep = std::pin::pin!(nuclei::time::sleep(timing.idle_sleep));
    let mut dirty = false;
    let mut pending_visibility = false;
    let mut settle_deadline = None;
    let mut last_proposed_fingerprint = None::<String>;
    let mut last_proposed_basis = None::<PlacementBasis>;
    let mut placement_open = true;
    let mut phase_transition_pending = false;
    let mut resync_required = false;
    let mut replicated_pending = false;
    let mut pending_since = None;
    let mut publication_epoch = None;
    let mut awaiting_release = false;
    let mut recovery_events = runtime_status.publication_recovery();
    let mut recovery_pending = *recovery_events.borrow_and_update() != 0;
    if recovery_pending {
        dirty = true;
        publication_epoch = Some(nuclei::time::Instant::now() + timing.publication_wait);
        sleep
            .as_mut()
            .reset(nuclei::time::Instant::now() + timing.debounce);
    }
    let ControlSubscription {
        changes: mut subscription,
        names_by_id,
    } = subscription;
    let Some(measured_mcp_ids) = retry_startup_read_until_shutdown(
        &node_did,
        "measured_available_mcp_service_ids",
        timing.settle_retry,
        &mut shutdown,
        || gents_tools::surface::measured_available_mcp_service_ids(&node, &node_did),
    )
    .await?
    else {
        return Ok(());
    };
    let mut measured_mcp_availability = measured_mcp_ids.into_iter().collect::<BTreeSet<_>>();

    loop {
        nuclei::select! {
            _ = shutdown.changed() => return Ok(()),
            _ = &mut sleep, if dirty => {
                pending_since = None;
                backend_admission.validate(&node).await?;
                replicated_pending = false;
                let now = nuclei::time::Instant::now();
                let deadline = epoch_deadline(publication_epoch, now, timing.publication_wait);
                publication_epoch = Some(deadline);
                let (publication, busy) = match tool_runtime.plugin_store_pin() {
                    None => (None, false),
                    Some(pin) => {
                        let (guard, observed) = match pin.try_shared() {
                            Ok(guard) => (Some(guard), ReadOutcome::Acquired),
                            Err(error) => (None, observed_store(&node_did, &error)),
                        };
                        match watch_store(pin.is_captured(), observed) {
                            StoreWatch::Reconcile => (guard, false),
                            StoreWatch::Contended => (None, true),
                            StoreWatch::Stop => {
                                tracing::info!(node_did = %node_did, ?observed, "stopping control watcher: its plugin store is gone or replaced");
                                return Ok(());
                            }
                        }
                    }
                };
                let disposition = reconcile(busy, now, deadline);
                if disposition == Disposition::KeepPrevious || (busy && awaiting_release) {
                    if disposition == Disposition::KeepPrevious {
                        tracing::debug!(node_did = %node_did, "plugin store is held by an installer; keeping the active runtime generation");
                    }
                    dirty = true;
                    sleep.as_mut().reset(next_publication_poll(now, deadline, timing.settle_retry));
                    continue;
                }
                if resync_required || pending_visibility || settle_deadline.is_some() {
                    match document_view::load_document_runtime_view_as(
                        &node, &node_did, resolve_context.identity.did()
                    ).await {
                        Ok(reloaded) => {
                            document_view = reloaded;
                            pending_visibility = document_view.has_unresolved_agent_references();
                            resync_required = false;
                        }
                        Err(error) => {
                            let transient_store =
                                gents_store::config_client::is_transient_store_failure_in(
                                    error.as_ref(),
                                );
                            tracing::error!(
                                node_did = %node_did,
                                error = %error,
                                transient_store,
                                "runtime control watcher failed to refresh document view during settle window"
                            );
                            runtime_status.publish_error(&format!("{error:#}")).await;
                            if resync_required
                                || retry_reconcile_resolve(
                                    settle_deadline.is_some_and(|deadline| {
                                        nuclei::time::Instant::now() < deadline
                                    }),
                                    recovery_pending,
                                    transient_store,
                                )
                            {
                                dirty = true;
                                sleep.as_mut().reset(nuclei::time::Instant::now() + timing.settle_retry);
                            } else {
                                dirty = false;
                                settle_deadline = None;
                                publication_epoch = None;
                                awaiting_release = false;
                                sleep.as_mut().reset(nuclei::time::Instant::now() + timing.idle_sleep);
                            }
                            continue;
                        }
                    }
                }
                if pending_visibility
                    && settle_deadline.is_some_and(|deadline| nuclei::time::Instant::now() >= deadline)
                {
                    let pending_details = document_view.pending_visibility_details();
                    let pending_summary = super::router::format_pending_visibility_error(&pending_details);
                    tracing::warn!(
                        node_did = %node_did,
                        pending_references = %pending_details.join("; "),
                        "runtime control watcher is still waiting for referenced control documents"
                    );
                    runtime_status
                        .publish_error(&pending_summary)
                        .await;
                }
                if pending_visibility
                {
                    dirty = true;
                    sleep.as_mut().reset(nuclei::time::Instant::now() + timing.settle_retry);
                    continue;
                }
                let phase_announced = phase_transition_pending;
                if phase_announced {
                    runtime_status
                        .set_reconcile_phase(ReconcilePhase::Resolving)
                        .await;
                    phase_transition_pending = false;
                }
                let mut proposed_update = false;
                let mut resolve_failed = false;
                let mut resolve_transient_store = false;
                match async {
                    let mut snapshot = document_view::resolve_document_runtime_snapshot_from_view(
                        &node,
                        &resolve_context,
                        &document_view,
                    )
                    .await?;
                    super::startup::snapshot::demote_unbuildable_agents(
                        system_log,
                        &tool_runtime,
                        &mut snapshot,
                        nuclei::time::Instant::from_std(deadline.into_std()),
                        &mut surface_failures,
                    )
                    .await?;
                    anyhow::Ok(snapshot)
                }
                .await
                {
                    Ok(snapshot) => {
                        let fingerprint = snapshot.configuration_fingerprint();
                        let basis = snapshot.placement_basis.clone();
                        let changed = last_proposed_fingerprint.as_deref() != Some(fingerprint.as_str())
                            || last_proposed_basis.as_ref() != Some(&basis);
                        if phase_announced || send_proposal(changed, recovery_pending && disposition == Disposition::Publish) {
                            if !phase_announced {
                                runtime_status
                                    .set_reconcile_phase(ReconcilePhase::Resolving)
                                    .await;
                            }
                            if proposals_tx.send(snapshot).await.is_err() {
                                return Ok(());
                            }
                            last_proposed_fingerprint = Some(fingerprint);
                            last_proposed_basis = Some(basis);
                            proposed_update = true;
                            if disposition == Disposition::Publish {
                                recovery_pending = false;
                            }
                        }
                    }
                    Err(error) => {
                        resolve_failed = true;
                        resolve_transient_store =
                            gents_store::config_client::is_transient_store_failure_in(
                                error.as_ref(),
                            );
                        if resolve_transient_store {
                            resync_required = true;
                        }
                        tracing::error!(
                            node_did = %node_did,
                            error = %error,
                            transient_store = resolve_transient_store,
                            "runtime reconcile resolve failed; keeping previous active generation"
                        );
                        runtime_status.publish_error(&format!("{error:#}")).await;
                    }
                }
                if let (Some(pin), Some(_)) = (tool_runtime.plugin_store_pin(), publication.as_ref()) {
                    if store_is_gone(&node_did, pin) {
                        tracing::info!(node_did = %node_did, "stopping control watcher: its plugin store was removed or replaced while it reconciled");
                        return Ok(());
                    }
                }
                drop(publication);
                if resolve_failed {
                    phase_transition_pending |= phase_announced;
                    if retry_reconcile_resolve(
                        settle_deadline.is_some_and(|deadline| nuclei::time::Instant::now() < deadline),
                        recovery_pending,
                        resolve_transient_store,
                    ) {
                        dirty = true;
                        sleep
                            .as_mut()
                            .reset(nuclei::time::Instant::now() + timing.settle_retry);
                    } else {
                        dirty = false;
                        settle_deadline = None;
                        publication_epoch = None;
                        awaiting_release = false;
                        sleep
                            .as_mut()
                            .reset(nuclei::time::Instant::now() + timing.idle_sleep);
                    }
                    continue;
                }
                if !proposed_update {
                    runtime_status
                        .set_reconcile_phase(ReconcilePhase::Idle)
                        .await;
                }
                if disposition == Disposition::PublishDemotingBusy {
                    resync_required = true;
                    awaiting_release = true;
                    dirty = true;
                    settle_deadline = None;
                    sleep.as_mut().reset(nuclei::time::Instant::now() + timing.settle_retry);
                    continue;
                }
                publication_epoch = None;
                awaiting_release = false;
                dirty = false;
                settle_deadline = None;
                sleep.as_mut().reset(nuclei::time::Instant::now() + timing.idle_sleep);
            }
            changed = recovery_events.changed() => {
                if changed.is_err() {
                    return Ok(());
                }
                recovery_events.borrow_and_update();
                recovery_pending = true;
                dirty = true;
                publication_epoch = Some(epoch_deadline(publication_epoch, nuclei::time::Instant::now(), timing.publication_wait));
                awaiting_release = false;
                sleep.as_mut().reset(after_wake(&mut pending_since, timing.debounce, timing.debounce));
            }
            changed = placement_resolves.changed(), if placement_open => {
                if changed.is_err() {
                    placement_open = false;
                    continue;
                }
                placement_resolves.borrow_and_update();
                resync_required = true;
                dirty = true;
                publication_epoch = Some(epoch_deadline(publication_epoch, nuclei::time::Instant::now(), timing.publication_wait));
                awaiting_release = false;
                sleep.as_mut().reset(after_wake(&mut pending_since, timing.local_debounce, timing.debounce));
            }
            Some(()) = health_events_rx.recv() => {
                tracing::info!(
                    node_did = %node_did,
                    "backend measured-health transition detected; scheduling reconcile"
                );
                dirty = true;
                phase_transition_pending = true;
                publication_epoch = Some(epoch_deadline(publication_epoch, nuclei::time::Instant::now(), timing.publication_wait));
                awaiting_release = false;
                runtime_status
                    .set_reconcile_phase(ReconcilePhase::Debouncing)
                    .await;
                sleep.as_mut().reset(after_wake(&mut pending_since, timing.debounce, timing.debounce));
            }
            batch = subscription.recv() => {
                let Some(batch) = batch else {
                    return Ok(());
                };

                if batch.resync_required {
                    if gents_store::subscription_source::overflowed(&batch) {
                        tracing::warn!(
                            node_did = %node_did,
                            updates = batch.updates,
                            "runtime control watcher document-change capacity exceeded; scheduling full reconcile"
                        );
                    }
                    resync_required = true;
                    dirty = true;
                    phase_transition_pending = true;
                    publication_epoch = Some(epoch_deadline(publication_epoch, nuclei::time::Instant::now(), timing.publication_wait));
                    awaiting_release = false;
                    settle_deadline =
                        Some(nuclei::time::Instant::now() + timing.settle_window);
                    runtime_status
                        .set_reconcile_phase(ReconcilePhase::Debouncing)
                        .await;
                    let resync_delay =
                        if gents_store::subscription_source::access_changed(&batch)
                            && !replicated_pending
                        {
                            timing.local_debounce
                        } else {
                            timing.debounce
                        };
                    sleep
                        .as_mut()
                        .reset(after_wake(&mut pending_since, resync_delay, timing.debounce));
                    continue;
                }

                let trigger_type = gents_store::collection::Collection::Trigger.graphql_type();
                let observation_type =
                    gents_protocol::schemas::INFERENCE_BACKEND_OBSERVATION_NAME;
                let mut batch_relevant = false;
                let mut batch_has_remote = false;
                let mut saw_mcp_health = false;
                let mut mcp_health_has_remote = false;
                let mut triggers = FilteredChanges::default();
                let mut observations = FilteredChanges::default();
                let mut sample_update = None;

                for update in batch.changes {
                    let collection_name = names_by_id
                        .get(&update.collection_id)
                        .copied()
                        .unwrap_or(update.collection_id.as_str());
                    if collection_name == "ToolServiceHealthState" {
                        saw_mcp_health = true;
                        mcp_health_has_remote |= !update.has_local_write;
                        if sample_update.is_none() {
                            sample_update = Some((
                                update.doc_id,
                                update.collection_id,
                                update.has_local_write,
                            ));
                        }
                        continue;
                    }
                    if collection_name == trigger_type || collection_name == observation_type {
                        if collection_name == trigger_type {
                            triggers.note(&update.doc_id, update.has_local_write);
                        } else {
                            observations.note(&update.doc_id, update.has_local_write);
                        }
                        if sample_update.is_none() {
                            sample_update = Some((
                                update.doc_id,
                                update.collection_id,
                                update.has_local_write,
                            ));
                        }
                        continue;
                    }
                    if document_view::is_relevant_control_collection(collection_name) {
                        batch_relevant = true;
                        batch_has_remote |= !update.has_local_write;
                        sample_update = Some((
                            update.doc_id,
                            update.collection_id,
                            update.has_local_write,
                        ));
                    }
                }

                if saw_mcp_health {
                    match gents_tools::surface::measured_available_mcp_service_ids(&node, &node_did)
                        .await
                    {
                        Ok(service_ids) => {
                            let current = service_ids.into_iter().collect::<BTreeSet<_>>();
                            if current != measured_mcp_availability {
                                measured_mcp_availability = current;
                                batch_relevant = true;
                                batch_has_remote |= mcp_health_has_remote;
                            }
                        }
                        Err(error) => {
                            tracing::warn!(
                                node_did,
                                %error,
                                "could not measure MCP availability after health-state update; scheduling reconcile"
                            );
                            batch_relevant = true;
                            batch_has_remote |= mcp_health_has_remote;
                        }
                    }
                }

                if !batch_relevant && !triggers.is_empty() {
                    batch_relevant = triggers.force_reload
                        || document_view::trigger_config_changed(
                            &node,
                            &node_did,
                            resolve_context.identity.did(),
                            &triggers.doc_ids,
                            &document_view,
                        )
                        .await
                        .unwrap_or_else(|error| {
                            tracing::error!(
                                node_did = %node_did,
                                error = %error,
                                "runtime control watcher failed to inspect Trigger updates; forcing full resync"
                            );
                            true
                        });
                    batch_has_remote |= batch_relevant && triggers.has_remote;
                }

                if !batch_relevant && !observations.is_empty() {
                    batch_relevant = observations.force_reload
                        || document_view::observation_config_changed(
                            &node,
                            &node_did,
                            resolve_context.identity.did(),
                            &observations.doc_ids,
                            &document_view,
                        )
                        .await
                        .unwrap_or_else(|error| {
                            tracing::error!(
                                node_did = %node_did,
                                error = %error,
                                "runtime control watcher failed to inspect backend observation updates; forcing full resync"
                            );
                            true
                        });
                    batch_has_remote |= batch_relevant && observations.has_remote;
                }

                if !batch_relevant {
                    continue;
                }

                if let Some((doc_id, collection_id, has_local_write)) = sample_update {
                    tracing::info!(
                        node_did = %node_did,
                        doc_id = %doc_id,
                        collection_id = %collection_id,
                        has_local_write = has_local_write,
                        "runtime control update detected"
                    );
                }
                resync_required = true;
                dirty = true;
                phase_transition_pending = true;
                publication_epoch = Some(epoch_deadline(
                    publication_epoch,
                    nuclei::time::Instant::now(),
                    timing.publication_wait,
                ));
                awaiting_release = false;
                settle_deadline = Some(nuclei::time::Instant::now() + timing.settle_window);
                runtime_status
                    .set_reconcile_phase(ReconcilePhase::Debouncing)
                    .await;
                replicated_pending |= batch_has_remote;
                let debounce = if replicated_pending {
                    timing.debounce
                } else {
                    timing.local_debounce
                };
                sleep
                    .as_mut()
                    .reset(after_wake(&mut pending_since, debounce, timing.debounce));
            }
        }
    }
}

/// The next look at a held plugin store: one retry interval later, but not
/// after the publication epoch expires while it is still open.
fn next_publication_poll(
    now: nuclei::time::Instant,
    deadline: nuclei::time::Instant,
    retry: Duration,
) -> nuclei::time::Instant {
    if now < deadline {
        deadline.min(now + retry)
    } else {
        now + retry
    }
}

/// A store the watcher could not observe at all is weighed as held: an I/O
/// failure is no evidence the store is gone.
fn observed_store(node_did: &str, error: &PublishedPluginReadError) -> ReadOutcome {
    error.outcome().unwrap_or_else(|| {
        tracing::warn!(node_did = %node_did, error = %ErrorChain(error), "plugin store lease is unreadable; treating it as held");
        ReadOutcome::Busy
    })
}

fn store_is_gone(node_did: &str, pin: &StoreReadPin) -> bool {
    let observed = match pin.validate() {
        Ok(()) => ReadOutcome::Acquired,
        Err(error) => observed_store(node_did, &error),
    };
    watch_store(pin.is_captured(), observed) == StoreWatch::Stop
}
