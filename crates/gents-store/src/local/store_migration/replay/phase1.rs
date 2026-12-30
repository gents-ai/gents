use std::collections::BTreeMap;
use std::sync::Arc;

use defra_node::Node as EmbeddedNode;
use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};
use rapidhash::{HashMapExt, RapidHashMap, RapidHashSet};
use schema::CollectionVersion;
use serde_json::Value;

use super::acp_replay::{backfill_node_key_relations_phase1, re_register_relationships_phase1};
use super::custom_replay::replay_custom_collections;
use super::mutate::{create_document_as, query_field_commit_cid};
use super::phase1_aux::{
    insert_extracted_attachments, replay_tool_file_content, verify_create_gate_preflight,
};
use super::remap::{RemapTable, RemappedDoc};
use super::rewrite::prepare_phase1_input;
use super::signatures::{handle_request_admission_signature, resign_retry_budget};
use super::stage::StagedMigrationWriteCap;
use super::{
    DerivedAgentEntry, PendingAcpRelationship, Phase2Backfill, ResolvedCustomCollection,
    ResolvedDoc,
};
use crate::identity::NodeIdentity;
use crate::local::store_migration::attachments::ExtractedAttachment;
use crate::local::store_migration::catalog::{collection_tier, Collection, HouseholdRelationIndex};
use crate::local::store_migration::deployment::ActorClass;
use crate::local::store_migration::export::{SpillStore, ToolFileVersion};
use crate::local::store_migration::{AcpProvider, Result, StoreMigrationError};

pub(super) struct Phase1Context<'a> {
    pub(super) staged: &'a Arc<EmbeddedNode>,
    pub(super) from_lineage: u64,
    pub(super) provider: AcpProvider,
    pub(super) write_cap: Option<StagedMigrationWriteCap>,
    pub(super) nac_owner: &'a identity::Did,
    pub(super) node_identity: &'a dyn NodeIdentity,
    pub(super) source_policy_ids: &'a BTreeMap<String, String>,
    pub(super) custom_policies: &'a BTreeMap<String, acp::Policy>,
    pub(super) derived_agents: &'a RapidHashMap<String, DerivedAgentEntry>,
    pub(super) target_schemas: &'a mut RapidHashMap<String, CollectionVersion>,
    pub(super) target_ids: &'a HomePolicyIds,
    pub(super) tool_file_versions: &'a RapidHashMap<String, Vec<ToolFileVersion>>,
    pub(super) spill: &'a SpillStore,
}

pub(super) struct Phase1Output {
    pub(super) remap: RemapTable,
    pub(super) phase2_items: Vec<Phase2Backfill>,
    pub(super) pending_acp: Vec<PendingAcpRelationship>,
    pub(super) event_source_cursors: Vec<(String, String, identity::Did, ActorClass)>,
    pub(super) inserted_attachments: usize,
}

