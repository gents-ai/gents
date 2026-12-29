use std::collections::BTreeMap;
use std::sync::Arc;

use defra_node::Node as EmbeddedNode;
use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};
use rapidhash::{HashMapExt, RapidHashMap, RapidHashSet};
use schema::CollectionVersion;
use serde_json::{json, Map, Value};

use super::acp_replay::re_register_relationships_phase1;
use super::phase1_aux::{
    insert_extracted_attachments, replay_custom_collections, replay_tool_file_content,
    verify_create_gate_preflight,
};
use super::remap::{RemapTable, RemappedDoc};
use super::rewrite::prepare_phase1_input;
use super::signatures::{handle_request_admission_signature, resign_retry_budget};
use super::{
    DerivedAgentEntry, PendingAcpRelationship, Phase2Backfill, ResolvedCustomCollection,
    ResolvedDoc,
};
use crate::config_client::ConfigAccess;
use crate::graphql::{document_composite_version, escape_graphql_string, mutation_documents};
use crate::identity::NodeIdentity;
use crate::local::store_migration::attachments::ExtractedAttachment;
use crate::local::store_migration::catalog::{collection_tier, Collection};
use crate::local::store_migration::deployment::{ActorClass, CustodyVerdict};
use crate::local::store_migration::export::ToolFileVersion;
use crate::local::store_migration::{Result, StoreMigrationError};

