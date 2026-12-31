use std::sync::Arc;

use defra_node::Node as EmbeddedNode;
use schema::CollectionVersion;

use super::remap::RemapTable;
use super::PendingAcpRelationship;
use crate::local::store_migration::{Result, StoreMigrationError};

pub(super) enum SubjectResolution {
    Ready(acp::Subject),
    Deferred,
}

pub(super) async fn re_register_relationships_phase1(
    staged: &Arc<EmbeddedNode>,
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
    let acp = staged.document_acp();
    for rel in relationships {
        if rel.relation == "owner" {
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
