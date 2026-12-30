use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use defra_node::Node as EmbeddedNode;
use nuclei::sync::CancellationToken;
use nuclei::sync::{watch, Notify};
use nuclei::time::Instant;
use rapidhash::{RapidHashMap, RapidHashSet};

use crate::triggers::engine::{FireIntent, FireResult, TriggerSource};
use crate::triggers::runtime_snapshot::ActiveRuntimeSnapshot;
use gents_documents::task_delivery::TriggerKind;
use gents_documents::{
    disarm_one_shot_trigger_runtime_fields, load_trigger_cursors_batch,
    update_trigger_runtime_fields, ScheduleCadence, TriggerCursor, TriggerRuntimeUpdate,
    TRIGGER_CURSOR_BATCH_SIZE,
};
use gents_store::config_client::{ConfigAccess, ConfigClientError};

const SCHEDULE_FALLBACK_POLL: Duration = Duration::from_secs(30);
const SCHEDULE_FAILURE_BACKOFF_BASE: Duration = Duration::from_secs(2);
const SCHEDULE_FAILURE_BACKOFF_MAX: Duration = Duration::from_secs(60);
const SCHEDULE_OBSERVED_COLLECTIONS: &[&str] = &["Trigger", "Schedule"];

/// Lean `Triggers.ScheduleOccurrence.CursorPollAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CursorPollAction {
    LoadCursor,
    DeferUntilAdvance,
}

/// Lean `Triggers.ScheduleOccurrence.cursorPollAction`.
pub(crate) fn cursor_poll_action(has_pending_advance: bool) -> CursorPollAction {
    if has_pending_advance {
        CursorPollAction::DeferUntilAdvance
    } else {
        CursorPollAction::LoadCursor
    }
}

/// Lean `Triggers.ScheduleOccurrence.BatchWakeAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BatchWakeAction {
    Ignore,
    RecordCacheOnly,
    RecordAndWake,
}

/// Lean `Triggers.ScheduleOccurrence.batchWakeAction`.
pub(crate) fn batch_wake_action(
    has_pending_advance: bool,
    matches_cached: bool,
    matches_pending_occurrence: bool,
) -> BatchWakeAction {
    if matches_cached {
        BatchWakeAction::Ignore
    } else if has_pending_advance {
        if matches_pending_occurrence {
            BatchWakeAction::Ignore
        } else {
            BatchWakeAction::RecordCacheOnly
        }
    } else {
        BatchWakeAction::RecordAndWake
    }
}

#[derive(Debug, Clone, Copy)]
struct FailureBackoff {
    failures: u32,
    retry_after: Instant,
}

#[derive(Debug, Clone)]
struct PendingAdvance {
    occurrence_next_run_at: String,
    advanced_next_run_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Default)]
struct ScheduleRetryState {
    backoffs: RapidHashMap<(String, String), FailureBackoff>,
    pending_advances: RapidHashMap<String, PendingAdvance>,
    cached_next_run_at: RapidHashMap<String, String>,
    disarmed_once: RapidHashSet<String>,
}

impl ScheduleRetryState {
    fn clear_trigger_backoffs(&mut self, trigger_id: &str) {
        self.backoffs.retain(|(id, _), _| id != trigger_id);
    }

    fn prune_stale_backoffs_for_trigger(&mut self, trigger_id: &str, current_next_run_at: &str) {
        self.backoffs
            .retain(|(id, next_run_at), _| id != trigger_id || next_run_at == current_next_run_at);
    }

    fn record_failure_backoff(
        &mut self,
        trigger_id: &str,
        occurrence_next_run_at: &str,
        backoff_base: Duration,
        backoff_max: Duration,
    ) {
        let entry = self
            .backoffs
            .entry((trigger_id.to_owned(), occurrence_next_run_at.to_owned()))
            .or_insert(FailureBackoff {
                failures: 0,
                retry_after: Instant::now(),
            });
        entry.failures = entry.failures.saturating_add(1);
        let delay = schedule_failure_backoff(entry.failures, backoff_base, backoff_max);
        entry.retry_after = Instant::now() + delay;
    }

    fn record_pending_advance(
        &mut self,
        trigger_id: &str,
        trigger_doc_id: &str,
        occurrence_next_run_at: String,
        advanced_next_run_at: Option<DateTime<Utc>>,
        advanced_next_run_at_str: Option<String>,
    ) {
        self.pending_advances.insert(
            trigger_id.to_owned(),
            PendingAdvance {
                occurrence_next_run_at,
                advanced_next_run_at,
            },
        );
        match advanced_next_run_at_str {
            Some(next) => {
                self.cached_next_run_at
                    .insert(trigger_doc_id.to_owned(), next);
            }
            None => {
                self.cached_next_run_at.remove(trigger_doc_id);
            }
        }
    }
}

