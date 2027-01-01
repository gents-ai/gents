use std::sync::{Arc, Mutex};

use defra_node::Node as EmbeddedNode;
use rapidhash::{RapidHashMap, RapidHashSet};
use schema::CollectionVersion;

use super::acp_replay::{backfill_node_key_relations_phase1, re_register_relationships_phase1};
use super::mutate::{
    create_documents_batch_as, query_field_commit_cids_batch, PHASE1_CREATE_BATCH_MAX_BYTES,
    PHASE1_CREATE_BATCH_MAX_DOCS,
};
use super::phase1_prepare::{
    prepare_batch_blocking, verify_create_gate_preflight, CreateGateAdmittedCache, CreateGateTarget,
};
use super::remap::{RemapTable, RemappedDoc};
use super::signatures::{handle_request_admission_signature, resign_retry_budget};
use super::stage::StagedMigrationWriteCap;
use super::{
    AcpVerifyEntry, DerivedAgentEntry, PendingAcpRelationship, Phase2Backfill, ResolvedDoc,
};
use crate::identity::NodeIdentity;
use crate::local::store_migration::catalog::{Collection, HouseholdRelationIndex};
use crate::local::store_migration::deployment::ActorClass;
use crate::local::store_migration::export::{DocIndexMeta, SpillHandle, SpillStore};
use crate::local::store_migration::{AcpProvider, Result, StoreMigrationError};

pub(super) struct PendingBatchItem {
    pub(super) old_doc_id: String,
    pub(super) fields_spill: SpillHandle,
    pub(super) meta: DocIndexMeta,
    pub(super) relationships: Vec<acp::DocumentRelationship>,
}

pub(super) struct Phase1Batch {
    collection: Collection,
    collection_name: &'static str,
    cv: Arc<CollectionVersion>,
    owner_did: identity::Did,
    actor_class: ActorClass,
    items: Vec<PendingBatchItem>,
    approx_bytes: usize,
}

pub(super) struct Phase1BatchState<'a> {
    pub(super) remap: &'a mut Arc<RemapTable>,
    pub(super) resource_doc_map: &'a mut Arc<RapidHashMap<(String, String), String>>,
    pub(super) policy_id_remap: Arc<RapidHashMap<String, String>>,
    pub(super) admitted_create_gates: Arc<Mutex<CreateGateAdmittedCache>>,
    pub(super) phase2_items: &'a mut Vec<Phase2Backfill>,
    pub(super) pending_acp: &'a mut Vec<PendingAcpRelationship>,
    pub(super) event_source_cursors: &'a mut Vec<(String, String, identity::Did, ActorClass)>,
    pub(super) acp_verify_entries: &'a mut Vec<AcpVerifyEntry>,
    pub(super) household_id: Arc<str>,
    pub(super) household_rels: Arc<HouseholdRelationIndex>,
    pub(super) referenced_blocks: Arc<RapidHashSet<String>>,
}

#[derive(Clone)]
pub(super) struct WaveSharedContext {
    pub(super) staged: Arc<EmbeddedNode>,
    pub(super) from_lineage: u64,
    pub(super) provider: AcpProvider,
    pub(super) write_cap: Option<StagedMigrationWriteCap>,
    pub(super) nac_owner: identity::Did,
    pub(super) node_identity: Arc<dyn NodeIdentity>,
    pub(super) derived_agents: Arc<RapidHashMap<String, DerivedAgentEntry>>,
    pub(super) household_id: Arc<str>,
    pub(super) household_rels: Arc<HouseholdRelationIndex>,
    pub(super) referenced_blocks: Arc<RapidHashSet<String>>,
    pub(super) prior_remap: Arc<RemapTable>,
    pub(super) prior_resource_doc_map: Arc<RapidHashMap<(String, String), String>>,
    pub(super) policy_id_remap: Arc<RapidHashMap<String, String>>,
    pub(super) admitted_create_gates: Arc<Mutex<CreateGateAdmittedCache>>,
    pub(super) spill: Arc<SpillStore>,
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
        cv: Arc<CollectionVersion>,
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
        shared: &WaveSharedContext,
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
        let household_policy = self
            .cv
            .policy
            .as_ref()
            .filter(|p| p.id == shared.household_id.as_ref());
        let needs_preflight = household_policy.is_some();
        let prep_col = self.collection;
        let prep_cv = Arc::clone(&self.cv);
        let prep_items = self.items;
        let prep_spill = Arc::clone(&shared.spill);
        let prep_remap = Arc::clone(&shared.prior_remap);
        let prep_policy_remap = Arc::clone(&shared.policy_id_remap);
        let mut prepared_items = nuclei::task::spawn_blocking(move || {
            prepare_batch_blocking(
                prep_col,
                prep_cv,
                prep_items,
                prep_spill,
                prep_remap,
                prep_policy_remap,
                needs_preflight,
            )
        })
        .join()
        .await
        .map_err(|error| StoreMigrationError::Join(error.to_string()))??;

