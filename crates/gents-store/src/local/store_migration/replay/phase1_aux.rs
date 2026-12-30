use std::sync::Arc;

use defra_node::Node as EmbeddedNode;
use rapidhash::{RapidHashMap, RapidHashSet};
use serde_json::{json, Map, Value};

use super::mutate::{
    create_document_as, create_documents_batch_as, execute_mutation_as, json_map_byte_len,
    PHASE1_CREATE_BATCH_MAX_BYTES, PHASE1_CREATE_BATCH_MAX_DOCS,
};
use super::ownership::classify_actor_class;
use super::phase1::Phase1Context;
use super::remap::RemapTable;
use super::stage::StagedMigrationWriteCap;
use super::{DerivedAgentEntry, ResolvedDoc};
use crate::config_client::ConfigAccess;
use crate::graphql::{document_composite_version, escape_graphql_string, mutation_documents};
use crate::local::store_migration::attachments::ExtractedAttachment;
use crate::local::store_migration::catalog::{
    check_migrated_create, edges_for_collection, gated_resource_spec, Collection, ParentField,
};
use crate::local::store_migration::deployment::ActorClass;
use crate::local::store_migration::{AcpProvider, Result, StoreMigrationError};

pub(super) type CreateGateAdmittedCache =
    RapidHashSet<(String, String, Option<(ParentField, String)>)>;

pub(super) async fn verify_create_gate_preflight(
    staged: &Arc<EmbeddedNode>,
    household_id: &str,
    resource_doc_map: &RapidHashMap<(String, String), String>,
    admitted_cache: &mut CreateGateAdmittedCache,
    entry: &ResolvedDoc,
    fields: &Map<String, Value>,
    resource_name: &str,
) -> Result<()> {
    let Some(spec) = gated_resource_spec(resource_name) else {
        return Ok(());
    };
    let parent_link = edges_for_collection(entry.doc.collection)
        .find(|e| e.acp_parent)
        .and_then(|e| {
            let old_parent = fields.get(e.field)?.as_str()?;
            let field = parent_field_from_wire(e.field)?;
            Some((field, old_parent))
        });
    let cache_key = (
        entry.owner_did.as_str().to_owned(),
        resource_name.to_owned(),
        parent_link.map(|(field, parent)| (field, parent.to_owned())),
    );
    if admitted_cache.contains(&cache_key) {
        return Ok(());
    }
    let verdict = check_migrated_create(
        staged.document_acp().as_ref(),
        household_id,
        resource_doc_map,
        &entry.owner_did,
        &spec.resource,
        parent_link,
    )
    .await
    .map_err(|error| StoreMigrationError::Replay(error.to_string()))?;
    if !verdict.admitted() {
        return Err(StoreMigrationError::Replay(format!(
            "create-gate preflight refused {} {} as {}: {verdict:?}",
            entry.doc.collection_name, entry.doc.old_doc_id, entry.owner_did
        )));
    }
    admitted_cache.insert(cache_key);
    Ok(())
}

fn parent_field_from_wire(wire: &str) -> Option<ParentField> {
    match wire {
        "_nodeID" => Some(ParentField::NodeId),
        "_owning_tenantID" => Some(ParentField::OwningTenantId),
        "_agentID" => Some(ParentField::AgentId),
        "_filed_underID" => Some(ParentField::FiledUnderId),
        "_requestID" => Some(ParentField::RequestId),
        "_controlID" => Some(ParentField::ControlId),
        "_workspaceID" => Some(ParentField::WorkspaceId),
        "_questionID" => Some(ParentField::QuestionId),
        _ => None,
    }
}

