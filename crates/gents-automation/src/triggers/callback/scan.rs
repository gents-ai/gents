use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use defra_node::Node as EmbeddedNode;
use gents_protocol::event_delivery::EventConsumer;
use nuclei::time::MissedTickBehavior;
use serde_json::Value;

use gents_store::config_client::ConfigAccess;
use gents_store::graphql::{document_composite_version, escape_graphql_string};
use gents_store::subscription_source::UpdateSubscriptionSource;

use super::claim::invocation_is_claimable;
use super::{
    documents::create_pending_invocation, documents::load_config_record,
    documents::load_config_record_scoped, documents::load_enabled_binding_records,
    documents::CallbackInvocationDoc,
};
use super::{CallbackEngine, LIFECYCLE_PENDING};
use gents_documents::callback::validate_callback_binding;
use gents_documents::callback_secret_fields::{
    reject_secret_bearing_callback_fields, strip_secret_fields,
};
use gents_documents::CallbackBinding as CallbackBindingDoc;

use crate::triggers::engine::event_delivery::source_scan::{load_doc_ids, load_source_rows};

const CALLBACK_RESCAN_INTERVAL: Duration = Duration::from_secs(30);
const NON_RETRYABLE_FAILED_CACHE_LIMIT: usize = 4096;

pub(super) const CALLBACK_CONFIG_COLLECTIONS: &[&str] =
    &["CallbackBinding", "Callback", "EventSource"];
pub(super) const CALLBACK_LIFECYCLE_COLLECTIONS: &[&str] = &[
    "CallbackBinding",
    "CallbackInvocation",
    "CallbackResult",
    "Callback",
    "EventSource",
];

use crate::triggers::engine::event_delivery::{self, Delivery, GroupOutcome};
pub(super) use crate::triggers::engine::event_source::SourceSchemaCache;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MaterializeOutcome {
    Materialized,
    FilterMiss,
    Unreadable,
    Inactive,
    Suspended,
}

#[derive(Clone)]
pub(super) struct LoadedCallbackConfig {
    pub(super) tenant_id: String,
    pub(super) binding_doc: String,
    pub(super) binding: CallbackBindingDoc,
    pub(super) source_doc: String,
    pub(super) source: gents_documents::EventSource,
    pub(super) callback: Option<(String, gents_documents::Callback)>,
}

impl LoadedCallbackConfig {
    fn scoped_binding_id(&self) -> String {
        gents_protocol::trigger_delivery::scoped_automation_key(
            &self.tenant_id,
            &self.binding.binding_id,
        )
    }
}

fn callback_settled_fingerprint(entry: &LoadedCallbackConfig) -> String {
    serde_json::json!([
        entry.tenant_id,
        entry.binding.agent_did,
        entry.binding.event_source_id,
        entry.binding.callback_id,
        entry.source.source_collection,
        entry.source.filter,
    ])
    .to_string()
}

pub(super) fn rescan_tick() -> nuclei::time::Interval {
    let mut tick = nuclei::time::interval(CALLBACK_RESCAN_INTERVAL);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    tick
}

impl CallbackEngine {
    pub(super) fn new(
        node: Arc<EmbeddedNode>,
        node_did: String,
        ceiling: Option<std::path::PathBuf>,
        cancel: nuclei::sync::CancellationToken,
    ) -> Self {
        Self::with_subscription_source(node.clone(), node, node_did, ceiling, cancel)
    }

    pub(super) fn with_subscription_source(
        subs: Arc<dyn UpdateSubscriptionSource>,
        node: Arc<EmbeddedNode>,
        node_did: String,
        ceiling: Option<std::path::PathBuf>,
        cancel: nuclei::sync::CancellationToken,
    ) -> Self {
        Self {
            node,
            node_did,
            snapshots: None,
            ceiling,
            plugins: Arc::default(),
            subscription_source: subs,
            subscription: None,
            subscribed_collections: RapidHashSet::new(),
            lifecycle_subscription: None,
            config_collection_ids: RapidHashSet::new(),
            invocation_collection_id: None,
            result_collection_id: None,
            desired_collections: RapidHashSet::new(),
            active_binding_agents: RapidHashSet::new(),
            loaded_bindings: Vec::new(),
            source_schema_cache: SourceSchemaCache::default(),
            seen_docs: RapidHashMap::new(),
            suppressed_docs: RapidHashMap::new(),
            cursor_bindings: RapidHashMap::new(),
            settled_cursors: RapidHashMap::new(),
            #[cfg(test)]
            arrival_batch_readonly_txns: 0,
            #[cfg(test)]
            arrival_checkpoint_txns: 0,
            group_collections: RapidHashSet::new(),
            group_actors: RapidHashMap::new(),
            collection_id_to_name: RapidHashMap::new(),
            group_page_cursors: RapidHashMap::new(),
            group_recovery_cursor: 0,
            non_retryable_failed: RapidHashSet::new(),
            recovery_has_open_work: true,
            next_retry_at: None,
            rescan_tick: rescan_tick(),
            cancel,
            workers: None,
            slot_freed: None,
        }
    }

