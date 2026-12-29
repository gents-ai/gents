use std::collections::BTreeMap;
use std::sync::Arc;

use defra_node::Node as EmbeddedNode;
use gents_protocol::schemas::HomePolicyIds;
use rapidhash::{HashMapExt, RapidHashMap};
use schema::CollectionVersion;
use serde_json::{json, Map, Value};

use super::rewrite::prepare_phase1_input;
use super::{DerivedAgentEntry, Phase2Backfill, ResolvedDoc};
use crate::config_client::ConfigAccess;
use crate::local::store_migration::attachments::ExtractedAttachment;
use crate::local::store_migration::catalog::collection_tier;
use crate::local::store_migration::deployment::{ActorClass, CustodyVerdict};
use crate::local::store_migration::{Result, StoreMigrationError};

pub(super) async fn execute_phase1_replay(
    staged: &Arc<EmbeddedNode>,
    ordered_docs: &[ResolvedDoc],
    extracted_attachments: &[ExtractedAttachment],
    derived_agents: &RapidHashMap<String, DerivedAgentEntry>,
    target_schemas: &RapidHashMap<String, CollectionVersion>,
    target_ids: &HomePolicyIds,
) -> Result<(
    RapidHashMap<String, String>,
    Vec<Phase2Backfill>,
    BTreeMap<String, usize>,
)> {
    let mut remap: RapidHashMap<String, String> = RapidHashMap::with_capacity(ordered_docs.len());
    let mut phase2_items: Vec<Phase2Backfill> = Vec::new();
    let mut expected_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut attachments_inserted = false;

    for entry in ordered_docs {
        let tier = collection_tier(entry.doc.collection);
        if !attachments_inserted && tier >= 3 {
            insert_extracted_attachments(
                staged,
                extracted_attachments,
                &remap,
                derived_agents,
                &mut expected_counts,
            )
            .await?;
            attachments_inserted = true;
        }

        let target_name = entry.doc.collection.sdl_name();
        let Some(cv) = target_schemas.get(target_name) else {
            return Err(StoreMigrationError::Replay(format!(
                "target schema missing durable collection {target_name}"
            )));
        };

        let (create_input, deferred_fields, deferred_terminal) =
            prepare_phase1_input(entry, cv, &remap);
        let new_doc_id = create_document_as(
            staged,
            &entry.owner_did,
            entry.actor_class,
            derived_agents,
            target_name,
            create_input,
        )
        .await?;

        remap.insert(entry.doc.old_doc_id.clone(), new_doc_id.clone());
        *expected_counts.entry(target_name.to_owned()).or_default() += 1;

        re_register_relationships(staged, entry, cv, &new_doc_id, &remap, target_ids).await?;

        if !deferred_fields.is_empty() || deferred_terminal.is_some() {
            phase2_items.push(Phase2Backfill {
                collection_name: target_name.to_owned(),
                new_doc_id,
                owner_did: entry.owner_did.clone(),
                actor_class: entry.actor_class,
                deferred_fields,
                deferred_terminal_output: deferred_terminal,
            });
        }
    }

    if !attachments_inserted {
        insert_extracted_attachments(
            staged,
            extracted_attachments,
            &remap,
            derived_agents,
            &mut expected_counts,
        )
        .await?;
    }

    Ok((remap, phase2_items, expected_counts))
}

async fn insert_extracted_attachments(
    staged: &Arc<EmbeddedNode>,
    attachments: &[ExtractedAttachment],
    remap: &RapidHashMap<String, String>,
    derived_agents: &RapidHashMap<String, DerivedAgentEntry>,
    expected_counts: &mut BTreeMap<String, usize>,
) -> Result<()> {
    for attachment in attachments {
        let Some(session_new_id) = remap.get(&attachment.session_old_id) else {
            return Err(StoreMigrationError::AttachmentExtraction {
                session_id: attachment.session_old_id.clone(),
                reason: "referenced AgentSession not present in remap table".to_owned(),
            });
        };
        let owner = identity::Did::new(&attachment.owner_did)
            .map_err(|error| StoreMigrationError::Replay(error.to_string()))?;
        let actor_class = if derived_agents.contains_key(owner.as_str()) {
            ActorClass::ManagedAgent
        } else {
            ActorClass::User
        };
        let mut input = Map::new();
        input.insert(
            "_filed_underID".to_owned(),
            Value::String(session_new_id.clone()),
        );
        input.insert(
            "session_doc_id".to_owned(),
            Value::String(session_new_id.clone()),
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
            staged,
            &owner,
            actor_class,
            derived_agents,
            "Attachment",
            input,
        )
        .await?;
        *expected_counts.entry("Attachment".to_owned()).or_default() += 1;
    }
    Ok(())
}