pub(super) async fn execute_phase1_replay(
    ctx: &mut Phase1Context<'_>,
    ordered_docs: &[ResolvedDoc],
    custom_collections: &[ResolvedCustomCollection],
    extracted_attachments: &[ExtractedAttachment],
) -> Result<Phase1Output> {
    let mut remap = RemapTable::with_capacity(ordered_docs.len());
    let mut phase2_items = Vec::new();
    let mut pending_acp = Vec::new();
    let mut event_source_cursors = Vec::new();
    let mut resource_doc_map: RapidHashMap<(String, String), String> = RapidHashMap::new();
    let household_rels = HouseholdRelationIndex::load();

    let policy_id_remap = replay_custom_collections(
        ctx,
        custom_collections,
        &household_rels,
        &mut remap,
        &mut pending_acp,
    )
    .await?;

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

    let mut attachments_inserted = false;
    let mut inserted_attachments = 0usize;
    let household_id = ctx.target_ids.id(BuiltInPolicy::Household);
    let total = ordered_docs.len();
    tracing::info!(
        durable_docs = total,
        custom_collections = custom_collections.len(),
        "starting phase 1 staged replay"
    );

    for (idx, entry) in ordered_docs.iter().enumerate() {
        let tier = collection_tier(entry.doc.collection);
        if !attachments_inserted && tier >= 3 {
            inserted_attachments = insert_extracted_attachments(
                ctx,
                extracted_attachments,
                &existing_attachments,
                &remap,
            )
            .await?;
            attachments_inserted = true;
        }

        let target_name = entry.doc.collection.sdl_name();
        let Some(cv) = ctx.target_schemas.get(target_name).cloned() else {
            return Err(StoreMigrationError::Replay(format!(
                "target schema missing durable collection {target_name}"
            )));
        };

        let mut fields = ctx.spill.read_fields(entry.doc.fields_spill)?;
        entry.doc.meta.apply_to_fields(&mut fields);

        if let Some(policy) = cv.policy.as_ref().filter(|p| p.id == household_id) {
            verify_create_gate_preflight(
                ctx.staged,
                household_id,
                &resource_doc_map,
                entry,
                &fields,
                &policy.resource_name,
            )
            .await?;
        }

        let mut prepared =
            prepare_phase1_input(entry.doc.collection, &fields, &cv, &remap, &policy_id_remap)?;
        if entry.doc.collection == Collection::AgentRequestRetryBudget {
            resign_retry_budget(&mut prepared.create_input, &fields, ctx.node_identity).await?;
        } else if entry.doc.collection == Collection::AgentRequest {
            handle_request_admission_signature(
                &mut prepared.create_input,
                &fields,
                ctx.node_identity,
                ctx.derived_agents,
            )
            .await?;
        }

        let (new_doc_id, composite_cid, payload_cid) =
            if entry.doc.collection == Collection::ToolFileContent {
                replay_tool_file_content(ctx, entry, prepared.create_input, &mut remap).await?
            } else {
                let want_ver = matches!(
                    entry.doc.collection,
                    Collection::AgentMessage
                        | Collection::AgentRequest
                        | Collection::RenderedRequestBlock
                );
                let (doc_id, composite, _) = create_document_as(
                    ctx.staged,
                    ctx.provider,
                    ctx.write_cap,
                    ctx.nac_owner,
                    &entry.owner_did,
                    entry.actor_class,
                    ctx.derived_agents,
                    target_name,
                    prepared.create_input,
                    want_ver,
                )
                .await?;
                let payload_cid = if entry.doc.collection == Collection::RenderedRequestBlock {
                    query_field_commit_cid(ctx.staged, ctx.nac_owner, &doc_id, "payload").await?
                } else {
                    None
                };
                (doc_id, composite, payload_cid)
            };

        if entry.doc.collection == Collection::EventSourceCursor {
            if let Some(src_col) = fields
                .get("source_collection")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                event_source_cursors.push((
                    new_doc_id.clone(),
                    src_col.to_owned(),
                    entry.owner_did.clone(),
                    entry.actor_class,
                ));
            }
        }
        drop(fields);

        remap.docs.insert(
            entry.doc.old_doc_id.clone(),
            RemappedDoc {
                collection: entry.doc.collection,
                new_doc_id: new_doc_id.clone(),
                composite_commit_cid: composite_cid,
                payload_field_commit_cid: payload_cid,
            },
        );
        if let Some(policy) = cv.policy.as_ref() {
            resource_doc_map.insert(
                (policy.resource_name.clone(), entry.doc.old_doc_id.clone()),
                new_doc_id.clone(),
            );
        }

        re_register_relationships_phase1(
            ctx.staged,
            household_id,
            &household_rels,
            &entry.owner_did,
            &cv,
            &new_doc_id,
            &entry.doc.relationships,
            &remap,
            &mut pending_acp,
        )
        .await?;

        if entry.doc.collection == Collection::Node {
            if let Some(node_did_str) = entry.doc.meta.get("node_did") {
                backfill_node_key_relations_phase1(
                    ctx.staged,
                    household_id,
                    &household_rels,
                    ctx.from_lineage,
                    &entry.owner_did,
                    &cv,
                    &new_doc_id,
                    node_did_str,
                    &entry.doc.relationships,
                )
                .await?;
            }
        }

        if !prepared.deferred_fields.is_empty()
            || !prepared.deferred_json.is_empty()
            || !prepared.deferred_json_strings.is_empty()
        {
            phase2_items.push(Phase2Backfill {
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

        if (idx + 1) % 2000 == 0 || idx + 1 == total {
            tracing::info!(completed = idx + 1, total, "phase 1 staged replay progress");
        }
    }

    if !attachments_inserted {
        inserted_attachments =
            insert_extracted_attachments(ctx, extracted_attachments, &existing_attachments, &remap)
                .await?;
    }

    Ok(Phase1Output {
        remap,
        phase2_items,
        pending_acp,
        event_source_cursors,
        inserted_attachments,
    })
}
