use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};
use std::collections::{BTreeMap, VecDeque};
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;
use chrono::{DateTime, SecondsFormat, Utc};
use defra_node::Node as EmbeddedNode;
use nuclei::sync::watch;
use nuclei::sync::CancellationToken;
use nuclei::time::MissedTickBehavior;

use crate::triggers::runtime_snapshot::ActiveRuntimeSnapshot;
use crate::triggers::snapshot_observer::RuntimeSnapshotObserver;
use gents_session::request::event_delivery::{
    EventDeliveryRuntimeContract, EventDeliverySourceContract,
};
use gents_store::subscription_source::UpdateSubscriptionSource;

use super::{FireIntent, TriggerSource};
use gents_documents::task_delivery::TriggerKind;

mod durable;
#[cfg(test)]
pub(in crate::triggers::engine) use durable::ensure_trigger_arrival_cursor;

const SEEN_DOCS_SEED_MAX_ATTEMPTS: usize = 20;
const SEEN_DOCS_SEED_RETRY_DELAY: Duration = Duration::from_millis(100);
const EVENT_SOURCE_RESCAN_INTERVAL: Duration = Duration::from_secs(5);
const GROUP_STARTUP_PAGE_BUDGET: usize = 1;
const GROUP_DUE_RECONCILE_BUDGET: usize = 16;
const MAX_ACTIVE_GROUP_TIMERS: usize = 4096;
const MAX_DORMANT_GROUP_TIMERS: usize = 4096;

/// Runtime-filled tool fields are never required (surface validation refuses
/// `fill` with `required`), so an absent or null source value leaves the fill
/// unset and the fire proceeds; the consuming tool decides whether it can run
/// without that value.
fn captured_source_field(doc: &serde_json::Value, field: &str) -> anyhow::Result<Option<String>> {
    let Some(value) = doc.get(field) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    if field == "requester_did" {
        let Some(text) = value.as_str() else {
            anyhow::bail!("runtime-filled source field `requester_did` must be a non-empty string");
        };
        if text.trim().is_empty() {
            anyhow::bail!("runtime-filled source field `requester_did` must be non-empty");
        }
        return Ok(Some(text.to_owned()));
    }
    let canonical = match value {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Number(number) => number.to_string(),
        serde_json::Value::Bool(flag) => flag.to_string(),
        _ => anyhow::bail!(
            "runtime-filled source field `{field}` must be a string, number, or boolean"
        ),
    };
    Ok(Some(canonical))
}

#[cfg(test)]
pub(super) use super::event_delivery::group_candidate_eligible;
use super::event_delivery::{self, Delivery, GroupOutcome, GROUP_RECOVERY_PAGE_SIZE};

