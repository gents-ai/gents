use std::sync::Arc;

use futures::stream::{self, StreamExt as _};
use rapidhash::{HashSetExt, RapidHashSet};
use schema::CollectionVersion;

use super::mutate::PHASE1_CREATE_BATCH_MAX_DOCS;
use super::phase1::Phase1Context;
use super::phase1_batch::{
    BatchFlushOutput, PendingBatchItem, Phase1Batch, Phase1BatchState, WaveSharedContext,
};
use super::ResolvedDoc;
use crate::local::backend_protection::migration_worker_count;
use crate::local::store_migration::catalog::Collection;
use crate::local::store_migration::deployment::ActorClass;
use crate::local::store_migration::{Result, StoreMigrationError};

const WAVE_DEPTH_MULTIPLIER: usize = 4;

pub(super) struct Phase1Wave {
    concurrency: usize,
    max_batches: usize,
    tier: Option<u64>,
    batches: Vec<Phase1Batch>,
    active: Option<Phase1Batch>,
    old_doc_ids: RapidHashSet<String>,
}

impl Phase1Wave {
    pub(super) fn new() -> Self {
        let concurrency = migration_worker_count();
        let max_batches = concurrency.saturating_mul(WAVE_DEPTH_MULTIPLIER);
        Self {
            concurrency,
            max_batches,
            tier: None,
            batches: Vec::with_capacity(max_batches),
            active: None,
            old_doc_ids: RapidHashSet::with_capacity(max_batches * PHASE1_CREATE_BATCH_MAX_DOCS),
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

    pub(super) fn has_dependency(&self, entry: &ResolvedDoc) -> bool {
        if self.old_doc_ids.is_empty() {
            return false;
        }
        if matches!(
            entry.doc.collection,
            Collection::AgentSessionInputEdit
                | Collection::AgentSessionGoalControl
                | Collection::AgentToolControl
                | Collection::AgentSessionGoalReceipt
        ) {
            return true;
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
        entry
            .doc
            .relationships
            .iter()
            .filter_map(|rel| relationship_target_doc_id(&rel.subject))
            .any(|id| self.old_doc_ids.contains(id))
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
        self.batches.len() >= self.max_batches
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn push(
        &mut self,
        tier: u64,
        collection: Collection,
        owner_did: identity::Did,
        actor_class: ActorClass,
        cv: Arc<CollectionVersion>,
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
        self.batches.len() >= self.max_batches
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
        let shared = WaveSharedContext {
            staged: Arc::clone(ctx.staged),
            from_lineage: ctx.from_lineage,
            provider: ctx.provider,
            write_cap: ctx.write_cap,
            nac_owner: ctx.nac_owner.clone(),
            node_identity: Arc::clone(ctx.node_identity),
            derived_agents: Arc::clone(ctx.derived_agents),
            household_id: Arc::clone(&state.household_id),
            household_rels: Arc::clone(&state.household_rels),
            referenced_blocks: Arc::clone(&state.referenced_blocks),
            prior_remap: Arc::clone(state.remap),
            prior_resource_doc_map: Arc::clone(state.resource_doc_map),
            policy_id_remap: Arc::clone(&state.policy_id_remap),
            admitted_create_gates: Arc::clone(&state.admitted_create_gates),
            spill: Arc::clone(ctx.spill),
        };
        let outputs: Vec<(usize, BatchFlushOutput)> = if batches.len() == 1 {
            let batch = batches.into_iter().next().expect("checked len == 1");
            let out = batch.execute_concurrent(&shared).await?;
            drop(shared);
            vec![(0, out)]
        } else {
            let mut ordered = Vec::with_capacity(batches.len());
            let mut stream = stream::iter(batches.into_iter().enumerate())
                .map(|(idx, batch)| {
                    let shared = shared.clone();
                    nuclei::spawn(async move {
                        let out = batch.execute_concurrent(&shared).await?;
                        Ok::<_, StoreMigrationError>((idx, out))
                    })
                    .join()
                })
                .buffer_unordered(self.concurrency);
            while let Some(joined) = stream.next().await {
                let item =
                    joined.map_err(|error| StoreMigrationError::Join(error.to_string()))??;
                ordered.push(item);
            }
            drop(stream);
            drop(shared);
            ordered.sort_by_key(|(idx, _)| *idx);
            ordered
        };

        let remap_mut =
            Arc::get_mut(state.remap).expect("phase 1 wave tasks completed before remap mutation");
        let resource_doc_mut = Arc::get_mut(state.resource_doc_map)
            .expect("phase 1 wave tasks completed before resource map mutation");
        let mut flushed = 0usize;
        for (_, out) in outputs {
            flushed += out.count;
            for (old_id, mapped) in out.remapped {
                remap_mut.docs.insert(old_id, mapped);
            }
            for (key, new_id) in out.resource_docs {
                resource_doc_mut.insert(key, new_id);
            }
            state.phase2_items.extend(out.phase2_items);
            state.pending_acp.extend(out.pending_acp);
            state.event_source_cursors.extend(out.event_source_cursors);
            state.acp_verify_entries.extend(out.acp_verify_entries);
        }
        Ok(flushed)
    }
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