    pub(super) fn ensure_lifecycle_subscription(&mut self) {
        if self.lifecycle_subscription.is_some() {
            return;
        }
        let collection_ids = gents_store::subscription_source::collection_ids(
            &self.node,
            CALLBACK_LIFECYCLE_COLLECTIONS.iter().copied(),
        )
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "callback engine lifecycle subscription unavailable; falling back to interval rescans");
            Vec::new()
        });
        if collection_ids.is_empty() {
            return;
        }
        self.config_collection_ids = gents_store::subscription_source::collection_ids(
            &self.node,
            CALLBACK_CONFIG_COLLECTIONS.iter().copied(),
        )
        .unwrap_or_default()
        .into_iter()
        .collect();
        self.invocation_collection_id = self
            .node
            .get_collection("CallbackInvocation")
            .ok()
            .flatten()
            .map(|def| def.collection_id);
        self.result_collection_id = self
            .node
            .get_collection("CallbackResult")
            .ok()
            .flatten()
            .map(|def| def.collection_id);
        self.lifecycle_subscription =
            Some(self.subscription_source.subscribe_changes(collection_ids));
    }

    pub(super) fn sync_source_subscription(&mut self) {
        if self.desired_collections.is_empty() {
            self.subscription = None;
            self.subscribed_collections.clear();
            return;
        }
        if self.subscription.is_some() && self.subscribed_collections == self.desired_collections {
            return;
        }
        let mut sorted = self
            .desired_collections
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        sorted.sort_unstable();
        match gents_store::subscription_source::collection_ids(&self.node, sorted.iter().copied()) {
            Ok(ids) => {
                self.subscription = Some(self.subscription_source.subscribe_changes(ids));
                self.subscribed_collections = self.desired_collections.clone();
            }
            Err(error) => {
                tracing::warn!(%error, "callback engine source subscription unavailable");
                self.subscription = None;
                self.subscribed_collections.clear();
            }
        }
    }

    pub(super) fn is_non_retryable_failed(&self, key: &(String, i64, String)) -> bool {
        self.non_retryable_failed.contains(key)
    }

    pub(super) fn mark_non_retryable_failed(&mut self, key: (String, i64, String)) {
        if self.non_retryable_failed.len() >= NON_RETRYABLE_FAILED_CACHE_LIMIT {
            self.non_retryable_failed.clear();
        }
        self.non_retryable_failed.insert(key);
    }

    pub(super) fn clear_non_retryable_failed(&mut self) {
        self.non_retryable_failed.clear();
    }

    /// Enabled configured agents with locally verified signing identities
    /// (`EventDelivery.Watcher.scanActors`): excludes `AgentDisabled` and
    /// unresolved agents.
    pub(super) fn watcher_agent_accesses(&self) -> Result<Vec<(String, ConfigAccess)>> {
        let snapshots = self
            .snapshots
            .as_ref()
            .context("callback Agent snapshot unavailable")?;
        let snapshot = snapshots.borrow();
        let identities = snapshot.watcher_identities()?;
        let mut seen = RapidHashSet::new();
        let mut accesses = Vec::with_capacity(identities.len());
        for identity in identities {
            let agent_did = identity.did().to_owned();
            if snapshot.unavailable_agents.get(&agent_did).is_some_and(|u| {
                u.public_reason
                    == gents_protocol::node_readiness::AgentReadinessUnavailableReason::AgentDisabled
            }) {
                continue;
            }
            if !seen.insert(agent_did.clone()) {
                continue;
            }
            let access = ConfigAccess::local_managed_agent(
                self.node.clone(),
                identity::Did::new(&agent_did)?,
                identity.as_ref(),
            )?;
            accesses.push((agent_did, access));
        }
        accesses.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(accesses)
    }

    pub(super) fn access_for_agent(&self, agent_did: &str) -> Result<ConfigAccess> {
        let snapshots = self
            .snapshots
            .as_ref()
            .context("callback Agent snapshot unavailable")?;
        let identities = snapshots.borrow().watcher_identities()?;
        let identity = identities
            .into_iter()
            .find(|identity| identity.did() == agent_did)
            .context("callback Agent identity unavailable")?;
        Ok(ConfigAccess::local_managed_agent(
            self.node.clone(),
            identity::Did::new(agent_did)?,
            identity.as_ref(),
        )?)
    }

    pub(super) async fn reconcile_bindings(&mut self) {
        let bindings = match load_enabled_binding_records(self.node.as_ref(), &self.node_did).await
        {
            Ok(bindings) => bindings,
            Err(error) => {
                tracing::warn!(%error, "callback engine failed to load CallbackBinding rows");
                return;
            }
        };
        let mut desired = RapidHashSet::new();
        let mut active_binding_agents = RapidHashSet::new();
        let mut cursor_bindings = RapidHashMap::new();
        let mut group_collections = RapidHashSet::new();
        let mut group_actors: RapidHashMap<String, RapidHashSet<String>> = RapidHashMap::new();
        let mut loaded_bindings = Vec::with_capacity(bindings.len());
        let mut cached_sources: RapidHashMap<
            (String, String),
            (String, gents_documents::EventSource),
        > = RapidHashMap::new();
        let mut cached_callbacks: RapidHashMap<
            (String, String),
            (String, gents_documents::Callback),
        > = RapidHashMap::new();
        for (binding_doc, tenant_id, binding) in bindings {
            active_binding_agents.insert(binding.agent_did.clone());
            let scoped_binding_id = gents_protocol::trigger_delivery::scoped_automation_key(
                &tenant_id,
                &binding.binding_id,
            );
            let source_key = (tenant_id.clone(), binding.event_source_id.clone());
            let source_entry = if let Some(cached) = cached_sources.get(&source_key) {
                Ok(Some(cached.clone()))
            } else {
                load_config_record_scoped::<gents_documents::EventSource>(
                    &self.node,
                    gents_store::collection::Collection::EventSource,
                    &binding.node_did,
                    &tenant_id,
                    &binding.event_source_id,
                )
                .await
                .inspect(|loaded| {
                    if let Some(entry) = loaded {
                        cached_sources.insert(source_key, entry.clone());
                    }
                })
            };
            match source_entry {
                Ok(Some((source_doc, source))) => {
                    if source.group.is_none() {
                        if !self.cursor_bindings.contains_key(&scoped_binding_id) {
                            let _ = self.load_cursor_scoped(&tenant_id, &binding, &source).await;
                        }
                        cursor_bindings
                            .insert(scoped_binding_id.clone(), source.source_collection.clone());
                    } else {
                        group_collections.insert(source.source_collection.clone());
                        group_actors
                            .entry(source.source_collection.clone())
                            .or_default()
                            .insert(binding.agent_did.clone());
                    }
                    desired.insert(source.source_collection.clone());
                    let callback_key = (tenant_id.clone(), binding.callback_id.clone());
                    let callback = if let Some(cached) = cached_callbacks.get(&callback_key) {
                        Some(cached.clone())
                    } else {
                        match load_config_record_scoped::<gents_documents::Callback>(
                            &self.node,
                            gents_store::collection::Collection::Callback,
                            &binding.node_did,
                            &tenant_id,
                            &binding.callback_id,
                        )
                        .await
                        {
                            Ok(Some(entry)) => {
                                cached_callbacks.insert(callback_key, entry.clone());
                                Some(entry)
                            }
                            Ok(None) => None,
                            Err(error) => {
                                tracing::warn!(%error, binding_id = %binding.binding_id, "callback load failed");
                                None
                            }
                        }
                    };
                    loaded_bindings.push(LoadedCallbackConfig {
                        tenant_id,
                        binding_doc,
                        binding,
                        source_doc,
                        source,
                        callback,
                    });
                }
                Ok(None) => {
                    tracing::warn!(binding_id = %binding.binding_id, "callback EventSource missing for owner")
                }
                Err(error) => {
                    tracing::warn!(%error, binding_id = %binding.binding_id, "callback EventSource load failed")
                }
            }
        }
        for (collection, actors) in &group_actors {
            let added = actors
                .iter()
                .filter(|actor| {
                    !self
                        .group_actors
                        .get(collection)
                        .is_some_and(|old| old.contains(*actor))
                })
                .cloned()
                .collect::<RapidHashSet<_>>();
            if added.is_empty() {
                continue;
            }
            if let Err(error) = self.seed_seen_docs(collection, &added).await {
                tracing::warn!(
                    source_collection = %collection,
                    %error,
                    "callback engine seed_seen_docs failed; forward-only semantics may be weaker"
                );
            }
        }
        self.desired_collections = desired;
        self.active_binding_agents = active_binding_agents;
        self.cursor_bindings = cursor_bindings;
        let active_fingerprints: RapidHashMap<String, String> = loaded_bindings
            .iter()
            .filter(|entry| entry.source.group.is_none())
            .map(|entry| {
                (
                    entry.scoped_binding_id(),
                    callback_settled_fingerprint(entry),
                )
            })
            .collect();
        self.settled_cursors.retain(|binding_id, (fingerprint, _)| {
            active_fingerprints
                .get(binding_id)
                .is_some_and(|current| current == fingerprint)
        });
        self.suppressed_docs
            .retain(|(binding_id, _, _, _), _| active_fingerprints.contains_key(binding_id));
        self.loaded_bindings = loaded_bindings;
        self.seen_docs
            .retain(|collection, _| group_collections.contains(collection));
        for (collection, actors) in &mut self.seen_docs {
            if let Some(active) = group_actors.get(collection) {
                actors.retain(|actor, _| active.contains(actor));
            }
        }
        self.group_collections = group_collections;
        self.group_actors = group_actors;
        self.sync_source_subscription();
    }

    async fn seed_seen_docs(
        &mut self,
        collection: &str,
        actors: &RapidHashSet<String>,
    ) -> Result<()> {
        for actor in actors {
            let access = match self.access_for_agent(actor) {
                Ok(access) => access,
                Err(error) => {
                    tracing::warn!(
                        source_collection = %collection,
                        agent_did = %actor,
                        %error,
                        "callback engine seed_seen_docs skipped unavailable Agent"
                    );
                    continue;
                }
            };
            let rows = nuclei::select! {
                biased;
                _ = self.cancel.cancelled() => return Ok(()),
                rows = load_source_rows(&access, collection, (collection == "CallbackResult").then_some("parent_linked"), None) => rows?,
            };
            let mut ids = RapidHashSet::new();
            for row in rows {
                if collection != "CallbackResult" || row["parent_linked"].as_bool() == Some(true) {
                    ids.insert(
                        row["_docID"]
                            .as_str()
                            .context("callback source seed lacks document ID")?
                            .to_owned(),
                    );
                }
            }
            self.seen_docs
                .entry(collection.to_string())
                .or_default()
                .entry(actor.clone())
                .or_default()
                .extend(ids);
        }
        Ok(())
    }

    fn has_seen(&self, collection: &str, doc_id: &str) -> bool {
        self.group_actors.get(collection).is_some_and(|actors| {
            actors
                .iter()
                .all(|actor| self.has_seen_as(collection, doc_id, actor))
        })
    }

    fn has_seen_as(&self, collection: &str, doc_id: &str, actor: &str) -> bool {
        self.seen_docs
            .get(collection)
            .and_then(|actors| actors.get(actor))
            .is_some_and(|docs| docs.contains(doc_id))
    }

    fn mark_seen(&mut self, collection: &str, doc_id: &str, actor: &str) {
        self.seen_docs
            .entry(collection.to_string())
            .or_default()
            .entry(actor.to_owned())
            .or_default()
            .insert(doc_id.to_string());
    }

    pub(super) async fn rescan_created_docs(&mut self) {
        self.recover_group_page().await;
        self.deliver_arrivals(None).await;
        let collections: Vec<String> = self.group_collections.iter().cloned().collect();
        for collection in collections {
            let mut ids = RapidHashSet::new();
            for actor in self.group_actors.get(&collection).into_iter().flatten() {
                let access = match self.access_for_agent(actor) {
                    Ok(access) => access,
                    Err(error) => {
                        tracing::warn!(source_collection = %collection, agent_did = %actor, %error, "callback engine rescan skipped unavailable Agent");
                        continue;
                    }
                };
                let read = nuclei::select! {
                    biased;
                    _ = self.cancel.cancelled() => return,
                    ids = load_doc_ids(&access, &collection) => ids,
                };
                match read {
                    Ok(found) => ids.extend(found),
                    Err(error) => {
                        tracing::warn!(source_collection = %collection, agent_did = %actor, %error, "callback engine rescan query failed")
                    }
                }
            }
            let mut ids = ids.into_iter().collect::<Vec<_>>();
            ids.sort();
            for doc_id in ids {
                if self.cancel.is_cancelled() {
                    return;
                }
                if self.has_seen(&collection, &doc_id) {
                    continue;
                }
                self.handle_created_doc(&collection, &doc_id).await;
            }
        }
    }

    pub(super) async fn handle_source_batch(&mut self, batch: events::DocumentChangeBatch) {
        if batch.resync_required {
            if gents_store::subscription_source::overflowed(&batch) {
                tracing::warn!(
                    updates = batch.updates,
                    "callback engine document-change capacity exceeded; rescanning created docs"
                );
            }
            self.rescan_created_docs().await;
            return;
        }
        if batch.changes.is_empty() {
            return;
        }

        let mut changed_cursor_collections = RapidHashSet::new();
        let mut group_docs = Vec::new();
        let mut seen_group_pairs = RapidHashSet::new();
        for update in batch.changes {
            let Some(collection) = self.resolve_collection_name(&update.collection_id).await else {
                continue;
            };
            if self
                .cursor_bindings
                .values()
                .any(|source| source == &collection)
            {
                changed_cursor_collections.insert(collection.clone());
            }
            if !update.doc_id.is_empty()
                && self.group_collections.contains(&collection)
                && !self.has_seen(&collection, &update.doc_id)
                && seen_group_pairs.insert((collection.clone(), update.doc_id.clone()))
            {
                group_docs.push((collection, update.doc_id));
            }
        }
        let mut cursor_collections = changed_cursor_collections.into_iter().collect::<Vec<_>>();
        cursor_collections.sort();
        for collection in cursor_collections {
            if self.cancel.is_cancelled() {
                return;
            }
            self.deliver_arrivals(Some(&collection)).await;
        }
        for (collection, doc_id) in group_docs {
            if self.cancel.is_cancelled() {
                return;
            }
            if !self.has_seen(&collection, &doc_id) {
                self.handle_created_doc(&collection, &doc_id).await;
            }
        }
    }

    #[cfg(test)]
    pub(super) async fn load_cursor(
        &self,
        binding: &CallbackBindingDoc,
        source: &gents_documents::EventSource,
    ) -> Result<String> {
        self.load_cursor_scoped(gents_store::identity::DEFAULT_TENANT_ID, binding, source)
            .await
    }

    pub(super) async fn load_cursor_scoped(
        &self,
        tenant_id: &str,
        binding: &CallbackBindingDoc,
        source: &gents_documents::EventSource,
    ) -> Result<String> {
        let consumer = EventConsumer::CallbackBinding {
            binding_id: gents_protocol::trigger_delivery::scoped_automation_key(
                tenant_id,
                &binding.binding_id,
            ),
        };
        let access = self.access_for_agent(&binding.agent_did)?;
        let record = access
            .transact_readonly("callback.read_arrival_cursor", |txn| {
                let consumer = &consumer;
                Box::pin(async move {
                    gents_documents::event_source_cursor::load_for_source(
                        txn,
                        &binding.node_did,
                        consumer,
                        &source.source_collection,
                    )
                    .await
                })
            })
            .await;
        let record = match record {
            Ok(Some(record)) => Ok(record),
            Ok(None) => {
                access
                    .transact_write("callback.seed_arrival_cursor", |txn| {
                        let consumer = &consumer;
                        Box::pin(async move {
                            gents_documents::event_consumer::load_or_seed_for_source(
                                txn,
                                &binding.node_did,
                                consumer,
                                &source.source_collection,
                            )
                            .await
                        })
                    })
                    .await
            }
            Err(error) => Err(error),
        };
        match record {
            Ok(record) => Ok(record.cursor.after),
            Err(error) => {
                tracing::warn!(
                    binding_id = %binding.binding_id,
                    %error,
                    "callback arrival cursor unavailable; delivery remains pending"
                );
                Err(error)
            }
        }
    }

    /// Advances the cursor when every arrival up to it is admitted or
    /// excluded by the cursor owner.
    async fn checkpoint(
        &mut self,
        tenant_id: &str,
        binding: &CallbackBindingDoc,
        collection: &str,
        position: &str,
    ) -> Result<bool> {
        #[cfg(test)]
        {
            self.arrival_checkpoint_txns += 1;
        }
        let consumer = EventConsumer::CallbackBinding {
            binding_id: gents_protocol::trigger_delivery::scoped_automation_key(
                tenant_id,
                &binding.binding_id,
            ),
        };
        let access = self.access_for_agent(&binding.agent_did)?;
        access
            .transact_write("callback.advance_arrival", |txn| {
                let consumer = &consumer;
                Box::pin(async move {
                    gents_documents::event_consumer::checkpoint_prefix(
                        txn,
                        &binding.node_did,
                        consumer,
                        collection,
                        position,
                        false,
                    )
                    .await
                })
            })
            .await
    }

    fn prune_settled_cursors(&mut self, binding_id: &str, through: u64) {
        if let Some((_, settled)) = self.settled_cursors.get_mut(binding_id) {
            settled.retain(|&cursor| cursor > through);
        }
    }

    fn record_settled_cursor(&mut self, entry: &LoadedCallbackConfig, cursor: u64) {
        let fingerprint = callback_settled_fingerprint(entry);
        let slot = self
            .settled_cursors
            .entry(entry.scoped_binding_id())
            .or_insert_with(|| (fingerprint.clone(), RapidHashSet::new()));
        if slot.0 != fingerprint {
            slot.0 = fingerprint;
            slot.1.clear();
        }
        slot.1.insert(cursor);
    }

    fn is_cursor_settled(&self, binding_id: &str, cursor: u64) -> bool {
        self.settled_cursors
            .get(binding_id)
            .is_some_and(|(_, settled)| settled.contains(&cursor))
    }

    pub(super) async fn deliver_arrivals(&mut self, collection: Option<&str>) {
        let loaded = self.loaded_bindings.clone();
        for entry in loaded {
            if self.cancel.is_cancelled() {
                return;
            }
            let scoped_id = entry.scoped_binding_id();
            if entry.source.group.is_some()
                || !self.cursor_bindings.contains_key(&scoped_id)
                || collection.is_some_and(|collection| collection != entry.source.source_collection)
            {
                continue;
            }
            if let Err(error) = self.deliver_binding_arrivals(&entry).await {
                tracing::warn!(
                    binding_id = %entry.binding.binding_id,
                    source_collection = %entry.source.source_collection,
                    %error,
                    "callback arrival delivery remains pending"
                );
            }
        }
    }

    async fn deliver_binding_arrivals(&mut self, entry: &LoadedCallbackConfig) -> Result<()> {
        use gents_documents::event_source_cursor::{
            decide_actor_probe, ActorProbeAction, ProbeMode, ProbeOutcomeKind,
        };
        let binding = &entry.binding;
        let source = &entry.source;
        let scoped_binding_id = entry.scoped_binding_id();
        let collection = source.source_collection.as_str();
        if !gents_store::identity::agent_dispatch_tenant_active(
            &self.node,
            &binding.node_did,
            &binding.agent_did,
        )
        .await
        .unwrap_or(false)
        {
            return Ok(());
        }
        let access = self.access_for_agent(&binding.agent_did)?;
        let consumer = EventConsumer::CallbackBinding {
            binding_id: scoped_binding_id.clone(),
        };
        let mut checkpointed_after = self
            .load_cursor_scoped(&entry.tenant_id, binding, source)
            .await?;
        let mut checkpointed_u64: u64 = checkpointed_after
            .parse()
            .context("callback arrival cursor is not a numeric position")?;
        self.prune_settled_cursors(&scoped_binding_id, checkpointed_u64);
        let mut scan_after = checkpointed_after.clone();
        let mut unadmitted = false;
        loop {
            let page_start = scan_after.clone();
            let page_start_u64: u64 = page_start
                .parse()
                .context("callback arrival page cursor is not numeric")?;
            let response = access
                .execute(&format!(
                    "{{ _documentArrivals(collection: \"{}\", after: \"{}\", limit: 128) {{ next entries {{ cursor docID }} }} }}",
                    escape_graphql_string(collection),
                    escape_graphql_string(&scan_after),
                ))
                .await?;
            let page = &response["data"]["_documentArrivals"];
            let next = page["next"]
                .as_str()
                .context("arrival query omitted next cursor")?;
            let next_u64: u64 = next
                .parse()
                .context("arrival query next cursor is not numeric")?;
            let entries = page["entries"]
                .as_array()
                .context("arrival query omitted entries")?;
            let mut parsed_entries = Vec::with_capacity(entries.len());
            let mut to_check = Vec::new();
            for item in entries {
                let doc_id = item["docID"]
                    .as_str()
                    .context("arrival lacks document ID")?;
                let position = item["cursor"].as_str().context("arrival lacks cursor")?;
                let pos_u64: u64 = position.parse().context("arrival cursor is not numeric")?;
                parsed_entries.push((pos_u64, position, doc_id));
                if !self.is_cursor_settled(&scoped_binding_id, pos_u64) {
                    to_check.push((pos_u64, doc_id));
                }
            }
            if !to_check.is_empty() {
                #[cfg(test)]
                {
                    self.arrival_batch_readonly_txns += 1;
                }
                let admitted_set = event_delivery::batch_admitted_arrivals(
                    &access,
                    "callback.batch_arrival_admitted",
                    &binding.node_did,
                    &consumer,
                    collection,
                    &to_check,
                )
                .await?;
                for pos_u64 in admitted_set {
                    self.record_settled_cursor(entry, pos_u64);
                }
            }
            // An arrival is admitted only once a worker records its claim, which
            // commits after publication. The rest of the page is still published
            // (idempotently, by arrival key) so a burst does not wait one rescan
            // per arrival; the cursor advances on a later pass. Unreadable or
            // hidden slots hold the durable cursor back without blocking later
            // readable arrivals or opening doomed checkpoint writes.
            let mut expected_cursor = page_start_u64.saturating_add(1);
            for (pos_u64, position, doc_id) in parsed_entries {
                if self.cancel.is_cancelled() {
                    return Ok(());
                }
                if pos_u64 > expected_cursor {
                    unadmitted = true;
                }
                expected_cursor = pos_u64.saturating_add(1);
                if self.is_cursor_settled(&scoped_binding_id, pos_u64) {
                    if !unadmitted {
                        if self
                            .checkpoint(&entry.tenant_id, binding, collection, position)
                            .await?
                        {
                            checkpointed_after = position.to_owned();
                            checkpointed_u64 = pos_u64;
                            self.prune_settled_cursors(&scoped_binding_id, checkpointed_u64);
                        } else {
                            unadmitted = true;
                        }
                    }
                    continue;
                }
                let observed_auth_rev =
                    gents_store::subscription_source::current_auth_rev(&self.node);
                let suppression_key = (
                    scoped_binding_id.clone(),
                    binding.agent_did.clone(),
                    collection.to_owned(),
                    doc_id.to_owned(),
                );
                let suppressed =
                    self.suppressed_docs.get(&suppression_key) == Some(&observed_auth_rev);
                if matches!(
                    decide_actor_probe(
                        ProbeMode::BoundedAtAuthRev,
                        true,
                        true,
                        false,
                        suppressed,
                        ProbeOutcomeKind::VisibleMatch,
                    ),
                    ActorProbeAction::SkipSuppressedAtCurrentAuthRev
                        | ActorProbeAction::SkipAlreadySeen
                        | ActorProbeAction::SkipTenantSuspended
                ) {
                    unadmitted = true;
                    continue;
                }
                let outcome = self
                    .materialize_for_binding_with_config(
                        Some(entry),
                        binding,
                        collection,
                        doc_id,
                        false,
                    )
                    .await?;
                match outcome {
                    MaterializeOutcome::Unreadable => {
                        if decide_actor_probe(
                            ProbeMode::BoundedAtAuthRev,
                            true,
                            true,
                            false,
                            false,
                            ProbeOutcomeKind::NotVisibleToActor,
                        ) == ActorProbeAction::SuppressAtCurrentAuthRev
                        {
                            self.suppressed_docs
                                .insert(suppression_key, observed_auth_rev);
                        }
                        unadmitted = true;
                        continue;
                    }
                    MaterializeOutcome::Inactive | MaterializeOutcome::Suspended => {
                        unadmitted = true;
                        continue;
                    }
                    MaterializeOutcome::FilterMiss => {
                        self.suppressed_docs.remove(&suppression_key);
                        self.record_settled_cursor(entry, pos_u64);
                    }
                    MaterializeOutcome::Materialized => {
                        self.suppressed_docs.remove(&suppression_key);
                    }
                }
                if unadmitted {
                    continue;
                }
                if self
                    .checkpoint(&entry.tenant_id, binding, collection, position)
                    .await?
                {
                    checkpointed_after = position.to_owned();
                    checkpointed_u64 = pos_u64;
                    self.prune_settled_cursors(&scoped_binding_id, checkpointed_u64);
                } else {
                    unadmitted = true;
                }
            }
            if next_u64 >= expected_cursor {
                unadmitted = true;
            }
            // The journal is drained only when a page makes no progress.
            if !unadmitted && next != checkpointed_after {
                if self
                    .checkpoint(&entry.tenant_id, binding, collection, next)
                    .await?
                {
                    checkpointed_after = next.to_owned();
                    checkpointed_u64 = next_u64;
                    self.prune_settled_cursors(&scoped_binding_id, checkpointed_u64);
                } else {
                    unadmitted = true;
                }
            }
            if next == page_start {
                return Ok(());
            }
            scan_after = next.to_owned();
        }
    }

    pub(super) async fn handle_created_doc(&mut self, collection: &str, doc_id: &str) {
        let loaded = self.loaded_bindings.clone();
        let mut unsettled = RapidHashSet::new();
        for entry in loaded {
            if entry.source.source_collection != collection || entry.source.group.is_none() {
                continue;
            }
            if self.has_seen_as(collection, doc_id, &entry.binding.agent_did) {
                continue;
            }
            if !gents_store::identity::agent_dispatch_tenant_active(
                &self.node,
                &entry.binding.node_did,
                &entry.binding.agent_did,
            )
            .await
            .unwrap_or(false)
            {
                unsettled.insert(entry.binding.agent_did.clone());
                continue;
            }
            match self
                .materialize_for_binding_with_config(
                    Some(&entry),
                    &entry.binding,
                    collection,
                    doc_id,
                    true,
                )
                .await
            {
                Ok(MaterializeOutcome::Unreadable | MaterializeOutcome::Suspended) => {
                    unsettled.insert(entry.binding.agent_did.clone());
                }
                Ok(
                    MaterializeOutcome::Materialized
                    | MaterializeOutcome::FilterMiss
                    | MaterializeOutcome::Inactive,
                ) => {}
                Err(error) => {
                    unsettled.insert(entry.binding.agent_did.clone());
                    tracing::warn!(
                        binding_id = %entry.binding.binding_id,
                        source_collection = %collection,
                        source_doc_id = %doc_id,
                        %error,
                        "callback invocation materialize failed"
                    );
                }
            }
        }
        let actors = self
            .group_actors
            .get(collection)
            .cloned()
            .unwrap_or_default();
        for actor in actors {
            if !unsettled.contains(&actor) {
                self.mark_seen(collection, doc_id, &actor);
            }
        }
    }

    #[cfg(test)]
    pub(super) async fn materialize_for_binding(
        &mut self,
        binding: &CallbackBindingDoc,
        collection: &str,
        doc_id: &str,
        grouped: bool,
    ) -> Result<bool> {
        Ok(self
            .materialize_for_binding_with_config(None, binding, collection, doc_id, grouped)
            .await?
            == MaterializeOutcome::Materialized)
    }

    async fn materialize_for_binding_with_config(
        &mut self,
        preloaded: Option<&LoadedCallbackConfig>,
        binding: &CallbackBindingDoc,
        collection: &str,
        doc_id: &str,
        grouped: bool,
    ) -> Result<MaterializeOutcome> {
        let tenant_id = preloaded.map_or(gents_store::identity::DEFAULT_TENANT_ID, |loaded| {
            loaded.tenant_id.as_str()
        });
        let (binding_doc, binding, source_doc, event, preloaded_callback) =
            if let Some(loaded) = preloaded {
                (
                    loaded.binding_doc.clone(),
                    loaded.binding.clone(),
                    loaded.source_doc.clone(),
                    loaded.source.clone(),
                    loaded.callback.clone(),
                )
            } else {
                let Some((binding_doc, binding)) = load_config_record::<CallbackBindingDoc>(
                    &self.node,
                    gents_store::collection::Collection::CallbackBinding,
                    &binding.node_did,
                    &binding.binding_id,
                )
                .await?
                else {
                    return Ok(MaterializeOutcome::Inactive);
                };
                let (source_doc, event) = load_config_record::<gents_documents::EventSource>(
                    &self.node,
                    gents_store::collection::Collection::EventSource,
                    &binding.node_did,
                    &binding.event_source_id,
                )
                .await?
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "CallbackBinding {} EventSource missing for owner",
                        binding.binding_id
                    )
                })?;
                (binding_doc, binding, source_doc, event, None)
            };
        let binding = &binding;
        if !binding.enabled {
            return Ok(MaterializeOutcome::Inactive);
        }
        if let Err(error) = validate_callback_binding(binding) {
            tracing::warn!(
                binding_id = %binding.binding_id,
                %error,
                "callback binding invalid at scan"
            );
            return Ok(MaterializeOutcome::Inactive);
        }
        if event.source_collection != collection || event.group.is_some() != grouped {
            return Ok(MaterializeOutcome::Inactive);
        }
        let access = self.access_for_agent(&binding.agent_did)?;
        if !event_delivery::callback_result_ready(&access, collection, doc_id).await? {
            return Ok(MaterializeOutcome::Unreadable);
        }
        anyhow::ensure!(
            event.event_kind.as_deref().unwrap_or("created") == "created",
            "callback EventSource requires supported created event kind"
        );

        reject_secret_bearing_callback_fields(&binding.binding_id, event.filter.as_deref(), None)?;
        let (callback_doc, callback) = match preloaded_callback {
            Some(entry) => entry,
            None => load_config_record_scoped::<gents_documents::Callback>(
                &self.node,
                gents_store::collection::Collection::Callback,
                &binding.node_did,
                tenant_id,
                &binding.callback_id,
            )
            .await?
            .ok_or_else(|| anyhow::anyhow!("Callback {} missing for owner", binding.callback_id))?,
        };
        if !callback.enabled {
            return Ok(MaterializeOutcome::Inactive);
        }
        let probe = probe_filter(&access, collection, doc_id, event.filter.as_deref()).await?;
        let probe_outcome =
            gents_documents::event_source_cursor::ProbeOutcomeKind::from_source_probe(
                probe.outcome(),
            );
        let source_tenant_active = if matches!(
            probe_outcome,
            gents_documents::event_source_cursor::ProbeOutcomeKind::VisibleMatch
                | gents_documents::event_source_cursor::ProbeOutcomeKind::VisibleMiss
        ) {
            crate::triggers::engine::event_source::source_doc_tenant_active(
                &self.source_schema_cache,
                &self.node,
                &access,
                &binding.node_did,
                collection,
                doc_id,
            )
            .await
        } else {
            true
        };
        let source_version = match (
            gents_documents::event_source_cursor::decide_actor_probe(
                gents_documents::event_source_cursor::ProbeMode::BoundedAtAuthRev,
                true,
                source_tenant_active,
                false,
                false,
                probe_outcome,
            ),
            probe,
        ) {
            (
                gents_documents::event_source_cursor::ActorProbeAction::Deliver,
                gents_documents::event_source_cursor::SourceProbeResult::Matched(version),
            ) => version,
            (gents_documents::event_source_cursor::ActorProbeAction::SettleFilterMiss, _) => {
                return Ok(MaterializeOutcome::FilterMiss);
            }
            (gents_documents::event_source_cursor::ActorProbeAction::SkipTenantSuspended, _) => {
                return Ok(MaterializeOutcome::Suspended);
            }
            (
                gents_documents::event_source_cursor::ActorProbeAction::SuppressAtCurrentAuthRev
                | gents_documents::event_source_cursor::ActorProbeAction::DeferUnreadableSpin
                | gents_documents::event_source_cursor::ActorProbeAction::RetryTransient
                | gents_documents::event_source_cursor::ActorProbeAction::SkipAlreadySeen
                | gents_documents::event_source_cursor::ActorProbeAction::SkipSuppressedAtCurrentAuthRev,
                _,
            ) => {
                return Ok(MaterializeOutcome::Unreadable);
            }
            _ => unreachable!("decide_actor_probe agrees with SourceProbeResult"),
        };
        let delivery = Delivery::Callback {
            binding,
            source: &event,
        };
        let correlation = match delivery.correlation_field() {
            Some(field) => {
                self.source_field(&access, collection, doc_id, field)
                    .await?
            }
            None => None,
        };
        let (key, input, origin) = if event.group.is_some() {
            delivery.validate_group()?;
            let correlation =
                correlation.ok_or_else(|| anyhow::anyhow!("callback group correlation missing"))?;
            let materialized = self
                .materialize_group(
                    tenant_id,
                    binding,
                    &event,
                    &correlation,
                    Some((&binding_doc, &source_doc, &callback_doc, &callback)),
                )
                .await?;
            return Ok(if materialized {
                MaterializeOutcome::Materialized
            } else {
                MaterializeOutcome::Inactive
            });
        } else {
            let scoped_binding_id = preloaded.map_or_else(
                || binding.binding_id.clone(),
                LoadedCallbackConfig::scoped_binding_id,
            );
            let input = fetch_source_doc(
                &self.node,
                &access,
                &self.source_schema_cache,
                collection,
                doc_id,
                Some(&source_version),
                binding,
            )
            .await?;
            (
                gents_protocol::trigger_delivery::idempotency_key(
                    &scoped_binding_id,
                    collection,
                    doc_id,
                ),
                input,
                gents_documents::CallbackInvocationOrigin::Event {
                    binding_id: binding.binding_id.clone(),
                    source_collection: collection.into(),
                    source_doc_id: doc_id.into(),
                    source_version: Some(source_version),
                },
            )
        };
        let invocation = CallbackInvocationDoc {
            invocation_id: uuid::Uuid::new_v4().to_string(),
            owner_node_did: binding.node_did.clone(),
            agent_did: binding.agent_did.clone(),
            callback_id: binding.callback_id.clone(),
            configuration_generation: Some(super::documents::configuration_generation(
                binding,
                &event,
                &callback,
                &super::documents::CallbackConfigDocIds {
                    binding: binding_doc,
                    source: source_doc,
                    callback: callback_doc,
                },
            )?),
            claimed_callback: None,
            input,
            origin,
            idempotency_key: key,
            caused_by_correlation: correlation,
            lifecycle_state: LIFECYCLE_PENDING.to_string(),
            attempts: Some(0),
            action_plan: None,
            action_journal: None,
            error: None,
            claimed_at: None,
            created_at: Some(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
        };
        self.publish_invocation(invocation, &callback).await?;
        Ok(MaterializeOutcome::Materialized)
    }

    async fn source_field(
        &self,
        access: &ConfigAccess,
        collection: &str,
        doc_id: &str,
        field: &str,
    ) -> Result<Option<String>> {
        gents_store::graphql::validate_collection_identifier(collection)?;
        gents_store::graphql::validate_graphql_name(field)?;
        let query = format!(
            "{{{collection}(filter:{{_docID:{{_eq:\"{}\"}}}},limit:1){{{field}}}}}",
            escape_graphql_string(doc_id)
        );
        let response = access
            .transact_readonly("source_field", |txn| {
                let query = &query;
                Box::pin(async move { txn.execute_local_response(query).await })
            })
            .await?;
        Ok(gents_store::graphql::rows::<Value>(&response, collection)?
            .first()
            .and_then(|row| row.get(field))
            .and_then(Value::as_str)
            .map(str::to_owned))
    }

    async fn publish_invocation(
        &self,
        invocation: CallbackInvocationDoc,
        callback: &gents_documents::Callback,
    ) -> Result<bool> {
        let access = self.access_for_agent(&invocation.agent_did)?;
        let stored = create_pending_invocation(&self.node, &access, &invocation).await?;
        if invocation_is_claimable(&self.node_did, &stored) {
            if let Err(error) = self.execute_invocation(&stored, callback).await {
                tracing::warn!(
                    invocation_id = %stored.invocation_id,
                    %error,
                    "callback invocation run failed"
                );
            }
        }
        Ok(true)
    }

    async fn materialize_group(
        &self,
        tenant_id: &str,
        binding: &CallbackBindingDoc,
        source: &gents_documents::EventSource,
        correlation: &str,
        expected_docs: Option<(&str, &str, &str, &gents_documents::Callback)>,
    ) -> Result<bool> {
        validate_callback_binding(binding)?;
        reject_secret_bearing_callback_fields(&binding.binding_id, source.filter.as_deref(), None)?;
        let (binding_doc, source_doc, callback_doc, callback) =
            if let Some((binding_doc, source_doc, callback_doc, callback)) = expected_docs {
                (
                    binding_doc.to_owned(),
                    source_doc.to_owned(),
                    callback_doc.to_owned(),
                    callback.clone(),
                )
            } else {
                let (binding_doc, current_binding) =
                    load_config_record_scoped::<CallbackBindingDoc>(
                        &self.node,
                        gents_store::collection::Collection::CallbackBinding,
                        &binding.node_did,
                        tenant_id,
                        &binding.binding_id,
                    )
                    .await?
                    .context("callback binding missing for owner")?;
                let (source_doc, current_source) =
                    load_config_record_scoped::<gents_documents::EventSource>(
                        &self.node,
                        gents_store::collection::Collection::EventSource,
                        &binding.node_did,
                        tenant_id,
                        &binding.event_source_id,
                    )
                    .await?
                    .context("callback source missing for owner")?;
                anyhow::ensure!(
                    &current_binding == binding && &current_source == source,
                    "callback group configuration changed before materialization"
                );
                let (callback_doc, callback) =
                    load_config_record_scoped::<gents_documents::Callback>(
                        &self.node,
                        gents_store::collection::Collection::Callback,
                        &binding.node_did,
                        tenant_id,
                        &binding.callback_id,
                    )
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("callback missing for owner"))?;
                (binding_doc, source_doc, callback_doc, callback)
            };
        if !binding.enabled || !callback.enabled {
            return Ok(false);
        }
        let delivery = Delivery::Callback { binding, source };
        let access = self.access_for_agent(&binding.agent_did)?;
        let GroupOutcome::Ready { docs, .. } = event_delivery::evaluate_group(
            &self.node,
            &self.source_schema_cache,
            &access,
            delivery,
            correlation,
        )
        .await?
        else {
            return Ok(false);
        };
        let fields = binding.projected_fields()?;
        let available = self
            .source_schema_cache
            .fields_for(&source.source_collection, &self.node)
            .await?;
        anyhow::ensure!(
            fields
                .iter()
                .all(|field| field == "_docID" || available.contains(field)),
            "callback input field is not a scalar source field"
        );
        let input = Value::Array(
            docs.into_iter()
                .map(|row| {
                    strip_secret_fields(Value::Object(
                        fields
                            .iter()
                            .filter_map(|field| {
                                row.get(field).cloned().map(|value| (field.clone(), value))
                            })
                            .collect(),
                    ))
                })
                .collect(),
        );
        let group_key = delivery.group_key(correlation);
        self.publish_invocation(
            CallbackInvocationDoc {
                invocation_id: uuid::Uuid::new_v4().to_string(),
                owner_node_did: binding.node_did.clone(),
                agent_did: binding.agent_did.clone(),
                callback_id: binding.callback_id.clone(),
                configuration_generation: Some(super::documents::configuration_generation(
                    binding,
                    source,
                    &callback,
                    &super::documents::CallbackConfigDocIds {
                        binding: binding_doc,
                        source: source_doc,
                        callback: callback_doc,
                    },
                )?),
                claimed_callback: None,
                input,
                origin: gents_documents::CallbackInvocationOrigin::EventGroup {
                    binding_id: binding.binding_id.clone(),
                    group_key: group_key.clone(),
                },
                idempotency_key: group_key,
                caused_by_correlation: Some(correlation.to_owned()),
                lifecycle_state: LIFECYCLE_PENDING.into(),
                attempts: Some(0),
                action_plan: None,
                action_journal: None,
                error: None,
                claimed_at: None,
                created_at: Some(
                    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                ),
            },
            &callback,
        )
        .await
    }

    async fn recover_group_page(&mut self) {
        let mut grouped = self
            .loaded_bindings
            .iter()
            .filter(|entry| entry.source.group.is_some())
            .cloned()
            .collect::<Vec<_>>();
        grouped.sort_by(|a, b| a.binding.binding_id.cmp(&b.binding.binding_id));
        let active = grouped
            .iter()
            .map(|entry| {
                Delivery::Callback {
                    binding: &entry.binding,
                    source: &entry.source,
                }
                .consumer_key()
            })
            .collect::<RapidHashSet<_>>();
        self.group_page_cursors
            .retain(|key, _| active.contains(key));
        if grouped.is_empty() {
            return;
        }
        let index = self.group_recovery_cursor % grouped.len();
        self.group_recovery_cursor = (index + 1) % grouped.len();
        let entry = &grouped[index];
        let binding = &entry.binding;
        let source = &entry.source;
        let delivery = Delivery::Callback { binding, source };
        let key = delivery.consumer_key();
        let access = match self.access_for_agent(&binding.agent_did) {
            Ok(access) => access,
            Err(error) => {
                tracing::warn!(%error, binding_id = %binding.binding_id, "callback group recovery Agent unavailable");
                return;
            }
        };
        match event_delivery::group_correlation_page(
            &access,
            delivery,
            self.group_page_cursors.get(&key).map(String::as_str),
        )
        .await
        {
            Ok((correlations, next, complete)) => {
                if complete {
                    self.group_page_cursors.remove(&key);
                } else if let Some(next) = next {
                    self.group_page_cursors.insert(key, next);
                }
                for correlation in correlations {
                    if self.cancel.is_cancelled() {
                        return;
                    }
                    let preloaded = entry.callback.as_ref().map(|(cb_doc, cb)| {
                        (
                            entry.binding_doc.as_str(),
                            entry.source_doc.as_str(),
                            cb_doc.as_str(),
                            cb,
                        )
                    });
                    if let Err(error) = self
                        .materialize_group(
                            &entry.tenant_id,
                            binding,
                            source,
                            &correlation,
                            preloaded,
                        )
                        .await
                    {
                        tracing::warn!(%error,binding_id=%binding.binding_id,"callback group recovery failed");
                    }
                }
            }
            Err(error) => {
                tracing::warn!(%error,binding_id=%binding.binding_id,"callback group recovery page failed")
            }
        }
    }

    async fn resolve_collection_name(&mut self, collection_id: &str) -> Option<String> {
        if let Some(name) = self.collection_id_to_name.get(collection_id) {
            return Some(name.clone());
        }
        let names = match self.node.list_collections() {
            Ok(names) => names,
            Err(error) => {
                tracing::warn!(%error, "callback engine failed to list collections");
                return None;
            }
        };
        for name in names {
            let def = match self.node.get_collection(&name) {
                Ok(Some(def)) => def,
                Ok(None) => continue,
                Err(error) => {
                    tracing::warn!(name = %name, %error, "callback engine collection lookup failed");
                    continue;
                }
            };
            self.collection_id_to_name
                .insert(def.collection_id.clone(), def.name.clone());
        }
        self.collection_id_to_name.get(collection_id).cloned()
    }
}

