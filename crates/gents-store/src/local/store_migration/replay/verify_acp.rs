use std::collections::BTreeSet;
use std::sync::Arc;

use defra_core::RequestContext;
use defra_node::Node as EmbeddedNode;
use futures::stream::{self, StreamExt as _};
use gents_protocol::schemas::BuiltInPolicy;
use rapidhash::RapidHashMap;
use serde_json::Value;

use super::ownership::TEMP_EXTERNAL_PERMS;
use super::remap::RemapTable;
use super::verify_probes::VerificationInput;
use crate::config_client::ConfigAccess;
use crate::local::backend_protection::migration_worker_count;
use crate::local::store_migration::catalog::{
    subject_policy_type, AcpRelationDisposition, HouseholdRelationIndex,
};
use crate::local::store_migration::{Result, StoreMigrationError};
use crate::node_scope::ContextCalls as _;

const ACP_VERIFY_CHUNK_MAX: usize = 256;

pub(super) async fn verify_acp_relationship_parity(input: &VerificationInput<'_>) -> bool {
    let household_id: Arc<str> = Arc::from(input.target_ids.id(BuiltInPolicy::Household));
    let household_rels = Arc::new(HouseholdRelationIndex::load());
    let concurrency = migration_worker_count();

    if !input.acp_verify_entries.is_empty() {
        let total = input.acp_verify_entries.len();
        let chunk_size = total.div_ceil(concurrency).clamp(1, ACP_VERIFY_CHUNK_MAX);
        let ranges = (0..total)
            .step_by(chunk_size)
            .map(|start| start..(start + chunk_size).min(total));
        let mut checks = stream::iter(ranges)
            .map(|range| {
                let staged = Arc::clone(input.staged);
                let household_id = Arc::clone(&household_id);
                let household_rels = Arc::clone(&household_rels);
                let from_lineage = input.from_lineage;
                let target_schemas = Arc::clone(input.target_schemas);
                let remap = Arc::clone(input.remap);
                let entries = Arc::clone(input.acp_verify_entries);
                nuclei::spawn(async move {
                    let acp = staged.document_acp();
                    for entry in &entries[range] {
                        if !verify_one_durable_acp(
                            acp.as_ref(),
                            &household_id,
                            &household_rels,
                            from_lineage,
                            &target_schemas,
                            &remap,
                            entry,
                        )
                        .await
                        {
                            return false;
                        }
                    }
                    true
                })
                .join()
            })
            .buffer_unordered(concurrency);

        while let Some(joined) = checks.next().await {
            if !matches!(joined, Ok(true)) {
                return false;
            }
        }
    }

    let acp = input.staged.document_acp();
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
                &household_id,
                &household_rels,
                input.from_lineage,
                &doc.owner_did,
                &policy.id,
                &policy.resource_name,
                new_id,
                None,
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

#[allow(clippy::too_many_arguments)]
async fn verify_one_durable_acp(
    acp: &dyn acp::DocumentACP,
    household_id: &str,
    household_rels: &HouseholdRelationIndex,
    from_lineage: u64,
    target_schemas: &RapidHashMap<String, schema::CollectionVersion>,
    remap: &RemapTable,
    entry: &super::AcpVerifyEntry,
) -> bool {
    let Some(cv) = target_schemas.get(entry.collection.sdl_name()) else {
        return false;
    };
    let Some(policy) = cv.policy.as_ref() else {
        return true;
    };
    let Some(mapped) = remap.docs.get(&entry.old_doc_id) else {
        return false;
    };
    check_doc_rels_present(
        acp,
        household_id,
        household_rels,
        from_lineage,
        &entry.owner_did,
        &policy.id,
        &policy.resource_name,
        &mapped.new_doc_id,
        entry.node_did.as_deref(),
        &entry.relationships,
        remap,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn check_doc_rels_present(
    acp: &dyn acp::DocumentACP,
    household_id: &str,
    household_rels: &HouseholdRelationIndex,
    from_lineage: u64,
    owner: &identity::Did,
    policy_id: &str,
    resource: &str,
    new_doc_id: &str,
    node_did: Option<&str>,
    source_rels: &[acp::DocumentRelationship],
    remap: &RemapTable,
) -> bool {
    let is_household = policy_id == household_id;
    let mut expected = BTreeSet::new();
    for rel in source_rels {
        if is_household {
            let Some(subject_type) = subject_policy_type(&rel.subject) else {
                return false;
            };
            match household_rels.migrate_relation(resource, &rel.relation, &subject_type) {
                AcpRelationDisposition::SkipNativeOwner | AcpRelationDisposition::DropRetired => {
                    continue;
                }
                AcpRelationDisposition::RefuseUndeclared => return false,
                AcpRelationDisposition::Keep => {}
            }
        } else if rel.relation == "owner" {
            continue;
        }
        expected.insert((rel.relation.clone(), remap_subject_str(&rel.subject, remap)));
    }
    if is_household {
        if let Some(node_did_str) = node_did {
            let existing: Vec<String> = source_rels
                .iter()
                .filter(|rel| rel.subject == node_did_str)
                .map(|rel| rel.relation.clone())
                .collect();
            for rel in household_rels.backfill_node_key_relations(from_lineage, &existing) {
                expected.insert((rel, node_did_str.to_owned()));
            }
        }
    }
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

pub(super) async fn verify_external_owner_nac_posture(
    staged: &Arc<EmbeddedNode>,
    extra_nac_grants: &RapidHashMap<String, Vec<String>>,
    external_owners: &BTreeSet<String>,
) -> Result<bool> {
    let nac = staged.nac_manager();
    for actor in external_owners {
        let Ok(actor_did) = identity::Did::new(actor) else {
            return Ok(false);
        };
        let expected: BTreeSet<&str> = extra_nac_grants
            .get(actor)
            .map(|perms| {
                perms
                    .iter()
                    .map(String::as_str)
                    .filter(|p| *p != acp::nac::NodePermission::DacBypass.as_str())
                    .collect()
            })
            .unwrap_or_default();
        for &perm in TEMP_EXTERNAL_PERMS {
            let observed = nac
                .check_permission(&actor_did, perm)
                .await
                .map_err(|err| {
                    StoreMigrationError::Replay(format!(
                        "verifying final NAC posture {perm:?} for {actor}: {err}"
                    ))
                })?;
            if observed != expected.contains(perm.as_str()) {
                return Ok(false);
            }
        }
        for &perm_str in &expected {
            if let Some(perm) = acp::nac::NodePermission::parse(perm_str) {
                let observed = nac
                    .check_permission(&actor_did, perm)
                    .await
                    .map_err(|err| {
                        StoreMigrationError::Replay(format!(
                            "verifying replayed NAC grant {perm_str} for {actor}: {err}"
                        ))
                    })?;
                if !observed {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

pub(super) async fn verify_projection_acp_bindings(
    staged: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
) -> Result<bool> {
    let query = "{ ProjectionAcpBinding { _docID policy_id enabled } }";
    let resp = ConfigAccess::read_local_as_nac_owner(
        staged,
        nac_owner,
        query,
        "store_migration.verify_projection_bindings",
    )
    .await
    .map_err(|error| StoreMigrationError::Replay(error.to_string()))?;
    let rows = gents_protocol::graphql::graphql_rows_from_response(&resp, "ProjectionAcpBinding");
    let owner_ctx = RequestContext::default().with_identity(Some(nac_owner.to_string()));
    for row in rows {
        if row.get("enabled").and_then(Value::as_bool) != Some(true) {
            continue;
        }
        let Some(policy_id) = row
            .get("policy_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return Ok(false);
        };
        let found = staged
            .get_dac_policy_as(&owner_ctx, policy_id)
            .await
            .map_err(|error| StoreMigrationError::Replay(error.to_string()))?;
        if found.is_none() {
            return Ok(false);
        }
    }
    Ok(true)
}
