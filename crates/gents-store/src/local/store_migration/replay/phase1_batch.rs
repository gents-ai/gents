use std::collections::BTreeMap;

use rapidhash::{RapidHashMap, RapidHashSet};
use schema::CollectionVersion;
use serde_json::{Map, Value};

use super::acp_replay::{backfill_node_key_relations_phase1, re_register_relationships_phase1};
use super::mutate::{
    create_documents_batch_as, query_field_commit_cids_batch, PHASE1_CREATE_BATCH_MAX_BYTES,
    PHASE1_CREATE_BATCH_MAX_DOCS,
};
use super::phase1::Phase1Context;
use super::remap::{RemapTable, RemappedDoc};
use super::{AcpVerifyEntry, PendingAcpRelationship, Phase2Backfill, ResolvedDoc};
use crate::local::store_migration::catalog::{Collection, HouseholdRelationIndex};
use crate::local::store_migration::deployment::ActorClass;
use crate::local::store_migration::Result;

pub(super) struct PendingBatchItem {
    pub(super) old_doc_id: String,
    pub(super) node_did: Option<String>,
    pub(super) relationships: Vec<acp::DocumentRelationship>,
    pub(super) create_input: Map<String, Value>,
    pub(super) deferred_fields: Map<String, Value>,
    pub(super) deferred_json: Map<String, Value>,
    pub(super) deferred_json_strings: BTreeMap<String, String>,
    pub(super) event_source_collection: Option<String>,
}

pub(super) struct Phase1Batch {
    collection: Collection,
    collection_name: &'static str,
    cv: CollectionVersion,
    owner_did: identity::Did,
    actor_class: ActorClass,
    items: Vec<PendingBatchItem>,
    approx_bytes: usize,
}

pub(super) struct Phase1BatchState<'a> {
    pub(super) remap: &'a mut RemapTable,
    pub(super) resource_doc_map: &'a mut RapidHashMap<(String, String), String>,
    pub(super) phase2_items: &'a mut Vec<Phase2Backfill>,
    pub(super) pending_acp: &'a mut Vec<PendingAcpRelationship>,
    pub(super) event_source_cursors: &'a mut Vec<(String, String, identity::Did, ActorClass)>,
    pub(super) acp_verify_entries: &'a mut Vec<AcpVerifyEntry>,
    pub(super) household_id: &'a str,
    pub(super) household_rels: &'a HouseholdRelationIndex,
    pub(super) referenced_blocks: &'a RapidHashSet<String>,
}

pub(super) struct BatchFlushOutput {
    pub(super) count: usize,
    pub(super) remapped: Vec<(String, RemappedDoc)>,
    pub(super) resource_docs: Vec<((String, String), String)>,
    pub(super) phase2_items: Vec<Phase2Backfill>,
    pub(super) pending_acp: Vec<PendingAcpRelationship>,
    pub(super) event_source_cursors: Vec<(String, String, identity::Did, ActorClass)>,
    pub(super) acp_verify_entries: Vec<AcpVerifyEntry>,
}

impl Phase1Batch {
    pub(super) fn new(
        collection: Collection,
        owner_did: identity::Did,
        actor_class: ActorClass,
        cv: CollectionVersion,
    ) -> Self {
        Self {
            collection,
            collection_name: collection.sdl_name(),
            cv,
            owner_did,
            actor_class,
            items: Vec::with_capacity(PHASE1_CREATE_BATCH_MAX_DOCS),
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

    pub(super) fn push(&mut self, item: PendingBatchItem, entry_bytes: usize) {
        self.approx_bytes = self.approx_bytes.saturating_add(entry_bytes);
        self.items.push(item);
    }

    pub(super) async fn execute_concurrent(
        self,
        ctx: &Phase1Context<'_>,
        household_id: &str,
        household_rels: &HouseholdRelationIndex,
        referenced_blocks: &RapidHashSet<String>,
        prior_remap: &RemapTable,
    ) -> Result<BatchFlushOutput> {
        let count = self.items.len();
        if count == 0 {
            return Ok(BatchFlushOutput {
                count: 0,
                remapped: Vec::new(),
                resource_docs: Vec::new(),
                phase2_items: Vec::new(),
                pending_acp: Vec::new(),
                event_source_cursors: Vec::new(),
                acp_verify_entries: Vec::new(),
            });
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
                item.old_doc_id,
                item.node_did,
                item.relationships,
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
            for (pos, ((old_doc_id, _, _, _, _, _, _), (new_doc_id, _))) in
                meta_items.iter().zip(created.iter()).enumerate()
            {
                if referenced_blocks.contains(old_doc_id.as_str()) {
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

        let mut remapped = Vec::with_capacity(count);
        let mut resource_docs = Vec::new();
        let mut phase2_items = Vec::new();
        let mut pending_acp = Vec::new();
        let mut event_source_cursors = Vec::new();
        let mut acp_verify_entries = Vec::new();
        let policy_resource = self.cv.policy.as_ref().map(|p| p.resource_name.clone());

        for (
            (
                (
                    old_doc_id,
                    node_did,
                    relationships,
                    deferred_fields,
                    deferred_json,
                    deferred_json_strings,
                    event_src,
                ),
                (new_doc_id, composite_cid),
            ),
            payload_cid,
        ) in meta_items.into_iter().zip(created).zip(payload_cids)
        {
            if let Some(src_col) = event_src {
                event_source_cursors.push((
                    new_doc_id.clone(),
                    src_col,
                    self.owner_did.clone(),
                    self.actor_class,
                ));
            }
            remapped.push((
                old_doc_id.clone(),
                RemappedDoc {
                    collection: self.collection,
                    new_doc_id: new_doc_id.clone(),
                    composite_commit_cid: composite_cid,
                    payload_field_commit_cid: payload_cid,
                },
            ));
            if let Some(ref res_name) = policy_resource {
                resource_docs.push(((res_name.clone(), old_doc_id.clone()), new_doc_id.clone()));
            }
            if !deferred_fields.is_empty()
                || !deferred_json.is_empty()
                || !deferred_json_strings.is_empty()
            {
                phase2_items.push(Phase2Backfill {
                    collection: self.collection,
                    collection_name: self.collection_name.to_owned(),
                    new_doc_id: new_doc_id.clone(),
                    owner_did: self.owner_did.clone(),
                    actor_class: self.actor_class,
                    deferred_fields,
                    deferred_json,
                    deferred_json_strings,
                });
            }

            re_register_relationships_phase1(
                ctx.staged,
                household_id,
                household_rels,
                &self.owner_did,
                &self.cv,
                &new_doc_id,
                &relationships,
                prior_remap,
                &mut pending_acp,
            )
            .await?;

            if self.collection == Collection::Node {
                if let Some(ref node_did_str) = node_did {
                    backfill_node_key_relations_phase1(
                        ctx.staged,
                        household_id,
                        household_rels,
                        ctx.from_lineage,
                        &self.owner_did,
                        &self.cv,
                        &new_doc_id,
                        node_did_str,
                        &relationships,
                    )
                    .await?;
                }
            }

            if policy_resource.is_some()
                && (!relationships.is_empty() || self.collection == Collection::Node)
            {
                acp_verify_entries.push(AcpVerifyEntry {
                    collection: self.collection,
                    old_doc_id,
                    owner_did: self.owner_did.clone(),
                    node_did,
                    relationships,
                });
            }
        }

        Ok(BatchFlushOutput {
            count,
            remapped,
            resource_docs,
            phase2_items,
            pending_acp,
            event_source_cursors,
            acp_verify_entries,
        })
    }
}