async fn create_document_as(
    staged: &Arc<EmbeddedNode>,
    owner_did: &identity::Did,
    actor_class: ActorClass,
    derived_agents: &RapidHashMap<String, DerivedAgentEntry>,
    collection_name: &str,
    input: Map<String, Value>,
) -> Result<String> {
    let mutation = format!(
        "mutation($input: {collection_name}MutationInputArg!) {{ create_{collection_name}(input: $input) {{ _docID }} }}"
    );
    let variables = json!({ "input": Value::Object(input) });
    let response = match actor_class {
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
                .transact_write("store_migration.create_agent", |txn| {
                    let mutation = mutation.clone();
                    let variables = variables.clone();
                    Box::pin(async move { txn.execute_with_variables(&mutation, &variables).await })
                })
                .await
                .map_err(|error| {
                    StoreMigrationError::Replay(format!("create {collection_name}: {error}"))
                })?
        }
        ActorClass::User => ConfigAccess::execute_staged_migration_write_as_nac_owner(
            staged,
            owner_did,
            &mutation,
            &variables,
            "store_migration.create_user",
        )
        .await
        .map_err(|error| {
            StoreMigrationError::Replay(format!("create {collection_name}: {error}"))
        })?,
        ActorClass::Node => ConfigAccess::transact_local_write(
            staged,
            Some(owner_did.clone()),
            "store_migration.create_node",
            |txn| {
                let mutation = mutation.clone();
                let variables = variables.clone();
                Box::pin(async move { txn.execute_with_variables(&mutation, &variables).await })
            },
        )
        .await
        .map_err(|error| {
            StoreMigrationError::Replay(format!("create {collection_name}: {error}"))
        })?,
        ActorClass::ExternalActor => {
            return Err(StoreMigrationError::OwnerCustodyRefused {
                doc_id: collection_name.to_owned(),
                verdict: CustodyVerdict::RefuseExternalOwnerUnreachable,
            });
        }
    };

    crate::graphql::created_doc_id(&response, collection_name)
        .map_err(|error| StoreMigrationError::Replay(error.to_string()))
}

async fn re_register_relationships(
    staged: &Arc<EmbeddedNode>,
    entry: &ResolvedDoc,
    cv: &CollectionVersion,
    new_doc_id: &str,
    remap: &RapidHashMap<String, String>,
    _target_ids: &HomePolicyIds,
) -> Result<()> {
    let Some(policy) = cv.policy.as_ref() else {
        return Ok(());
    };
    let acp = staged.document_acp();
    for rel in &entry.doc.relationships {
        if rel.relation == "owner" {
            continue;
        }
        let Some(subject) = parse_and_remap_subject(&rel.subject, remap) else {
            continue;
        };
        if let Err(error) = acp
            .add_relationship(
                &entry.owner_did,
                subject,
                &policy.id,
                &policy.resource_name,
                new_doc_id,
                &rel.relation,
                &[],
            )
            .await
        {
            tracing::debug!(
                collection = %cv.name,
                relation = %rel.relation,
                subject = %rel.subject,
                %error,
                "skipping non-applicable legacy relationship during re-registration"
            );
        }
    }
    Ok(())
}

fn parse_and_remap_subject(
    raw: &str,
    remap: &RapidHashMap<String, String>,
) -> Option<acp::Subject> {
    if raw == "*" {
        return Some(acp::Subject::Wildcard);
    }
    if raw.starts_with("did:") {
        return identity::Did::new(raw).ok().map(acp::Subject::Entity);
    }
    let (resource, rest) = raw.split_once(':')?;
    if rest == "*" {
        return Some(acp::Subject::TypedWildcard {
            resource: resource.to_owned(),
        });
    }
    let (old_id, relation) = match rest.split_once('#') {
        Some((id, rel)) => (id, rel),
        None => (rest, ""),
    };
    let new_id = remap.get(old_id).map_or(old_id, String::as_str);
    Some(acp::Subject::entity_set(resource, new_id, relation))
}
