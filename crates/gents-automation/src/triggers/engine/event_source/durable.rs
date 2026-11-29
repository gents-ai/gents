use super::*;
use gents_protocol::event_delivery::EventConsumer;
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;

pub(super) struct PendingCheckpoint {
    arrival: CheckpointArrival,
    access: ConfigAccess,
    result: tokio::sync::oneshot::Receiver<super::super::FireResult>,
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
        for trigger_id in parked {
            let agent = self
                .snapshot_rx
                .borrow()
                .active_event_triggers()
                .get(&trigger_id)
                .map(|trigger| trigger.task.agent_did.clone());
            let Some(agent) = agent else {
                continue;
            };
            let Ok(current) = self.read_source_doc(collection, doc_id, &agent).await else {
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
        for (trigger_id, collection, doc_id) in refused {
            let agent = self
                .snapshot_rx
                .borrow()
                .active_event_triggers()
                .get(&trigger_id)
                .map(|trigger| trigger.task.agent_did.clone());
            let Some(agent) = agent else {
                continue;
            };
            let Ok(current) = self.read_source_doc(&collection, &doc_id, &agent).await else {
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
            return;
        };
        let result = tokio::select! {
            _ = self.cancel.cancelled() => return,
            result = result => result,
        };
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
            let advanced = access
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
                .await;
            self.durable_ready = advanced.as_ref().copied().unwrap_or(false);
            match advanced {
                Ok(true) => {
                    self.parked_arrivals.remove(&pending.trigger_id);
                    return;
                }
                Ok(false) => {}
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

    async fn next_trigger_arrival(
        &mut self,
        snapshot: &ActiveRuntimeSnapshot,
        trigger: &gents_documents::automation::ResolvedEventTrigger,
    ) -> anyhow::Result<Option<FireIntent>> {
        let owner = Self::delivery(snapshot, trigger)?.owner().to_owned();
        let selected = snapshot
            .agent(&trigger.task.agent_did)
            .context("selected event Task agent is unavailable")?;
        let access = ConfigAccess::local_managed_agent(
            self.node.clone(),
            identity::Did::new(&trigger.task.agent_did)?,
            selected.agent_identity.as_ref(),
        )?;
        let record = ensure_trigger_arrival_cursor(
            &access,
            &owner,
            &trigger.trigger_id,
            &trigger.source_collection,
        )
        .await?;
        let response = access.execute(&format!(
            "{{ _documentArrivals(collection: \"{}\", after: \"{}\", limit: 128) {{ head next entries {{ cursor docID }} }} }}",
            escape_graphql_string(&record.cursor.source_collection), escape_graphql_string(&record.cursor.after))).await?;
        let page = &response["data"]["_documentArrivals"];
        let entries = page["entries"]
            .as_array()
            .context("arrival query omitted entries")?;
        for entry in entries {
            let doc_id = entry["docID"]
                .as_str()
                .context("arrival lacks document ID")?;
            let position = entry["cursor"].as_str().context("arrival lacks cursor")?;
            if !event_delivery::callback_result_ready(
                &self.node,
                &trigger.source_collection,
                doc_id,
                &trigger.task.agent_did,
            )
            .await?
            {
                anyhow::bail!("callback result is not yet visible and linked");
            }
            if !self.probe_filter(doc_id, trigger).await? {
                self.advance_arrival(&access, &owner, trigger, position)
                    .await?;
                continue;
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
                anyhow::bail!("source document {doc_id} could not be rendered into a fire")
            };
            let source_document = intent.doc_vars.clone();
            let (tx, rx) = tokio::sync::oneshot::channel();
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
                let _ = tx.send(result.clone());
                observe(result);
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
        let next = page["next"]
            .as_str()
            .context("arrival query omitted next cursor")?;
        if next != record.cursor.after {
            self.advance_arrival(&access, &owner, trigger, next).await?;
        }
        Ok(None)
    }

    async fn advance_arrival(
        &self,
        access: &ConfigAccess,
        owner: &str,
        trigger: &gents_documents::automation::ResolvedEventTrigger,
        position: &str,
    ) -> anyhow::Result<()> {
        access
            .transact_write("trigger.exclude_arrival", |txn| {
                Box::pin(async {
                    gents_documents::event_consumer::exclude_arrival(
                        txn,
                        owner,
                        &EventConsumer::Trigger {
                            trigger_id: trigger.trigger_id.clone(),
                        },
                        &trigger.source_collection,
                        position,
                    )
                    .await
                })
            })
            .await
    }
}
