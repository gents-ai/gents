use std::collections::BTreeMap;

use rapidhash::{HashSetExt, RapidHashMap, RapidHashSet};
use schema::CollectionVersion;
use serde_json::{Map, Value};

use super::acp_replay::{backfill_node_key_relations_phase1, re_register_relationships_phase1};
use super::mutate::{
    create_documents_batch_as, query_field_commit_cids_batch, PHASE1_CREATE_BATCH_MAX_BYTES,
    PHASE1_CREATE_BATCH_MAX_DOCS,
};
use super::phase1::Phase1Context;
use super::remap::{RemapTable, RemappedDoc};
use super::{PendingAcpRelationship, Phase2Backfill, ResolvedDoc};
use crate::local::store_migration::catalog::{
    edges_for_collection, Collection, HouseholdRelationIndex, ReplayPhase,
};
use crate::local::store_migration::deployment::ActorClass;
use crate::local::store_migration::Result;

pub(super) struct PendingBatchItem<'a> {
    pub(super) entry: &'a ResolvedDoc,
    pub(super) create_input: Map<String, Value>,
    pub(super) deferred_fields: Map<String, Value>,
    pub(super) deferred_json: Map<String, Value>,
    pub(super) deferred_json_strings: BTreeMap<String, String>,
    pub(super) event_source_collection: Option<String>,
}

pub(super) struct Phase1Batch<'a> {
    collection: Collection,
    collection_name: &'static str,
    cv: CollectionVersion,
    owner_did: identity::Did,
    actor_class: ActorClass,
    items: Vec<PendingBatchItem<'a>>,
    old_doc_ids: RapidHashSet<&'a str>,
    approx_bytes: usize,
}

pub(super) struct Phase1BatchState<'a> {
    pub(super) remap: &'a mut RemapTable,
    pub(super) resource_doc_map: &'a mut RapidHashMap<(String, String), String>,
    pub(super) phase2_items: &'a mut Vec<Phase2Backfill>,
    pub(super) pending_acp: &'a mut Vec<PendingAcpRelationship>,
    pub(super) event_source_cursors: &'a mut Vec<(String, String, identity::Did, ActorClass)>,
    pub(super) household_id: &'a str,
    pub(super) household_rels: &'a HouseholdRelationIndex,
    pub(super) referenced_blocks: &'a RapidHashSet<&'a str>,
}

impl<'a> Phase1Batch<'a> {
    pub(super) fn new(entry: &'a ResolvedDoc, cv: CollectionVersion) -> Self {
        Self {
            collection: entry.doc.collection,
            collection_name: entry.doc.collection.sdl_name(),
            cv,
            owner_did: entry.owner_did.clone(),
            actor_class: entry.actor_class,
            items: Vec::with_capacity(PHASE1_CREATE_BATCH_MAX_DOCS),
            old_doc_ids: RapidHashSet::with_capacity(PHASE1_CREATE_BATCH_MAX_DOCS),
            approx_bytes: 0,
        }
    }

    pub(super) fn matches_header(&self, entry: &ResolvedDoc) -> bool {
        self.collection == entry.doc.collection
            && self.owner_did == entry.owner_did
            && self.actor_class == entry.actor_class
    }

    pub(super) fn is_full(&self) -> bool {
        self.items.len() >= PHASE1_CREATE_BATCH_MAX_DOCS
            || self.approx_bytes >= PHASE1_CREATE_BATCH_MAX_BYTES
    }

    pub(super) fn can_fit_bytes(&self, entry_bytes: usize) -> bool {
        self.items.is_empty()
            || self.approx_bytes.saturating_add(entry_bytes) <= PHASE1_CREATE_BATCH_MAX_BYTES
    }