pub(super) struct Phase1Context<'a> {
    pub(super) staged: &'a Arc<EmbeddedNode>,
    pub(super) nac_owner: &'a identity::Did,
    pub(super) node_identity: &'a dyn NodeIdentity,
    pub(super) source_policy_ids: &'a BTreeMap<String, String>,
    pub(super) derived_agents: &'a RapidHashMap<String, DerivedAgentEntry>,
    pub(super) target_schemas: &'a mut RapidHashMap<String, CollectionVersion>,
    pub(super) target_ids: &'a HomePolicyIds,
    pub(super) tool_file_versions: &'a RapidHashMap<String, Vec<ToolFileVersion>>,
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

    replay_custom_collections(ctx, custom_collections, &mut remap, &mut pending_acp).await?;

    let existing_attachments: RapidHashSet<(String, String)> = ordered_docs
        .iter()
        .filter(|e| e.doc.collection == Collection::Attachment)
        .filter_map(|e| {
            let sid = e
                .doc
                .fields
                .get("_filed_underID")
                .or_else(|| e.doc.fields.get("session_doc_id"))
                .and_then(Value::as_str)?;
            let digest = e.doc.fields.get("digest").and_then(Value::as_str)?;
            Some((sid.to_owned(), digest.to_owned()))
        })
        .collect();

    let mut attachments_inserted = false;
    let mut inserted_attachments = 0usize;
    let household_id = ctx.target_ids.id(BuiltInPolicy::Household);

    for entry in ordered_docs {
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

        if let Some(policy) = cv.policy.as_ref().filter(|p| p.id == household_id) {
            verify_create_gate_preflight(
                ctx.staged,
                household_id,
                &resource_doc_map,
                entry,
                &policy.resource_name,
            )
            .await?;
        }

        let mut prepared = prepare_phase1_input(entry, &cv, &remap)?;
        if entry.doc.collection == Collection::AgentRequestRetryBudget {
            resign_retry_budget(
                &mut prepared.create_input,
                &entry.doc.fields,
                ctx.node_identity,
            )
            .await?;
        } else if entry.doc.collection == Collection::AgentRequest {
            handle_request_admission_signature(
                &mut prepared.create_input,
                &entry.doc.fields,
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
            if let Some(src_col) = entry
                .doc
                .fields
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
            &entry.owner_did,
            &cv,
            &new_doc_id,
            &entry.doc.relationships,
            &remap,
            &mut pending_acp,
        )
        .await?;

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

pub(super) async fn execute_mutation_as(
    staged: &Arc<EmbeddedNode>,
    owner_did: &identity::Did,
    actor_class: ActorClass,
    derived_agents: &RapidHashMap<String, DerivedAgentEntry>,
    collection_name: &str,
    mutation: &str,
    variables: &Value,
) -> Result<Value> {
    match actor_class {
        ActorClass::ManagedAgent => {
            let entry = derived_agents.get(owner_did.as_str()).ok_or_else(|| {
                StoreMigrationError::OwnerCustodyRefused {
                    doc_id: collection_name.to_owned(),
                    verdict: CustodyVerdict::RefuseAgentDerivationMismatch,
                }
            })?;
            let access = ConfigAccess::local_with_agent_signer(
                Arc::clone(staged),
                owner_did.clone(),
                entry.signer.clone(),
            )
            .map_err(|error| StoreMigrationError::Replay(error.to_string()))?;
            access
                .transact_write::<_, crate::config_client::ConfigClientError, _>(
                    "store_migration.agent",
                    |txn| {
                        let mutation = mutation.to_owned();
                        let variables = variables.clone();
                        Box::pin(
                            async move { txn.execute_with_variables(&mutation, &variables).await },
                        )
                    },
                )
                .await
                .map_err(|error| StoreMigrationError::Replay(error.to_string()))
        }
        ActorClass::User => ConfigAccess::execute_staged_migration_write_as_nac_owner(
            staged,
            owner_did,
            mutation,
            variables,
            "store_migration.user",
        )
        .await
        .map_err(|error| StoreMigrationError::Replay(error.to_string())),
        ActorClass::Node => {
            ConfigAccess::transact_local_write::<_, crate::config_client::ConfigClientError, _>(
                staged,
                Some(owner_did.clone()),
                "store_migration.node",
                |txn| {
                    let mutation = mutation.to_owned();
                    let variables = variables.clone();
                    Box::pin(async move { txn.execute_with_variables(&mutation, &variables).await })
                },
            )
            .await
            .map_err(|error| StoreMigrationError::Replay(error.to_string()))
        }
        ActorClass::ExternalActor => Err(StoreMigrationError::OwnerCustodyRefused {
            doc_id: collection_name.to_owned(),
            verdict: CustodyVerdict::RefuseExternalOwnerUnreachable,
        }),
    }
}

pub(super) async fn create_document_as(
    staged: &Arc<EmbeddedNode>,
    owner_did: &identity::Did,
    actor_class: ActorClass,
    derived_agents: &RapidHashMap<String, DerivedAgentEntry>,
    collection_name: &str,
    input: Map<String, Value>,
    select_version: bool,
) -> Result<(String, Option<String>, Option<String>)> {
    let ver_sel = if select_version {
        " _version { cid height fieldName }"
    } else {
        ""
    };
    let mutation = format!(
        "mutation($input: {collection_name}MutationInputArg!) {{ create_{collection_name}(input: $input) {{ _docID{ver_sel} }} }}"
    );
    let variables = json!({ "input": Value::Object(input) });
    let response = execute_mutation_as(
        staged,
        owner_did,
        actor_class,
        derived_agents,
        collection_name,
        &mutation,
        &variables,
    )
    .await?;
    let doc_id = crate::graphql::created_doc_id(&response, collection_name)
        .map_err(|error| StoreMigrationError::Replay(error.to_string()))?;
    if !select_version {
        return Ok((doc_id, None, None));
    }
    let rows = mutation_documents(&response, &format!("create_{collection_name}"))
        .map_err(|error| StoreMigrationError::Replay(error.to_string()))?
        .unwrap_or_default();
    let composite = rows
        .first()
        .and_then(|row| {
            document_composite_version(row, collection_name)
                .ok()
                .flatten()
        })
        .map(|c| c.cid);
    Ok((doc_id, composite, None))
}

async fn query_field_commit_cid(
    staged: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    doc_id: &str,
    field_name: &str,
) -> Result<Option<String>> {
    let query = format!(
        r#"query {{ _commits(docID: "{}") {{ cid height fieldName }} }}"#,
        escape_graphql_string(doc_id)
    );
    let response = ConfigAccess::read_local_as_nac_owner(
        staged,
        nac_owner,
        &query,
        "store_migration.field_commit",
    )
    .await
    .map_err(|error| StoreMigrationError::Replay(error.to_string()))?;
    Ok(response
        .pointer("/data/_commits")
        .and_then(Value::as_array)
        .and_then(|rows| {
            rows.iter()
                .find(|v| v.get("fieldName").and_then(Value::as_str) == Some(field_name))
                .and_then(|v| v.get("cid").and_then(Value::as_str))
                .map(str::to_owned)
        }))
}