pub(super) async fn replay_tool_file_content(
    ctx: &Phase1Context<'_>,
    entry: &ResolvedDoc,
    mut base_input: Map<String, Value>,
    remap: &mut RemapTable,
) -> Result<(String, Option<String>, Option<String>)> {
    let versions = ctx
        .tool_file_versions
        .get(&entry.doc.old_doc_id)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if versions.is_empty() {
        return create_document_as(
            ctx.staged,
            ctx.provider,
            ctx.write_cap,
            ctx.nac_owner,
            &entry.owner_did,
            entry.actor_class,
            ctx.derived_agents,
            "ToolFileContent",
            base_input,
            true,
        )
        .await;
    }
    let expected_text = base_input
        .remove("text")
        .and_then(|v| v.as_str().map(str::to_owned));
    let expected_blob = base_input
        .remove("blob")
        .and_then(|v| v.as_str().map(str::to_owned));
    let (v0_text, v0_blob) = ctx.spill.read_tool_file_version(versions[0].spill)?;
    if let Some(t) = v0_text {
        base_input.insert("text".to_owned(), Value::String(t));
    }
    if let Some(b) = v0_blob {
        base_input.insert("blob".to_owned(), Value::String(b));
    }
    let (new_id, mut last_cid, _) = create_document_as(
        ctx.staged,
        ctx.provider,
        ctx.write_cap,
        ctx.nac_owner,
        &entry.owner_did,
        entry.actor_class,
        ctx.derived_agents,
        "ToolFileContent",
        base_input,
        true,
    )
    .await?;
    if let Some(cid) = &last_cid {
        remap
            .tool_file_cids
            .insert(versions[0].old_cid.clone(), cid.clone());
    }
    for ver in &versions[1..] {
        let (v_text, v_blob) = ctx.spill.read_tool_file_version(ver.spill)?;
        let mut patch = Map::new();
        if let Some(t) = v_text {
            patch.insert("text".to_owned(), Value::String(t));
        }
        if let Some(b) = v_blob {
            patch.insert("blob".to_owned(), Value::String(b));
        }
        if patch.is_empty() {
            if let Some(cid) = &last_cid {
                remap
                    .tool_file_cids
                    .insert(ver.old_cid.clone(), cid.clone());
            }
            continue;
        }
        let cid = update_tool_file_version(
            ctx.staged,
            ctx.provider,
            ctx.write_cap,
            ctx.nac_owner,
            &entry.owner_did,
            entry.actor_class,
            ctx.derived_agents,
            &new_id,
            patch,
        )
        .await?;
        remap
            .tool_file_cids
            .insert(ver.old_cid.clone(), cid.clone());
        last_cid = Some(cid);
    }
    verify_tool_file_current_content(
        ctx.staged,
        &entry.owner_did,
        &new_id,
        expected_text.as_deref(),
        expected_blob.as_deref(),
    )
    .await?;
    Ok((new_id, last_cid, None))
}