pub(super) async fn probe_filter(
    access: &ConfigAccess,
    collection: &str,
    source_doc_id: &str,
    filter: Option<&str>,
) -> Result<gents_documents::event_source_cursor::SourceProbeResult> {
    event_delivery::probe_document(access, collection, source_doc_id, filter).await
}

pub(super) async fn fetch_source_doc(
    node: &std::sync::Arc<EmbeddedNode>,
    access: &ConfigAccess,
    cache: &SourceSchemaCache,
    collection: &str,
    source_doc_id: &str,
    expected_source_version: Option<&str>,
    binding: &CallbackBindingDoc,
) -> Result<Value> {
    anyhow::ensure!(
        access.actor_did().as_deref() == Some(binding.agent_did.as_str()),
        "callback source read actor does not match binding agent"
    );
    let projected = binding.projected_fields()?;
    let available = cache.fields_for(collection, node).await?;
    for field in &projected {
        anyhow::ensure!(
            available.contains(field) || field == "_docID",
            "callback input field {field} is not a safe scalar source field"
        );
    }
    let fields = projected;
    let projection = fields.join("\n                    ");
    let query = format!(
        r#"query {{
            {collection}(filter: {{ _docID: {{ _eq: "{id}" }} }}, limit: 1) {{
                _docID
                _version {{ cid height fieldName }}
                {projection}
            }}
        }}"#,
        id = escape_graphql_string(source_doc_id),
    );
    let response = access
        .transact_readonly("fetch_source_doc", |txn| {
            let query = &query;
            Box::pin(async move { txn.execute_local_response(query).await })
        })
        .await?;
    let Some(row) = response
        .data
        .as_ref()
        .and_then(|data| data.get(collection))
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .cloned()
    else {
        anyhow::bail!("source doc {source_doc_id} not found in {collection}");
    };
    let actual = document_composite_version(&row, "fetch callback source")?.ok_or_else(|| {
        anyhow::anyhow!("callback source {source_doc_id} has no composite version")
    })?;
    if let Some(expected) = expected_source_version {
        if actual.cid != expected {
            anyhow::bail!(
                "callback source {source_doc_id} changed after invocation: expected version {expected}, found {}",
                actual.cid
            );
        }
    }
    let object = row
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("callback source is not an object"))?;
    let projected = fields
        .into_iter()
        .filter_map(|field| object.get(&field).cloned().map(|value| (field, value)))
        .collect();
    Ok(strip_secret_fields(Value::Object(projected)))
}