struct PendingAdvanceGuard {
    retry_state: Arc<Mutex<ScheduleRetryState>>,
    advance_wake: Arc<Notify>,
    trigger_id: String,
    trigger_doc_id: String,
    armed: bool,
}

impl PendingAdvanceGuard {
    fn new(
        retry_state: Arc<Mutex<ScheduleRetryState>>,
        advance_wake: Arc<Notify>,
        trigger_id: String,
        trigger_doc_id: String,
    ) -> Self {
        Self {
            retry_state,
            advance_wake,
            trigger_id,
            trigger_doc_id,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PendingAdvanceGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut state = self
            .retry_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.pending_advances.remove(&self.trigger_id);
        state.cached_next_run_at.remove(&self.trigger_doc_id);
        drop(state);
        self.advance_wake.notify_one();
    }
}

pub(crate) fn schedule_failure_backoff(failures: u32, base: Duration, max: Duration) -> Duration {
    let shift = failures.saturating_sub(1).min(30);
    let multiplier = 1u32.checked_shl(shift).unwrap_or(u32::MAX);
    base.saturating_mul(multiplier).min(max)
}

fn min_duration(current: Option<Duration>, candidate: Duration) -> Option<Duration> {
    Some(match current {
        Some(existing) => existing.min(candidate),
        None => candidate,
    })
}

async fn schedule_visibility(
    node: &Arc<EmbeddedNode>,
    runtime_did: &str,
    doc_ids: &[String],
) -> Result<Vec<bool>, ConfigClientError> {
    if node.node_identity_did() != Some(runtime_did) {
        return Err(ConfigClientError::TransactionActorMismatch);
    }
    if doc_ids.iter().any(String::is_empty) {
        return Err(ConfigClientError::InvalidOwnerObservation);
    }
    let actor =
        identity::Did::new(runtime_did).map_err(ConfigClientError::RelationshipTargetIdentity)?;
    ConfigAccess::local_as(node.clone(), actor)
        .transact_readonly("schedule.cached_visibility", |txn| {
            let doc_ids = doc_ids.to_vec();
            Box::pin(async move {
                let observations = txn.document_owners("Schedule", &doc_ids).await?;
                if observations.len() != doc_ids.len()
                    || observations
                        .iter()
                        .zip(&doc_ids)
                        .any(|(row, id)| row.doc_id != *id)
                {
                    return Err(ConfigClientError::InvalidOwnerObservation);
                }
                Ok(observations.into_iter().map(|row| row.visible).collect())
            })
        })
        .await
}

pub struct ScheduleSource {
    snapshot_rx: watch::Receiver<Arc<ActiveRuntimeSnapshot>>,
    snapshot_open: bool,
    node: Arc<EmbeddedNode>,
    subscription: Option<gents_store::subscription_source::ChangeSubscription>,
    subscription_initialized: bool,
    schedule_collection_id: Option<String>,
    trigger_collection_id: Option<String>,
    visible_schedules: RapidHashMap<String, bool>,
    retry_state: Arc<Mutex<ScheduleRetryState>>,
    advance_wake: Arc<Notify>,
    tick_every: Duration,
    failure_backoff_base: Duration,
    failure_backoff_max: Duration,
    cancel: CancellationToken,
    #[cfg(test)]
    idle_ticks_tx: Option<watch::Sender<usize>>,
}

impl ScheduleSource {
    pub fn new(
        snapshot_rx: watch::Receiver<Arc<ActiveRuntimeSnapshot>>,
        node: Arc<EmbeddedNode>,
        cancel: CancellationToken,
    ) -> Self {
        Self {
            snapshot_rx,
            snapshot_open: true,
            node,
            subscription: None,
            subscription_initialized: false,
            schedule_collection_id: None,
            trigger_collection_id: None,
            visible_schedules: RapidHashMap::default(),
            retry_state: Arc::new(Mutex::new(ScheduleRetryState::default())),
            advance_wake: Arc::new(Notify::new()),
            tick_every: SCHEDULE_FALLBACK_POLL,
            failure_backoff_base: SCHEDULE_FAILURE_BACKOFF_BASE,
            failure_backoff_max: SCHEDULE_FAILURE_BACKOFF_MAX,
            cancel,
            #[cfg(test)]
            idle_ticks_tx: None,
        }
    }

