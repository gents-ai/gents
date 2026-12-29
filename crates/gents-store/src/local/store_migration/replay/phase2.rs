use std::collections::BTreeMap;
use std::sync::Arc;

use defra_core::RequestContext;
use defra_node::Node as EmbeddedNode;
use gents_protocol::schemas::HomePolicyIds;
use rapidhash::{RapidHashMap, RapidHashSet};
use serde_json::{json, Map, Value};

use super::rewrite::remap_json_str_keys;
use super::{DerivedAgentEntry, Phase2Backfill, ResolvedDoc};
use crate::config_client::ConfigAccess;
use crate::local::backend_protection::validate_policy_binding;
use crate::local::store_migration::catalog::Collection;
use crate::local::store_migration::deployment::{ActorClass, CustodyVerdict};
use crate::local::store_migration::verify::VerifyChecks;
use crate::local::store_migration::{Result, StoreMigrationError};
use crate::node_scope::ContextCalls as _;

pub(super) async fn execute_phase2_backfill(
    staged: &Arc<EmbeddedNode>,
    items: Vec<Phase2Backfill>,
    remap: &RapidHashMap<String, String>,
    derived_agents: &RapidHashMap<String, DerivedAgentEntry>,
) -> Result<usize> {
    let mut applied = 0usize;
    for item in items {
        let mut update_input = Map::new();
        for (field, raw_val) in item.deferred_fields {
            let mut val = raw_val;
            if let Some(old_id) = val.as_str() {
                if let Some(new_id) = remap.get(old_id) {
                    val = Value::String(new_id.clone());
                }
            }
            update_input.insert(field, val);
        }
        if let Some(mut term_val) = item.deferred_terminal_output {
            remap_json_str_keys(&mut term_val, &["message_doc_id"], remap);
            update_input.insert("terminal_output".to_owned(), term_val);
        }
        if update_input.is_empty() {
            continue;
        }
        let collection_name = item.collection_name;
        let mutation = format!(
            "mutation($docID: [ID!], $input: {collection_name}MutationInputArg!) {{ update_{collection_name}(docID: $docID, input: $input) {{ _docID }} }}"
        );
        let variables = json!({
            "docID": [item.new_doc_id],
            "input": Value::Object(update_input),
        });
        match item.actor_class {
            ActorClass::ManagedAgent => {
                let entry = derived_agents.get(item.owner_did.as_str()).ok_or_else(|| {
                    StoreMigrationError::OwnerCustodyRefused {
                        doc_id: item.new_doc_id.clone(),
                        verdict: CustodyVerdict::RefuseAgentDerivationMismatch,
                    }
                })?;
                let access = ConfigAccess::local_with_agent_signer(
                    Arc::clone(staged),
                    item.owner_did.clone(),
                    entry.signer.clone(),
                )
                .map_err(|error| StoreMigrationError::Replay(error.to_string()))?;
                access
                    .transact_write("store_migration.phase2_agent", |txn| {
                        let mutation = mutation.clone();
                        let variables = variables.clone();
                        Box::pin(
                            async move { txn.execute_with_variables(&mutation, &variables).await },
                        )
                    })
                    .await
                    .map_err(|error| {
                        StoreMigrationError::Replay(format!("phase2 {collection_name}: {error}"))
                    })?;
            }
            ActorClass::User => {
                ConfigAccess::execute_staged_migration_write_as_nac_owner(
                    staged,
                    &item.owner_did,
                    &mutation,
                    &variables,
                    "store_migration.phase2_user",
                )
                .await
                .map_err(|error| {
                    StoreMigrationError::Replay(format!("phase2 {collection_name}: {error}"))
                })?;
            }
            ActorClass::Node => {
                ConfigAccess::transact_local_write(
                    staged,
                    Some(item.owner_did.clone()),
                    "store_migration.phase2_node",
                    |txn| {
                        let mutation = mutation.clone();
                        let variables = variables.clone();
                        Box::pin(
                            async move { txn.execute_with_variables(&mutation, &variables).await },
                        )
                    },
                )
                .await
                .map_err(|error| {
                    StoreMigrationError::Replay(format!("phase2 {collection_name}: {error}"))
                })?;
            }
            ActorClass::ExternalActor => {
                return Err(StoreMigrationError::OwnerCustodyRefused {
                    doc_id: item.new_doc_id,
                    verdict: CustodyVerdict::RefuseExternalOwnerUnreachable,
                });
            }
        }
        applied += 1;
    }
    Ok(applied)
}

pub(super) async fn run_pre_seal_verification(
    staged: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    node_did: &str,
    ordered_docs: &[ResolvedDoc],
    expected_counts: &BTreeMap<String, usize>,
    target_ids: &HomePolicyIds,
) -> Result<VerifyChecks> {
    let policy_ok = validate_policy_binding(staged, target_ids).await.is_ok();
    let schema_ok = crate::schema::catalog::validate_existing_schema(staged, target_ids)
        .await
        .is_ok();
    Ok(VerifyChecks {
        doc_count_parity: verify_doc_counts(staged, nac_owner, expected_counts).await,
        identity_did_parity: verify_identity_parity(staged, nac_owner, node_did, ordered_docs)
            .await,
        acp_read_probe: verify_acp_read_probe(staged, nac_owner, expected_counts).await,
        acp_write_probe: verify_nac_write_posture(staged, nac_owner, node_did).await,
        schema_compatible: policy_ok && schema_ok,
        ..VerifyChecks::default()
    })
}