fn take_due_group_batch(
    mut due: Vec<GroupTrackingKey>,
    cursor: &mut usize,
) -> Vec<GroupTrackingKey> {
    due.sort_by(|left, right| {
        left.consumer_key
            .cmp(&right.consumer_key)
            .then_with(|| left.correlation.cmp(&right.correlation))
    });
    if due.is_empty() {
        return Vec::new();
    }
    let start = *cursor % due.len();
    let count = due.len().min(GROUP_DUE_RECONCILE_BUDGET);
    let batch = (0..count)
        .map(|offset| due[(start + offset) % due.len()].clone())
        .collect();
    *cursor = (start + count) % due.len();
    batch
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct GroupTrackingKey {
    consumer_key: String,
    correlation: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SourceDocumentKey {
    source_collection: String,
    source_doc_id: String,
}

#[derive(Debug, Clone)]
struct GroupTimer {
    first_seen: DateTime<Utc>,
    last_touched: Instant,
    dormant: bool,
    quiesced: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ActorTriggerKey {
    collection: String,
    trigger_id: String,
    actor_did: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SuppressedDocKey {
    collection: String,
    trigger_id: String,
    actor_did: String,
    doc_id: String,
}

#[derive(Default)]
struct DeliveryBuild {
    intents: Vec<FireIntent>,
    correlation_pending: bool,
    unsettled: bool,
    settled_triggers: Vec<(String, String)>,
    deferred: Vec<(String, String)>,
}

pub struct EventSource {
    durable_checkpoint: Option<durable::PendingCheckpoint>,
    durable_ready: bool,
    parked_arrivals: RapidHashMap<String, durable::ParkedArrival>,
    settled_cursors: RapidHashMap<String, (String, RapidHashSet<u64>)>,
    last_refusal_scan: Option<Instant>,
    durable_after_trigger: Option<String>,
    runtime_observer: Option<Arc<dyn RuntimeSnapshotObserver>>,
    snapshot_rx: watch::Receiver<Arc<ActiveRuntimeSnapshot>>,
    node: Arc<EmbeddedNode>,
    subscription_source: Arc<dyn UpdateSubscriptionSource>,
    subscription: Option<gents_store::subscription_source::ChangeSubscription>,
    subscribed_collections: RapidHashSet<String>,
    dirty_collections: RapidHashSet<String>,
    desired_collections: RapidHashSet<String>,
    subscription_seed_failures: BTreeMap<String, String>,
    reconciled_generation: u64,
    cancel: CancellationToken,
    source_schema_cache: SourceSchemaCache,
    collection_id_to_name: RapidHashMap<String, String>,
    seen_docs: RapidHashMap<ActorTriggerKey, RapidHashSet<String>>,
    suppressed_docs: RapidHashMap<SuppressedDocKey, u64>,
    startup_deferred_documents: RapidHashSet<SourceDocumentKey>,
    pub(super) deferrals: super::deferred_delivery::DeferralWatch,
    pending_intents: Mutex<VecDeque<FireIntent>>,
    pending_runtime_writes: Arc<Mutex<Vec<nuclei::sync::oneshot::Receiver<()>>>>,
    group_timers: Arc<Mutex<RapidHashMap<GroupTrackingKey, GroupTimer>>>,
    group_due_cursor: usize,
    group_recovery_cursor: usize,
    group_page_cursors: RapidHashMap<String, String>,
    group_trigger_fingerprints: RapidHashMap<String, String>,
    #[cfg(test)]
    group_recovery_page_queries: AtomicUsize,
    #[cfg(test)]
    group_membership_queries: AtomicUsize,
    #[cfg(test)]
    seed_failure_tx: Option<watch::Sender<usize>>,
    #[cfg(test)]
    idle_listen_tx: Option<watch::Sender<usize>>,
    unacknowledged_cleanup: gents_store::drop_cleanup::CleanupTracker,
    /// Periodic live rescan that closes the lossy-subscription gap; the
    /// interval is stored so busy `next_fire()` calls do not reset the cadence.
    rescan_tick: nuclei::time::Interval,
    rescan_interval: Duration,
}

/// Per-source-collection cache of projectable field names from GraphQL
/// introspection; entries are never invalidated because the active schema for
/// a collection is stable across the runtime's lifetime.
///
/// Filtering: DefraDB introspection exposes auto-generated fields (aggregates
/// like `_count`, `_sum`, and per-field wrappers) that cannot be selected in a
/// plain projection; anything starting with `_` or an upper-case aggregate
/// keyword is dropped.
#[derive(Default)]
pub(crate) struct SourceSchemaCache {
    by_collection: nuclei::sync::Mutex<RapidHashMap<String, Vec<String>>>,
}

impl SourceSchemaCache {
    pub(crate) async fn fields_for(
        &self,
        collection: &str,
        node: &EmbeddedNode,
    ) -> anyhow::Result<Vec<String>> {
        gents_store::graphql::validate_collection_identifier(collection)?;
        gents_documents::reject_protected_collection_name(collection)?;
        let mut guard = self.by_collection.lock().await;
        if let Some(fields) = guard.get(collection) {
            return Ok(fields.clone());
        }
        let response = gents_store::graphql::graphql_with_transaction_retry(
            node,
            &source_fields_query(collection)?,
            "introspect",
        )
        .await
        .with_context(|| format!("introspect {collection}"))?;
        let fields = source_fields_from(response.data.as_ref(), collection)?;
        guard.insert(collection.to_string(), fields.clone());
        Ok(fields)
    }
}

/// Checks whether the source document's tenant (when its collection declares
/// `tenant_id` and the document carries a non-empty `tenant_id`) is active on
/// `node`. Non-tenant-scoped collections and node-tier documents return `true`;
/// suspended tenant documents return `false` so `decide_actor_probe` skips
/// delivery (`SkipTenantSuspended`).
pub(crate) async fn source_doc_tenant_active(
    schema_cache: &SourceSchemaCache,
    node: &Arc<EmbeddedNode>,
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    collection: &str,
    doc_id: &str,
) -> bool {
    let Ok(fields) = schema_cache.fields_for(collection, node).await else {
        return true;
    };
    if !fields.iter().any(|field| field == "tenant_id") {
        return true;
    }
    let query = format!(
        r#"{{ {collection}(filter: {{ _docID: {{ _eq: "{}" }} }}, limit: 1) {{ tenant_id }} }}"#,
        gents_store::graphql::escape_graphql_string(doc_id),
    );
    let Ok(response) = access.execute(&query).await else {
        return false;
    };
    let rows = gents_protocol::graphql::graphql_rows_from_response(&response, collection);
    let Some(row) = rows.first() else {
        return true;
    };
    let tenant_id = row
        .get("tenant_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    if tenant_id.is_empty() {
        return true;
    }
    gents_store::identity::is_tenant_active(node, node_did, tenant_id)
        .await
        .unwrap_or(false)
}

/// The introspection query for a collection's own fields. `collection` names
/// a live document collection, not an arbitrary string, so it is validated
/// before being spliced in and escaped as the string literal it fills.
pub(crate) fn source_fields_query(collection: &str) -> anyhow::Result<String> {
    gents_store::graphql::validate_collection_identifier(collection)?;
    gents_documents::reject_protected_collection_name(collection)?;
    Ok(format!(
        r#"query {{
            __type(name: "{}") {{
                fields {{ name }}
            }}
        }}"#,
        gents_store::graphql::escape_graphql_string(collection)
    ))
}

pub(crate) fn source_fields_from(
    data: Option<&serde_json::Value>,
    collection: &str,
) -> anyhow::Result<Vec<String>> {
    let Some(fields) = data
        .and_then(|d| d.get("__type"))
        .and_then(|t| t.get("fields"))
        .and_then(serde_json::Value::as_array)
    else {
        anyhow::bail!("introspection returned no fields for {}", collection);
    };
    Ok(fields
        .iter()
        .filter_map(|f| f.get("name").and_then(|n| n.as_str()).map(str::to_string))
        .filter(|name| !name.starts_with('_'))
        .filter(|name| {
            !gents_store::config_client::schema_introspection::is_aggregate_pseudo_field(name)
        })
        .collect())
}

fn event_source_rescan_tick(interval: Duration) -> nuclei::time::Interval {
    let interval = if interval.is_zero() {
        EVENT_SOURCE_RESCAN_INTERVAL
    } else {
        interval
    };
    let mut tick = nuclei::time::interval(interval);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    tick
}

impl EventSource {
    pub fn new(
        snapshot_rx: watch::Receiver<Arc<ActiveRuntimeSnapshot>>,
        node: Arc<EmbeddedNode>,
        cancel: CancellationToken,
    ) -> Self {
        Self::with_subscription_source(node.clone(), snapshot_rx, node, cancel)
    }

    pub fn with_subscription_source(
        subs: Arc<dyn UpdateSubscriptionSource>,
        snapshot_rx: watch::Receiver<Arc<ActiveRuntimeSnapshot>>,
        node: Arc<EmbeddedNode>,
        cancel: CancellationToken,
    ) -> Self {
        Self {
            runtime_observer: None,
            snapshot_rx,
            node,
            subscription_source: subs,
            subscription: None,
            subscribed_collections: RapidHashSet::new(),
            dirty_collections: RapidHashSet::new(),
            desired_collections: RapidHashSet::new(),
            subscription_seed_failures: BTreeMap::new(),
            reconciled_generation: 0,
            cancel,
            source_schema_cache: SourceSchemaCache::default(),
            collection_id_to_name: RapidHashMap::new(),
            durable_checkpoint: None,
            durable_ready: true,
            parked_arrivals: RapidHashMap::new(),
            settled_cursors: RapidHashMap::new(),
            last_refusal_scan: None,
            durable_after_trigger: None,
            seen_docs: RapidHashMap::new(),
            suppressed_docs: RapidHashMap::new(),
            startup_deferred_documents: RapidHashSet::new(),
            deferrals: Default::default(),
            pending_intents: Mutex::new(VecDeque::new()),
            pending_runtime_writes: Arc::new(Mutex::new(Vec::new())),
            group_timers: Arc::new(Mutex::new(RapidHashMap::new())),
            group_due_cursor: 0,
            group_recovery_cursor: 0,
            group_page_cursors: RapidHashMap::new(),
            group_trigger_fingerprints: RapidHashMap::new(),
            #[cfg(test)]
            group_recovery_page_queries: AtomicUsize::new(0),
            #[cfg(test)]
            group_membership_queries: AtomicUsize::new(0),
            #[cfg(test)]
            seed_failure_tx: None,
            #[cfg(test)]
            idle_listen_tx: None,
            unacknowledged_cleanup: gents_store::drop_cleanup::CleanupTracker::new(),
            rescan_tick: event_source_rescan_tick(EVENT_SOURCE_RESCAN_INTERVAL),
            rescan_interval: EVENT_SOURCE_RESCAN_INTERVAL,
        }
    }

    pub fn with_runtime_observer(
        mut self,
        observer: Option<Arc<dyn RuntimeSnapshotObserver>>,
    ) -> Self {
        self.runtime_observer = observer;
        self
    }

    #[doc(hidden)]
    pub fn with_rescan_interval(mut self, interval: Duration) -> Self {
        self.rescan_tick = event_source_rescan_tick(interval);
        if !interval.is_zero() {
            self.rescan_interval = interval;
        }
        self
    }

    #[cfg(test)]
    pub(crate) fn with_seed_failure_signal(mut self, tx: watch::Sender<usize>) -> Self {
        self.seed_failure_tx = Some(tx);
        self
    }

    #[cfg(test)]
    pub(crate) fn with_idle_listen_signal(mut self, tx: watch::Sender<usize>) -> Self {
        self.idle_listen_tx = Some(tx);
        self
    }

    #[cfg(test)]
    pub(crate) fn unacknowledged_cleanup(&self) -> &gents_store::drop_cleanup::CleanupTracker {
        &self.unacknowledged_cleanup
    }

    #[cfg(test)]
    pub(crate) fn subscribed_collections(&self) -> Vec<String> {
        let mut v: Vec<String> = self.desired_collections.iter().cloned().collect();
        v.sort();
        v
    }

    #[cfg(test)]
    pub(crate) fn drop_subscription(&mut self) {
        self.subscription = None;
        self.subscribed_collections.clear();
    }

    #[cfg(test)]
    pub(super) fn is_durable_ready(&self) -> bool {
        self.durable_ready
    }

    #[cfg(test)]
    pub(super) fn dirty_collection_names(&self) -> Vec<String> {
        let mut names = self.dirty_collections.iter().cloned().collect::<Vec<_>>();
        names.sort();
        names
    }

    fn ready_collections(&self) -> RapidHashSet<String> {
        self.desired_collections
            .iter()
            .filter(|collection| !self.subscription_seed_failures.contains_key(*collection))
            .cloned()
            .collect()
    }

    fn mark_all_ready_dirty(&mut self) {
        let ready = self.ready_collections();
        self.dirty_collections.extend(ready);
    }

    fn open_subscription(&mut self) -> bool {
        let ready = self.ready_collections();
        if ready.is_empty() {
            self.subscription = None;
            self.subscribed_collections.clear();
            return false;
        }
        let mut sorted_ready = ready.iter().map(String::as_str).collect::<Vec<_>>();
        sorted_ready.sort_unstable();
        match gents_store::subscription_source::collection_ids(
            &self.node,
            sorted_ready.iter().copied(),
        ) {
            Ok(ids) => {
                self.subscription = Some(self.subscription_source.subscribe_changes(ids));
                self.subscribed_collections = ready;
                true
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    "event source failed to resolve collection IDs for change subscription; retrying on tick"
                );
                self.subscription = None;
                self.subscribed_collections.clear();
                false
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn group_recovery_page_query_count(&self) -> usize {
        self.group_recovery_page_queries.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn group_membership_query_count(&self) -> usize {
        self.group_membership_queries.load(Ordering::Relaxed)
    }

    pub(crate) async fn reconcile_subscriptions(&mut self, snapshot: &ActiveRuntimeSnapshot) {
        // Resolve-time quarantine keeps identifier-invalid source
        // collections out of active_event_triggers, but this source must
        // not trust that another code path assembled the snapshot the same
        // way: names that fail the collection-identifier check never enter
        // the desired set, so no seed/rescan/probe query is built from them.
        let desired: RapidHashSet<String> = snapshot
            .active_event_triggers()
            .values()
            .map(|t| t.source_collection.clone())
            .filter(|collection| {
                match gents_store::graphql::validate_collection_identifier(collection) {
                    Ok(()) => true,
                    Err(error) => {
                        tracing::warn!(
                            source_collection = %collection,
                            generation = snapshot.generation,
                            %error,
                            "event source refusing to observe source collection: \
                             not a valid GraphQL collection identifier",
                        );
                        false
                    }
                }
            })
            .collect();

        let added: Vec<String> = desired
            .difference(&self.desired_collections)
            .cloned()
            .collect();
        for added_collection in &added {
            tracing::info!(
                source_collection = %added_collection,
                generation = snapshot.generation,
                "event source now observing source collection",
            );
        }
        for removed in self.desired_collections.difference(&desired) {
            tracing::info!(
                source_collection = %removed,
                generation = snapshot.generation,
                "event source no longer observing source collection",
            );
        }

        let active_trigger_fingerprints: RapidHashMap<String, String> = snapshot
            .active_event_triggers()
            .values()
            .filter(|t| {
                t.event_kind == "created"
                    && t.fire_mode == gents_documents::automation::EventTriggerFireMode::PerDocument
            })
            .map(|t| {
                (
                    t.trigger_id.clone(),
                    durable::trigger_settled_fingerprint(t),
                )
            })
            .collect();
        self.settled_cursors.retain(|trigger_id, (fingerprint, _)| {
            active_trigger_fingerprints
                .get(trigger_id)
                .is_some_and(|current| current == fingerprint)
        });
        let active_all_trigger_ids: RapidHashSet<&str> = snapshot
            .active_event_triggers()
            .keys()
            .map(String::as_str)
            .collect();
        self.suppressed_docs
            .retain(|key, _| active_all_trigger_ids.contains(key.trigger_id.as_str()));
        self.seen_docs
            .retain(|key, _| active_all_trigger_ids.contains(key.trigger_id.as_str()));

        for trigger in snapshot.active_event_triggers().values() {
            if trigger.event_kind != "created"
                || trigger.fire_mode
                    != gents_documents::automation::EventTriggerFireMode::PerDocument
            {
                continue;
            }
            let Ok(delivery) = Self::delivery(snapshot, trigger) else {
                continue;
            };
            let Some(selected) = snapshot.agent(&trigger.task.agent_did) else {
                tracing::warn!(
                    trigger_id = %trigger.trigger_id,
                    agent_did = %trigger.task.agent_did,
                    "arrival registration remains pending: selected event Task agent is unavailable"
                );
                continue;
            };
            let access = match identity::Did::new(&trigger.task.agent_did) {
                Ok(agent_did) => gents_store::config_client::ConfigAccess::local_managed_agent(
                    self.node.clone(),
                    agent_did,
                    selected.agent_identity.as_ref(),
                )
                .map_err(anyhow::Error::from),
                Err(error) => Err(error.into()),
            };
            let access = match access {
                Ok(access) => access,
                Err(error) => {
                    tracing::warn!(%error, trigger_id = %trigger.trigger_id, "arrival registration remains pending");
                    continue;
                }
            };
            if let Err(error) = durable::ensure_trigger_arrival_cursor(
                &access,
                delivery.owner(),
                &trigger.trigger_id,
                &trigger.source_collection,
            )
            .await
            {
                tracing::warn!(%error, trigger_id = %trigger.trigger_id, "arrival registration remains pending");
            }
        }
        self.desired_collections = desired;
        self.durable_ready = true;
        self.subscription_seed_failures
            .retain(|collection, _| self.desired_collections.contains(collection));

        let mut group_triggers = snapshot
            .active_event_triggers()
            .values()
            .filter(|trigger| {
                trigger.fire_mode == gents_documents::automation::EventTriggerFireMode::PerGroup
            })
            .cloned()
            .collect::<Vec<_>>();
        group_triggers.sort_by(|left, right| left.trigger_id.cmp(&right.trigger_id));
        let active_group_trigger_ids = group_triggers
            .iter()
            .map(|trigger| trigger.trigger_id.as_str())
            .collect::<RapidHashSet<_>>();
        let changed_group_trigger_ids = group_triggers
            .iter()
            .filter_map(|trigger| {
                let fingerprint = Self::delivery(snapshot, trigger).ok()?.config_key();
                (self.group_trigger_fingerprints.get(&trigger.trigger_id) != Some(&fingerprint))
                    .then(|| trigger.trigger_id.clone())
            })
            .collect::<RapidHashSet<_>>();
        self.group_timers
            .lock()
            .expect("group_timers mutex poisoned")
            .retain(|key, _| {
                group_triggers.iter().any(|trigger| {
                    Self::delivery(snapshot, trigger)
                        .is_ok_and(|delivery| delivery.consumer_key() == key.consumer_key)
                })
            });
        self.group_page_cursors.retain(|trigger_id, _| {
            active_group_trigger_ids.contains(trigger_id.as_str())
                && !changed_group_trigger_ids.contains(trigger_id)
        });
        self.group_trigger_fingerprints = group_triggers
            .iter()
            .filter_map(|trigger| {
                Self::delivery(snapshot, trigger)
                    .ok()
                    .map(|delivery| (trigger.trigger_id.clone(), delivery.config_key()))
            })
            .collect();

        let mut collections_to_seed = added;
        collections_to_seed.extend(self.subscription_seed_failures.keys().cloned());
        collections_to_seed.sort();
        collections_to_seed.dedup();
        for collection in collections_to_seed {
            match self
                .seed_seen_docs_for_collection_with_retry(&collection, snapshot)
                .await
            {
                Ok(()) => {
                    self.subscription_seed_failures.remove(&collection);
                }
                Err(err) => {
                    self.subscription_seed_failures
                        .insert(collection.clone(), format!("{err:#}"));
                    tracing::warn!(
                        source_collection = %collection,
                        %err,
                        "event source seed_seen_docs_for_collection failed; withholding \
                         readiness and delivery for this collection",
                    );
                }
            }
        }

        // A snapshot generation bump is not permission to full-scan every
        // source collection: admit at most one page of changed group
        // membership here, so the rotating sweep eventually covers the
        // remaining pages and triggers.
        for trigger in group_triggers
            .iter()
            .filter(|trigger| changed_group_trigger_ids.contains(&trigger.trigger_id))
            .take(GROUP_STARTUP_PAGE_BUDGET)
        {
            let mut seen = RapidHashSet::new();
            let (intents, next_cursor, complete) = self
                .recover_trigger_group_page(snapshot, trigger, None, &mut seen)
                .await;
            if complete {
                self.group_page_cursors.remove(&trigger.trigger_id);
            } else if let Some(next_cursor) = next_cursor {
                self.group_page_cursors
                    .insert(trigger.trigger_id.clone(), next_cursor);
            }
            self.pending_intents
                .lock()
                .expect("pending_intents mutex poisoned")
                .extend(intents);
        }

        let ready = self.ready_collections();
        self.dirty_collections
            .retain(|collection| ready.contains(collection));
        self.dirty_collections.extend(ready.iter().cloned());

        if ready.is_empty() {
            self.subscription = None;
            self.subscribed_collections.clear();
        } else if (self.subscription.is_none() || self.subscribed_collections != ready)
            && self.open_subscription()
        {
            tracing::info!(
                collections = ready.len(),
                generation = snapshot.generation,
                "event source opened collection-scoped ChangeSubscription",
            );
        }

        self.reconciled_generation = snapshot.generation;
        if let Some(observer) = &self.runtime_observer {
            let error = (!self.subscription_seed_failures.is_empty()).then(|| {
                format!(
                    "subscription seeding failed: {:?}",
                    self.subscription_seed_failures
                )
            });
            observer.on_event_sources_reconciled(
                snapshot.generation,
                &snapshot.configuration_fingerprint(),
                error.as_deref().map_or(Ok(()), Err),
            );
        }
    }

    async fn seed_seen_docs_for_collection(
        &mut self,
        collection: &str,
        snapshot: &ActiveRuntimeSnapshot,
    ) -> anyhow::Result<()> {
        gents_store::graphql::validate_collection_identifier(collection)?;
        let mut correlation_probes: BTreeMap<(String, Option<String>, String), Vec<String>> =
            BTreeMap::new();
        let mut actors = std::collections::BTreeSet::new();
        for trigger in snapshot
            .active_event_triggers()
            .values()
            .filter(|trigger| trigger.source_collection == collection)
        {
            actors.insert(trigger.task.agent_did.clone());
            let Some(field) = trigger
                .correlation_field
                .as_deref()
                .map(str::trim)
                .filter(|field| !field.is_empty())
            else {
                continue;
            };
            correlation_probes
                .entry((
                    trigger.task.agent_did.clone(),
                    trigger.filter.clone(),
                    field.to_string(),
                ))
                .or_default()
                .push(trigger.trigger_id.clone());
        }
        for (_, _, field) in correlation_probes.keys() {
            gents_store::graphql::validate_graphql_name(field)?;
        }
        let mut triggers_by_actor: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for trigger in snapshot
            .active_event_triggers()
            .values()
            .filter(|trigger| trigger.source_collection == collection)
        {
            triggers_by_actor
                .entry(trigger.task.agent_did.clone())
                .or_default()
                .push(trigger.trigger_id.clone());
        }
        let mut visible_by_actor: BTreeMap<String, RapidHashSet<String>> = BTreeMap::new();
        let mut deferred_by_doc: RapidHashMap<String, RapidHashSet<String>> = RapidHashMap::new();
        for actor in actors {
            let access = self.agent_access(snapshot, &actor)?;
            let rows = nuclei::select! {
                biased;
                _ = self.cancel.cancelled() => anyhow::bail!("event source seeding cancelled"),
                rows = super::event_delivery::source_scan::load_source_rows(&access, collection,
                    (collection == "CallbackResult").then_some("parent_linked"), None) => rows?,
            };
            let actor_seen = visible_by_actor.entry(actor.clone()).or_default();
            for row in rows {
                let id = row["_docID"]
                    .as_str()
                    .context("event source seed lacks document ID")?;
                if collection == "CallbackResult" && row["parent_linked"].as_bool() != Some(true) {
                    let pending = triggers_by_actor.get(&actor).into_iter().flatten().cloned();
                    deferred_by_doc
                        .entry(id.to_owned())
                        .or_default()
                        .extend(pending);
                } else {
                    actor_seen.insert(id.to_owned());
                }
            }
        }
        for ((actor, filter, field), correlated_trigger_ids) in correlation_probes {
            let access = self.agent_access(snapshot, &actor)?;
            let filter = filter
                .as_deref()
                .map(str::trim)
                .filter(|filter| !filter.is_empty())
                .unwrap_or("{}");
            gents_store::graphql::validate_graphql_filter_fragment(filter)?;
            let rows = nuclei::select! {
                biased;
                _ = self.cancel.cancelled() => anyhow::bail!("event source correlation seeding cancelled"),
                rows = super::event_delivery::source_scan::load_source_rows(&access, collection, Some(&field), Some(filter)) => rows?,
            };
            for row in rows {
                let correlation = row
                    .get(&field)
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty());
                let pending: Vec<&String> = match correlation {
                    None => correlated_trigger_ids.iter().collect(),
                    Some(_) => Vec::new(),
                };
                if !pending.is_empty() {
                    if let Some(doc_id) = row.get("_docID").and_then(serde_json::Value::as_str) {
                        deferred_by_doc
                            .entry(doc_id.to_string())
                            .or_default()
                            .extend(pending.into_iter().cloned());
                    }
                }
            }
        }
        for doc_id in deferred_by_doc.keys() {
            self.startup_deferred_documents.insert(SourceDocumentKey {
                source_collection: collection.to_owned(),
                source_doc_id: doc_id.clone(),
            });
        }
        for (actor, actor_doc_ids) in visible_by_actor {
            let Some(actor_triggers) = triggers_by_actor.get(&actor) else {
                continue;
            };
            for trigger_id in actor_triggers {
                let entry = self
                    .seen_docs
                    .entry(ActorTriggerKey {
                        collection: collection.to_owned(),
                        trigger_id: trigger_id.clone(),
                        actor_did: actor.clone(),
                    })
                    .or_default();
                for doc_id in &actor_doc_ids {
                    let is_deferred_for_trigger = deferred_by_doc
                        .get(doc_id)
                        .is_some_and(|pending| pending.contains(trigger_id));
                    if !is_deferred_for_trigger {
                        entry.insert(doc_id.clone());
                    }
                }
            }
        }
        let deferred = deferred_by_doc.len();
        if deferred > 0 {
            tracing::debug!(
                source_collection = %collection,
                deferred_docs = deferred,
                "event source left pre-existing docs with incomplete correlation eligible for a follow-up update",
            );
        }
        Ok(())
    }

    async fn seed_seen_docs_for_collection_with_retry(
        &mut self,
        collection: &str,
        snapshot: &ActiveRuntimeSnapshot,
    ) -> anyhow::Result<()> {
        let mut last_error = None;
        for attempt in 1..=SEEN_DOCS_SEED_MAX_ATTEMPTS {
            anyhow::ensure!(
                !self.cancel.is_cancelled(),
                "event source seeding cancelled"
            );
            match self
                .seed_seen_docs_for_collection(collection, snapshot)
                .await
            {
                Ok(()) => return Ok(()),
                Err(error) => {
                    last_error = Some(error);
                    #[cfg(test)]
                    if let Some(tx) = &self.seed_failure_tx {
                        tx.send_modify(|failures| *failures += 1);
                    }
                }
            }
            if attempt < SEEN_DOCS_SEED_MAX_ATTEMPTS {
                nuclei::select! {
                    biased;
                    _ = self.cancel.cancelled() => anyhow::bail!("event source seeding cancelled"),
                    _ = nuclei::time::sleep(SEEN_DOCS_SEED_RETRY_DELAY) => {}
                }
            }
        }
        Err(last_error.expect("seed retry loop always attempts at least once"))
    }

    #[cfg(test)]
    pub(super) fn has_seen(&self, collection: &str, doc_id: &str) -> bool {
        self.seen_docs
            .iter()
            .any(|(key, docs)| key.collection == collection && docs.contains(doc_id))
    }

    fn has_seen_trigger_for_actor(
        &self,
        collection: &str,
        trigger_id: &str,
        actor_did: &str,
        doc_id: &str,
    ) -> bool {
        self.seen_docs
            .get(&ActorTriggerKey {
                collection: collection.to_owned(),
                trigger_id: trigger_id.to_owned(),
                actor_did: actor_did.to_owned(),
            })
            .is_some_and(|docs| docs.contains(doc_id))
    }

    fn mark_trigger_seen_for_actor(
        &mut self,
        collection: &str,
        trigger_id: &str,
        actor_did: &str,
        doc_id: &str,
    ) {
        self.seen_docs
            .entry(ActorTriggerKey {
                collection: collection.to_owned(),
                trigger_id: trigger_id.to_owned(),
                actor_did: actor_did.to_owned(),
            })
            .or_default()
            .insert(doc_id.to_owned());
        self.suppressed_docs.remove(&SuppressedDocKey {
            collection: collection.to_owned(),
            trigger_id: trigger_id.to_owned(),
            actor_did: actor_did.to_owned(),
            doc_id: doc_id.to_owned(),
        });
    }

    pub(super) fn is_suppressed_at_rev(
        &self,
        collection: &str,
        trigger_id: &str,
        actor_did: &str,
        doc_id: &str,
        auth_rev: u64,
    ) -> bool {
        self.suppressed_docs.get(&SuppressedDocKey {
            collection: collection.to_owned(),
            trigger_id: trigger_id.to_owned(),
            actor_did: actor_did.to_owned(),
            doc_id: doc_id.to_owned(),
        }) == Some(&auth_rev)
    }

    pub(super) fn mark_suppressed_at_rev(
        &mut self,
        collection: &str,
        trigger_id: &str,
        actor_did: &str,
        doc_id: &str,
        auth_rev: u64,
    ) {
        self.suppressed_docs.insert(
            SuppressedDocKey {
                collection: collection.to_owned(),
                trigger_id: trigger_id.to_owned(),
                actor_did: actor_did.to_owned(),
                doc_id: doc_id.to_owned(),
            },
            auth_rev,
        );
    }

    pub(super) fn clear_suppressed(
        &mut self,
        collection: &str,
        trigger_id: &str,
        actor_did: &str,
        doc_id: &str,
    ) {
        self.suppressed_docs.remove(&SuppressedDocKey {
            collection: collection.to_owned(),
            trigger_id: trigger_id.to_owned(),
            actor_did: actor_did.to_owned(),
            doc_id: doc_id.to_owned(),
        });
    }

    pub(super) fn agent_access(
        &self,
        snapshot: &ActiveRuntimeSnapshot,
        agent_did: &str,
    ) -> anyhow::Result<gents_store::config_client::ConfigAccess> {
        let agent = snapshot
            .agent(agent_did)
            .with_context(|| format!("event source Agent {agent_did} is unavailable"))?;
        Ok(
            gents_store::config_client::ConfigAccess::local_managed_agent(
                self.node.clone(),
                identity::Did::new(agent_did)?,
                agent.agent_identity.as_ref(),
            )?,
        )
    }

    fn commit_delivery_seen_state(
        &mut self,
        collection: &str,
        doc_id: &str,
        build: &DeliveryBuild,
    ) {
        for (trigger_id, actor_did) in &build.settled_triggers {
            self.deferrals.settled(collection, doc_id, trigger_id);
            self.mark_trigger_seen_for_actor(collection, trigger_id, actor_did, doc_id);
        }
        if build.correlation_pending || build.unsettled {
            for (trigger_id, field) in &build.deferred {
                self.deferrals
                    .deferred(collection, doc_id, trigger_id, field);
            }
        } else {
            self.deferrals.settled_document(collection, doc_id);
            self.startup_deferred_documents.remove(&SourceDocumentKey {
                source_collection: collection.to_owned(),
                source_doc_id: doc_id.to_owned(),
            });
        }
    }

    async fn resolve_collection_name(&mut self, collection_id: &str) -> Option<String> {
        if let Some(name) = self.collection_id_to_name.get(collection_id) {
            return Some(name.clone());
        }

        let names = match self.node.list_collections() {
            Ok(names) => names,
            Err(e) => {
                tracing::warn!(
                    collection_id = %collection_id,
                    error = %e,
                    "event source failed to list collections; dropping event",
                );
                return None;
            }
        };

        for name in names {
            let def = match self.node.get_collection(&name) {
                Ok(Some(def)) => def,
                Ok(None) => continue,
                Err(e) => {
                    tracing::warn!(
                        name = %name,
                        error = %e,
                        "event source failed to fetch collection definition while resolving id",
                    );
                    continue;
                }
            };
            self.collection_id_to_name
                .insert(def.collection_id.clone(), def.name.clone());
        }

        self.collection_id_to_name.get(collection_id).cloned()
    }

    /// Run the trigger's `filter` against the source doc, narrowed by
    /// `_docID`, via a `limit: 1` probe. Returns `Ok(true)` when the doc
    /// matches, `Ok(false)` when it doesn't, and `Err` when the probe query
    /// itself errored — the caller treats errors as "skip this fire" so a
    /// transient GraphQL failure doesn't brick the source.
    ///
    /// Trust boundary, one defense per interpolation position:
    /// `source_collection` is validated as a collection identifier, the
    /// `_docID` from the event payload is escaped, and `trigger.filter` —
    /// spliced in whole as an object fragment, where escaping would break
    /// the syntax — is checked as a balanced filter object. A break-out has
    /// to close an `]`, `}` or `)` it never opened, which is that check
    /// rejects.
    ///
    /// The CLI apply probe is not a substitute: it executes the filter
    /// rather than validating it, in a different embedding than this one.
    async fn probe_filter(
        &self,
        access: &gents_store::config_client::ConfigAccess,
        source_doc_id: &str,
        trigger: &gents_documents::automation::ResolvedEventTrigger,
    ) -> anyhow::Result<gents_documents::event_source_cursor::SourceProbeResult> {
        event_delivery::probe_document(
            access,
            &trigger.source_collection,
            source_doc_id,
            trigger.filter.as_deref(),
        )
        .await
    }

    async fn fetch_source_doc(
        &self,
        access: &gents_store::config_client::ConfigAccess,
        collection: &str,
        source_doc_id: &str,
    ) -> anyhow::Result<serde_json::Value> {
        self.read_source_doc(access, collection, source_doc_id)
            .await?
            .with_context(|| format!("source doc {source_doc_id} not found in {collection}"))
    }

    /// The hydrated source document, or `None` when this reader sees no row.
    pub(super) async fn read_source_doc(
        &self,
        access: &gents_store::config_client::ConfigAccess,
        collection: &str,
        source_doc_id: &str,
    ) -> anyhow::Result<Option<serde_json::Value>> {
        anyhow::ensure!(
            access.actor_did().is_some(),
            "event source doc read requires an explicit actor identity"
        );
        // `fields_for` validates this binding before the query is built, so
        // it is the one gate for both sites.
        let fields = self
            .source_schema_cache
            .fields_for(collection, &self.node)
            .await?;
        let projection = fields.join("\n                    ");
        let query = format!(
            r#"query {{
                {collection}(filter: {{ _docID: {{ _eq: "{id}" }} }}, limit: 1) {{
                    _docID
                    {projection}
                }}
            }}"#,
            collection = collection,
            id = gents_store::graphql::escape_graphql_string(source_doc_id),
            projection = projection,
        );
        let response = access
            .transact_readonly("event.fetch_source_doc", |txn| {
                let query = &query;
                Box::pin(async move { txn.execute_local_response(query).await })
            })
            .await?;
        let Some(rows) = response
            .data
            .as_ref()
            .and_then(|d| d.get(collection))
            .and_then(serde_json::Value::as_array)
        else {
            anyhow::bail!(
                "source doc {} not found in {} (no rows in response)",
                source_doc_id,
                collection
            );
        };
        Ok(rows.first().cloned())
    }

    fn trigger_context_for_doc(
        snapshot: &ActiveRuntimeSnapshot,
        trigger: &gents_documents::automation::ResolvedEventTrigger,
        doc: &serde_json::Value,
    ) -> anyhow::Result<Option<String>> {
        let fields = snapshot
            .tool_surface(&trigger.task.agent_did)
            .map(|surface| surface.source_fill_fields())
            .unwrap_or_default();
        let mut source_fields = std::collections::BTreeMap::new();
        for field in fields {
            // Ownerless automation still runs; the stamped mailbox tool
            // itself fails closed if that stage tries to file without owner
            // lineage.
            if let Some(canonical) = captured_source_field(doc, &field)? {
                source_fields.insert(field, canonical);
            }
        }
        gents_session::request::lifecycle::snapshot_workspace_lineage_source_fields(
            doc,
            &mut source_fields,
            trigger.workspace_authority.as_deref(),
        );
        if source_fields.is_empty() {
            return Ok(None);
        }
        let encoded = serde_json::to_string(
            &gents_session::request::lifecycle::TriggerExecutionContext {
                version: 1,
                source_fields,
            },
        )?;
        if encoded.len() > gents_session::request::lifecycle::MAX_TRIGGER_CONTEXT_BYTES {
            anyhow::bail!(
                "trigger execution context exceeds {} bytes",
                gents_session::request::lifecycle::MAX_TRIGGER_CONTEXT_BYTES
            );
        }
        Ok(Some(encoded))
    }

    fn delivery<'a>(
        snapshot: &'a ActiveRuntimeSnapshot,
        trigger: &'a gents_documents::automation::ResolvedEventTrigger,
    ) -> anyhow::Result<Delivery<'a>> {
        let agent = snapshot
            .agent(&trigger.task.agent_did)
            .ok_or_else(|| anyhow::anyhow!("group trigger agent is unavailable"))?;
        Ok(Delivery::Trigger {
            node_did: agent.node_did(),
            trigger,
        })
    }

    #[cfg(test)]
    pub(super) fn group_state_keys(
        owner: &str,
        trigger: &gents_documents::automation::ResolvedEventTrigger,
        correlation: &str,
    ) -> (String, String) {
        let delivery = Delivery::Trigger {
            node_did: owner,
            trigger,
        };
        (delivery.group_key(correlation), delivery.config_key())
    }

    fn cache_group_clock(
        &self,
        key: &GroupTrackingKey,
        first_seen: DateTime<Utc>,
        reactivate: bool,
    ) {
        let mut timers = self
            .group_timers
            .lock()
            .expect("group_timers mutex poisoned");
        if let Some(timer) = timers.get_mut(key) {
            timer.last_touched = Instant::now();
            if reactivate {
                timer.dormant = false;
            }
        } else if timers
            .iter()
            .filter(|(existing, timer)| existing.consumer_key == key.consumer_key && !timer.dormant)
            .count()
            < MAX_ACTIVE_GROUP_TIMERS
        {
            timers.insert(
                key.clone(),
                GroupTimer {
                    first_seen,
                    last_touched: Instant::now(),
                    dormant: false,
                    quiesced: false,
                },
            );
        }
    }

    fn mark_group_dormant(&self, key: &GroupTrackingKey) {
        let mut timers = self
            .group_timers
            .lock()
            .expect("group_timers mutex poisoned");
        if let Some(timer) = timers.get_mut(key) {
            timer.dormant = true;
            timer.last_touched = Instant::now();
        }
        let dormant_count = timers
            .iter()
            .filter(|(existing, timer)| existing.consumer_key == key.consumer_key && timer.dormant)
            .count();
        if dormant_count > MAX_DORMANT_GROUP_TIMERS {
            if let Some(oldest) = timers
                .iter()
                .filter(|(existing, timer)| {
                    existing.consumer_key == key.consumer_key && timer.dormant
                })
                .min_by_key(|(_, timer)| timer.last_touched)
                .map(|(key, _)| key.clone())
            {
                timers.remove(&oldest);
            }
        }
    }

    async fn reconcile_group(
        &self,
        snapshot: &ActiveRuntimeSnapshot,
        trigger: &gents_documents::automation::ResolvedEventTrigger,
        correlation: &str,
        reactivate: bool,
    ) -> Option<FireIntent> {
        if correlation.trim().is_empty() {
            tracing::warn!(
                trigger_id = %trigger.trigger_id,
                "event-trigger group has an empty correlation; failing closed",
            );
            return None;
        }
        let delivery = match Self::delivery(snapshot, trigger) {
            Ok(delivery) => delivery,
            Err(error) => {
                tracing::warn!(%error,"event group owner unavailable");
                return None;
            }
        };
        let key = GroupTrackingKey {
            consumer_key: delivery.consumer_key(),
            correlation: correlation.to_string(),
        };
        if self
            .group_timers
            .lock()
            .expect("group_timers mutex poisoned")
            .get(&key)
            .is_some_and(|timer| timer.quiesced)
        {
            return None;
        }
        #[cfg(test)]
        self.group_membership_queries
            .fetch_add(1, Ordering::Relaxed);
        let agent = snapshot.agent(&trigger.task.agent_did)?;
        let access = match gents_store::config_client::ConfigAccess::local_managed_agent(
            self.node.clone(),
            identity::Did::new(&trigger.task.agent_did).ok()?,
            agent.agent_identity.as_ref(),
        ) {
            Ok(access) => access,
            Err(error) => {
                tracing::warn!(%error, "event group signer unavailable");
                return None;
            }
        };
        let (docs, complete, state_doc_id) = match event_delivery::evaluate_group(
            &self.node,
            &self.source_schema_cache,
            &access,
            delivery,
            correlation,
        )
        .await
        {
            Ok(GroupOutcome::Ready {
                state_doc_id,
                first_seen,
                docs,
                complete,
            }) => {
                self.cache_group_clock(&key, first_seen, reactivate);
                (docs, complete, state_doc_id)
            }
            Ok(GroupOutcome::Pending {
                first_seen,
                dormant,
            }) => {
                self.cache_group_clock(&key, first_seen, reactivate);
                if dormant {
                    self.mark_group_dormant(&key);
                }
                return None;
            }
            Ok(GroupOutcome::Empty | GroupOutcome::Quiesced) => return None,
            Err(error) => {
                tracing::warn!(trigger_id=%trigger.trigger_id,%correlation,%error,"event group reconciliation failed");
                return None;
            }
        };

        let representative = docs
            .first()
            .expect("non-empty group has representative")
            .clone();
        let source_doc_id = representative
            .get("_docID")
            .and_then(serde_json::Value::as_str)
            .expect("group projection always selects _docID")
            .to_string();
        let trigger_context =
            match Self::trigger_context_for_doc(snapshot, trigger, &representative) {
                Ok(context) => context,
                Err(error) => {
                    tracing::error!(
                        trigger_id = %trigger.trigger_id,
                        %correlation,
                        %error,
                        "event-trigger source-field snapshot failed; failing closed",
                    );
                    return None;
                }
            };
        let fired_at = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
        let (_, logical_trigger_id) =
            gents_protocol::trigger_delivery::split_scoped_automation_key(&trigger.trigger_id);
        let event_vars = serde_json::json!({
            "fired_at": fired_at,
            "trigger_id": logical_trigger_id,
            "trigger_kind": TriggerKind::Event.as_str(),
            "source_collection": trigger.source_collection,
            "source_doc_id": source_doc_id,
            "correlation": correlation,
        });
        let group_vars = serde_json::json!({
            "state_doc_id": state_doc_id,
            "correlation_value": correlation,
            "count": docs.len(),
            "docs": docs,
            "complete": complete,
        });
        let owner_for_callback = Self::delivery(snapshot, trigger).ok()?.owner().to_owned();
        let trigger_id_for_callback = trigger.trigger_id.clone();
        let source_doc_id_for_callback = source_doc_id.clone();
        let node_for_callback = self.node.clone();
        let runtime_writes = self.pending_runtime_writes.clone();
        let timers = self.group_timers.clone();
        let key_for_callback = key.clone();

        Some(FireIntent {
            trigger_id: Some(trigger.trigger_id.clone()),
            trigger_kind: TriggerKind::Event,
            task: trigger.task.clone(),
            concurrency: trigger.concurrency,
            event_vars,
            doc_vars: Some(representative),
            correlation: Some(correlation.to_string()),
            group_vars: Some(group_vars),
            trigger_context,
            args_vars: None,
            durable_fire_key: gents_protocol::trigger_delivery::durable_fire_key(
                "event-group",
                &[&delivery.group_key(correlation)],
            ),
            pre_materialized_request_id: None,
            event_source_generation: Some(
                gents_documents::automation::resolved_event_admission_generation(trigger),
            ),
            manual_command_run: None,
            on_result: Box::new(move |result| {
                if matches!(
                    result,
                    super::FireResult::Fired { .. }
                        | super::FireResult::Duplicate { .. }
                        | super::FireResult::Skipped { .. }
                ) {
                    timers
                        .lock()
                        .expect("group_timers mutex poisoned")
                        .remove(&key_for_callback);
                }
                let done = EventSource::spawn_runtime_field_write(
                    node_for_callback,
                    owner_for_callback,
                    trigger_id_for_callback,
                    source_doc_id_for_callback,
                    result,
                );
                runtime_writes
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(done);
            }),
        })
    }

    async fn marked_group_correlations(
        &self,
        access: &gents_store::config_client::ConfigAccess,
        snapshot: &ActiveRuntimeSnapshot,
        trigger: &gents_documents::automation::ResolvedEventTrigger,
        correlations: &[String],
    ) -> RapidHashSet<String> {
        if correlations.is_empty() {
            return RapidHashSet::new();
        }
        let Some(node_did) = snapshot
            .agent(&trigger.task.agent_did)
            .map(|agent| agent.node_did())
        else {
            return RapidHashSet::new();
        };
        let delivery = Delivery::Trigger { node_did, trigger };
        let keys = correlations
            .iter()
            .map(|correlation| {
                (
                    correlation.clone(),
                    gents_protocol::trigger_delivery::durable_fire_key(
                        "event-group",
                        &[&delivery.group_key(correlation)],
                    ),
                )
            })
            .collect::<RapidHashMap<_, _>>();
        use gents_protocol::document_query::{
            fields::agent_request as fields, Filter, Query, Selection,
        };
        let (_, logical_trigger_id) =
            gents_protocol::trigger_delivery::split_scoped_automation_key(&trigger.trigger_id);
        let query = Query::select(
            Selection::new()
                .field(fields::CAUSED_BY_CORRELATION)
                .field(fields::REQUEST_ID)
                .field(fields::RETRY_KEY),
        )
        .filter(Filter::eq(fields::NODE_DID, node_did))
        .filter(Filter::eq(fields::AGENT_DID, &trigger.task.agent_did))
        .filter(Filter::eq(fields::CAUSED_BY_TRIGGER_ID, logical_trigger_id))
        .filter(Filter::any_of(fields::CAUSED_BY_CORRELATION, correlations))
        .limit(GROUP_RECOVERY_PAGE_SIZE as u64)
        .render();
        let response = match access.read(&query).await {
            Ok(response) => response,
            Err(error) => {
                tracing::warn!(
                    trigger_id = %trigger.trigger_id,
                    error = %error,
                    "event-trigger batched marker prune failed; dispatch will retain the final marker check",
                );
                return RapidHashSet::new();
            }
        };
        response
            .get("data")
            .and_then(|data| data.get("AgentRequest"))
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|row| {
                let correlation = row.get("caused_by_correlation")?.as_str()?;
                let key = keys.get(correlation)?;
                let request_id = row.get("request_id")?.as_str()?;
                (event_delivery::request_matches_fire_key(node_did, request_id, key)
                    || row["retry_key"].as_str() == Some(key.as_str()))
                .then(|| correlation.to_owned())
            })
            .collect()
    }

    async fn quiesced_group_correlations(
        &self,
        access: &gents_store::config_client::ConfigAccess,
        delivery: Delivery<'_>,
        correlations: &[String],
    ) -> RapidHashSet<String> {
        if correlations.is_empty() {
            return RapidHashSet::new();
        }
        let keys_to_correlations = correlations
            .iter()
            .map(|correlation| {
                let key = delivery.group_key(correlation);
                (key, correlation.clone())
            })
            .collect::<RapidHashMap<_, _>>();
        use gents_protocol::document_query::{
            fields::event_group_state as fields, Filter, Query, Selection,
        };
        let query = Query::select(
            Selection::new()
                .field(fields::GROUP_KEY)
                .field(fields::QUIESCED_AT),
        )
        .filter(Filter::eq(fields::NODE_DID, delivery.owner()))
        .filter(Filter::any_of(
            fields::GROUP_KEY,
            keys_to_correlations.keys(),
        ))
        .limit(GROUP_RECOVERY_PAGE_SIZE as u64)
        .render();
        let response = match access.read(&query).await {
            Ok(response) => response,
            Err(error) => {
                tracing::warn!(
                    consumer = ?delivery.consumer(),
                    error = %error,
                    "event-trigger durable quiescence prune failed; invalid groups may be rechecked",
                );
                return RapidHashSet::new();
            }
        };
        response
            .get("data")
            .and_then(|data| data.get("EventGroupState"))
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter(|row| row.get("quiesced_at").is_some_and(|value| !value.is_null()))
            .filter_map(|row| {
                row.get("group_key")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|key| keys_to_correlations.get(key))
                    .cloned()
            })
            .collect()
    }

    async fn recover_trigger_group_page(
        &self,
        snapshot: &ActiveRuntimeSnapshot,
        trigger: &gents_documents::automation::ResolvedEventTrigger,
        cursor: Option<&str>,
        seen_correlations: &mut RapidHashSet<String>,
    ) -> (Vec<FireIntent>, Option<String>, bool) {
        #[cfg(test)]
        self.group_recovery_page_queries
            .fetch_add(1, Ordering::Relaxed);
        let started = Instant::now();
        let delivery = match Self::delivery(snapshot, trigger) {
            Ok(value) => value,
            Err(error) => {
                tracing::warn!(%error,"group recovery owner unavailable");
                return (Vec::new(), None, true);
            }
        };
        let Some(agent) = snapshot.agent(&trigger.task.agent_did) else {
            tracing::warn!(trigger_id = %trigger.trigger_id, "event group Agent unavailable");
            return (Vec::new(), cursor.map(str::to_owned), false);
        };
        let access = match identity::Did::new(&trigger.task.agent_did)
            .map_err(anyhow::Error::from)
            .and_then(|actor| {
                gents_store::config_client::ConfigAccess::local_managed_agent(
                    self.node.clone(),
                    actor,
                    agent.agent_identity.as_ref(),
                )
                .map_err(anyhow::Error::from)
            }) {
            Ok(access) => access,
            Err(error) => {
                tracing::warn!(%error, "event group Agent signer unavailable");
                return (Vec::new(), cursor.map(str::to_owned), false);
            }
        };
        let (correlations, next_cursor, complete) =
            match event_delivery::group_correlation_page(&access, delivery, cursor).await {
                Ok(page) => page,
                Err(error) => {
                    tracing::warn!(%error,"event group recovery page failed");
                    return (Vec::new(), cursor.map(str::to_owned), false);
                }
            };
        let correlations = correlations
            .into_iter()
            .filter(|value| seen_correlations.insert(value.clone()))
            .collect::<Vec<_>>();
        let marked = self
            .marked_group_correlations(&access, snapshot, trigger, &correlations)
            .await;
        let quiesced = self
            .quiesced_group_correlations(&access, delivery, &correlations)
            .await;
        let mut intents = Vec::new();
        for correlation in correlations
            .iter()
            .filter(|value| !marked.contains(*value) && !quiesced.contains(*value))
        {
            if self.cancel.is_cancelled() {
                break;
            }
            let tracking_key = GroupTrackingKey {
                consumer_key: delivery.consumer_key(),
                correlation: correlation.clone(),
            };
            if self
                .group_timers
                .lock()
                .expect("group_timers mutex poisoned")
                .get(&tracking_key)
                .is_some_and(|timer| timer.dormant)
            {
                continue;
            }
            if let Some(intent) = self
                .reconcile_group(snapshot, trigger, correlation, false)
                .await
            {
                intents.push(intent);
            }
        }
        tracing::debug!(
            trigger_id = %trigger.trigger_id,
            page_complete = complete,
            dirty_groups = correlations.len(),
            marker_pruned = marked.len(),
            quiesced_pruned = quiesced.len(),
            emitted_intents = intents.len(),
            sweep_millis = started.elapsed().as_millis(),
            "event-trigger group recovery page reconciled",
        );
        (intents, next_cursor, complete)
    }

    async fn reconcile_due_and_rotating_groups(&mut self) -> Option<FireIntent> {
        let snapshot = self.snapshot_rx.borrow().clone();
        let now = Utc::now();
        let due = {
            let timers = self
                .group_timers
                .lock()
                .expect("group_timers mutex poisoned");
            timers
                .iter()
                .filter(|(_, timer)| !timer.dormant && !timer.quiesced)
                .filter_map(|(key, timer)| {
                    let trigger = snapshot.active_event_triggers().values().find(|trigger| {
                        Self::delivery(&snapshot, trigger)
                            .is_ok_and(|delivery| delivery.consumer_key() == key.consumer_key)
                    })?;
                    let timeout = Duration::from_secs(trigger.group_timeout_secs?);
                    now.signed_duration_since(timer.first_seen)
                        .to_std()
                        .is_ok_and(|elapsed| elapsed >= timeout)
                        .then(|| key.clone())
                })
                .collect::<Vec<_>>()
        };
        let due = take_due_group_batch(due, &mut self.group_due_cursor);
        let mut intents = Vec::new();
        for key in due {
            if self.cancel.is_cancelled() {
                return None;
            }
            let Some(trigger) = snapshot.active_event_triggers().values().find(|trigger| {
                Self::delivery(&snapshot, trigger)
                    .is_ok_and(|delivery| delivery.consumer_key() == key.consumer_key)
            }) else {
                continue;
            };
            if let Some(intent) = self
                .reconcile_group(snapshot.as_ref(), trigger, &key.correlation, false)
                .await
            {
                intents.push(intent);
            }
        }

        let mut group_triggers = snapshot
            .active_event_triggers()
            .values()
            .filter(|trigger| {
                trigger.fire_mode == gents_documents::automation::EventTriggerFireMode::PerGroup
            })
            .cloned()
            .collect::<Vec<_>>();
        group_triggers.sort_by(|left, right| left.trigger_id.cmp(&right.trigger_id));
        if self.cancel.is_cancelled() {
            return None;
        }
        if let Some(trigger) =
            group_triggers.get(self.group_recovery_cursor % group_triggers.len().max(1))
        {
            self.group_recovery_cursor = self.group_recovery_cursor.wrapping_add(1);
            let cursor = self.group_page_cursors.get(&trigger.trigger_id).cloned();
            let mut seen = RapidHashSet::new();
            let (page_intents, next_cursor, complete) = self
                .recover_trigger_group_page(
                    snapshot.as_ref(),
                    trigger,
                    cursor.as_deref(),
                    &mut seen,
                )
                .await;
            intents.extend(page_intents);
            if complete {
                self.group_page_cursors.remove(&trigger.trigger_id);
            } else if let Some(next_cursor) = next_cursor {
                self.group_page_cursors
                    .insert(trigger.trigger_id.clone(), next_cursor);
            }
        }
        self.take_first_and_queue_rest(intents)
    }

    pub(super) async fn await_pending_runtime_writes(&self) {
        let receivers = std::mem::take(
            &mut *self
                .pending_runtime_writes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        for rx in receivers {
            nuclei::select! {
                biased;
                _ = self.cancel.cancelled() => return,
                _ = rx => {}
            }
        }
    }

    pub(super) fn spawn_runtime_field_write(
        node: Arc<EmbeddedNode>,
        node_did: String,
        trigger_id: String,
        source_doc_id: String,
        result: crate::triggers::engine::FireResult,
    ) -> nuclei::sync::oneshot::Receiver<()> {
        let (done_tx, done_rx) = nuclei::sync::oneshot::channel();
        nuclei::spawn(async move {
            let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
            let (status, error_value, fire_delta) = match &result {
                crate::triggers::engine::FireResult::Fired { request_id: id }
                | crate::triggers::engine::FireResult::CommandStarted { run_id: id } => {
                    tracing::debug!(
                        trigger_id = %trigger_id,
                        fired = %id,
                        "event trigger fire materialized"
                    );
                    ("fired", None, Some(1))
                }
                crate::triggers::engine::FireResult::Duplicate { request_id } => {
                    tracing::debug!(%trigger_id, %request_id, "duplicate event fire refused");
                    ("duplicate", None, None)
                }
                crate::triggers::engine::FireResult::Skipped { reason } => {
                    ("skipped", Some(reason.clone()), None)
                }
                crate::triggers::engine::FireResult::Errored { error }
                | crate::triggers::engine::FireResult::Rejected { error } => {
                    ("error", Some(error.clone()), None)
                }
                crate::triggers::engine::FireResult::BudgetExhausted { reason } => (
                    gents_documents::BUDGET_EXHAUSTED_STATUS,
                    Some(reason.clone()),
                    None,
                ),
            };
            let update = gents_documents::TriggerRuntimeUpdate {
                next_run_at: None,
                last_attempt_at: Some(now),
                last_fired_source_doc_id: Some(source_doc_id),
                last_status: Some(status.to_string()),
                last_error: error_value,
                fire_count_delta: fire_delta,
            };
            if let Err(error) = gents_documents::update_trigger_runtime_fields(
                &node,
                &node_did,
                &trigger_id,
                update,
            )
            .await
            {
                tracing::warn!(
                    trigger_id = %trigger_id,
                    %error,
                    "event trigger runtime-field update failed"
                );
            }
            let _ = done_tx.send(());
        })
        .detach();
        done_rx
    }

    /// A fire whose result never reached the acknowledgment channel has no
    /// `on_result` writer of its own, so its park would otherwise leave no
    /// durable reason and a seed wait would spend its whole deadline on it.
    fn spawn_unacknowledged_field_write(
        runtime: &gents_store::drop_cleanup::DropCleanup,
        node: Arc<EmbeddedNode>,
        node_did: String,
        trigger_id: String,
        source_doc_id: String,
    ) {
        runtime.spawn(async move {
            let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
            let update = gents_documents::TriggerRuntimeUpdate {
                last_attempt_at: Some(now),
                last_fired_source_doc_id: Some(source_doc_id),
                last_status: Some(crate::triggers::engine::UNACKNOWLEDGED_STATUS.to_string()),
                last_error: Some(
                    "the fire produced no result before its acknowledgment channel closed"
                        .to_string(),
                ),
                ..Default::default()
            };
            if let Err(error) = gents_documents::update_trigger_runtime_fields(
                &node,
                &node_did,
                &trigger_id,
                update,
            )
            .await
            {
                tracing::warn!(
                    trigger_id = %trigger_id,
                    %error,
                    "event trigger runtime-field update failed"
                );
            }
        });
    }

    /// A candidate's filter miss or probe/fetch error is settled in
    /// isolation: it must not prevent the other matching triggers from
    /// firing. Candidates are ordered by `trigger_id` so dispatch order is
    /// stable across ticks.
    /// Build a `FireIntent` for every active event-source trigger whose
    /// `source_collection` matches `collection_name` AND `event_kind` matches
    /// `kind`. Each candidate's operator-authored filter is probed against
    /// `source_doc_id`; candidates that miss the filter or whose probe errors
    /// are skipped (those failures are isolated to the one candidate — they
    /// must not prevent the other matching triggers from firing). A
    /// successful candidate is hydrated via `fetch_source_doc` and wrapped in
    /// a `FireIntent` with a bookkeeping `on_result` callback identical to
    /// the single-trigger path.
    ///
    /// Candidates are ordered by `trigger_id` for determinism so tests and
    /// dispatch order are stable across ticks.
    async fn build_intents_for_all_matching(
        &mut self,
        snapshot: &ActiveRuntimeSnapshot,
        collection_name: &str,
        source_doc_id: &str,
        kind: &str,
    ) -> DeliveryBuild {
        let mut candidates: Vec<gents_documents::automation::ResolvedEventTrigger> = snapshot
            .active_event_triggers()
            .values()
            .filter(|t| t.source_collection == collection_name && t.event_kind == kind)
            .cloned()
            .collect();
        candidates.sort_by(|a, b| a.trigger_id.cmp(&b.trigger_id));

        self.build_intents_for_candidates(
            snapshot,
            collection_name,
            source_doc_id,
            candidates,
            true,
        )
        .await
    }

    async fn build_intents_for_candidates(
        &mut self,
        snapshot: &ActiveRuntimeSnapshot,
        collection_name: &str,
        source_doc_id: &str,
        candidates: Vec<gents_documents::automation::ResolvedEventTrigger>,
        use_seen: bool,
    ) -> DeliveryBuild {
        use gents_documents::event_source_cursor::{
            decide_actor_probe, ActorProbeAction, ProbeMode, ProbeOutcomeKind,
        };
        let mut build = DeliveryBuild {
            intents: Vec::with_capacity(candidates.len()),
            correlation_pending: false,
            unsettled: false,
            settled_triggers: Vec::with_capacity(candidates.len()),
            deferred: Vec::new(),
        };
        for trigger in candidates {
            let actor_did = trigger.task.agent_did.clone();
            if use_seen
                && self.has_seen_trigger_for_actor(
                    collection_name,
                    &trigger.trigger_id,
                    &actor_did,
                    source_doc_id,
                )
            {
                continue;
            }
            let observed_auth_rev = gents_store::subscription_source::current_auth_rev(&self.node);
            let tenant_active = match Self::delivery(snapshot, &trigger) {
                Ok(delivery) => gents_store::identity::agent_dispatch_tenant_active(
                    &self.node,
                    delivery.owner(),
                    &actor_did,
                )
                .await
                .unwrap_or(false),
                Err(_) => true,
            };
            let suppressed = self.is_suppressed_at_rev(
                collection_name,
                &trigger.trigger_id,
                &actor_did,
                source_doc_id,
                observed_auth_rev,
            );
            match decide_actor_probe(
                ProbeMode::BoundedAtAuthRev,
                tenant_active,
                true,
                false,
                suppressed,
                ProbeOutcomeKind::VisibleMatch,
            ) {
                ActorProbeAction::SkipTenantSuspended
                | ActorProbeAction::SkipAlreadySeen
                | ActorProbeAction::SkipSuppressedAtCurrentAuthRev => {
                    build.unsettled = true;
                    continue;
                }
                _ => {}
            }
            let access = match self.agent_access(snapshot, &actor_did) {
                Ok(access) => access,
                Err(error) => {
                    tracing::warn!(
                        trigger_id = %trigger.trigger_id,
                        source_collection = %collection_name,
                        %source_doc_id,
                        %error,
                        "event source: selected Agent identity unavailable; deferring delivery",
                    );
                    build.unsettled = true;
                    continue;
                }
            };
            match event_delivery::callback_result_ready(&access, collection_name, source_doc_id)
                .await
            {
                Ok(true) => {}
                Ok(false) => {
                    build.correlation_pending = true;
                    build.deferred.push((
                        trigger.trigger_id.clone(),
                        "callback parent link".to_owned(),
                    ));
                    continue;
                }
                Err(error) => {
                    tracing::warn!(trigger_id = %trigger.trigger_id, %error, "callback result readiness unavailable");
                    build.correlation_pending = true;
                    build.deferred.push((
                        trigger.trigger_id.clone(),
                        "callback parent link".to_owned(),
                    ));
                    continue;
                }
            }
            let probe_outcome = match self.probe_filter(&access, source_doc_id, &trigger).await {
                Ok(probe) => ProbeOutcomeKind::from_source_probe(probe.outcome()),
                Err(err) => {
                    tracing::warn!(
                        trigger_id = %trigger.trigger_id,
                        source_collection = %collection_name,
                        %source_doc_id,
                        %err,
                        "event source: filter probe failed; deferring this trigger",
                    );
                    ProbeOutcomeKind::TransientError
                }
            };
            let source_tenant_active = if matches!(
                probe_outcome,
                ProbeOutcomeKind::VisibleMatch | ProbeOutcomeKind::VisibleMiss
            ) {
                match Self::delivery(snapshot, &trigger) {
                    Ok(delivery) => {
                        source_doc_tenant_active(
                            &self.source_schema_cache,
                            &self.node,
                            &access,
                            delivery.owner(),
                            collection_name,
                            source_doc_id,
                        )
                        .await
                    }
                    Err(_) => true,
                }
            } else {
                true
            };
            match decide_actor_probe(
                ProbeMode::BoundedAtAuthRev,
                tenant_active,
                source_tenant_active,
                false,
                false,
                probe_outcome,
            ) {
                ActorProbeAction::Deliver => {
                    self.clear_suppressed(
                        collection_name,
                        &trigger.trigger_id,
                        &actor_did,
                        source_doc_id,
                    );
                }
                ActorProbeAction::SettleFilterMiss => {
                    tracing::trace!(
                        trigger_id = %trigger.trigger_id,
                        source_collection = %collection_name,
                        %source_doc_id,
                        "event source: filter miss, skipping this trigger",
                    );
                    self.clear_suppressed(
                        collection_name,
                        &trigger.trigger_id,
                        &actor_did,
                        source_doc_id,
                    );
                    build
                        .settled_triggers
                        .push((trigger.trigger_id.clone(), actor_did));
                    continue;
                }
                ActorProbeAction::SuppressAtCurrentAuthRev => {
                    tracing::trace!(
                        trigger_id = %trigger.trigger_id,
                        source_collection = %collection_name,
                        %source_doc_id,
                        observed_auth_rev,
                        "event source: source document not visible to selected Agent; suppressing until auth_rev changes",
                    );
                    self.mark_suppressed_at_rev(
                        collection_name,
                        &trigger.trigger_id,
                        &actor_did,
                        source_doc_id,
                        observed_auth_rev,
                    );
                    build.unsettled = true;
                    continue;
                }
                ActorProbeAction::RetryTransient
                | ActorProbeAction::DeferUnreadableSpin
                | ActorProbeAction::SkipTenantSuspended
                | ActorProbeAction::SkipAlreadySeen
                | ActorProbeAction::SkipSuppressedAtCurrentAuthRev => {
                    build.unsettled = true;
                    continue;
                }
            }

            let doc_vars = match self
                .fetch_source_doc(&access, &trigger.source_collection, source_doc_id)
                .await
            {
                Ok(value) => Some(value),
                Err(err) => {
                    tracing::warn!(
                        trigger_id = %trigger.trigger_id,
                        source_collection = %collection_name,
                        %source_doc_id,
                        %err,
                        "event source: source-doc fetch failed; deferring this trigger",
                    );
                    build.unsettled = true;
                    continue;
                }
            };
            let correlation = match trigger.correlation_field.as_deref() {
                None => None,
                Some(field) => match doc_vars
                    .as_ref()
                    .and_then(|doc| doc.get(field))
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                {
                    Some(value) => Some(value.to_string()),
                    None => {
                        build.correlation_pending = true;
                        build
                            .deferred
                            .push((trigger.trigger_id.clone(), field.to_owned()));
                        tracing::debug!(
                            trigger_id = %trigger.trigger_id,
                            %source_doc_id,
                            correlation_field = %field,
                            "event source correlation is not ready; deferring document delivery",
                        );
                        continue;
                    }
                },
            };

            if trigger.fire_mode == gents_documents::automation::EventTriggerFireMode::PerGroup {
                let correlation =
                    correlation.expect("resolved per_group trigger has correlation_field");
                if let Some(intent) = self
                    .reconcile_group(snapshot, &trigger, &correlation, true)
                    .await
                {
                    build.intents.push(intent);
                }
                build
                    .settled_triggers
                    .push((trigger.trigger_id.clone(), actor_did));
                continue;
            }

            let trigger_context = match Self::trigger_context_for_doc(
                snapshot,
                &trigger,
                doc_vars.as_ref().expect("source doc was hydrated"),
            ) {
                Ok(context) => context,
                Err(error) => {
                    tracing::warn!(
                        trigger_id = %trigger.trigger_id,
                        %source_doc_id,
                        %error,
                        "event source trigger-context snapshot failed; skipping fire",
                    );
                    build
                        .settled_triggers
                        .push((trigger.trigger_id.clone(), actor_did));
                    continue;
                }
            };

            let fired_at = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
            let (_, logical_trigger_id) =
                gents_protocol::trigger_delivery::split_scoped_automation_key(&trigger.trigger_id);
            let event_vars = serde_json::json!({
                "fired_at": fired_at,
                "trigger_id": logical_trigger_id,
                "trigger_kind": TriggerKind::Event.as_str(),
                "source_collection": collection_name,
                "source_doc_id": source_doc_id,
                "correlation": correlation,
            });

            tracing::info!(
                trigger_id = %trigger.trigger_id,
                source_collection = %collection_name,
                %source_doc_id,
                "event source matched event to trigger; emitting fire intent",
            );

            let Ok(delivery) = Self::delivery(snapshot, &trigger) else {
                continue;
            };
            let owner_for_callback = delivery.owner().to_owned();
            let trigger_id_for_callback = trigger.trigger_id.clone();
            let source_doc_id_for_callback = source_doc_id.to_string();
            let node_for_callback = self.node.clone();
            let runtime_writes = self.pending_runtime_writes.clone();

            build.intents.push(FireIntent {
                trigger_id: Some(trigger.trigger_id.clone()),
                trigger_kind: TriggerKind::Event,
                task: trigger.task.clone(),
                concurrency: trigger.concurrency,
                event_vars,
                doc_vars,
                correlation,
                group_vars: None,
                trigger_context,
                args_vars: None,
                durable_fire_key: gents_protocol::trigger_delivery::durable_fire_key(
                    "event-document",
                    &[&trigger.trigger_id, source_doc_id],
                ),
                pre_materialized_request_id: None,
                event_source_generation: Some(
                    gents_documents::automation::resolved_event_admission_generation(&trigger),
                ),
                manual_command_run: None,
                on_result: Box::new(move |result| {
                    let done = EventSource::spawn_runtime_field_write(
                        node_for_callback,
                        owner_for_callback,
                        trigger_id_for_callback,
                        source_doc_id_for_callback,
                        result,
                    );
                    runtime_writes
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push(done);
                }),
            });
            build
                .settled_triggers
                .push((trigger.trigger_id.clone(), actor_did));
        }
        build
    }

    fn take_first_and_queue_rest(&self, mut intents: Vec<FireIntent>) -> Option<FireIntent> {
        if intents.is_empty() {
            return None;
        }
        let first = intents.remove(0);
        let mut queue = self
            .pending_intents
            .lock()
            .expect("pending_intents mutex poisoned");
        for intent in intents {
            queue.push_back(intent);
        }
        Some(first)
    }

    #[cfg(test)]
    pub(super) async fn conformance_rescan(&mut self) -> Option<FireIntent> {
        self.finish_durable_checkpoint().await;
        self.rescan_created_docs().await
    }

    async fn rescan_created_docs(&mut self) -> Option<FireIntent> {
        if let Some(intent) = self.reconcile_due_and_rotating_groups().await {
            return Some(intent);
        }
        let snapshot = self.snapshot_rx.borrow().clone();
        let mut deferred = self
            .startup_deferred_documents
            .iter()
            .cloned()
            .collect::<Vec<_>>();
        deferred.sort_by(|a, b| {
            (&a.source_collection, &a.source_doc_id).cmp(&(&b.source_collection, &b.source_doc_id))
        });
        for doc in deferred {
            let build = self
                .build_intents_for_all_matching(
                    snapshot.as_ref(),
                    &doc.source_collection,
                    &doc.source_doc_id,
                    "created",
                )
                .await;
            self.commit_delivery_seen_state(&doc.source_collection, &doc.source_doc_id, &build);
            if let Some(intent) = self.take_first_and_queue_rest(build.intents) {
                return Some(intent);
            }
        }
        self.mark_all_ready_dirty();
        self.durable_ready = true;
        self.next_durable_fire().await
    }
}