    fn ensure_subscription(&mut self) {
        if self.subscription_initialized {
            return;
        }
        self.subscription_initialized = true;
        self.schedule_collection_id = self
            .node
            .get_collection("Schedule")
            .ok()
            .flatten()
            .map(|def| def.collection_id);
        self.trigger_collection_id = self
            .node
            .get_collection("Trigger")
            .ok()
            .flatten()
            .map(|def| def.collection_id);
        match gents_store::subscription_source::subscribe_collections(
            &self.node,
            SCHEDULE_OBSERVED_COLLECTIONS.iter().copied(),
        ) {
            Ok(subscription) => self.subscription = Some(subscription),
            Err(error) => {
                tracing::warn!(
                    %error,
                    "schedule source change subscription unavailable; using fallback poll"
                );
            }
        }
    }

    #[cfg(test)]
    pub(crate) async fn prime_cache_for_test(&mut self, snapshot: &ActiveRuntimeSnapshot) {
        self.ensure_subscription();
        self.visible_schedules.clear();
        let owner_did = snapshot
            .node
            .as_ref()
            .map(|node| node.node_did.clone())
            .unwrap_or_else(|| snapshot.local_did.clone());
        let cursor_keys = snapshot
            .active_schedules()
            .values()
            .map(|schedule| {
                self.visible_schedules
                    .insert(schedule.schedule_id.clone(), true);
                (
                    (owner_did.clone(), schedule.schedule_id.clone()),
                    schedule.trigger_doc_id.clone(),
                )
            })
            .collect::<Vec<_>>();
        let query_keys = cursor_keys
            .iter()
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        let values = gents_documents::load_trigger_next_run_at_batch(&self.node, &query_keys).await;
        let mut retry_state = self
            .retry_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        retry_state.cached_next_run_at.clear();
        for ((_, trigger_doc_id), value) in cursor_keys.into_iter().zip(values) {
            if let Ok(Some(next_run_at)) = value {
                retry_state
                    .cached_next_run_at
                    .insert(trigger_doc_id, next_run_at);
            }
        }
    }

