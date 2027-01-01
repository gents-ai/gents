use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use defra_node::Node as EmbeddedNode;
use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};
use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};
use schema::CollectionVersion;

use super::acp_replay::re_register_relationships_phase1;
use super::custom_replay::replay_custom_documents;
use super::custom_schema_replay::{
    build_source_schema_lookup, register_custom_policies_and_schemas,
};
use super::phase1_aux::{insert_extracted_attachments, replay_tool_file_content};
use super::phase1_batch::{PendingBatchItem, Phase1BatchState};
use super::phase1_prepare::{
    extract_acp_parent_link, verify_create_gate_preflight, CreateGateTarget,
};
use super::phase1_wave::Phase1Wave;
use super::remap::{RemapTable, RemappedDoc};
use super::rewrite::prepare_phase1_input;
use super::stage::StagedMigrationWriteCap;
use super::{
    AcpVerifyEntry, DerivedAgentEntry, PendingAcpRelationship, Phase2Backfill,
    ResolvedCustomCollection, ResolvedDoc,
};
use crate::identity::NodeIdentity;
use crate::local::store_migration::attachments::ExtractedAttachment;
use crate::local::store_migration::catalog::{collection_tier, Collection, HouseholdRelationIndex};
use crate::local::store_migration::deployment::ActorClass;
use crate::local::store_migration::export::{SpillStore, ToolFileVersion};
use crate::local::store_migration::{AcpProvider, Result, StoreMigrationError};

const SPILL_FRAME_OVERHEAD_BYTES: usize = 28;

pub(super) struct Phase1Context<'a> {
    pub(super) staged: &'a Arc<EmbeddedNode>,
    pub(super) from_lineage: u64,
    pub(super) provider: AcpProvider,
    pub(super) write_cap: Option<StagedMigrationWriteCap>,
    pub(super) nac_owner: &'a identity::Did,
    pub(super) node_identity: &'a Arc<dyn NodeIdentity>,
    pub(super) source_policy_ids: &'a BTreeMap<String, String>,
    pub(super) custom_policies: &'a BTreeMap<String, acp::Policy>,
    pub(super) source_collection_names: &'a RapidHashMap<String, String>,
    pub(super) derived_agents: &'a Arc<RapidHashMap<String, DerivedAgentEntry>>,
    pub(super) target_schemas: &'a mut RapidHashMap<String, CollectionVersion>,
    pub(super) target_ids: &'a HomePolicyIds,
    pub(super) tool_file_versions: &'a RapidHashMap<String, Vec<ToolFileVersion>>,
    pub(super) spill: &'a Arc<SpillStore>,
}

pub(super) struct Phase1Output {
    pub(super) remap: Arc<RemapTable>,
    pub(super) phase2_items: Vec<Phase2Backfill>,
    pub(super) pending_acp: Vec<PendingAcpRelationship>,
    pub(super) event_source_cursors: Vec<(String, String, identity::Did, ActorClass)>,
    pub(super) acp_verify_entries: Arc<Vec<AcpVerifyEntry>>,
    pub(super) inserted_attachments: usize,
}

struct ProgressTracker {
    completed: usize,
    total: usize,
    last_logged_bucket: usize,
}

impl ProgressTracker {
    fn new(total: usize) -> Self {
        Self {
            completed: 0,
            total,
            last_logged_bucket: 0,
        }
    }

    fn advance(&mut self, count: usize) {
        self.completed += count;
        let bucket = self.completed / 2000;
        if bucket > self.last_logged_bucket || self.completed == self.total {
            self.last_logged_bucket = bucket;
            tracing::info!(
                completed = self.completed,
                total = self.total,
                "phase 1 staged replay progress"
            );
        }
    }
}

async fn flush_wave(
    wave: &mut Phase1Wave,
    ctx: &Phase1Context<'_>,
    state: &mut Phase1BatchState<'_>,
    progress: &mut ProgressTracker,
) -> Result<()> {
    if !wave.is_empty() {
        let flushed = wave.flush(ctx, state).await?;
        progress.advance(flushed);
    }
    Ok(())
}

