use std::sync::Arc;

use defra_node::Node as EmbeddedNode;
use schema::CollectionVersion;

use super::remap::RemapTable;
use super::PendingAcpRelationship;
use crate::local::store_migration::catalog::{
    subject_policy_type, AcpRelationDisposition, HouseholdRelationIndex,
};
use crate::local::store_migration::{Result, StoreMigrationError};

pub(super) enum SubjectResolution {
    Ready(acp::Subject),
    Deferred,
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn re_register_relationships_phase1(
    staged: &Arc<EmbeddedNode>,
    household_id: &str,
    household_rels: &HouseholdRelationIndex,
    owner_did: &identity::Did,
    cv: &CollectionVersion,
    new_doc_id: &str,
    relationships: &[acp::DocumentRelationship],
    remap: &RemapTable,
    pending_acp: &mut Vec<PendingAcpRelationship>,
) -> Result<()> {
    let Some(policy) = cv.policy.as_ref() else {
        return Ok(());
    };
    let is_household = policy.id == household_id;
    let acp = staged.document_acp();
    for rel in relationships {
        if is_household {
            let subject_type = subject_policy_type(&rel.subject).ok_or_else(|| {
                StoreMigrationError::Replay(format!("malformed ACP subject: {}", rel.subject))
            })?;
            match household_rels.migrate_relation(
                &policy.resource_name,
                &rel.relation,
                &subject_type,
            ) {
                AcpRelationDisposition::SkipNativeOwner => continue,
                AcpRelationDisposition::DropRetired => {
                    tracing::debug!(
                        collection = %cv.name,
                        resource = %policy.resource_name,
                        relation = %rel.relation,
                        subject = %rel.subject,
                        "dropping retired household ACP relation during migration"
                    );
                    continue;
                }
                AcpRelationDisposition::RefuseUndeclared => {
                    return Err(StoreMigrationError::Replay(format!(
                        "undeclared household ACP relation {}.{} ({}) on target resource {}",
                        cv.name, rel.relation, rel.subject, policy.resource_name
                    )));
                }
                AcpRelationDisposition::Keep => {}
            }
        } else if rel.relation == "owner" {
            continue;
        }
        match resolve_subject_if_ready(&rel.subject, remap)? {
            SubjectResolution::Ready(subject) => {
                acp.add_relationship(
                    owner_did,
                    subject,
                    &policy.id,
                    &policy.resource_name,
                    new_doc_id,
                    &rel.relation,
                    &[],
                )
                .await
                .map_err(|error| {
                    StoreMigrationError::Replay(format!(
                        "re-registering ACP relation {}.{} ({}) on {}: {error}",
                        cv.name, rel.relation, rel.subject, new_doc_id
                    ))
                })?;
            }
            SubjectResolution::Deferred => {
                pending_acp.push(PendingAcpRelationship {
                    collection_name: cv.name.clone(),
                    policy_id: policy.id.clone(),
                    resource_name: policy.resource_name.clone(),
                    new_doc_id: new_doc_id.to_owned(),
                    owner_did: owner_did.clone(),
                    relation: rel.relation.clone(),
                    raw_subject: rel.subject.clone(),
                });
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn backfill_node_key_relations_phase1(
    staged: &Arc<EmbeddedNode>,
    household_id: &str,
    household_rels: &HouseholdRelationIndex,
    from_lineage: u64,
    owner_did: &identity::Did,
    cv: &CollectionVersion,
    new_doc_id: &str,
    node_did_str: &str,
    relationships: &[acp::DocumentRelationship],
) -> Result<()> {
    let Some(policy) = cv.policy.as_ref().filter(|p| p.id == household_id) else {
        return Ok(());
    };
    let existing: Vec<String> = relationships
        .iter()
        .filter(|rel| rel.subject == node_did_str)
        .map(|rel| rel.relation.clone())
        .collect();
    let missing = household_rels.backfill_node_key_relations(from_lineage, &existing);
    if missing.is_empty() {
        return Ok(());
    }
    let node_did = identity::Did::new(node_did_str).map_err(|error| {
        StoreMigrationError::Replay(format!(
            "invalid node_did {node_did_str} on Node {new_doc_id}: {error}"
        ))
    })?;
    let acp = staged.document_acp();
    for relation in missing {
        acp.add_actor_relationship(
            owner_did,
            &node_did,
            &policy.id,
            &policy.resource_name,
            new_doc_id,
            &relation,
            &[],
        )
        .await
        .map_err(|error| {
            StoreMigrationError::Replay(format!(
                "backfilling Node.{relation} ({node_did_str}) on {new_doc_id}: {error}"
            ))
        })?;
        tracing::info!(
            node_doc_id = %new_doc_id,
            node_did = %node_did_str,
            relation = %relation,
            from_lineage,
            "backfilled missing RC9 Node create-gate key relation"
        );
    }
    Ok(())
}

pub(super) fn resolve_subject_if_ready(raw: &str, remap: &RemapTable) -> Result<SubjectResolution> {
    if raw == "*" {
        return Ok(SubjectResolution::Ready(acp::Subject::Wildcard));
    }
    if raw.starts_with("did:") {
        let did =
            identity::Did::new(raw).map_err(|e| StoreMigrationError::Replay(e.to_string()))?;
        return Ok(SubjectResolution::Ready(acp::Subject::Entity(did)));
    }
    let Some((resource, rest)) = raw.split_once(':') else {
        return Err(StoreMigrationError::Replay(format!(
            "malformed ACP subject: {raw}"
        )));
    };
    if rest == "*" {
        return Ok(SubjectResolution::Ready(acp::Subject::TypedWildcard {
            resource: resource.to_owned(),
        }));
    }
    let (old_id, relation) = match rest.split_once('#') {
        Some((id, rel)) => (id, rel),
        None => (rest, ""),
    };
    match remap.lookup_any(old_id) {
        Some(new_id) => Ok(SubjectResolution::Ready(acp::Subject::entity_set(
            resource, new_id, relation,
        ))),
        None => Ok(SubjectResolution::Deferred),
    }
}