/// A durable fire's acknowledgment. Dropping the guard without acknowledging
/// means the driver died between emitting the intent and seeing it answered —
/// the one loss mode no live owner can report; Drop records it on the Trigger
/// so a seed wait can tell a lost fire from a configuration error.
pub(super) struct UnacknowledgedGuard {
    node: Arc<EmbeddedNode>,
    node_did: String,
    trigger_id: String,
    source_doc_id: String,
    runtime: gents_store::drop_cleanup::DropCleanup,
    armed: std::cell::Cell<bool>,
}

impl UnacknowledgedGuard {
    pub(super) fn new(
        node: Arc<EmbeddedNode>,
        node_did: String,
        trigger_id: String,
        source_doc_id: String,
        tracker: &gents_store::drop_cleanup::CleanupTracker,
    ) -> Self {
        let runtime = gents_store::drop_cleanup::DropCleanup::tracked_for_node(&node, tracker);
        Self {
            node,
            node_did,
            trigger_id,
            source_doc_id,
            runtime,
            armed: std::cell::Cell::new(true),
        }
    }

    fn acknowledge(&self) {
        self.armed.set(false);
    }
}

impl Drop for UnacknowledgedGuard {
    fn drop(&mut self) {
        if self.armed.get() {
            EventSource::spawn_unacknowledged_field_write(
                &self.runtime,
                self.node.clone(),
                self.node_did.clone(),
                self.trigger_id.clone(),
                self.source_doc_id.clone(),
            );
        }
    }
}

