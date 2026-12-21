use super::*;
use gents_protocol::event_delivery::EventConsumer;
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;

pub(super) fn trigger_settled_fingerprint(
    trigger: &gents_documents::automation::ResolvedEventTrigger,
) -> String {
    serde_json::json!([
        trigger.task.agent_did,
        trigger.source_collection,
        trigger.filter,
    ])
    .to_string()
}

pub(super) struct PendingCheckpoint {
    arrival: CheckpointArrival,
    access: ConfigAccess,
    result: nuclei::sync::oneshot::Receiver<super::super::FireResult>,
}

struct CheckpointArrival {
    owner: String,
    trigger_id: String,
    collection: String,
    position: String,
    source_doc_id: String,
    source_document: Option<serde_json::Value>,
    generation: u64,
}

const MAX_RETRY_BACKOFF_INTERVALS: u32 = 64;

pub(super) struct ParkedArrival {
    position: String,
    collection: String,
    source_doc_id: String,
    source_document: Option<serde_json::Value>,
    generation: u64,
    retry_at: Option<Instant>,
    attempts: u32,
}

impl EventSource {
    pub(super) async fn release_parked_document(&mut self, collection: &str, doc_id: &str) {
        if collection == gents_store::collection::Collection::Trigger.graphql_type() {
            return;
        }
        let parked = self
            .parked_arrivals
            .iter()
            .filter(|(_, parked)| parked.collection == collection && parked.source_doc_id == doc_id)
            .map(|(trigger_id, _)| trigger_id.clone())
            .collect::<Vec<_>>();
        if parked.is_empty() {
            return;
        }
        let snapshot = self.snapshot_rx.borrow().clone();
        for trigger_id in parked {
            let agent = snapshot
                .active_event_triggers()
                .get(&trigger_id)
                .map(|trigger| trigger.task.agent_did.clone());
            let Some(agent) = agent else {
                continue;
            };
            let Ok(access) = self.agent_access(&snapshot, &agent) else {
                continue;
            };
            let Ok(current) = self.read_source_doc(&access, collection, doc_id).await else {
                continue;
            };
            self.release_if_changed(&trigger_id, current.as_ref());
        }
    }

    fn release_if_changed(&mut self, trigger_id: &str, current: Option<&serde_json::Value>) {
        if self
            .parked_arrivals
            .get(trigger_id)
            .is_some_and(|parked| current.is_none() || parked.source_document.as_ref() != current)
        {
            tracing::debug!(%trigger_id, deleted = current.is_none(),
                "refused source document changed; retrying its fire");
            if let Some(parked) = self.parked_arrivals.remove(trigger_id) {
                self.dirty_collections.insert(parked.collection);
            }
        }
    }
}

pub(in crate::triggers::engine) async fn ensure_trigger_arrival_cursor(
    access: &ConfigAccess,
    owner: &str,
    trigger_id: &str,
    source_collection: &str,
) -> anyhow::Result<gents_documents::event_source_cursor::CursorRecord> {
    let consumer = EventConsumer::Trigger {
        trigger_id: trigger_id.to_owned(),
    };
    if let Some(record) = access
        .transact_readonly("trigger.read_arrival_cursor", |txn| {
            let consumer = &consumer;
            Box::pin(async move {
                gents_documents::event_source_cursor::load_for_source(
                    txn,
                    owner,
                    consumer,
                    source_collection,
                )
                .await
            })
        })
        .await?
    {
        return Ok(record);
    }
    access
        .transact_write("trigger.seed_arrival_cursor", |txn| {
            let consumer = &consumer;
            Box::pin(async move {
                gents_documents::event_consumer::load_or_seed_for_source(
                    txn,
                    owner,
                    consumer,
                    source_collection,
                )
                .await
            })
        })
        .await
}

