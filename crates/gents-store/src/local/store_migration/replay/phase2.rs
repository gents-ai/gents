use std::sync::Arc;

use defra_node::Node as EmbeddedNode;
use futures::stream::{self, StreamExt as _};
use rapidhash::{HashMapExt, RapidHashMap};
use serde_json::{Map, Value};

use super::acp_replay::{resolve_subject_if_ready, SubjectResolution};
use super::mutate::{
    apply_verified_updates_batch, json_map_byte_len, VerifiedUpdateEntry,
    PHASE1_CREATE_BATCH_MAX_BYTES, PHASE2_UPDATE_BATCH_MAX_DOCS,
};
use super::payload_rewrite::{
    remap_json_any_keys, remap_json_typed_keys, rewrite_json_string_doc_ids,
};
use super::remap::RemapTable;
use super::rewrite::CONTROL_JSON_DOC_ID_KEYS;
use super::stage::StagedMigrationWriteCap;
use super::{DerivedAgentEntry, PendingAcpRelationship, Phase2Backfill};
use crate::config_client::ConfigAccess;
use crate::graphql::escape_graphql_string;
use crate::local::backend_protection::migration_worker_count;
use crate::local::store_migration::catalog::{
    edges_for_collection, resolve_field_reference, Collection, FieldReferenceResolution,
    ReplayPhase,
};
use crate::local::store_migration::deployment::ActorClass;
use crate::local::store_migration::{AcpProvider, Result, StoreMigrationError};

#[allow(clippy::too_many_arguments)]
pub(super) async fn execute_phase2_backfill(
    staged: &Arc<EmbeddedNode>,
    provider: AcpProvider,
    write_cap: Option<StagedMigrationWriteCap>,
    nac_owner: &identity::Did,
    items: Vec<Phase2Backfill>,
    pending_acp: Vec<PendingAcpRelationship>,
    event_source_cursors: Vec<(String, String, identity::Did, ActorClass)>,
    remap: &RemapTable,
    derived_agents: &Arc<RapidHashMap<String, DerivedAgentEntry>>,
) -> Result<usize> {
    tracing::info!(
        pending_acp = pending_acp.len(),
        backfill_items = items.len(),
        event_source_cursors = event_source_cursors.len(),
        "starting phase 2 backfill"
    );
    let mut applied = 0usize;

    for rel in pending_acp {
        let subject = match resolve_subject_if_ready(&rel.raw_subject, remap)? {
            SubjectResolution::Ready(s) => s,
            SubjectResolution::Deferred => {
                return Err(StoreMigrationError::UnresolvedReference {
                    collection: rel.collection_name,
                    field: format!("acp.{}", rel.relation),
                    old_id: rel.raw_subject,
                    expected_target: "migrated ACP subject".to_owned(),
                });
            }
        };
        staged
            .document_acp()
            .add_relationship(
                &rel.owner_did,
                subject,
                &rel.policy_id,
                &rel.resource_name,
                &rel.new_doc_id,
                &rel.relation,
                &[],
            )
            .await
            .map_err(|error| {
                StoreMigrationError::Replay(format!(
                    "phase2 ACP relation {}.{} ({}) on {}: {error}",
                    rel.collection_name, rel.relation, rel.raw_subject, rel.new_doc_id
                ))
            })?;
        applied += 1;
    }

    let mut actor_groups: Vec<(identity::Did, ActorClass, Vec<VerifiedUpdateEntry>)> = Vec::new();
    let mut actor_index: RapidHashMap<(String, u8), usize> = RapidHashMap::new();
    for item in items {
        let mut update_input = Map::new();
        for (field, raw_val) in item.deferred_fields {
            if let Some(old_id) = raw_val.as_str().filter(|s| !s.is_empty()) {
                let target_edge = edges_for_collection(item.collection)
                    .find(|e| e.phase == ReplayPhase::Phase2Mutable && e.field == field);
                let new_id = if let Some(edge) = target_edge {
                    let mapped = remap.docs.get(old_id);
                    match resolve_field_reference(
                        item.collection,
                        &field,
                        old_id,
                        mapped.map(|e| e.collection),
                    ) {
                        FieldReferenceResolution::Remap => mapped
                            .map(|e| e.new_doc_id.clone())
                            .unwrap_or_else(|| old_id.to_owned()),
                        FieldReferenceResolution::PreserveVerbatim => old_id.to_owned(),
                        FieldReferenceResolution::RefuseUnresolved
                        | FieldReferenceResolution::RefuseWrongCollection => {
                            return Err(StoreMigrationError::UnresolvedReference {
                                collection: item.collection_name,
                                field,
                                old_id: old_id.to_owned(),
                                expected_target: edge.target.sdl_name().to_owned(),
                            });
                        }
                    }
                } else {
                    remap.lookup_any(old_id).unwrap_or(old_id).to_owned()
                };
                update_input.insert(field, Value::String(new_id));
            }
        }
        for (field, mut val) in item.deferred_json {
            remap_deferred_json(item.collection, &field, &mut val, remap)?;
            update_input.insert(field, val);
        }
        for (field, raw) in item.deferred_json_strings {
            let rewritten = rewrite_json_string_doc_ids(&raw, CONTROL_JSON_DOC_ID_KEYS, remap)?;
            update_input.insert(field, Value::String(rewritten));
        }
        if update_input.is_empty() {
            continue;
        }
        let key = (
            item.owner_did.as_str().to_owned(),
            actor_class_key(item.actor_class),
        );
        let group_idx = match actor_index.get(&key).copied() {
            Some(idx) => idx,
            None => {
                let idx = actor_groups.len();
                actor_index.insert(key, idx);
                actor_groups.push((item.owner_did, item.actor_class, Vec::new()));
                idx
            }
        };
        actor_groups[group_idx].2.push(VerifiedUpdateEntry {
            collection_name: item.collection_name,
            new_doc_id: item.new_doc_id,
            update_input,
        });
    }

    let mut update_batches: Vec<(identity::Did, ActorClass, Vec<VerifiedUpdateEntry>)> = Vec::new();
    for (owner_did, actor_class, entries) in actor_groups {
        let mut batch: Vec<VerifiedUpdateEntry> = Vec::with_capacity(PHASE2_UPDATE_BATCH_MAX_DOCS);
        let mut batch_bytes = 0usize;
        for entry in entries {
            let entry_bytes = json_map_byte_len(&entry.update_input);
            if !batch.is_empty()
                && (batch.len() >= PHASE2_UPDATE_BATCH_MAX_DOCS
                    || batch_bytes.saturating_add(entry_bytes) > PHASE1_CREATE_BATCH_MAX_BYTES)
            {
                update_batches.push((owner_did.clone(), actor_class, std::mem::take(&mut batch)));
                batch_bytes = 0;
            }
            batch_bytes = batch_bytes.saturating_add(entry_bytes);
            batch.push(entry);
        }
        if !batch.is_empty() {
            update_batches.push((owner_did, actor_class, batch));
        }
    }

    let concurrency = migration_worker_count();
    let batch_results: Vec<Result<usize>> = stream::iter(update_batches)
        .map(|(owner_did, actor_class, batch)| {
            let staged = Arc::clone(staged);
            let nac_owner = nac_owner.clone();
            let derived_agents = Arc::clone(derived_agents);
            let count = batch.len();
            nuclei::spawn(async move {
                apply_verified_updates_batch(
                    &staged,
                    provider,
                    write_cap,
                    &nac_owner,
                    &owner_did,
                    actor_class,
                    &derived_agents,
                    batch,
                )
                .await?;
                Ok(count)
            })
            .join()
        })
        .buffer_unordered(concurrency)
        .map(|joined| joined.map_err(|error| StoreMigrationError::Join(error.to_string()))?)
        .collect()
        .await;
    for res in batch_results {
        applied += res?;
    }

    for (cursor_doc_id, source_collection, owner_did, actor_class) in event_source_cursors {
        let head = query_arrival_head(staged, nac_owner, &source_collection).await?;
        let mut patch = Map::new();
        patch.insert("after".to_owned(), Value::String(head));
        apply_verified_updates_batch(
            staged,
            provider,
            write_cap,
            nac_owner,
            &owner_did,
            actor_class,
            derived_agents,
            vec![VerifiedUpdateEntry {
                collection_name: "EventSourceCursor".to_owned(),
                new_doc_id: cursor_doc_id,
                update_input: patch,
            }],
        )
        .await?;
        applied += 1;
    }

    tracing::info!(applied, "completed phase 2 backfill");
    Ok(applied)
}

