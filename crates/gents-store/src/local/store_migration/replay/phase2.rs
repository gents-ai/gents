use std::sync::Arc;

use defra_node::Node as EmbeddedNode;
use rapidhash::RapidHashMap;
use serde_json::{json, Map, Value};

use super::acp_replay::{resolve_subject_if_ready, SubjectResolution};
use super::mutate::execute_mutation_as;
use super::payload_rewrite::{
    remap_json_any_keys, remap_json_typed_keys, rewrite_json_string_doc_ids,
};
use super::remap::RemapTable;
use super::rewrite::CONTROL_JSON_DOC_ID_KEYS;
use super::stage::StagedMigrationWriteCap;
use super::{DerivedAgentEntry, PendingAcpRelationship, Phase2Backfill};
use crate::config_client::ConfigAccess;
use crate::graphql::{escape_graphql_string, mutation_documents};
use crate::local::store_migration::catalog::{edges_for_collection, Collection, ReplayPhase};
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
    derived_agents: &RapidHashMap<String, DerivedAgentEntry>,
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

    for item in items {
        let mut update_input = Map::new();
        for (field, raw_val) in item.deferred_fields {
            if let Some(old_id) = raw_val.as_str().filter(|s| !s.is_empty()) {
                let target_edge = edges_for_collection(item.collection)
                    .find(|e| e.phase == ReplayPhase::Phase2Mutable && e.field == field);
                let new_id = if let Some(edge) = target_edge {
                    remap
                        .lookup_typed(old_id, edge.target, &item.collection_name, &field)?
                        .to_owned()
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
        apply_verified_update(
            staged,
            provider,
            write_cap,
            nac_owner,
            &item.owner_did,
            item.actor_class,
            derived_agents,
            &item.collection_name,
            &item.new_doc_id,
            update_input,
        )
        .await?;
        applied += 1;
    }

    for (cursor_doc_id, source_collection, owner_did, actor_class) in event_source_cursors {
        let head = query_arrival_head(staged, nac_owner, &source_collection).await?;
        let mut patch = Map::new();
        patch.insert("after".to_owned(), Value::String(head));
        apply_verified_update(
            staged,
            provider,
            write_cap,
            nac_owner,
            &owner_did,
            actor_class,
            derived_agents,
            "EventSourceCursor",
            &cursor_doc_id,
            patch,
        )
        .await?;
        applied += 1;
    }

    tracing::info!(applied, "completed phase 2 backfill");
    Ok(applied)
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

#[allow(clippy::too_many_arguments)]
async fn apply_verified_update(
    staged: &Arc<EmbeddedNode>,
    provider: AcpProvider,
    write_cap: Option<StagedMigrationWriteCap>,
    nac_owner: &identity::Did,
    owner_did: &identity::Did,
    actor_class: ActorClass,
    derived_agents: &RapidHashMap<String, DerivedAgentEntry>,
    collection_name: &str,
    new_doc_id: &str,
    update_input: Map<String, Value>,
) -> Result<()> {
    let mutation = format!(
        "mutation($docID: [ID!], $input: {collection_name}MutationInputArg!) {{ update_{collection_name}(docID: $docID, input: $input) {{ _docID }} }}"
    );
    let variables = json!({
        "docID": [new_doc_id],
        "input": Value::Object(update_input),
    });
    let response = execute_mutation_as(
        staged,
        provider,
        write_cap,
        nac_owner,
        owner_did,
        actor_class,
        derived_agents,
        collection_name,
        &mutation,
        &variables,
    )
    .await?;
    let rows = mutation_documents(&response, &format!("update_{collection_name}"))
        .map_err(|e| StoreMigrationError::Replay(e.to_string()))?
        .unwrap_or_default();
    if rows.len() != 1 || rows[0].get("_docID").and_then(Value::as_str) != Some(new_doc_id) {
        return Err(StoreMigrationError::Replay(format!(
            "phase2 update_{collection_name} affected {} rows (expected 1 for {new_doc_id})",
            rows.len()
        )));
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