        if let Some(policy) = household_policy {
            for item in &prepared_items {
                verify_create_gate_preflight(
                    &shared.staged,
                    &shared.household_id,
                    &shared.prior_resource_doc_map,
                    &shared.admitted_create_gates,
                    CreateGateTarget {
                        collection_name: self.collection_name,
                        old_doc_id: &item.old_doc_id,
                        owner_did: &self.owner_did,
                        parent_link: item.parent_link.as_ref().map(|(f, s)| (*f, s.as_str())),
                        resource_name: &policy.resource_name,
                    },
                )
                .await?;
            }
        }
        if self.collection == Collection::AgentRequestRetryBudget {
            for item in &mut prepared_items {
                if let Some(old_fields) = item.old_fields.take() {
                    resign_retry_budget(
                        &mut item.create_input,
                        &old_fields,
                        shared.node_identity.as_ref(),
                    )
                    .await?;
                }
            }
        } else if self.collection == Collection::AgentRequest {
            for item in &mut prepared_items {
                if let Some(old_fields) = item.old_fields.take() {
                    handle_request_admission_signature(
                        &mut item.create_input,
                        &old_fields,
                        shared.node_identity.as_ref(),
                        &shared.derived_agents,
                    )
                    .await?;
                }
            }
        }

        let want_ver = matches!(
            self.collection,
            Collection::AgentMessage | Collection::AgentRequest
        );
        let mut inputs = Vec::with_capacity(count);
        for item in &mut prepared_items {
            inputs.push(std::mem::take(&mut item.create_input));
        }

        let created = create_documents_batch_as(
            &shared.staged,
            shared.provider,
            shared.write_cap,
            &shared.nac_owner,
            &self.owner_did,
            self.actor_class,
            &shared.derived_agents,
            self.collection_name,
            inputs,
            want_ver,
        )
        .await?;

        let mut payload_cids: Vec<Option<String>> = vec![None; count];
        if self.collection == Collection::RenderedRequestBlock {
            let mut needed_positions = Vec::new();
            let mut needed_doc_ids = Vec::new();
            for (pos, (item, (new_doc_id, _))) in
                prepared_items.iter().zip(created.iter()).enumerate()
            {
                if shared.referenced_blocks.contains(item.old_doc_id.as_str()) {
                    needed_positions.push(pos);
                    needed_doc_ids.push(new_doc_id.clone());
                }
            }
            if !needed_doc_ids.is_empty() {
                let cids = query_field_commit_cids_batch(
                    &shared.staged,
                    &shared.nac_owner,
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

        for ((item, (new_doc_id, composite_cid)), payload_cid) in
            prepared_items.into_iter().zip(created).zip(payload_cids)
        {
            if let Some(src_col) = item.event_source_collection {
                event_source_cursors.push((
                    new_doc_id.clone(),
                    src_col,
                    self.owner_did.clone(),
                    self.actor_class,
                ));
            }
            remapped.push((
                item.old_doc_id.clone(),
                RemappedDoc {
                    collection: self.collection,
                    new_doc_id: new_doc_id.clone(),
                    composite_commit_cid: composite_cid,
                    payload_field_commit_cid: payload_cid,
                },
            ));
            if let Some(ref res_name) = policy_resource {
                resource_docs.push((
                    (res_name.clone(), item.old_doc_id.clone()),
                    new_doc_id.clone(),
                ));
            }
            if !item.deferred_fields.is_empty()
                || !item.deferred_json.is_empty()
                || !item.deferred_json_strings.is_empty()
            {
                phase2_items.push(Phase2Backfill {
                    collection: self.collection,
                    collection_name: self.collection_name.to_owned(),
                    new_doc_id: new_doc_id.clone(),
                    owner_did: self.owner_did.clone(),
                    actor_class: self.actor_class,
                    deferred_fields: item.deferred_fields,
                    deferred_json: item.deferred_json,
                    deferred_json_strings: item.deferred_json_strings,
                });
            }

            re_register_relationships_phase1(
                &shared.staged,
                &shared.household_id,
                &shared.household_rels,
                &self.owner_did,
                &self.cv,
                &new_doc_id,
                &item.relationships,
                &shared.prior_remap,
                &mut pending_acp,
            )
            .await?;

            if self.collection == Collection::Node {
                if let Some(ref node_did_str) = item.node_did {
                    backfill_node_key_relations_phase1(
                        &shared.staged,
                        &shared.household_id,
                        &shared.household_rels,
                        shared.from_lineage,
                        &self.owner_did,
                        &self.cv,
                        &new_doc_id,
                        node_did_str,
                        &item.relationships,
                    )
                    .await?;
                }
            }

            if policy_resource.is_some()
                && (!item.relationships.is_empty() || self.collection == Collection::Node)
            {
                acp_verify_entries.push(AcpVerifyEntry {
                    collection: self.collection,
                    old_doc_id: item.old_doc_id,
                    owner_did: self.owner_did.clone(),
                    node_did: item.node_did,
                    relationships: item.relationships,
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
