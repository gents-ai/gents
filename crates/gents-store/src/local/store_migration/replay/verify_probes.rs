use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use defra_core::RequestContext;
use defra_node::Node as EmbeddedNode;
use gents_protocol::schemas::HomePolicyIds;
use rapidhash::{RapidHashMap, RapidHashSet};
use schema::CollectionVersion;
use serde_json::Value;

use super::remap::RemapTable;
use super::{ResolvedCustomCollection, ResolvedDoc};
use crate::config_client::ConfigAccess;
use crate::local::backend_protection::{require_runtime_may_start, validate_policy_binding};
use crate::local::store_migration::catalog::Collection;
use crate::local::store_migration::verify::VerifyChecks;
use crate::local::store_migration::Result;
use crate::node_scope::ContextCalls as _;

pub(super) struct VerificationInput<'a> {
    pub(super) staged: &'a Arc<EmbeddedNode>,
    pub(super) nac_owner: &'a identity::Did,
    pub(super) node_did: &'a str,
    pub(super) ordered_docs: &'a [ResolvedDoc],
    pub(super) custom_collections: &'a [ResolvedCustomCollection],
    pub(super) expected_counts: &'a BTreeMap<String, usize>,
    pub(super) remap: &'a RemapTable,
    pub(super) target_schemas: &'a RapidHashMap<String, CollectionVersion>,
    pub(super) target_ids: &'a HomePolicyIds,
}

pub(super) async fn run_pre_seal_verification(
    input: &VerificationInput<'_>,
) -> Result<VerifyChecks> {
    let policy_ok = validate_policy_binding(input.staged, input.target_ids)
        .await
        .is_ok();
    let schema_ok =
        crate::schema::catalog::validate_existing_schema(input.staged, input.target_ids)
            .await
            .is_ok();
    let counts_ok = verify_doc_counts(input.staged, input.nac_owner, input.expected_counts).await;
    let rels_ok = verify_acp_relationship_parity(input).await;
    let read_ok = verify_acp_read_probe(input.staged, input.nac_owner, input.expected_counts).await;
    let identity_ok = verify_identity_parity(
        input.staged,
        input.nac_owner,
        input.node_did,
        input.ordered_docs,
    )
    .await;
    let write_ok = verify_nac_write_posture(input.staged, input.nac_owner, input.node_did).await;
    tracing::info!(
        policy_ok,
        schema_ok,
        counts_ok,
        rels_ok,
        read_ok,
        identity_ok,
        write_ok,
        "completed pre-seal verification gates"
    );
    Ok(VerifyChecks {
        doc_count_parity: counts_ok,
        identity_did_parity: identity_ok,
        acp_read_probe: read_ok && rels_ok,
        acp_write_probe: write_ok,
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
        .filter_map(|entry| entry.doc.meta.get("agent_did").map(str::to_owned))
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
    let probe = if expected_counts.get("Node").copied().unwrap_or(0) > 0 {
        Some(("Node", expected_counts["Node"]))
    } else if expected_counts.get("Agent").copied().unwrap_or(0) > 0 {
        Some(("Agent", expected_counts["Agent"]))
    } else {
        expected_counts
            .iter()
            .find(|(_, &c)| c > 0)
            .map(|(k, &c)| (k.as_str(), c))
    };
    let result = match probe {
        None => true,
        Some((col, expected)) => {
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
            let owner_rows = ConfigAccess::read_local_as_nac_owner(
                staged,
                nac_owner,
                &query,
                "store_migration.verify_owner",
            )
            .await
            .map(|val| gents_protocol::graphql::graphql_rows_from_response(&val, col).len())
            .unwrap_or(usize::MAX);
            outsider_rows == 0 && owner_rows == expected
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

async fn verify_acp_relationship_parity(input: &VerificationInput<'_>) -> bool {
    let acp = input.staged.document_acp();
    for entry in input.ordered_docs {
        let Some(cv) = input.target_schemas.get(entry.doc.collection.sdl_name()) else {
            return false;
        };
        let Some(policy) = cv.policy.as_ref() else {
            continue;
        };
        let Some(mapped) = input.remap.docs.get(&entry.doc.old_doc_id) else {
            return false;
        };
        if !check_doc_rels_present(
            acp.as_ref(),
            &entry.owner_did,
            &policy.id,
            &policy.resource_name,
            &mapped.new_doc_id,
            &entry.doc.relationships,
            input.remap,
        )
        .await
        {
            return false;
        }
    }
    for col in input.custom_collections {
        let Some(cv) = input.target_schemas.get(&col.schema.name) else {
            return false;
        };
        let Some(policy) = cv.policy.as_ref() else {
            continue;
        };
        for doc in &col.docs {
            let Some((_, new_id)) = input.remap.custom_docs.get(&doc.doc.old_doc_id) else {
                return false;
            };
            if !check_doc_rels_present(
                acp.as_ref(),
                &doc.owner_did,
                &policy.id,
                &policy.resource_name,
                new_id,
                &doc.doc.relationships,
                input.remap,
            )
            .await
            {
                return false;
            }
        }
    }
    true
}

async fn check_doc_rels_present(
    acp: &dyn acp::DocumentACP,
    owner: &identity::Did,
    policy_id: &str,
    resource: &str,
    new_doc_id: &str,
    source_rels: &[acp::DocumentRelationship],
    remap: &RemapTable,
) -> bool {
    let expected: BTreeSet<(String, String)> = source_rels
        .iter()
        .filter(|r| r.relation != "owner")
        .map(|r| (r.relation.clone(), remap_subject_str(&r.subject, remap)))
        .collect();
    if expected.is_empty() {
        return true;
    }
    let Ok(actual) = acp
        .list_relationships(owner, policy_id, resource, new_doc_id)
        .await
    else {
        return false;
    };
    let observed: BTreeSet<(String, String)> = actual
        .into_iter()
        .filter(|r| r.relation != "owner")
        .map(|r| (r.relation, r.subject))
        .collect();
    expected.is_subset(&observed)
}

fn remap_subject_str(raw: &str, remap: &RemapTable) -> String {
    if raw == "*" || raw.starts_with("did:") {
        return raw.to_owned();
    }
    let Some((res, rest)) = raw.split_once(':') else {
        return raw.to_owned();
    };
    if rest == "*" {
        return raw.to_owned();
    }
    let (old_id, rel) = match rest.split_once('#') {
        Some((id, r)) => (id, r),
        None => (rest, ""),
    };
    let new_id = remap.lookup_any(old_id).unwrap_or(old_id);
    acp::Subject::entity_set(res, new_id, rel).to_string()
}

async fn verify_nac_write_posture(
    staged: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    node_did: &str,
) -> bool {
    if require_runtime_may_start(staged).await.is_err() {
        return false;
    }
    let nac = Arc::clone(staged.nac_manager());
    let Ok(node_identity_did) = identity::Did::new(node_did) else {
        return false;
    };
    if nac.owner().await.as_ref() != Some(nac_owner) {
        return false;
    }
    for perm in crate::identity::node_runtime_permissions() {
        if !nac
            .check_permission(&node_identity_did, perm)
            .await
            .unwrap_or(false)
        {
            return false;
        }
    }
    true
}
