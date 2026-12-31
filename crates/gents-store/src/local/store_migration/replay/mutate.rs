use std::sync::Arc;

use defra_node::Node as EmbeddedNode;
use rapidhash::RapidHashMap;
use serde_json::{json, Map, Value};

use super::stage::StagedMigrationWriteCap;
use super::DerivedAgentEntry;
use crate::config_client::ConfigAccess;
use crate::graphql::{
    commit_holds_field, document_composite_version, escape_graphql_string, mutation_documents,
    FIELD_COMMIT_SELECTION,
};
use crate::local::store_migration::deployment::{ActorClass, CustodyVerdict};
use crate::local::store_migration::{AcpProvider, Result, StoreMigrationError};

#[allow(clippy::too_many_arguments)]
pub(super) async fn execute_mutation_as(
    staged: &Arc<EmbeddedNode>,
    provider: AcpProvider,
    write_cap: Option<StagedMigrationWriteCap>,
    nac_owner: &identity::Did,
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
                    collection: collection_name.to_owned(),
                    doc_id: String::new(),
                    owner_did: owner_did.as_str().to_owned(),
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
        ActorClass::User if provider == AcpProvider::Local => {
            let cap = write_cap.ok_or_else(|| StoreMigrationError::OwnerCustodyRefused {
                collection: collection_name.to_owned(),
                doc_id: String::new(),
                owner_did: owner_did.as_str().to_owned(),
                verdict: CustodyVerdict::RefuseUserCustodyUnavailable,
            })?;
            ConfigAccess::execute_staged_migration_write_as_actor(
                cap,
                staged,
                nac_owner,
                owner_did,
                mutation,
                variables,
                "store_migration.user",
            )
            .await
            .map_err(|error| StoreMigrationError::Replay(error.to_string()))
        }
        ActorClass::User => Err(StoreMigrationError::OwnerCustodyRefused {
            collection: collection_name.to_owned(),
            doc_id: String::new(),
            owner_did: owner_did.as_str().to_owned(),
            verdict: CustodyVerdict::RefuseUserCustodyUnavailable,
        }),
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
        ActorClass::ExternalActor if provider == AcpProvider::Local => {
            let cap = write_cap.ok_or_else(|| StoreMigrationError::OwnerCustodyRefused {
                collection: collection_name.to_owned(),
                doc_id: String::new(),
                owner_did: owner_did.as_str().to_owned(),
                verdict: CustodyVerdict::RefuseExternalOwnerUnreachable,
            })?;
            ConfigAccess::execute_staged_migration_write_as_actor(
                cap,
                staged,
                nac_owner,
                owner_did,
                mutation,
                variables,
                "store_migration.local_owner",
            )
            .await
            .map_err(|error| StoreMigrationError::Replay(error.to_string()))
        }
        ActorClass::ExternalActor => Err(StoreMigrationError::OwnerCustodyRefused {
            collection: collection_name.to_owned(),
            doc_id: String::new(),
            owner_did: owner_did.as_str().to_owned(),
            verdict: CustodyVerdict::RefuseExternalOwnerUnreachable,
        }),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn create_document_as(
    staged: &Arc<EmbeddedNode>,
    provider: AcpProvider,
    write_cap: Option<StagedMigrationWriteCap>,
    nac_owner: &identity::Did,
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

pub(super) async fn query_field_commit_cid(
    staged: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    doc_id: &str,
    field_name: &str,
) -> Result<Option<String>> {
    let query = format!(
        r#"query {{ _commits(docID: "{}") {{ {FIELD_COMMIT_SELECTION} }} }}"#,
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
                .find(|v| commit_holds_field(v, field_name))
                .and_then(|v| v.get("cid").and_then(Value::as_str))
                .map(str::to_owned)
        }))
}