impl EventDeliveryRuntimeContract for EventSource {
    const EVENT_DELIVERY_CONTRACT: EventDeliverySourceContract = EventDeliverySourceContract {
        name: "EventSource",
        dedupe_policy: "monotone_once",
        rescan_bounded_by: 1,
        deviation: None,
    };
}

impl TriggerSource for EventSource {
    fn next_fire(
        &mut self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<FireIntent>> + Send + '_>> {
        Box::pin(async move {
            loop {
                self.finish_durable_checkpoint().await;
                if let Some(intent) = self
                    .pending_intents
                    .lock()
                    .expect("pending_intents mutex poisoned")
                    .pop_front()
                {
                    return Some(intent);
                }

                let snapshot = self.snapshot_rx.borrow().clone();
                if snapshot.generation > self.reconciled_generation {
                    self.reconcile_subscriptions(snapshot.as_ref()).await;
                }

                if self.durable_ready {
                    if let Some(intent) = self.next_durable_fire().await {
                        return Some(intent);
                    }
                }

                if self.subscription.is_none() || self.desired_collections.is_empty() {
                    nuclei::select! {
                        biased;
                        _ = self.cancel.cancelled() => return None,
                        _ = self.rescan_tick.tick(), if !self.desired_collections.is_empty() => {
                            self.mark_all_ready_dirty();
                            self.durable_ready = true;
                            self.open_subscription();
                            continue;
                        }
                        res = self.snapshot_rx.changed() => {
                            if res.is_err() {
                                return None;
                            }
                            continue;
                        }
                    }
                }

                let mut batch = None;
                let mut subscription_closed = false;
                let rescan_due = {
                    #[cfg(test)]
                    if let Some(tx) = &self.idle_listen_tx {
                        tx.send_modify(|n| *n += 1);
                    }
                    let subscription = self
                        .subscription
                        .as_mut()
                        .expect("subscription is Some when desired_collections is non-empty");
                    nuclei::select! {
                        biased;
                        _ = self.cancel.cancelled() => return None,
                        res = self.snapshot_rx.changed() => {
                            if res.is_err() {
                                return None;
                            }
                            continue;
                        }
                        _ = self.rescan_tick.tick() => true,
                        received = subscription.recv() => {
                            match received {
                                Some(b) => {
                                    batch = Some(b);
                                    false
                                }
                                None => {
                                    tracing::warn!("event source subscription closed; durable delivery continues on source ticks");
                                    subscription_closed = true;
                                    true
                                }
                            }
                        }
                    }
                };
                if subscription_closed {
                    self.subscription = None;
                    self.subscribed_collections.clear();
                }
                if rescan_due {
                    if let Some(intent) = self.rescan_created_docs().await {
                        return Some(intent);
                    }
                    continue;
                }
                let batch = batch.expect("subscription recv branch sets batch");
                if let Some(intent) = self.on_change_batch(batch).await {
                    return Some(intent);
                }
            }
        })
    }
}