#[cfg(test)]
mod grouped_tests {
    use super::*;
    use serde_json::json;

    /// Each case seeds a grouped callback binding whose source holds the case's
    /// members, quiesces the group first when the case says so, and runs the
    /// scan's `materialize_group`.
    #[nuclei::test]
    async fn group_capture_follows_the_model() {
        gents_lean_vocab::snapshot().await;
        for case in gents_lean_vocab::families::event_delivery_group_capture::cases() {
            let input = &case.input;
            let db = crate::triggers::callback::test_node_builder("callback-group-capture").await;
            let node = db.node.clone();
            let owner = db.node_identity.did();
            crate::triggers::callback::seed_test_agent(&node, owner).await;
            node.add_collection("type CallbackMember { batch:String value:String }")
                .await
                .unwrap();
            for index in 0..input.actual_count {
                let response = node
                    .execute(&format!(
                        "mutation{{create_CallbackMember(input:{{batch:\"batch\",value:\"{index}\"}}){{_docID}}}}"
                    ))
                    .await;
                assert!(!response.has_errors(), "{:?}", response.errors);
            }
            let binding: CallbackBindingDoc = serde_json::from_value(json!({"node_did":owner,"binding_id":"binding","agent_did":gents_store::test_support::fixture_agent_did(gents_store::test_support::FIXTURE_AGENT_NONCE),"event_source_id":"source","callback_id":"callback","input_fields":["value"]})).unwrap();
            let source: gents_documents::EventSource = serde_json::from_value(json!({"node_did":owner,"event_source_id":"source","source_collection":"CallbackMember","correlation_field":"batch","group":{"expected_count":input.expected_count}})).unwrap();
            crate::triggers::callback::seed_test_configuration(
                &node,
                owner,
                vec![
                    (
                        gents_store::collection::Collection::Callback,
                        json!({"callback_id":"callback","enabled":true,
                    "handler":{"kind":"built_in","emitter":"create_workspace"}}),
                    ),
                    (
                        gents_store::collection::Collection::EventSource,
                        serde_json::to_value(&source).unwrap(),
                    ),
                    (
                        gents_store::collection::Collection::CallbackBinding,
                        serde_json::to_value(&binding).unwrap(),
                    ),
                ],
            )
            .await;
            let mut engine = CallbackEngine::new(
                node.clone(),
                owner.into(),
                None,
                nuclei::sync::CancellationToken::new(),
            );
            engine.snapshots = Some(crate::triggers::callback::test_snapshot());
            let delivery = Delivery::Callback {
                binding: &binding,
                source: &source,
            };
            if input.quiesced {
                let access = engine.access_for_agent(&binding.agent_did).unwrap();
                let record = crate::triggers::engine::event_delivery::load_or_create_group(
                    &access, delivery, "batch",
                )
                .await
                .unwrap();
                crate::triggers::engine::event_delivery::quiesce_group(&access, &record, "fixture")
                    .await
                    .unwrap();
            }
            engine
                .materialize_group(
                    gents_store::identity::DEFAULT_TENANT_ID,
                    &binding,
                    &source,
                    "batch",
                    None,
                )
                .await
                .unwrap();
            let response = node
                .execute("{CallbackInvocation {owner_node_did origin}}")
                .await;
            let rows =
                gents_store::graphql::rows::<Value>(&response, "CallbackInvocation").unwrap();
            assert!(rows.len() <= 1, "{}: one invocation per group", input.name);
            let invocation = rows.first();
            case.check(
                gents_lean_vocab::families::event_delivery_group_capture::CaptureOutput {
                    captured: invocation.is_some(),
                    owned_by_group_node: invocation
                        .is_some_and(|row| row["owner_node_did"] == owner),
                    origin_is_group: invocation.is_some_and(|row| {
                        row["origin"]["group_key"] == delivery.group_key("batch").as_str()
                    }),
                },
            );
            node.shutdown().await.expect("node shutdown");
        }
    }