pub(super) async fn execute_phase1_replay(
    ctx: &mut Phase1Context<'_>,
    ordered_docs: Vec<ResolvedDoc>,
    custom_collections: &[ResolvedCustomCollection],
    extracted_attachments: &[ExtractedAttachment],
) -> Result<Phase1Output> {
    let total = ordered_docs.len();
    let mut remap = Arc::new(RemapTable::with_capacity(total));
    let mut phase2_items = Vec::new();
    let mut pending_acp = Vec::new();
    let mut event_source_cursors = Vec::new();
    let mut acp_verify_entries = Vec::new();
    let mut resource_doc_map: Arc<RapidHashMap<(String, String), String>> =
        Arc::new(RapidHashMap::new());
    let admitted_create_gates = Arc::new(Mutex::new(RapidHashSet::new()));
    let household_rels = Arc::new(HouseholdRelationIndex::load());

    let source_lookup = build_source_schema_lookup(ctx.source_collection_names, custom_collections);
    let policy_id_remap = Arc::new(
        register_custom_policies_and_schemas(ctx, custom_collections, &source_lookup).await?,
    );

    let shared_target_schemas: RapidHashMap<String, Arc<CollectionVersion>> = ctx
        .target_schemas
        .iter()
        .map(|(name, cv)| (name.clone(), Arc::new(cv.clone())))
        .collect();

    let existing_attachments: RapidHashSet<(String, String)> = ordered_docs
        .iter()
        .filter(|e| e.doc.collection == Collection::Attachment)
        .filter_map(|e| {
            let sid = e
                .doc
                .meta
                .get("_filed_underID")
                .or_else(|| e.doc.meta.get("session_doc_id"))?;
            let digest = e.doc.meta.attachment_digest.as_deref()?;
            Some((sid.to_owned(), digest.to_owned()))
        })
        .collect();

    let referenced_blocks: Arc<RapidHashSet<String>> = Arc::new(
        ordered_docs
            .iter()
            .filter(|e| {
                matches!(
                    e.doc.collection,
                    Collection::RenderedRequest | Collection::ProviderContextReduction
                )
            })
            .flat_map(|e| e.doc.meta.phase1_refs.iter().cloned())
            .collect(),
    );

    let mut attachments_inserted = false;
    let mut inserted_attachments = 0usize;
    let household_id_str = ctx.target_ids.id(BuiltInPolicy::Household);
    let household_id: Arc<str> = Arc::from(household_id_str);
    let mut wave = Phase1Wave::new();
    tracing::info!(
        durable_docs = total,
        custom_collections = custom_collections.len(),
        wave_concurrency = wave.concurrency(),
        "starting phase 1 staged replay"
    );

    let mut state = Phase1BatchState {
        remap: &mut remap,
        resource_doc_map: &mut resource_doc_map,
        policy_id_remap: Arc::clone(&policy_id_remap),
        admitted_create_gates: Arc::clone(&admitted_create_gates),
        phase2_items: &mut phase2_items,
        pending_acp: &mut pending_acp,
        event_source_cursors: &mut event_source_cursors,
        acp_verify_entries: &mut acp_verify_entries,
        household_id,
        household_rels: Arc::clone(&household_rels),
        referenced_blocks,
    };
    let mut progress = ProgressTracker::new(total);

    for entry in ordered_docs {
        let tier = collection_tier(entry.doc.collection);
        if !attachments_inserted && tier >= 3 {
            flush_wave(&mut wave, ctx, &mut state, &mut progress).await?;
            inserted_attachments = insert_extracted_attachments(
                ctx,
                extracted_attachments,
                &existing_attachments,
                state.remap.as_ref(),
            )
            .await?;
            attachments_inserted = true;
        }

        let target_name = entry.doc.collection.sdl_name();
        let Some(cv) = shared_target_schemas.get(target_name) else {
            return Err(StoreMigrationError::Replay(format!(
                "target schema missing durable collection {target_name}"
            )));
        };

        if entry.doc.collection == Collection::ToolFileContent {
            flush_wave(&mut wave, ctx, &mut state, &mut progress).await?;
            let mut fields = ctx.spill.read_fields(entry.doc.fields_spill)?;
            entry.doc.meta.apply_to_fields(&mut fields);
            if let Some(policy) = cv.policy.as_ref().filter(|p| p.id == household_id_str) {
                let parent_link = extract_acp_parent_link(entry.doc.collection, &fields);
                verify_create_gate_preflight(
                    ctx.staged,
                    household_id_str,
                    state.resource_doc_map.as_ref(),
                    &state.admitted_create_gates,
                    CreateGateTarget {
                        collection_name: &entry.doc.collection_name,
                        old_doc_id: &entry.doc.old_doc_id,
                        owner_did: &entry.owner_did,
                        parent_link: parent_link.as_ref().map(|(f, s)| (*f, s.as_str())),
                        resource_name: &policy.resource_name,
                    },
                )
                .await?;
            }
            let prepared = prepare_phase1_input(
                entry.doc.collection,
                &fields,
                cv,
                state.remap.as_ref(),
                &policy_id_remap,
            )?;
            drop(fields);
            let remap_mut = Arc::get_mut(state.remap)
                .expect("phase 1 wave tasks completed before remap mutation");
            let (new_doc_id, composite_cid, payload_cid) =
                replay_tool_file_content(ctx, &entry, prepared.create_input, remap_mut).await?;
            remap_mut.docs.insert(
                entry.doc.old_doc_id.clone(),
                RemappedDoc {
                    collection: entry.doc.collection,
                    new_doc_id: new_doc_id.clone(),
                    composite_commit_cid: composite_cid,
                    payload_field_commit_cid: payload_cid,
                },
            );
            if let Some(policy) = cv.policy.as_ref() {
                let resource_doc_mut = Arc::get_mut(state.resource_doc_map)
                    .expect("phase 1 wave tasks completed before resource map mutation");
                resource_doc_mut.insert(
                    (policy.resource_name.clone(), entry.doc.old_doc_id.clone()),
                    new_doc_id.clone(),
                );
            }
            re_register_relationships_phase1(
                ctx.staged,
                household_id_str,
                &household_rels,
                &entry.owner_did,
                cv,
                &new_doc_id,
                &entry.doc.relationships,
                state.remap.as_ref(),
                state.pending_acp,
            )
            .await?;
            if !prepared.deferred_fields.is_empty()
                || !prepared.deferred_json.is_empty()
                || !prepared.deferred_json_strings.is_empty()
            {
                state.phase2_items.push(Phase2Backfill {
                    collection: entry.doc.collection,
                    collection_name: target_name.to_owned(),
                    new_doc_id,
                    owner_did: entry.owner_did.clone(),
                    actor_class: entry.actor_class,
                    deferred_fields: prepared.deferred_fields,
                    deferred_json: prepared.deferred_json,
                    deferred_json_strings: prepared.deferred_json_strings,
                });
            }
            if cv.policy.is_some() && !entry.doc.relationships.is_empty() {
                state.acp_verify_entries.push(AcpVerifyEntry {
                    collection: entry.doc.collection,
                    old_doc_id: entry.doc.old_doc_id,
                    owner_did: entry.owner_did,
                    node_did: None,
                    relationships: entry.doc.relationships,
                });
            }
            progress.advance(1);
            continue;
        }

        let is_node = entry.doc.collection == Collection::Node;
        if is_node || wave.tier_differs(tier) || wave.has_dependency(&entry) {
            flush_wave(&mut wave, ctx, &mut state, &mut progress).await?;
        }

        let entry_bytes = usize::try_from(entry.doc.fields_spill.len)
            .unwrap_or(usize::MAX)
            .saturating_sub(SPILL_FRAME_OVERHEAD_BYTES);
        if wave.seal_active_if_needed(&entry, entry_bytes) {
            flush_wave(&mut wave, ctx, &mut state, &mut progress).await?;
        }

        let collection = entry.doc.collection;
        let owner_did = entry.owner_did;
        let actor_class = entry.actor_class;
        let item = PendingBatchItem {
            old_doc_id: entry.doc.old_doc_id,
            fields_spill: entry.doc.fields_spill,
            meta: entry.doc.meta,
            relationships: entry.doc.relationships,
        };
        let wave_full = wave.push(
            tier,
            collection,
            owner_did,
            actor_class,
            Arc::clone(cv),
            item,
            entry_bytes,
        );

        if is_node || wave_full {
            flush_wave(&mut wave, ctx, &mut state, &mut progress).await?;
        }
    }

    flush_wave(&mut wave, ctx, &mut state, &mut progress).await?;

    if !attachments_inserted {
        inserted_attachments = insert_extracted_attachments(
            ctx,
            extracted_attachments,
            &existing_attachments,
            state.remap.as_ref(),
        )
        .await?;
    }

    replay_custom_documents(
        ctx,
        &shared_target_schemas,
        custom_collections,
        &source_lookup,
        &household_rels,
        Arc::get_mut(state.remap).expect("phase 1 waves finished before custom document replay"),
        state.pending_acp,
    )
    .await?;

    Ok(Phase1Output {
        remap,
        phase2_items,
        pending_acp,
        event_source_cursors,
        acp_verify_entries: Arc::new(acp_verify_entries),
        inserted_attachments,
    })
}