fn actor_class_key(class: ActorClass) -> u8 {
    match class {
        ActorClass::User => 0,
        ActorClass::Node => 1,
        ActorClass::ManagedAgent => 2,
        ActorClass::ExternalActor => 3,
    }
}

fn remap_deferred_json(
    col: Collection,
    field: &str,
    val: &mut Value,
    remap: &RemapTable,
) -> Result<()> {
    let col_name = col.sdl_name();
    match (col, field) {
        (Collection::AgentRequest | Collection::AgentToolCall, "terminal_output") => {
            remap_json_typed_keys(
                val,
                &[("message_doc_id", Collection::AgentMessage)],
                remap,
                col_name,
                field,
            )?;
        }
        (Collection::AgentSession, "provenance") => {
            remap_json_typed_keys(
                val,
                &[
                    ("parent_request_doc_id", Collection::AgentRequest),
                    ("opening_request_doc_id", Collection::AgentRequest),
                    ("session_doc_id", Collection::AgentSession),
                ],
                remap,
                col_name,
                field,
            )?;
        }
        (Collection::AgentSession, "observation") => {
            remap_json_typed_keys(
                val,
                &[("request_doc_id", Collection::AgentRequest)],
                remap,
                col_name,
                field,
            )?;
        }
        (Collection::AgentToolCall, "job_pin") => {
            remap_json_typed_keys(
                val,
                &[
                    ("chain_root_doc_id", Collection::AgentToolCall),
                    ("resume_of", Collection::AgentToolCall),
                    ("replayed_from", Collection::AgentToolCall),
                ],
                remap,
                col_name,
                field,
            )?;
        }
        _ => remap_json_any_keys(val, CONTROL_JSON_DOC_ID_KEYS, remap),
    }
    Ok(())
}

async fn query_arrival_head(
    staged: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    source_collection: &str,
) -> Result<String> {
    let query = format!(
        r#"{{ _documentArrivals(collection: "{}", limit: 1) {{ head }} }}"#,
        escape_graphql_string(source_collection)
    );
    let Ok(response) = ConfigAccess::read_local_as_nac_owner(
        staged,
        nac_owner,
        &query,
        "store_migration.arrival_head",
    )
    .await
    else {
        return Ok("0".to_owned());
    };
    Ok(response
        .pointer("/data/_documentArrivals/head")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("0")
        .to_owned())
}