    #[nuclei::test]
    async fn group_invocation_freezes_projected_array_once_and_surfaces_planner_error() {
        let db = crate::triggers::callback::test_node_builder("callback-grouped").await;
        let node = db.node.clone();
        let owner = db.node_identity.did();
        crate::triggers::callback::seed_test_agent(&node, owner).await;

        node.add_collection("type CallbackMember { batch:String value:String hidden:String }")
            .await
            .unwrap();
        for value in ["one", "two"] {
            let response=node.execute(&format!("mutation{{create_CallbackMember(input:{{batch:\"batch\",value:\"{value}\",hidden:\"not-selected\"}}){{_docID}}}}" )).await;
            assert!(!response.has_errors(), "{:?}", response.errors);
        }
        let binding:CallbackBindingDoc=serde_json::from_value(json!({"node_did":owner,"binding_id":"binding","agent_did":gents_store::test_support::fixture_agent_did(gents_store::test_support::FIXTURE_AGENT_NONCE),"event_source_id":"source","callback_id":"callback","input_fields":["value"]})).unwrap();
        let source:gents_documents::EventSource=serde_json::from_value(json!({"node_did":owner,"event_source_id":"source","source_collection":"CallbackMember","correlation_field":"batch","group":{"expected_count":2}})).unwrap();
        crate::triggers::callback::seed_test_configuration(
            &node,
            owner,
            vec![
                (
                    gents_store::collection::Collection::Callback,
                    json!({"callback_id":"callback","enabled":true,
                "handler":{"kind":"built_in","emitter":"create_workspace"}}),
                ),
                (
                    gents_store::collection::Collection::EventSource,
                    serde_json::to_value(&source).unwrap(),
                ),
                (
                    gents_store::collection::Collection::CallbackBinding,
                    serde_json::to_value(&binding).unwrap(),
                ),
            ],
        )
        .await;
        let mut engine = CallbackEngine::new(
            node.clone(),
            owner.into(),
            None,
            nuclei::sync::CancellationToken::new(),
        );
        engine.snapshots = Some(crate::triggers::callback::test_snapshot());
        assert!(engine
            .materialize_group(
                gents_store::identity::DEFAULT_TENANT_ID,
                &binding,
                &source,
                "batch",
                None,
            )
            .await
            .unwrap());
        let query = "{CallbackInvocation {input origin idempotency_key lifecycle_state error}}";
        let response = node.execute(query).await;
        let rows = gents_store::graphql::rows::<Value>(&response, "CallbackInvocation").unwrap();
        assert_eq!(rows.len(), 1);
        let frozen = crate::triggers::callback::documents::callback_input_from_storage(
            rows[0]["input"].clone(),
        );
        let members = node
            .execute("{CallbackMember(order:{_docID:ASC}){value}}")
            .await;
        let ordered = gents_store::graphql::rows::<Value>(&members, "CallbackMember").unwrap();
        assert_eq!(
            frozen,
            Value::Array(ordered),
            "group projection must retain canonical member order"
        );
        assert_eq!(frozen.as_array().unwrap().len(), 2);
        assert!(frozen
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row.as_object().unwrap().len() == 1 && row.get("value").is_some()));
        assert_eq!(rows[0]["origin"]["kind"], "event_group");
        assert_eq!(rows[0]["lifecycle_state"], "denied");
        assert!(!rows[0]["error"].as_str().unwrap().is_empty());
        let response=node.execute(r#"mutation {update_CallbackMember(filter:{batch:{_eq:"batch"}},input:{value:"changed"}){_docID}}"#).await;
        assert!(!response.has_errors(), "{:?}", response.errors);
        engine.snapshots = Some(crate::triggers::callback::test_snapshot());
        assert!(engine
            .materialize_group(
                gents_store::identity::DEFAULT_TENANT_ID,
                &binding,
                &source,
                "batch",
                None,
            )
            .await
            .unwrap());
        let response = node.execute(query).await;
        let rows = gents_store::graphql::rows::<Value>(&response, "CallbackInvocation").unwrap();
        assert_eq!(
            rows.len(),
            1,
            "same group must not materialize a second invocation"
        );
        assert_eq!(
            crate::triggers::callback::documents::callback_input_from_storage(
                rows[0]["input"].clone()
            ),
            frozen,
            "replay must preserve original projected input"
        );
        node.shutdown().await.expect("node shutdown");
    }
}