impl EventSource {
    async fn release_changed_refusals(&mut self) {
        let now = Instant::now();
        if self
            .last_refusal_scan
            .is_some_and(|last| now.duration_since(last) < self.rescan_interval)
        {
            return;
        }
        self.last_refusal_scan = Some(now);
        let refused = self
            .parked_arrivals
            .iter()
            .filter(|(_, parked)| parked.retry_at.is_none())
            .map(|(trigger_id, parked)| {
                (
                    trigger_id.clone(),
                    parked.collection.clone(),
                    parked.source_doc_id.clone(),
                )
            })
            .collect::<Vec<_>>();
        let snapshot = self.snapshot_rx.borrow().clone();
        for (trigger_id, collection, doc_id) in refused {
            let agent = snapshot
                .active_event_triggers()
                .get(&trigger_id)
                .map(|trigger| trigger.task.agent_did.clone());
            let Some(agent) = agent else {
                continue;
            };
            let Ok(access) = self.agent_access(&snapshot, &agent) else {
                continue;
            };
            let Ok(current) = self.read_source_doc(&access, &collection, &doc_id).await else {
                continue;
            };
            self.release_if_changed(&trigger_id, current.as_ref());
        }
    }
}

impl ParkedArrival {
    fn blocks(&self, generation: u64, now: Instant) -> bool {
        generation == self.generation && self.retry_at.is_none_or(|retry_at| now < retry_at)
    }
}