async fn verify_tool_file_current_content(
    staged: &Arc<EmbeddedNode>,
    owner_did: &identity::Did,
    new_doc_id: &str,
    expected_text: Option<&str>,
    expected_blob: Option<&str>,
) -> Result<()> {
    let query = format!(
        r#"{{ ToolFileContent(docID: ["{}"]) {{ _docID text blob }} }}"#,
        escape_graphql_string(new_doc_id)
    );
    let resp = ConfigAccess::transact_local_readonly(
        staged,
        Some(owner_did.clone()),
        "store_migration.verify_tool_file",
        |txn| {
            let query = query.clone();
            Box::pin(async move {
                let mut resp = txn.execute(&query).await?;
                txn.retain_rows_owned_by_actor(&mut resp, "ToolFileContent")
                    .await?;
                Ok::<_, crate::config_client::ConfigClientError>(resp)
            })
        },
    )
    .await
    .map_err(|error| StoreMigrationError::Replay(error.to_string()))?;
    let rows = gents_protocol::graphql::graphql_rows_from_response(&resp, "ToolFileContent");
    if rows.len() != 1 {
        return Err(StoreMigrationError::Replay(format!(
            "ToolFileContent readback for {new_doc_id} returned {} rows (expected 1)",
            rows.len()
        )));
    }
    let actual_text = rows[0].get("text").and_then(Value::as_str);
    let actual_blob = rows[0].get("blob").and_then(Value::as_str);
    if actual_text != expected_text || actual_blob != expected_blob {
        return Err(StoreMigrationError::Replay(format!(
            "ToolFileContent {new_doc_id} replayed head diverged from exported current content"
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn update_tool_file_version(
    staged: &Arc<EmbeddedNode>,
    provider: AcpProvider,
    write_cap: Option<StagedMigrationWriteCap>,
    nac_owner: &identity::Did,
    owner_did: &identity::Did,
    actor_class: ActorClass,
    derived_agents: &RapidHashMap<String, DerivedAgentEntry>,
    doc_id: &str,
    patch: Map<String, Value>,
) -> Result<String> {
    let mutation = "mutation($docID: [ID!], $input: ToolFileContentMutationInputArg!) { update_ToolFileContent(docID: $docID, input: $input) { _docID _version { cid height fieldName } } }";
    let variables = json!({ "docID": [doc_id], "input": Value::Object(patch) });
    let response = execute_mutation_as(
        staged,
        provider,
        write_cap,
        nac_owner,
        owner_did,
        actor_class,
        derived_agents,
        "ToolFileContent",
        mutation,
        &variables,
    )
    .await?;
    let rows = mutation_documents(&response, "update_ToolFileContent")
        .map_err(|e| StoreMigrationError::Replay(e.to_string()))?
        .ok_or_else(|| {
            StoreMigrationError::Replay("ToolFileContent update returned no rows".to_owned())
        })?;
    if rows.len() != 1 {
        return Err(StoreMigrationError::Replay(format!(
            "ToolFileContent update returned {} rows (expected 1)",
            rows.len()
        )));
    }
    let commit = document_composite_version(&rows[0], "ToolFileContent")
        .map_err(|e| StoreMigrationError::Replay(e.to_string()))?
        .ok_or_else(|| {
            StoreMigrationError::Replay("ToolFileContent update returned no commit CID".to_owned())
        })?;
    Ok(commit.cid)
}

pub(super) async fn insert_extracted_attachments(
    ctx: &Phase1Context<'_>,
    attachments: &[ExtractedAttachment],
    existing: &RapidHashSet<(String, String)>,
    remap: &RemapTable,
) -> Result<usize> {
    let mut inserted = 0usize;
    let mut batch_owner: Option<(identity::Did, ActorClass)> = None;
    let mut batch_inputs: Vec<Map<String, Value>> = Vec::new();
    let mut batch_bytes = 0usize;

    for attachment in attachments {
        if existing.contains(&(attachment.session_old_id.clone(), attachment.digest.clone())) {
            continue;
        }
        let session_new_id = remap
            .lookup_typed(
                &attachment.session_old_id,
                Collection::AgentSession,
                "Attachment",
                "_filed_underID",
            )
            .map_err(|_| StoreMigrationError::AttachmentExtraction {
                session_id: attachment.session_old_id.clone(),
                reason: "referenced AgentSession not present in remap table".to_owned(),
            })?;
        let owner = identity::Did::new(&attachment.owner_did)
            .map_err(|error| StoreMigrationError::Replay(error.to_string()))?;
        let actor_class = classify_actor_class(
            &owner,
            ctx.nac_owner,
            ctx.node_identity.did(),
            ctx.derived_agents,
        );
        let mut input = Map::new();
        input.insert(
            "_filed_underID".to_owned(),
            Value::String(session_new_id.to_owned()),
        );
        input.insert(
            "session_doc_id".to_owned(),
            Value::String(session_new_id.to_owned()),
        );
        input.insert(
            "digest".to_owned(),
            Value::String(attachment.digest.clone()),
        );
        input.insert(
            "size".to_owned(),
            Value::Number(serde_json::Number::from(attachment.size)),
        );
        input.insert("data".to_owned(), Value::String(attachment.data.clone()));
        let entry_bytes = json_map_byte_len(&input);

        let must_flush = !batch_inputs.is_empty()
            && (batch_owner.as_ref() != Some(&(owner.clone(), actor_class))
                || batch_inputs.len() >= PHASE1_CREATE_BATCH_MAX_DOCS
                || batch_bytes.saturating_add(entry_bytes) > PHASE1_CREATE_BATCH_MAX_BYTES);
        if must_flush {
            if let Some((cur_owner, cur_class)) = batch_owner.take() {
                let flushed = std::mem::take(&mut batch_inputs);
                let count = flushed.len();
                create_documents_batch_as(
                    ctx.staged,
                    ctx.provider,
                    ctx.write_cap,
                    ctx.nac_owner,
                    &cur_owner,
                    cur_class,
                    ctx.derived_agents,
                    "Attachment",
                    flushed,
                    false,
                )
                .await?;
                inserted += count;
                batch_bytes = 0;
            }
        }
        if batch_owner.is_none() {
            batch_owner = Some((owner, actor_class));
        }
        batch_bytes = batch_bytes.saturating_add(entry_bytes);
        batch_inputs.push(input);
    }

    if let Some((cur_owner, cur_class)) = batch_owner.take() {
        if !batch_inputs.is_empty() {
            let count = batch_inputs.len();
            create_documents_batch_as(
                ctx.staged,
                ctx.provider,
                ctx.write_cap,
                ctx.nac_owner,
                &cur_owner,
                cur_class,
                ctx.derived_agents,
                "Attachment",
                batch_inputs,
                false,
            )
            .await?;
            inserted += count;
        }
    }
    Ok(inserted)
}
