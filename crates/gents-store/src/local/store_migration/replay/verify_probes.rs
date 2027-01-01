use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use defra_core::RequestContext;
use defra_node::Node as EmbeddedNode;
use futures::stream::{self, StreamExt as _};
use gents_protocol::schemas::HomePolicyIds;
use rapidhash::{RapidHashMap, RapidHashSet};
use schema::CollectionVersion;
use serde_json::Value;

use super::remap::RemapTable;
use super::verify_acp::{
    verify_acp_relationship_parity, verify_external_owner_nac_posture,
    verify_projection_acp_bindings,
};
use super::{AcpVerifyEntry, ResolvedCustomCollection};
use crate::config_client::ConfigAccess;
use crate::local::backend_protection::{
    migration_worker_count, require_runtime_may_start, validate_policy_binding,
};
use crate::local::store_migration::verify::VerifyChecks;
use crate::local::store_migration::{Result, StoreMigrationError};
use crate::node_scope::ContextCalls as _;

pub(super) struct VerificationInput<'a> {
    pub(super) staged: &'a Arc<EmbeddedNode>,
    pub(super) from_lineage: u64,
    pub(super) nac_owner: &'a identity::Did,
    pub(super) node_did: &'a str,
    pub(super) acp_verify_entries: &'a Arc<Vec<AcpVerifyEntry>>,
    pub(super) expected_agents: &'a RapidHashSet<String>,
    pub(super) custom_collections: &'a [ResolvedCustomCollection],
    pub(super) expected_counts: &'a BTreeMap<String, usize>,
    pub(super) extra_nac_grants: &'a RapidHashMap<String, Vec<String>>,
    pub(super) external_owners: &'a BTreeSet<String>,
    pub(super) remap: &'a Arc<RemapTable>,
    pub(super) target_schemas: &'a Arc<RapidHashMap<String, CollectionVersion>>,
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
    let bindings_ok = verify_projection_acp_bindings(input.staged, input.nac_owner).await?;
    let counts_ok = verify_doc_counts(input.staged, input.nac_owner, input.expected_counts).await;
    let rels_ok = verify_acp_relationship_parity(input).await;
    let read_ok =
        verify_acp_read_probe(input.staged, input.nac_owner, input.expected_counts).await?;
    let identity_ok = verify_identity_parity(
        input.staged,
        input.nac_owner,
        input.node_did,
        input.expected_agents,
    )
    .await;
    let write_ok = verify_nac_write_posture(input.staged, input.nac_owner, input.node_did).await;
    let ext_nac_ok = verify_external_owner_nac_posture(
        input.staged,
        input.extra_nac_grants,
        input.external_owners,
    )
    .await?;
    tracing::info!(
        policy_ok,
        schema_ok,
        bindings_ok,
        counts_ok,
        rels_ok,
        read_ok,
        identity_ok,
        write_ok,
        ext_nac_ok,
        "completed pre-seal verification gates"
    );
    Ok(VerifyChecks {
        doc_count_parity: counts_ok,
        identity_did_parity: identity_ok,
        acp_read_probe: read_ok && rels_ok,
        acp_write_probe: write_ok && ext_nac_ok,
        schema_compatible: policy_ok && schema_ok && bindings_ok,
        ..VerifyChecks::default()
    })
}

async fn verify_doc_counts(
    staged: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    expected_counts: &BTreeMap<String, usize>,
) -> bool {
    let concurrency = migration_worker_count();
    let entries: Vec<(String, usize)> = expected_counts
        .iter()
        .map(|(name, &expected)| (name.clone(), expected))
        .collect();
    let mut checks = stream::iter(entries)
        .map(|(collection_name, expected)| {
            let staged = Arc::clone(staged);
            let nac_owner = nac_owner.clone();
            nuclei::spawn(async move {
                let query = format!("{{ COUNT({collection_name}: {{}}) }}");
                let Ok(val) = ConfigAccess::read_local_as_nac_owner(
                    &staged,
                    &nac_owner,
                    &query,
                    "store_migration.verify_count",
                )
                .await
                else {
                    return false;
                };
                let actual = val
                    .pointer("/data/COUNT")
                    .and_then(Value::as_u64)
                    .and_then(|count| usize::try_from(count).ok());
                actual == Some(expected)
            })
            .join()
        })
        .buffer_unordered(concurrency);

    while let Some(joined) = checks.next().await {
        if !matches!(joined, Ok(true)) {
            return false;
        }
    }
    true
}

async fn verify_identity_parity(
    staged: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    node_did: &str,
    expected_agents: &RapidHashSet<String>,
) -> bool {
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
        && &observed_agents == expected_agents
}

async fn verify_acp_read_probe(
    staged: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    expected_counts: &BTreeMap<String, usize>,
) -> Result<bool> {
    let outsider_seed = rand::random::<[u8; 32]>();
    let Some(outsider_did) = crypto::ed25519_key_from_seed(&outsider_seed)
        .ok()
        .and_then(|kp| identity::RawIdentity::from_bytes(crypto::KeyType::Ed25519, &kp).ok())
        .and_then(|raw| identity::Identity::did(&raw).ok())
    else {
        return Ok(false);
    };
    let owner_ctx = RequestContext::default().with_identity(Some(nac_owner.to_string()));
    let probe_perms = [
        acp::nac::NodePermission::CollectionGet,
        acp::nac::NodePermission::DocumentRead,
    ];
    let mut granted = Vec::with_capacity(probe_perms.len());
    for perm in probe_perms {
        let existed = staged
            .add_nac_actor_relationship_as(&owner_ctx, perm.as_str(), outsider_did.as_str())
            .await
            .map_err(|error| {
                StoreMigrationError::Replay(format!(
                    "granting temporary ACP probe NAC {perm:?}: {error}"
                ))
            })?;
        if !existed {
            granted.push(perm);
        }
    }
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
    for perm in granted {
        staged
            .delete_nac_actor_relationship_as(&owner_ctx, perm.as_str(), outsider_did.as_str())
            .await
            .map_err(|error| {
                StoreMigrationError::Replay(format!(
                    "revoking temporary ACP probe NAC {perm:?}: {error}"
                ))
            })?;
    }
    Ok(result)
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