async fn verify_doc_counts(
    staged: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    expected_counts: &BTreeMap<String, usize>,
) -> bool {
    for (collection_name, &expected) in expected_counts {
        let query = format!("{{ {collection_name} {{ _docID }} }}");
        let Ok(val) = ConfigAccess::read_local_as_nac_owner(
            staged,
            nac_owner,
            &query,
            "store_migration.verify_count",
        )
        .await
        else {
            return false;
        };
        let actual =
            gents_protocol::graphql::graphql_rows_from_response(&val, collection_name).len();
        if actual != expected {
            return false;
        }
    }
    true
}

async fn verify_identity_parity(
    staged: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    node_did: &str,
    ordered_docs: &[ResolvedDoc],
) -> bool {
    let expected_agents: RapidHashSet<String> = ordered_docs
        .iter()
        .filter(|entry| entry.doc.collection == Collection::Agent)
        .filter_map(|entry| {
            entry
                .doc
                .fields
                .get("agent_did")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    let observed_agents = ConfigAccess::read_local_as_nac_owner(
        staged,
        nac_owner,
        "{ Agent { agent_did } }",
        "store_migration.verify_agents",
    )
    .await
    .map(|val| {
        gents_protocol::graphql::graphql_rows_from_response(&val, "Agent")
            .iter()
            .filter_map(|row| {
                row.get("agent_did")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .collect::<RapidHashSet<_>>()
    })
    .unwrap_or_default();
    staged.nac_manager().owner().await.as_ref() == Some(nac_owner)
        && staged.node_identity_did() == Some(node_did)
        && observed_agents == expected_agents
}

async fn verify_acp_read_probe(
    staged: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    expected_counts: &BTreeMap<String, usize>,
) -> bool {
    let outsider_seed = rand::random::<[u8; 32]>();
    let Some(outsider_did) = crypto::ed25519_key_from_seed(&outsider_seed)
        .ok()
        .and_then(|kp| identity::RawIdentity::from_bytes(crypto::KeyType::Ed25519, &kp).ok())
        .and_then(|raw| identity::Identity::did(&raw).ok())
    else {
        return false;
    };
    let owner_ctx = RequestContext::default().with_identity(Some(nac_owner.to_string()));
    let _ = staged
        .add_nac_actor_relationship_as(
            &owner_ctx,
            acp::nac::NodePermission::CollectionGet.as_str(),
            outsider_did.as_str(),
        )
        .await;
    let _ = staged
        .add_nac_actor_relationship_as(
            &owner_ctx,
            acp::nac::NodePermission::DocumentRead.as_str(),
            outsider_did.as_str(),
        )
        .await;
    let probe_collection = if expected_counts.contains_key("Node") {
        Some("Node")
    } else if expected_counts.contains_key("Agent") {
        Some("Agent")
    } else {
        expected_counts.keys().next().map(String::as_str)
    };
    let result = match probe_collection {
        None => true,
        Some(col) => {
            let query = format!("{{ {col} {{ _docID }} }}");
            let outsider_rows = ConfigAccess::transact_local_readonly(
                staged,
                Some(outsider_did.clone()),
                "store_migration.verify_outsider",
                |txn| {
                    let query = query.clone();
                    Box::pin(async move { txn.execute(&query).await })
                },
            )
            .await
            .map(|val| gents_protocol::graphql::graphql_rows_from_response(&val, col).len())
            .unwrap_or(1);
            let owner_ok = ConfigAccess::transact_local_readonly(
                staged,
                Some(nac_owner.clone()),
                "store_migration.verify_owner",
                |txn| {
                    let query = query.clone();
                    Box::pin(async move { txn.execute(&query).await })
                },
            )
            .await
            .is_ok();
            outsider_rows == 0 && owner_ok
        }
    };
    let _ = staged
        .delete_nac_actor_relationship_as(
            &owner_ctx,
            acp::nac::NodePermission::CollectionGet.as_str(),
            outsider_did.as_str(),
        )
        .await;
    let _ = staged
        .delete_nac_actor_relationship_as(
            &owner_ctx,
            acp::nac::NodePermission::DocumentRead.as_str(),
            outsider_did.as_str(),
        )
        .await;
    result
}

async fn verify_nac_write_posture(
    staged: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    node_did: &str,
) -> bool {
    let nac = Arc::clone(staged.nac_manager());
    let Ok(node_identity_did) = identity::Did::new(node_did) else {
        return false;
    };
    let enabled = nac.is_enabled().await;
    let owns = nac.owner().await.as_ref() == Some(nac_owner);
    let node_has_bypass = nac
        .check_permission(&node_identity_did, acp::nac::NodePermission::DacBypass)
        .await
        .unwrap_or(true);
    let mut runtime_perms_ok = true;
    for perm in crate::identity::node_runtime_permissions() {
        if !nac
            .check_permission(&node_identity_did, perm)
            .await
            .unwrap_or(false)
        {
            runtime_perms_ok = false;
            break;
        }
    }
    enabled && owns && !node_has_bypass && runtime_perms_ok
}
