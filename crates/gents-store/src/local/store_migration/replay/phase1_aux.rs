use std::sync::Arc;

use defra_core::RequestContext;
use defra_node::Node as EmbeddedNode;
use rapidhash::{RapidHashMap, RapidHashSet};
use serde_json::{json, Map, Value};

use super::acp_replay::re_register_relationships_phase1;
use super::ownership::classify_actor_class;
use super::phase1::{create_document_as, execute_mutation_as, Phase1Context};
use super::remap::RemapTable;
use super::{DerivedAgentEntry, PendingAcpRelationship, ResolvedCustomCollection, ResolvedDoc};
use crate::graphql::{document_composite_version, mutation_documents};
use crate::local::store_migration::attachments::ExtractedAttachment;
use crate::local::store_migration::catalog::{
    check_migrated_create, edges_for_collection, gated_resource_spec, Collection, ParentField,
};
use crate::local::store_migration::deployment::ActorClass;
use crate::local::store_migration::export::collection_version_to_sdl;
use crate::local::store_migration::{Result, StoreMigrationError};
use crate::node_scope::ContextCalls as _;

pub(super) async fn replay_custom_collections(
    ctx: &mut Phase1Context<'_>,
    custom_collections: &[ResolvedCustomCollection],
    remap: &mut RemapTable,
    pending_acp: &mut Vec<PendingAcpRelationship>,
) -> Result<()> {
    let owner_ctx = RequestContext::default().with_identity(Some(ctx.nac_owner.to_string()));
    for col in custom_collections {
        let sdl = collection_version_to_sdl(&col.schema, ctx.source_policy_ids, ctx.target_ids)?;
        let created = ctx
            .staged
            .add_collection_as(&owner_ctx, &sdl)
            .await
            .map_err(|error| StoreMigrationError::CustomCollection {
                collection: col.schema.name.clone(),
                reason: error.to_string(),
            })?;
        let cv = created
            .into_iter()
            .find(|c| c.name == col.schema.name)
            .ok_or_else(|| StoreMigrationError::CustomCollection {
                collection: col.schema.name.clone(),
                reason: "staged node did not register custom collection".to_owned(),
            })?;
        ctx.target_schemas.insert(cv.name.clone(), cv.clone());
        for doc in &col.docs {
            let mut input = Map::new();
            for (k, v) in &doc.doc.fields {
                if !v.is_null() {
                    input.insert(k.clone(), v.clone());
                }
            }
            let (new_id, _, _) = create_document_as(
                ctx.staged,
                &doc.owner_did,
                doc.actor_class,
                ctx.derived_agents,
                &cv.name,
                input,
                false,
            )
            .await?;
            remap.custom_docs.insert(
                doc.doc.old_doc_id.clone(),
                (cv.name.clone(), new_id.clone()),
            );
            re_register_relationships_phase1(
                ctx.staged,
                &doc.owner_did,
                &cv,
                &new_id,
                &doc.doc.relationships,
                remap,
                pending_acp,
            )
            .await?;
        }
    }
    Ok(())
}

pub(super) async fn verify_create_gate_preflight(
    staged: &Arc<EmbeddedNode>,
    household_id: &str,
    resource_doc_map: &RapidHashMap<(String, String), String>,
    entry: &ResolvedDoc,
    resource_name: &str,
) -> Result<()> {
    let Some(spec) = gated_resource_spec(resource_name) else {
        return Ok(());
    };
    let parent_link = edges_for_collection(entry.doc.collection)
        .find(|e| e.acp_parent)
        .and_then(|e| {
            let old_parent = entry.doc.fields.get(e.field)?.as_str()?;
            let field = parent_field_from_wire(e.field)?;
            Some((field, old_parent))
        });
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
            &entry.owner_did,
            entry.actor_class,
            ctx.derived_agents,
            "ToolFileContent",
            base_input,
            true,
        )
        .await;
    }
    base_input.remove("text");
    base_input.remove("blob");
    if let Some(t) = &versions[0].text {
        base_input.insert("text".to_owned(), Value::String(t.clone()));
    }
    if let Some(b) = &versions[0].blob {
        base_input.insert("blob".to_owned(), Value::String(b.clone()));
    }
    let (new_id, mut last_cid, _) = create_document_as(
        ctx.staged,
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
        let mut patch = Map::new();
        if let Some(t) = &ver.text {
            patch.insert("text".to_owned(), Value::String(t.clone()));
        }
        if let Some(b) = &ver.blob {
            patch.insert("blob".to_owned(), Value::String(b.clone()));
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
    Ok((new_id, last_cid, None))
}

async fn update_tool_file_version(
    staged: &Arc<EmbeddedNode>,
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

        let _ = create_document_as(
            ctx.staged,
            &owner,
            actor_class,
            ctx.derived_agents,
            "Attachment",
            input,
            false,
        )
        .await?;
        inserted += 1;
    }
    Ok(inserted)
}