impl EventSource {
    /// Serves one coalesced change batch. A matching document update wakes the
    /// durable scan (`EventDelivery.Wake.action`); it delivers a document
    /// directly only to a grouped or startup-deferred consumer.
    async fn on_change_batch(&mut self, batch: events::DocumentChangeBatch) -> Option<FireIntent> {
        if batch.resync_required {
            if gents_store::subscription_source::overflowed(&batch) {
                tracing::warn!(
                    updates = batch.updates,
                    "event source document-change capacity exceeded; periodic rescan will recover created docs",
                );
            }
            self.mark_all_ready_dirty();
            self.durable_ready = true;
            return self.rescan_created_docs().await;
        }
        if batch.changes.is_empty() {
            return None;
        }

        let snapshot = self.snapshot_rx.borrow().clone();
        let mut all_intents = Vec::new();
        for update in batch.changes {
            // A `@branchable` collection publishes a second, collection-level
            // update per write with an empty doc id. The document-level update
            // of the same write carries the document; this one names none.
            if update.doc_id.is_empty() {
                continue;
            }
            let collection_id = update.collection_id;
            let doc_id = update.doc_id;
            let Some(collection_name) = self.resolve_collection_name(&collection_id).await else {
                tracing::trace!(
                    collection_id = %collection_id,
                    doc_id = %doc_id,
                    "event source could not resolve collection_id to name; skipping event",
                );
                continue;
            };

            if !self.desired_collections.contains(&collection_name) {
                continue;
            }
            if self
                .subscription_seed_failures
                .contains_key(&collection_name)
            {
                tracing::debug!(
                    source_collection = %collection_name,
                    doc_id = %doc_id,
                    "event source withholding delivery until forward-only seed succeeds",
                );
                continue;
            }

            self.dirty_collections.insert(collection_name.clone());
            self.durable_ready = true;
            self.release_parked_document(&collection_name, &doc_id)
                .await;

            let mut build = self
                .build_intents_for_all_matching(
                    snapshot.as_ref(),
                    &collection_name,
                    &doc_id,
                    "created",
                )
                .await;
            let startup_deferred = self
                .startup_deferred_documents
                .contains(&SourceDocumentKey {
                    source_collection: collection_name.clone(),
                    source_doc_id: doc_id.clone(),
                });
            build
                .intents
                .retain(|intent| startup_deferred || intent.group_vars.is_some());
            self.commit_delivery_seen_state(&collection_name, &doc_id, &build);
            all_intents.extend(build.intents);
        }
        self.take_first_and_queue_rest(all_intents)
    }