    pub(crate) async fn should_wake_on_batch(
        &mut self,
        snapshot: &ActiveRuntimeSnapshot,
        batch: events::DocumentChangeBatch,
    ) -> bool {
        if batch.resync_required
            || self.schedule_collection_id.is_none()
            || self.trigger_collection_id.is_none()
        {
            self.visible_schedules.clear();
            self.retry_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .cached_next_run_at
                .clear();
            return true;
        }
        if batch.changes.is_empty() {
            return false;
        }
        if batch.changes.iter().any(|change| {
            Some(change.collection_id.as_str()) == self.schedule_collection_id.as_deref()
        }) {
            self.visible_schedules.clear();
            return true;
        }
        let active_trigger_docs = snapshot
            .active_schedules()
            .iter()
            .map(|(trigger_id, schedule)| (schedule.trigger_doc_id.as_str(), trigger_id.as_str()))
            .collect::<RapidHashMap<_, _>>();
        let mut changed_trigger_docs = Vec::new();
        let mut seen = RapidHashSet::default();
        for change in batch.changes {
            if Some(change.collection_id.as_str()) == self.trigger_collection_id.as_deref()
                && !change.doc_id.is_empty()
                && active_trigger_docs.contains_key(change.doc_id.as_str())
                && seen.insert(change.doc_id.clone())
            {
                changed_trigger_docs.push(change.doc_id);
            }
        }
        if changed_trigger_docs.is_empty() {
            return false;
        }
        let quoted = changed_trigger_docs
            .iter()
            .map(|id| format!(r#""{}""#, gents_store::graphql::escape_graphql_string(id)))
            .collect::<Vec<_>>()
            .join(", ");
        let query = format!(
            "{{ Trigger(filter: {{ _docID: {{ _in: [{quoted}] }} }}) {{ _docID next_run_at }} }}"
        );
        let Ok(response) = gents_store::graphql::graphql_with_transaction_retry(
            &self.node,
            &query,
            "query changed schedule Trigger next_run_at",
        )
        .await
        else {
            return true;
        };
        let Some(rows) = response
            .data
            .as_ref()
            .and_then(|data| data.get("Trigger"))
            .and_then(serde_json::Value::as_array)
        else {
            return true;
        };
        if rows.len() != changed_trigger_docs.len() {
            return true;
        }
        let mut state = self
            .retry_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut any_changed = false;
        for row in rows {
            let Some(doc_id) = row.get("_docID").and_then(serde_json::Value::as_str) else {
                return true;
            };
            let observed = row.get("next_run_at").and_then(serde_json::Value::as_str);
            let pending = active_trigger_docs
                .get(doc_id)
                .copied()
                .and_then(|trigger_id| state.pending_advances.get(trigger_id));
            let cached = state.cached_next_run_at.get(doc_id).map(String::as_str);
            let matches_cached = matches!((observed, cached), (Some(obs), Some(c)) if obs == c);
            let matches_pending_occurrence = matches!(
                (observed, pending),
                (Some(obs), Some(entry)) if entry.occurrence_next_run_at == obs
            );
            let action = batch_wake_action(
                pending.is_some(),
                matches_cached,
                matches_pending_occurrence,
            );
            if matches!(
                action,
                BatchWakeAction::RecordCacheOnly | BatchWakeAction::RecordAndWake
            ) {
                match observed {
                    Some(obs) => {
                        state
                            .cached_next_run_at
                            .insert(doc_id.to_owned(), obs.to_owned());
                    }
                    None => {
                        state.cached_next_run_at.remove(doc_id);
                    }
                }
            }
            if action == BatchWakeAction::RecordAndWake {
                any_changed = true;
            }
        }
        any_changed
    }

    #[cfg(test)]
    pub(crate) fn with_tick_every(mut self, tick_every: Duration) -> Self {
        self.tick_every = tick_every;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_failure_backoff(mut self, base: Duration, max: Duration) -> Self {
        self.failure_backoff_base = base;
        self.failure_backoff_max = max;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_idle_tick_signal(mut self, tx: watch::Sender<usize>) -> Self {
        self.idle_ticks_tx = Some(tx);
        self
    }
}

impl TriggerSource for ScheduleSource {
    fn next_fire(&mut self) -> Pin<Box<dyn Future<Output = Option<FireIntent>> + Send + '_>> {
        Box::pin(async move {
            self.ensure_subscription();
            // `None` means "source permanently done, drop it"; an idle tick
            // must not exit, or the engine's outer loop kills the schedule
            // driver.
            loop {
                if self.cancel.is_cancelled() {
                    return None;
                }

                let snapshot = self.snapshot_rx.borrow().clone();
                let now = Utc::now();
                let now_instant = Instant::now();

                let schedules = snapshot
                    .active_schedules()
                    .iter()
                    .filter_map(|(trigger_id, resolved)| {
                        let node_did = if resolved.task.command.is_some() {
                            Some(snapshot.local_did.as_str())
                        } else {
                            snapshot
                                .agent(&resolved.task.agent_did)
                                .map(|behavior| behavior.node_did())
                        };
                        node_did.map(|node_did| (trigger_id, resolved, node_did))
                    })
                    .collect::<Vec<_>>();

                let mut earliest_wake: Option<Duration> = None;

                for schedule_chunk in schedules.chunks(TRIGGER_CURSOR_BATCH_SIZE) {
                    let mut groups: BTreeMap<&str, Vec<(usize, String)>> = BTreeMap::new();
                    let mut visible = vec![false; schedule_chunk.len()];
                    for (index, &(_, resolved, node_did)) in schedule_chunk.iter().enumerate() {
                        if let Some(allowed) = self
                            .visible_schedules
                            .get(&resolved.schedule_doc_id)
                            .copied()
                        {
                            visible[index] = allowed;
                        } else {
                            groups
                                .entry(node_did)
                                .or_default()
                                .push((index, resolved.schedule_doc_id.clone()));
                        }
                    }
                    for (node_did, group) in groups {
                        let ids = group.iter().map(|(_, id)| id.clone()).collect::<Vec<_>>();
                        match schedule_visibility(&self.node, node_did, &ids).await {
                            Ok(allowed) => {
                                for ((index, schedule_doc_id), allowed) in
                                    group.into_iter().zip(allowed)
                                {
                                    visible[index] = allowed;
                                    self.visible_schedules.insert(schedule_doc_id, allowed);
                                }
                            }
                            Err(error) => {
                                earliest_wake = min_duration(earliest_wake, self.tick_every);
                                tracing::warn!(%error, "failed to observe cached Schedule visibility")
                            }
                        }
                    }
                    if visible.iter().any(|allowed| !allowed) {
                        earliest_wake = min_duration(earliest_wake, self.tick_every);
                    }
                    let schedule_chunk = schedule_chunk
                        .iter()
                        .copied()
                        .zip(visible)
                        .filter_map(|(schedule, visible)| visible.then_some(schedule))
                        .collect::<Vec<_>>();
                    if schedule_chunk.is_empty() {
                        continue;
                    }
                    let mut poll_chunk = Vec::with_capacity(schedule_chunk.len());
                    {
                        let state = self
                            .retry_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        for &(trigger_id, resolved, node_did) in &schedule_chunk {
                            if state.disarmed_once.contains(trigger_id) {
                                continue;
                            }
                            let pending = state.pending_advances.get(trigger_id);
                            match cursor_poll_action(pending.is_some()) {
                                CursorPollAction::DeferUntilAdvance => {
                                    if let Some(next_at) =
                                        pending.and_then(|entry| entry.advanced_next_run_at)
                                    {
                                        if let Ok(wait) = (next_at - now).to_std() {
                                            if !wait.is_zero() {
                                                earliest_wake = min_duration(earliest_wake, wait);
                                            }
                                        }
                                    }
                                }
                                CursorPollAction::LoadCursor => {
                                    poll_chunk.push((trigger_id, resolved, node_did));
                                }
                            }
                        }
                    }
                    if poll_chunk.is_empty() {
                        continue;
                    }
                    let cursor_scopes = poll_chunk
                        .iter()
                        .map(|&(trigger_id, _, node_did)| {
                            (node_did.to_owned(), trigger_id.to_string())
                        })
                        .collect::<Vec<_>>();
                    let cursors = load_trigger_cursors_batch(&self.node, &cursor_scopes).await;

                    for ((trigger_id, resolved, node_did), cursor_result) in
                        poll_chunk.iter().copied().zip(cursors)
                    {
                        let next_run_at = match cursor_result {
                            Ok(TriggerCursor::Disabled) => {
                                self.retry_state
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                                    .cached_next_run_at
                                    .remove(&resolved.trigger_doc_id);
                                continue;
                            }
                            Ok(TriggerCursor::Active(Some(s))) => {
                                let desired_once = match &resolved.cadence {
                                    ScheduleCadence::Once { at } => {
                                        gents_documents::parse_once_at(at).ok()
                                    }
                                    _ => None,
                                };
                                let existing_dt = DateTime::parse_from_rfc3339(&s)
                                    .ok()
                                    .map(|dt| dt.with_timezone(&Utc));
                                if let Some(desired_dt) = desired_once {
                                    if existing_dt != Some(desired_dt) {
                                        let desired_str =
                                            desired_dt.to_rfc3339_opts(SecondsFormat::Secs, true);
                                        if let Err(e) = update_trigger_runtime_fields(
                                            &self.node,
                                            node_did,
                                            trigger_id,
                                            TriggerRuntimeUpdate {
                                                last_fired_source_doc_id: None,
                                                next_run_at: Some(desired_str.clone()),
                                                last_attempt_at: None,
                                                last_status: None,
                                                last_error: None,
                                                fire_count_delta: None,
                                            },
                                        )
                                        .await
                                        {
                                            earliest_wake =
                                                min_duration(earliest_wake, self.tick_every);
                                            tracing::warn!(
                                                trigger_id = %trigger_id,
                                                error = %e,
                                                "failed to update edited one-shot Trigger.next_run_at; will retry next tick"
                                            );
                                            continue;
                                        }
                                        self.retry_state
                                            .lock()
                                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                                            .cached_next_run_at
                                            .insert(
                                                resolved.trigger_doc_id.clone(),
                                                desired_str.clone(),
                                            );
                                        desired_str
                                    } else {
                                        self.retry_state
                                            .lock()
                                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                                            .cached_next_run_at
                                            .insert(resolved.trigger_doc_id.clone(), s.clone());
                                        s
                                    }
                                } else {
                                    self.retry_state
                                        .lock()
                                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                                        .cached_next_run_at
                                        .insert(resolved.trigger_doc_id.clone(), s.clone());
                                    s
                                }
                            }
                            Ok(TriggerCursor::Active(None)) => {
                                let seeded_dt =
                                    match gents_documents::automation::seed_schedule_next_run_at(
                                        &resolved.cadence,
                                        now,
                                    ) {
                                        Ok(next) => next,
                                        Err(e) => {
                                            earliest_wake =
                                                min_duration(earliest_wake, self.tick_every);
                                            tracing::warn!(
                                                trigger_id = %trigger_id,
                                                error = %e,
                                                "failed to compute initial Trigger.next_run_at; skipping this tick"
                                            );
                                            continue;
                                        }
                                    };
                                let seeded = seeded_dt.to_rfc3339_opts(SecondsFormat::Secs, true);
                                if let Err(e) = update_trigger_runtime_fields(
                                    &self.node,
                                    node_did,
                                    trigger_id,
                                    TriggerRuntimeUpdate {
                                        last_fired_source_doc_id: None,
                                        next_run_at: Some(seeded.clone()),
                                        last_attempt_at: None,
                                        last_status: None,
                                        last_error: None,
                                        fire_count_delta: None,
                                    },
                                )
                                .await
                                {
                                    earliest_wake = min_duration(earliest_wake, self.tick_every);
                                    tracing::warn!(
                                        trigger_id = %trigger_id,
                                        error = %e,
                                        "failed to seed Trigger.next_run_at on first-seen; \
                                         will retry next tick"
                                    );
                                    continue;
                                }
                                self.retry_state
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                                    .cached_next_run_at
                                    .insert(resolved.trigger_doc_id.clone(), seeded.clone());
                                seeded
                            }
                            Err(e) => {
                                earliest_wake = min_duration(earliest_wake, self.tick_every);
                                tracing::warn!(
                                    trigger_id = %trigger_id,
                                    error = %e,
                                    "failed to load Trigger.next_run_at; skipping this tick"
                                );
                                continue;
                            }
                        };

                        let parsed = match DateTime::parse_from_rfc3339(&next_run_at) {
                            Ok(dt) => dt.with_timezone(&Utc),
                            Err(e) => {
                                tracing::warn!(
                                    trigger_id = %trigger_id,
                                    next_run_at = %next_run_at,
                                    error = %e,
                                    "Trigger.next_run_at is not valid RFC3339; skipping"
                                );
                                continue;
                            }
                        };

                        let key = (trigger_id.clone(), next_run_at.clone());
                        let backoff_until = {
                            let mut state = self
                                .retry_state
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            state.prune_stale_backoffs_for_trigger(trigger_id, &next_run_at);
                            state.backoffs.get(&key).map(|entry| entry.retry_after)
                        };

                        if parsed > now {
                            let wait = (parsed - now).to_std().unwrap_or_default();
                            earliest_wake = min_duration(earliest_wake, wait);
                            continue;
                        }

                        if let Some(retry_after) = backoff_until {
                            if retry_after > now_instant {
                                earliest_wake =
                                    min_duration(earliest_wake, retry_after - now_instant);
                                continue;
                            }
                        }

                        let fired_at = now.to_rfc3339_opts(SecondsFormat::Secs, true);
                        let (_, logical_trigger_id) =
                            gents_protocol::trigger_delivery::split_scoped_automation_key(
                                trigger_id,
                            );
                        let event_vars = serde_json::json!({
                            "fired_at": fired_at,
                            "trigger_id": logical_trigger_id,
                            "trigger_kind": "schedule",
                        });

                        let advanced_next_run_at =
                            match gents_documents::automation::advance_schedule_next_run_at(
                                &resolved.cadence,
                                parsed,
                                now,
                            ) {
                                Ok(next) => next,
                                Err(e) => {
                                    earliest_wake = min_duration(earliest_wake, self.tick_every);
                                    tracing::warn!(
                                        trigger_id = %trigger_id,
                                        error = %e,
                                        "failed to compute advanced Trigger.next_run_at; skipping this tick"
                                    );
                                    continue;
                                }
                            };
                        let advanced_next_run_at_str = advanced_next_run_at
                            .map(|next| next.to_rfc3339_opts(SecondsFormat::Secs, true));
                        let disarm_once = advanced_next_run_at.is_none();
                        let last_attempt_at = now.to_rfc3339_opts(SecondsFormat::Nanos, true);

                        let node_for_callback = self.node.clone();
                        let trigger_id_for_callback = trigger_id.clone();
                        let trigger_doc_id_for_callback = resolved.trigger_doc_id.clone();
                        let owner_for_callback = node_did.to_owned();
                        let retry_state = self.retry_state.clone();
                        let advance_wake = self.advance_wake.clone();
                        let backoff_base = self.failure_backoff_base;
                        let backoff_max = self.failure_backoff_max;
                        let occurrence_next_run_at = next_run_at.clone();

                        return Some(FireIntent {
                            trigger_id: Some(trigger_id.clone()),
                            trigger_kind: TriggerKind::Schedule,
                            task: resolved.task.clone(),
                            concurrency: resolved.concurrency,
                            event_vars,
                            doc_vars: None,
                            correlation: None,
                            group_vars: None,
                            trigger_context: None,
                            args_vars: None,
                            durable_fire_key:
                                gents_protocol::trigger_delivery::schedule_occurrence_key(
                                    trigger_id,
                                    &next_run_at,
                                ),
                            pre_materialized_request_id: None,
                            event_source_generation: None,
                            manual_command_run: None,
                            on_result: Box::new(move |result| {
                                let mut pending_guard = None;
                                let mut should_disarm = false;
                                let advance_outcome = match &result {
                                    FireResult::Fired { request_id: id } => {
                                        tracing::debug!(
                                            trigger_id = %trigger_id_for_callback,
                                            fired = %id,
                                            "schedule fire materialized"
                                        );
                                        Some((
                                            "fired",
                                            Some(1),
                                            disarm_once,
                                            disarm_once.then(|| id.clone()),
                                        ))
                                    }
                                    FireResult::CommandStarted { run_id: id } => {
                                        tracing::debug!(
                                            trigger_id = %trigger_id_for_callback,
                                            fired = %id,
                                            "schedule fire materialized"
                                        );
                                        Some(("fired", Some(1), disarm_once, None))
                                    }
                                    FireResult::Duplicate { request_id: id } => Some((
                                        "duplicate",
                                        None,
                                        disarm_once,
                                        disarm_once.then(|| id.clone()),
                                    )),
                                    FireResult::Skipped { .. } if !disarm_once => {
                                        Some(("skipped", None, false, None))
                                    }
                                    FireResult::Skipped { .. }
                                    | FireResult::Errored { .. }
                                    | FireResult::Rejected { .. }
                                    | FireResult::BudgetExhausted { .. } => None,
                                };
                                let updates = if let Some((
                                    status,
                                    fire_count_delta,
                                    disarm,
                                    disarmed_request_id,
                                )) = advance_outcome
                                {
                                    should_disarm = disarm;
                                    retry_state
                                        .lock()
                                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                                        .record_pending_advance(
                                            &trigger_id_for_callback,
                                            &trigger_doc_id_for_callback,
                                            occurrence_next_run_at.clone(),
                                            advanced_next_run_at,
                                            advanced_next_run_at_str.clone(),
                                        );
                                    pending_guard = Some(PendingAdvanceGuard::new(
                                        retry_state.clone(),
                                        advance_wake.clone(),
                                        trigger_id_for_callback.clone(),
                                        trigger_doc_id_for_callback.clone(),
                                    ));
                                    TriggerRuntimeUpdate {
                                        last_fired_source_doc_id: disarmed_request_id,
                                        next_run_at: advanced_next_run_at_str.clone(),
                                        last_attempt_at: Some(last_attempt_at.clone()),
                                        last_status: Some(status.to_string()),
                                        last_error: None,
                                        fire_count_delta,
                                    }
                                } else {
                                    retry_state
                                        .lock()
                                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                                        .record_failure_backoff(
                                            &trigger_id_for_callback,
                                            &occurrence_next_run_at,
                                            backoff_base,
                                            backoff_max,
                                        );
                                    match &result {
                                        FireResult::Skipped { .. } => TriggerRuntimeUpdate {
                                            last_fired_source_doc_id: None,
                                            next_run_at: None,
                                            last_attempt_at: Some(last_attempt_at.clone()),
                                            last_status: Some("skipped".to_string()),
                                            last_error: None,
                                            fire_count_delta: None,
                                        },
                                        FireResult::Errored { error }
                                        | FireResult::Rejected { error } => TriggerRuntimeUpdate {
                                            last_fired_source_doc_id: None,
                                            next_run_at: None,
                                            last_attempt_at: Some(last_attempt_at.clone()),
                                            last_status: Some("error".to_string()),
                                            last_error: Some(error.clone()),
                                            fire_count_delta: None,
                                        },
                                        FireResult::BudgetExhausted { reason } => {
                                            TriggerRuntimeUpdate {
                                                last_fired_source_doc_id: None,
                                                next_run_at: None,
                                                last_attempt_at: Some(last_attempt_at.clone()),
                                                last_status: Some(
                                                    gents_documents::BUDGET_EXHAUSTED_STATUS
                                                        .to_string(),
                                                ),
                                                last_error: Some(reason.clone()),
                                                fire_count_delta: None,
                                            }
                                        }
                                        _ => unreachable!(),
                                    }
                                };
                                nuclei::spawn(async move {
                                    let write_result = if should_disarm {
                                        disarm_one_shot_trigger_runtime_fields(
                                            &node_for_callback,
                                            &owner_for_callback,
                                            &trigger_id_for_callback,
                                            &occurrence_next_run_at,
                                            updates,
                                        )
                                        .await
                                    } else {
                                        update_trigger_runtime_fields(
                                            &node_for_callback,
                                            &owner_for_callback,
                                            &trigger_id_for_callback,
                                            updates,
                                        )
                                        .await
                                    };
                                    match write_result {
                                        Ok(()) => {
                                            if let Some(mut guard) = pending_guard {
                                                let cache_diverged = {
                                                    let mut state =
                                                        retry_state.lock().unwrap_or_else(
                                                            |poisoned| poisoned.into_inner(),
                                                        );
                                                    state
                                                        .pending_advances
                                                        .remove(&trigger_id_for_callback);
                                                    guard.disarm();
                                                    state.clear_trigger_backoffs(
                                                        &trigger_id_for_callback,
                                                    );
                                                    if should_disarm {
                                                        state.disarmed_once.insert(
                                                            trigger_id_for_callback.clone(),
                                                        );
                                                        false
                                                    } else {
                                                        state
                                                            .cached_next_run_at
                                                            .get(&trigger_doc_id_for_callback)
                                                            .map(String::as_str)
                                                            != advanced_next_run_at_str.as_deref()
                                                    }
                                                };
                                                if cache_diverged
                                                    || advanced_next_run_at
                                                        .is_some_and(|next| next <= Utc::now())
                                                {
                                                    advance_wake.notify_one();
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            tracing::warn!(
                                                trigger_id = %trigger_id_for_callback,
                                                error = %e,
                                                "failed to write Trigger runtime fields after fire",
                                            );
                                            let mut state = retry_state
                                                .lock()
                                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                                            state
                                                .cached_next_run_at
                                                .remove(&trigger_doc_id_for_callback);
                                            if let Some(mut guard) = pending_guard {
                                                state
                                                    .pending_advances
                                                    .remove(&trigger_id_for_callback);
                                                guard.disarm();
                                                state.record_failure_backoff(
                                                    &trigger_id_for_callback,
                                                    &occurrence_next_run_at,
                                                    backoff_base,
                                                    backoff_max,
                                                );
                                            }
                                        }
                                    }
                                })
                                .detach();
                            }),
                        });
                    }
                }

                let wait_for =
                    earliest_wake.map_or(self.tick_every, |duration| duration.min(self.tick_every));
                let wake_deadline = Instant::now() + wait_for;

                let timer_fired = loop {
                    nuclei::select! {
                        biased;
                        _ = self.cancel.cancelled() => return None,
                        changed = self.snapshot_rx.changed(), if self.snapshot_open => {
                            if changed.is_err() {
                                self.snapshot_open = false;
                            }
                            self.visible_schedules.clear();
                            let latest = self.snapshot_rx.borrow().clone();
                            let mut state = self
                                .retry_state
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            state.cached_next_run_at.clear();
                            state
                                .disarmed_once
                                .retain(|trigger_id| latest.active_schedules().contains_key(trigger_id));
                            break false;
                        }
                        batch = async {
                            match self.subscription.as_mut() {
                                Some(subscription) => subscription.recv().await,
                                None => std::future::pending().await,
                            }
                        } => {
                            match batch {
                                None => {
                                    self.subscription = None;
                                    self.visible_schedules.clear();
                                    break false;
                                }
                                Some(batch) => {
                                    if self.should_wake_on_batch(&snapshot, batch).await {
                                        break false;
                                    }
                                }
                            }
                        }
                        _ = self.advance_wake.notified() => break false,
                        _ = nuclei::time::sleep_until(wake_deadline) => {
                            self.visible_schedules.clear();
                            break true;
                        }
                    }
                };
                #[cfg(test)]
                if timer_fired {
                    if let Some(tx) = &self.idle_ticks_tx {
                        tx.send_modify(|ticks| *ticks += 1);
                    }
                }
                #[cfg(not(test))]
                let _ = timer_fired;
            }
        })
    }
}

#[cfg(test)]
mod tests;
