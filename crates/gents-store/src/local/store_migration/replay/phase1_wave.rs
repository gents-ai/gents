use futures::future::{BoxFuture, FutureExt as _};
use futures::stream::{self, StreamExt as _};
use rapidhash::{HashSetExt, RapidHashSet};
use schema::CollectionVersion;
use serde_json::{Map, Value};

use super::mutate::PHASE1_CREATE_BATCH_MAX_DOCS;
use super::phase1::Phase1Context;
use super::phase1_batch::{BatchFlushOutput, PendingBatchItem, Phase1Batch, Phase1BatchState};
use super::remap::RemapTable;
use super::ResolvedDoc;
use crate::local::backend_protection::migration_worker_count;
use crate::local::store_migration::catalog::{edges_for_collection, Collection, ReplayPhase};
use crate::local::store_migration::deployment::ActorClass;
use crate::local::store_migration::Result;

pub(super) struct Phase1Wave {
    concurrency: usize,
    tier: Option<u64>,
    batches: Vec<Phase1Batch>,
    active: Option<Phase1Batch>,
    old_doc_ids: RapidHashSet<String>,
}

impl Phase1Wave {
    pub(super) fn new() -> Self {
        let concurrency = migration_worker_count();
        Self {
            concurrency,
            tier: None,
            batches: Vec::with_capacity(concurrency),
            active: None,
            old_doc_ids: RapidHashSet::with_capacity(concurrency * PHASE1_CREATE_BATCH_MAX_DOCS),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.batches.is_empty() && self.active.is_none()
    }

    pub(super) fn concurrency(&self) -> usize {
        self.concurrency
    }

    pub(super) fn tier_differs(&self, tier: u64) -> bool {
        self.tier.is_some_and(|cur| cur != tier)
    }

    pub(super) fn has_dependency(&self, entry: &ResolvedDoc, fields: &Map<String, Value>) -> bool {
        if self.old_doc_ids.is_empty() {
            return false;
        }
        if entry
            .doc
            .meta
            .phase1_refs
            .iter()
            .any(|id| self.old_doc_ids.contains(id.as_str()))
        {
            return true;
        }
        if entry
            .doc
            .relationships
            .iter()
            .filter_map(|rel| relationship_target_doc_id(&rel.subject))
            .any(|id| self.old_doc_ids.contains(id))
        {
            return true;
        }
        for edge in edges_for_collection(entry.doc.collection) {
            if edge.phase != ReplayPhase::Phase1Immutable {
                continue;
            }
            if let Some(id) = fields.get(edge.field).and_then(Value::as_str) {
                if self.old_doc_ids.contains(id) {
                    return true;
                }
            }
        }
        if matches!(
            entry.doc.collection,
            Collection::AgentSessionInputEdit
                | Collection::AgentSessionGoalControl
                | Collection::AgentToolControl
                | Collection::AgentSessionGoalReceipt
        ) {
            for key in ["intent_json", "receipt_json"] {
                if let Some(raw) = fields.get(key).and_then(Value::as_str) {
                    if self
                        .old_doc_ids
                        .iter()
                        .any(|old_id| raw.contains(old_id.as_str()))
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    pub(super) fn seal_active_if_needed(
        &mut self,
        entry: &ResolvedDoc,
        entry_bytes: usize,
    ) -> bool {
        let must_seal = self.active.as_ref().is_some_and(|batch| {
            !batch.matches_header(entry) || batch.is_full() || !batch.can_fit_bytes(entry_bytes)
        });
        if must_seal {
            if let Some(batch) = self.active.take() {
                self.batches.push(batch);
            }
        }
        self.batches.len() >= self.concurrency
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn push(
        &mut self,
        tier: u64,
        collection: Collection,
        owner_did: identity::Did,
        actor_class: ActorClass,
        cv: CollectionVersion,
        item: PendingBatchItem,
        entry_bytes: usize,
    ) -> bool {
        self.tier = Some(tier);
        self.old_doc_ids.insert(item.old_doc_id.clone());
        let batch = self
            .active
            .get_or_insert_with(|| Phase1Batch::new(collection, owner_did, actor_class, cv));
        batch.push(item, entry_bytes);
        if batch.is_full() {
            if let Some(full) = self.active.take() {
                self.batches.push(full);
            }
        }
        self.batches.len() >= self.concurrency
    }

    pub(super) async fn flush(
        &mut self,
        ctx: &Phase1Context<'_>,
        state: &mut Phase1BatchState<'_>,
    ) -> Result<usize> {
        if let Some(active) = self.active.take() {
            self.batches.push(active);
        }
        self.tier = None;
        self.old_doc_ids.clear();
        if self.batches.is_empty() {
            return Ok(0);
        }
        let batches = std::mem::take(&mut self.batches);
        let outputs: Vec<(usize, BatchFlushOutput)> = if batches.len() == 1 {
            let batch = batches.into_iter().next().expect("checked len == 1");
            let out = batch
                .execute_concurrent(
                    ctx,
                    state.household_id,
                    state.household_rels,
                    state.referenced_blocks,
                    state.remap,
                )
                .await?;
            vec![(0, out)]
        } else {
            let household_id = state.household_id;
            let household_rels = state.household_rels;
            let referenced_blocks = state.referenced_blocks;
            let prior_remap: &RemapTable = state.remap;
            let futs: Vec<BoxFuture<'_, Result<(usize, BatchFlushOutput)>>> = batches
                .into_iter()
                .enumerate()
                .map(|(idx, batch)| {
                    run_indexed_batch(
                        idx,
                        batch,
                        ctx,
                        household_id,
                        household_rels,
                        referenced_blocks,
                        prior_remap,
                    )
                    .boxed()
                })
                .collect();
            let results: Vec<Result<(usize, BatchFlushOutput)>> = stream::iter(futs)
                .buffer_unordered(self.concurrency)
                .collect()
                .await;
            let mut ordered = Vec::with_capacity(results.len());
            for res in results {
                ordered.push(res?);
            }
            ordered.sort_by_key(|(idx, _)| *idx);
            ordered
        };

        let mut flushed = 0usize;
        for (_, out) in outputs {
            flushed += out.count;
            for (old_id, mapped) in out.remapped {
                state.remap.docs.insert(old_id, mapped);
            }
            for (key, new_id) in out.resource_docs {
                state.resource_doc_map.insert(key, new_id);
            }
            state.phase2_items.extend(out.phase2_items);
            state.pending_acp.extend(out.pending_acp);
            state.event_source_cursors.extend(out.event_source_cursors);
            state.acp_verify_entries.extend(out.acp_verify_entries);
        }
        Ok(flushed)
    }
}

async fn run_indexed_batch(
    idx: usize,
    batch: Phase1Batch,
    ctx: &Phase1Context<'_>,
    household_id: &str,
    household_rels: &crate::local::store_migration::catalog::HouseholdRelationIndex,
    referenced_blocks: &RapidHashSet<String>,
    prior_remap: &RemapTable,
) -> Result<(usize, BatchFlushOutput)> {
    let out = batch
        .execute_concurrent(
            ctx,
            household_id,
            household_rels,
            referenced_blocks,
            prior_remap,
        )
        .await?;
    Ok((idx, out))
}

pub(super) fn relationship_target_doc_id(subject: &str) -> Option<&str> {
    if subject == "*" || subject.starts_with("did:") {
        return None;
    }
    let (_, rest) = subject.split_once(':')?;
    if rest == "*" {
        return None;
    }
    Some(rest.split_once('#').map_or(rest, |(id, _)| id))
}