    #[cfg(test)]
    pub(super) async fn conformance_notification(&mut self) -> Option<FireIntent> {
        self.finish_durable_checkpoint().await;
        let batch = self.subscription.as_mut()?.recv().await?;
        if let Some(intent) = self.on_change_batch(batch).await {
            return Some(intent);
        }
        if self.durable_ready {
            self.next_durable_fire().await
        } else {
            None
        }
    }
}

#[cfg(test)]
mod source_field_capture_tests {
    use super::captured_source_field;

    #[test]
    fn captured_source_field_follows_the_source_field_capture_model() {
        use gents_lean_vocab::families::triggers_source_field_capture_capture as wire;

        wire::replay(|input: &wire::Input<String, String>| {
            let field = match input.role.as_str() {
                "general" => "ambient",
                "requester_did" => "requester_did",
                other => panic!("unknown field role {other}"),
            };
            let doc = match input.kind.as_str() {
                "absent" => serde_json::json!({}),
                "null" => serde_json::json!({ field: null }),
                "text" => serde_json::json!({ field: "did:test:owner" }),
                "blank_text" => serde_json::json!({ field: "   " }),
                "integer" => serde_json::json!({ field: 42 }),
                "finite_float" => serde_json::json!({ field: 12.5 }),
                "boolean" => serde_json::json!({ field: true }),
                "array" => serde_json::json!({ field: [12.5] }),
                "object" => serde_json::json!({ field: {"celsius": 12.5} }),
                other => panic!("unknown value kind {other}"),
            };
            match captured_source_field(&doc, field) {
                Ok(None) => "unset".to_owned(),
                Ok(Some(_)) => "captured".to_owned(),
                Err(_) => "refused".to_owned(),
            }
        });
    }