impl EventSource {
    pub(super) async fn finish_durable_checkpoint(&mut self) {
        let Some(PendingCheckpoint {
            arrival: pending,
            access,
            result,
        }) = self.durable_checkpoint.take()
        else {
            self.await_pending_runtime_writes().await;
            return;
        };
        let result = nuclei::select! {
            _ = self.cancel.cancelled() => return,
            result = result => result,
        };
        self.await_pending_runtime_writes().await;
        let refusal = match &result {
            Ok(super::super::FireResult::Rejected { error }) => Some(error.clone()),
            Ok(super::super::FireResult::BudgetExhausted { reason }) => Some(reason.clone()),
            Ok(super::super::FireResult::Skipped { reason })
                if reason != super::super::SERIAL_BUSY =>
            {
                Some(reason.clone())
            }
            _ => None,
        };
        let acknowledged = matches!(
            &result,
            Ok(super::super::FireResult::Fired { .. } | super::super::FireResult::Duplicate { .. })
        ) || matches!(&result, Ok(super::super::FireResult::Skipped { reason }) if reason == super::super::SERIAL_BUSY);
        if acknowledged {
            let advanced = {
                let _trigger_guard = gents_documents::lock_trigger_delivery(
                    &self.node,
                    &pending.owner,
                    &pending.trigger_id,
                )
                .await;
                access
                    .transact_write("trigger.advance_arrival", |txn| {
                        Box::pin(async {
                            gents_documents::event_consumer::checkpoint_prefix(
                                txn,
                                &pending.owner,
                                &EventConsumer::Trigger {
                                    trigger_id: pending.trigger_id.clone(),
                                },
                                &pending.collection,
                                &pending.position,
                                matches!(&result, Ok(super::super::FireResult::Skipped { reason })
                                    if reason == super::super::SERIAL_BUSY),
                            )
                            .await
                        })
                    })
                    .await
            };
            self.durable_ready = advanced.as_ref().copied().unwrap_or(false);
            match advanced {
                Ok(true) => {
                    self.parked_arrivals.remove(&pending.trigger_id);
                    if let Ok(pos) = pending.position.parse::<u64>() {
                        self.prune_settled_trigger_cursors(&pending.trigger_id, pos);
                    }
                    return;
                }
                Ok(false) => {
                    if matches!(
                        &result,
                        Ok(super::super::FireResult::Fired { .. }
                            | super::super::FireResult::Duplicate { .. })
                    ) {
                        let consumer = EventConsumer::Trigger {
                            trigger_id: pending.trigger_id.clone(),
                        };
                        let admitted = access
                            .transact_readonly("trigger.verify_arrival_admitted", |txn| {
                                let consumer = &consumer;
                                let pending = &pending;
                                Box::pin(async move {
                                    gents_documents::event_source_cursor::arrival_admitted(
                                        txn,
                                        &pending.owner,
                                        consumer,
                                        &pending.collection,
                                        &pending.source_doc_id,
                                    )
                                    .await
                                })
                            })
                            .await
                            .unwrap_or(false);
                        if admitted {
                            self.parked_arrivals.remove(&pending.trigger_id);
                            if let Ok(pos) = pending.position.parse::<u64>() {
                                let snapshot = self.snapshot_rx.borrow().clone();
                                if let Some(trigger) =
                                    snapshot.active_event_triggers().get(&pending.trigger_id)
                                {
                                    self.record_settled_trigger_cursor(trigger, pos);
                                }
                            }
                            self.durable_ready = true;
                            return;
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, trigger_id = %pending.trigger_id, "arrival checkpoint remains pending");
                }
            }
        } else {
            self.durable_ready = false;
            match &result {
                Ok(super::super::FireResult::Errored { error }) => {
                    tracing::warn!(trigger_id = %pending.trigger_id, source_doc_id = %pending.source_doc_id,
                        %error, "event trigger materialization failed; preserving arrival for retry");
                }
                Err(error) => {
                    tracing::warn!(trigger_id = %pending.trigger_id, source_doc_id = %pending.source_doc_id,
                        %error, "event trigger acknowledgment channel closed; preserving arrival for retry");
                }
                _ => {}
            }
        }
        self.park_arrival(&pending, refusal);
    }

    fn park_arrival(&mut self, pending: &CheckpointArrival, refusal: Option<String>) {
        let attempts = self
            .parked_arrivals
            .get(&pending.trigger_id)
            .filter(|parked| {
                parked.position == pending.position && parked.generation == pending.generation
            })
            .map_or(1, |parked| parked.attempts.saturating_add(1));
        let retry_at = match &refusal {
            Some(reason) => {
                tracing::warn!(
                    trigger_id = %pending.trigger_id,
                    source_collection = %pending.collection,
                    source_doc_id = %pending.source_doc_id,
                    %reason,
                    "event trigger fire refused; the document stays pending until the configuration changes",
                );
                None
            }
            None => {
                let delay = self.rescan_interval.saturating_mul(
                    2u32.saturating_pow(attempts - 1)
                        .min(MAX_RETRY_BACKOFF_INTERVALS),
                );
                tracing::warn!(
                    trigger_id = %pending.trigger_id,
                    source_collection = %pending.collection,
                    source_doc_id = %pending.source_doc_id,
                    attempts,
                    retry_in_ms = delay.as_millis() as u64,
                    "event trigger fire was not acknowledged; retrying after backoff",
                );
                Some(Instant::now() + delay)
            }
        };
        self.parked_arrivals.insert(
            pending.trigger_id.clone(),
            ParkedArrival {
                position: pending.position.clone(),
                collection: pending.collection.clone(),
                source_doc_id: pending.source_doc_id.clone(),
                source_document: pending.source_document.clone(),
                generation: pending.generation,
                retry_at,
                attempts,
            },
        );
    }

    pub(super) async fn next_durable_fire(&mut self) -> Option<FireIntent> {
        self.durable_ready = false;
        let snapshot = self.snapshot_rx.borrow().clone();
        let mut triggers = snapshot
            .active_event_triggers()
            .values()
            .filter(|t| {
                t.event_kind == "created"
                    && t.fire_mode == gents_documents::automation::EventTriggerFireMode::PerDocument
            })
            .cloned()
            .collect::<Vec<_>>();
        triggers.sort_by(|a, b| a.trigger_id.cmp(&b.trigger_id));
        let now = Instant::now();
        self.parked_arrivals.retain(|trigger_id, parked| {
            parked.generation == snapshot.generation
                && triggers.iter().any(|t| &t.trigger_id == trigger_id)
        });
        self.release_changed_refusals().await;
        let dirty = std::mem::take(&mut self.dirty_collections);
        triggers.retain(|t| {
            dirty.contains(&t.source_collection)
                && self
                    .parked_arrivals
                    .get(&t.trigger_id)
                    .is_none_or(|parked| !parked.blocks(snapshot.generation, now))
        });
        if let Some(last) = &self.durable_after_trigger {
            let offset = triggers
                .iter()
                .position(|t| &t.trigger_id > last)
                .unwrap_or(0);
            triggers.rotate_left(offset);
        }
        for (idx, trigger) in triggers.iter().enumerate() {
            match self.next_trigger_arrival(&snapshot, trigger).await {
                Ok(Some(intent)) => {
                    for remaining in &triggers[idx..] {
                        self.dirty_collections
                            .insert(remaining.source_collection.clone());
                    }
                    self.durable_after_trigger = Some(trigger.trigger_id.clone());
                    return Some(intent);
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(%error, trigger_id = %trigger.trigger_id,
                        "durable trigger delivery remains pending");
                    self.dirty_collections
                        .insert(trigger.source_collection.clone());
                }
            }
        }
        None
    }

    fn prune_settled_trigger_cursors(&mut self, trigger_id: &str, through: u64) {
        if let Some((_, settled)) = self.settled_cursors.get_mut(trigger_id) {
            settled.retain(|&cursor| cursor > through);
        }
    }

    fn record_settled_trigger_cursor(
        &mut self,
        trigger: &gents_documents::automation::ResolvedEventTrigger,
        cursor: u64,
    ) {
        let fingerprint = trigger_settled_fingerprint(trigger);
        let slot = self
            .settled_cursors
            .entry(trigger.trigger_id.clone())
            .or_insert_with(|| (fingerprint.clone(), RapidHashSet::new()));
        if slot.0 != fingerprint {
            slot.0 = fingerprint;
            slot.1.clear();
        }
        slot.1.insert(cursor);
    }

    fn is_trigger_cursor_settled(&self, trigger_id: &str, cursor: u64) -> bool {
        self.settled_cursors
            .get(trigger_id)
            .is_some_and(|(_, settled)| settled.contains(&cursor))
    }

    async fn next_trigger_arrival(
        &mut self,
        snapshot: &ActiveRuntimeSnapshot,
        trigger: &gents_documents::automation::ResolvedEventTrigger,
    ) -> anyhow::Result<Option<FireIntent>> {
        use gents_documents::event_source_cursor::{
            decide_actor_probe, ActorProbeAction, ProbeMode, ProbeOutcomeKind,
        };
        let owner = Self::delivery(snapshot, trigger)?.owner().to_owned();
        if !gents_store::identity::agent_dispatch_tenant_active(
            &self.node,
            &owner,
            &trigger.task.agent_did,
        )
        .await
        .unwrap_or(false)
        {
            return Ok(None);
        }
        let access = self.agent_access(snapshot, &trigger.task.agent_did)?;
        let record = ensure_trigger_arrival_cursor(
            &access,
            &owner,
            &trigger.trigger_id,
            &trigger.source_collection,
        )
        .await?;
        let consumer = EventConsumer::Trigger {
            trigger_id: trigger.trigger_id.clone(),
        };
        let mut checkpointed_after = record.cursor.after.clone();
        let mut checkpointed_u64: u64 = checkpointed_after
            .parse()
            .context("trigger arrival cursor is not numeric")?;
        self.prune_settled_trigger_cursors(&trigger.trigger_id, checkpointed_u64);
        let mut scan_after = checkpointed_after.clone();
        let mut blocked_checkpoint = false;
        loop {
            let page_start = scan_after.clone();
            let page_start_u64: u64 = page_start
                .parse()
                .context("trigger arrival page cursor is not numeric")?;
            let response = access.execute(&format!(
                "{{ _documentArrivals(collection: \"{}\", after: \"{}\", limit: 128) {{ head next entries {{ cursor docID }} }} }}",
                escape_graphql_string(&record.cursor.source_collection), escape_graphql_string(&scan_after))).await?;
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
            for entry in entries {
                let doc_id = entry["docID"]
                    .as_str()
                    .context("arrival lacks document ID")?;
                let position = entry["cursor"].as_str().context("arrival lacks cursor")?;
                let pos_u64: u64 = position.parse().context("arrival cursor is not numeric")?;
                parsed_entries.push((pos_u64, position, doc_id));
                if !self.is_trigger_cursor_settled(&trigger.trigger_id, pos_u64) {
                    to_check.push((pos_u64, doc_id));
                }
            }
            if !to_check.is_empty() {
                let admitted_set = event_delivery::batch_admitted_arrivals(
                    &access,
                    "trigger.batch_arrival_admitted",
                    &owner,
                    &consumer,
                    &trigger.source_collection,
                    &to_check,
                )
                .await?;
                for pos_u64 in admitted_set {
                    self.record_settled_trigger_cursor(trigger, pos_u64);
                }
            }
            let mut expected_cursor = page_start_u64.saturating_add(1);
            for (pos_u64, position, doc_id) in parsed_entries {
                if pos_u64 > expected_cursor {
                    blocked_checkpoint = true;
                }
                expected_cursor = pos_u64.saturating_add(1);
                if self.is_trigger_cursor_settled(&trigger.trigger_id, pos_u64) {
                    if !blocked_checkpoint {
                        if self
                            .try_advance_arrival(&access, &owner, trigger, position)
                            .await?
                        {
                            checkpointed_after = position.to_owned();
                            checkpointed_u64 = pos_u64;
                            self.prune_settled_trigger_cursors(
                                &trigger.trigger_id,
                                checkpointed_u64,
                            );
                        } else {
                            blocked_checkpoint = true;
                        }
                    }
                    continue;
                }
                if !event_delivery::callback_result_ready(
                    &access,
                    &trigger.source_collection,
                    doc_id,
                )
                .await?
                {
                    blocked_checkpoint = true;
                    continue;
                }
                let observed_auth_rev =
                    gents_store::subscription_source::current_auth_rev(&self.node);
                let suppressed = self.is_suppressed_at_rev(
                    &trigger.source_collection,
                    &trigger.trigger_id,
                    &trigger.task.agent_did,
                    doc_id,
                    observed_auth_rev,
                );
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
                    blocked_checkpoint = true;
                    continue;
                }
                let probe = self.probe_filter(&access, doc_id, trigger).await?;
                let probe_outcome = ProbeOutcomeKind::from_source_probe(probe.outcome());
                let source_tenant_active = if matches!(
                    probe_outcome,
                    ProbeOutcomeKind::VisibleMatch | ProbeOutcomeKind::VisibleMiss
                ) {
                    super::source_doc_tenant_active(
                        &self.source_schema_cache,
                        &self.node,
                        &access,
                        &owner,
                        &trigger.source_collection,
                        doc_id,
                    )
                    .await
                } else {
                    true
                };
                match decide_actor_probe(
                    ProbeMode::BoundedAtAuthRev,
                    true,
                    source_tenant_active,
                    false,
                    false,
                    probe_outcome,
                ) {
                    ActorProbeAction::SettleFilterMiss => {
                        self.clear_suppressed(
                            &trigger.source_collection,
                            &trigger.trigger_id,
                            &trigger.task.agent_did,
                            doc_id,
                        );
                        self.record_settled_trigger_cursor(trigger, pos_u64);
                        if !blocked_checkpoint {
                            if self
                                .try_advance_arrival(&access, &owner, trigger, position)
                                .await?
                            {
                                checkpointed_after = position.to_owned();
                                checkpointed_u64 = pos_u64;
                                self.prune_settled_trigger_cursors(
                                    &trigger.trigger_id,
                                    checkpointed_u64,
                                );
                            } else {
                                blocked_checkpoint = true;
                            }
                        }
                        continue;
                    }
                    ActorProbeAction::SuppressAtCurrentAuthRev => {
                        self.mark_suppressed_at_rev(
                            &trigger.source_collection,
                            &trigger.trigger_id,
                            &trigger.task.agent_did,
                            doc_id,
                            observed_auth_rev,
                        );
                        blocked_checkpoint = true;
                        continue;
                    }
                    ActorProbeAction::Deliver => {
                        self.clear_suppressed(
                            &trigger.source_collection,
                            &trigger.trigger_id,
                            &trigger.task.agent_did,
                            doc_id,
                        );
                    }
                    ActorProbeAction::DeferUnreadableSpin
                    | ActorProbeAction::RetryTransient
                    | ActorProbeAction::SkipTenantSuspended
                    | ActorProbeAction::SkipAlreadySeen
                    | ActorProbeAction::SkipSuppressedAtCurrentAuthRev => {
                        blocked_checkpoint = true;
                        continue;
                    }
                }
                let mut build = self
                    .build_intents_for_candidates(
                        snapshot,
                        &trigger.source_collection,
                        doc_id,
                        vec![trigger.clone()],
                        false,
                    )
                    .await;
                let Some(mut intent) = build.intents.pop() else {
                    if build.correlation_pending {
                        self.commit_delivery_seen_state(&trigger.source_collection, doc_id, &build);
                    }
                    if build.unsettled {
                        blocked_checkpoint = true;
                        continue;
                    }
                    anyhow::bail!("source document {doc_id} could not be rendered into a fire")
                };
                let source_document = intent.doc_vars.clone();
                let (tx, rx) = nuclei::sync::oneshot::channel();
                let observe = intent.on_result;
                let unacknowledged = UnacknowledgedGuard::new(
                    self.node.clone(),
                    owner.clone(),
                    trigger.trigger_id.clone(),
                    doc_id.to_string(),
                    &self.unacknowledged_cleanup,
                );
                intent.on_result = Box::new(move |result| {
                    unacknowledged.acknowledge();
                    observe(result.clone());
                    let _ = tx.send(result);
                });
                self.durable_checkpoint = Some(PendingCheckpoint {
                    access,
                    arrival: CheckpointArrival {
                        owner,
                        trigger_id: trigger.trigger_id.clone(),
                        collection: trigger.source_collection.clone(),
                        position: position.into(),
                        source_doc_id: doc_id.into(),
                        source_document,
                        generation: snapshot.generation,
                    },
                    result: rx,
                });
                return Ok(Some(intent));
            }
            if next_u64 >= expected_cursor {
                blocked_checkpoint = true;
            }
            if !blocked_checkpoint && next != checkpointed_after {
                if self
                    .try_advance_arrival(&access, &owner, trigger, next)
                    .await?
                {
                    checkpointed_after = next.to_owned();
                    checkpointed_u64 = next_u64;
                    self.prune_settled_trigger_cursors(&trigger.trigger_id, checkpointed_u64);
                } else {
                    blocked_checkpoint = true;
                }
            }
            if next == page_start {
                break;
            }
            scan_after = next.to_owned();
        }
        Ok(None)
    }

    async fn try_advance_arrival(
        &self,
        access: &ConfigAccess,
        owner: &str,
        trigger: &gents_documents::automation::ResolvedEventTrigger,
        position: &str,
    ) -> anyhow::Result<bool> {
        let _trigger_guard =
            gents_documents::lock_trigger_delivery(&self.node, owner, &trigger.trigger_id).await;
        access
            .transact_write("trigger.exclude_arrival", |txn| {
                Box::pin(async {
                    gents_documents::event_consumer::checkpoint_prefix(
                        txn,
                        owner,
                        &EventConsumer::Trigger {
                            trigger_id: trigger.trigger_id.clone(),
                        },
                        &trigger.source_collection,
                        position,
                        false,
                    )
                    .await
                })
            })
            .await
    }
}