    pub(super) fn has_intra_batch_dependency(
        &self,
        entry: &ResolvedDoc,
        fields: &Map<String, Value>,
    ) -> bool {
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
                    if self.old_doc_ids.iter().any(|old_id| raw.contains(old_id)) {
                        return true;
                    }
                }
            }
        }
        false
    }

    pub(super) fn push(&mut self, item: PendingBatchItem<'a>, entry_bytes: usize) {
        self.old_doc_ids.insert(item.entry.doc.old_doc_id.as_str());
        self.approx_bytes = self.approx_bytes.saturating_add(entry_bytes);
        self.items.push(item);
    }

    pub(super) async fn flush(
        self,
        ctx: &Phase1Context<'_>,
        state: &mut Phase1BatchState<'_>,
    ) -> Result<usize> {
        let count = self.items.len();
        if count == 0 {
            return Ok(0);
        }
        let want_ver = matches!(
            self.collection,
            Collection::AgentMessage | Collection::AgentRequest
        );
        let mut inputs = Vec::with_capacity(count);
        let mut meta_items = Vec::with_capacity(count);
        for item in self.items {
            inputs.push(item.create_input);
            meta_items.push((
                item.entry,
                item.deferred_fields,
                item.deferred_json,
                item.deferred_json_strings,
                item.event_source_collection,
            ));
        }

        let created = create_documents_batch_as(
            ctx.staged,
            ctx.provider,
            ctx.write_cap,
            ctx.nac_owner,
            &self.owner_did,
            self.actor_class,
            ctx.derived_agents,
            self.collection_name,
            inputs,
            want_ver,
        )
        .await?;

        let mut payload_cids: Vec<Option<String>> = vec![None; count];
        if self.collection == Collection::RenderedRequestBlock {
            let mut needed_positions = Vec::new();
            let mut needed_doc_ids = Vec::new();
            for (pos, ((entry, _, _, _, _), (new_doc_id, _))) in
                meta_items.iter().zip(created.iter()).enumerate()
            {
                if state
                    .referenced_blocks
                    .contains(entry.doc.old_doc_id.as_str())
                {
                    needed_positions.push(pos);
                    needed_doc_ids.push(new_doc_id.clone());
                }
            }
            if !needed_doc_ids.is_empty() {
                let cids = query_field_commit_cids_batch(
                    ctx.staged,
                    ctx.nac_owner,
                    &needed_doc_ids,
                    "payload",
                )
                .await?;
                for (pos, cid) in needed_positions.into_iter().zip(cids) {
                    payload_cids[pos] = cid;
                }
            }
        }

        let mut new_doc_ids = Vec::with_capacity(count);
        for (
            (
                (entry, deferred_fields, deferred_json, deferred_json_strings, event_src),
                (new_doc_id, composite_cid),
            ),
            payload_cid,
        ) in meta_items.into_iter().zip(created).zip(payload_cids)
        {
            if let Some(src_col) = event_src {
                state.event_source_cursors.push((
                    new_doc_id.clone(),
                    src_col,
                    entry.owner_did.clone(),
                    entry.actor_class,
                ));
            }
            state.remap.docs.insert(
                entry.doc.old_doc_id.clone(),
                RemappedDoc {
                    collection: entry.doc.collection,
                    new_doc_id: new_doc_id.clone(),
                    composite_commit_cid: composite_cid,
                    payload_field_commit_cid: payload_cid,
                },
            );
            if let Some(policy) = self.cv.policy.as_ref() {
                state.resource_doc_map.insert(
                    (policy.resource_name.clone(), entry.doc.old_doc_id.clone()),
                    new_doc_id.clone(),
                );
            }
            if !deferred_fields.is_empty()
                || !deferred_json.is_empty()
                || !deferred_json_strings.is_empty()
            {
                state.phase2_items.push(Phase2Backfill {
                    collection: entry.doc.collection,
                    collection_name: self.collection_name.to_owned(),
                    new_doc_id: new_doc_id.clone(),
                    owner_did: entry.owner_did.clone(),
                    actor_class: entry.actor_class,
                    deferred_fields,
                    deferred_json,
                    deferred_json_strings,
                });
            }
            new_doc_ids.push((entry, new_doc_id));
        }

        for (entry, new_doc_id) in &new_doc_ids {
            re_register_relationships_phase1(
                ctx.staged,
                state.household_id,
                state.household_rels,
                &entry.owner_did,
                &self.cv,
                new_doc_id,
                &entry.doc.relationships,
                state.remap,
                state.pending_acp,
            )
            .await?;

            if self.collection == Collection::Node {
                if let Some(node_did_str) = entry.doc.meta.get("node_did") {
                    backfill_node_key_relations_phase1(
                        ctx.staged,
                        state.household_id,
                        state.household_rels,
                        ctx.from_lineage,
                        &entry.owner_did,
                        &self.cv,
                        new_doc_id,
                        node_did_str,
                        &entry.doc.relationships,
                    )
                    .await?;
                }
            }
        }

        Ok(count)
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