    #[test]
    fn scalar_source_fields_format_deterministically() {
        assert!(serde_json::Number::from_f64(f64::NAN).is_none());
        assert!(serde_json::Number::from_f64(f64::INFINITY).is_none());
        assert!(serde_json::Number::from_f64(f64::NEG_INFINITY).is_none());
        let max_u64 = u64::MAX.to_string();
        let cases: &[(&str, serde_json::Value, &str)] = &[
            ("packet_id", serde_json::json!("pkt-1"), "pkt-1"),
            ("ambient", serde_json::json!(12.5), "12.5"),
            ("delta", serde_json::json!(-4.25), "-4.25"),
            ("zero_float", serde_json::json!(0.0), "0.0"),
            ("neg_zero_float", serde_json::json!(-0.0), "-0.0"),
            ("small_float", serde_json::json!(1e-7), "1e-7"),
            ("count", serde_json::json!(42), "42"),
            ("negative_int", serde_json::json!(-7), "-7"),
            ("zero_int", serde_json::json!(0), "0"),
            ("max_u64", serde_json::json!(u64::MAX), max_u64.as_str()),
            ("calibrated", serde_json::json!(true), "true"),
            ("archived", serde_json::json!(false), "false"),
        ];
        for (field, value, expected) in cases {
            let doc = serde_json::json!({ *field: value });
            assert_eq!(
                captured_source_field(&doc, field).unwrap().as_deref(),
                Some(*expected),
                "field {field} ({value})"
            );
        }
    }
}

#[cfg(test)]
mod native_route_tests {
    use gents_protocol::trigger_delivery::HandoffRoute;

    fn route_json(route: &HandoffRoute) -> serde_json::Value {
        serde_json::json!({
            "handoff_id": route.handoff_id,
            "reply_session_id": route.reply_session_id,
            "attempt": route.attempt,
        })
    }

    #[test]
    fn native_documents_carry_the_modeled_route() {
        use gents_lean_vocab::families::native_route_delivery as wire;
        let fields = |route: &HandoffRoute| wire::Fields {
            handoff_id: route.handoff_id.clone(),
            reply_session_id: route.reply_session_id.clone(),
            attempt: route.attempt,
        };
        gents_lean_vocab::families::native_route_delivery::replay(|case: &wire::DeliveryInput| {
            let input = serde_json::json!({
                "handoff_id": &case.input.handoff_id,
                "reply_session_id": &case.input.reply_session_id,
                "attempt": &case.input.attempt,
            });
            let stamped = HandoffRoute::from_fields(&input);
            let receipt = gents_session::workspace::WorkspaceReceiptDoc {
                path_capability_digest: "digest".into(),
                receipt_id: "receipt".into(),
                workspace_id: "workspace".into(),
                produced_by_request_id: "request".into(),
                produced_by_request_doc_id: "request-doc".into(),
                kind: "writer".into(),
                base_sha: "base".into(),
                seal_hash: "seal".into(),
                work_unit_id: Some("unit".into()),
                caused_by_correlation: Some("unit".into()),
                head_sha: None,
                changed_files: None,
                diff_artifact: None,
                unresolved_conflicts: None,
                integration_instructions: None,
                route: stamped.clone(),
            };
            let mutation = gents_session::workspace::workspace_receipt_create_mutation(&receipt);
            assert!(
                mutation.contains(&gents_session::workspace::handoff_route_fields(&stamped)),
                "{}: {mutation}",
                case.name
            );
            let observed = route_json(&stamped);
            wire::DeliveryOutput {
                stamped: fields(&stamped),
                admitted: crate::triggers::engine::dispatch::outcome_fire_admitted(
                    case.emit_outcome,
                    Some(&observed),
                ),
                delivered: fields(&HandoffRoute::from_fields(&observed)),
            }
        });
    }

    #[test]
    fn source_fields_query_refuses_protected_collections() {
        for collection in gents_documents::PROTECTED_DATASTORE_COLLECTIONS {
            let err = super::source_fields_query(collection)
                .expect_err(&format!("expected {collection} to be refused"));
            assert!(
                err.to_string().contains("protected"),
                "expected protected refusal for {collection}, got: {err}"
            );
        }
        assert!(super::source_fields_query("FireOutcome").is_ok());
    }
}
