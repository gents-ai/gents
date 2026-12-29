use std::sync::Arc;

use defra_core::RequestContext;
use defra_node::Node as EmbeddedNode;
use gents_protocol::agent_identity::AgentIdentityBinding;
use rapidhash::{HashMapExt, RapidHashMap};
use schema::CollectionVersion;
use serde_json::Value;

use super::{DerivedAgentEntry, ResolvedCustomCollection, ResolvedCustomDoc, ResolvedDoc};
use crate::identity::{is_valid_agent_creation_nonce, resolve_agent_identity, NodeIdentity};
use crate::local::backend_protection::grant_node_runtime;
use crate::local::store_migration::catalog::Collection;
use crate::local::store_migration::deployment::{
    resolve_owner_custody, ActorClass, CustodyVerdict, UnreachableOwnerPolicy,
};
use crate::local::store_migration::export::{
    ExportedCustomCollection, ExportedDocument, SourceSnapshot,
};
use crate::local::store_migration::{Result, StoreMigrationError};
use crate::node_scope::ContextCalls as _;

pub(super) fn derive_managed_agents(
    snapshot: &SourceSnapshot,
    node_identity: &dyn NodeIdentity,
) -> Result<RapidHashMap<String, DerivedAgentEntry>> {
    let mut derived = RapidHashMap::new();
    for doc in &snapshot.durable_docs {
        if doc.collection != Collection::Agent {
            continue;
        }
        let Some(agent_did) = doc.fields.get("agent_did").and_then(Value::as_str) else {
            continue;
        };
        let doc_node_did = doc
            .fields
            .get("node_did")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !doc_node_did.is_empty() && doc_node_did != node_identity.did() {
            continue;
        }
        let nonce = doc
            .fields
            .get("creation_nonce")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !is_valid_agent_creation_nonce(nonce) {
            return Err(StoreMigrationError::OwnerCustodyRefused {
                doc_id: doc.old_doc_id.clone(),
                verdict: resolve_owner_custody(ActorClass::ManagedAgent, true, true, false, false),
            });
        }
        let binding = AgentIdentityBinding {
            creation_nonce: nonce.to_owned(),
            agent_did: agent_did.to_owned(),
        };
        match resolve_agent_identity(node_identity, &binding) {
            Ok(identity) => {
                let Some(signer) = identity.managed_agent_signer() else {
                    return Err(StoreMigrationError::OwnerCustodyRefused {
                        doc_id: doc.old_doc_id.clone(),
                        verdict: CustodyVerdict::RefuseNodeKeyUnavailable,
                    });
                };
                derived.insert(agent_did.to_owned(), DerivedAgentEntry { identity, signer });
            }
            Err(_) => {
                return Err(StoreMigrationError::OwnerCustodyRefused {
                    doc_id: doc.old_doc_id.clone(),
                    verdict: resolve_owner_custody(
                        ActorClass::ManagedAgent,
                        true,
                        true,
                        true,
                        false,
                    ),
                });
            }
        }
    }
    Ok(derived)
}

pub(super) fn classify_actor_class(
    owner_did: &identity::Did,
    nac_owner: &identity::Did,
    node_did: &str,
    derived_agents: &RapidHashMap<String, DerivedAgentEntry>,
) -> ActorClass {
    if owner_did == nac_owner {
        ActorClass::User
    } else if owner_did.as_str() == node_did {
        ActorClass::Node
    } else if derived_agents.contains_key(owner_did.as_str()) {
        ActorClass::ManagedAgent
    } else {
        ActorClass::ExternalActor
    }
}

pub(super) fn resolve_batch_ownership(
    docs: Vec<ExportedDocument>,
    nac_owner: &identity::Did,
    node_did: &str,
    derived_agents: &RapidHashMap<String, DerivedAgentEntry>,
    user_custody_held: bool,
    policy: UnreachableOwnerPolicy,
) -> Result<(Vec<ResolvedDoc>, usize)> {
    let mut resolved = Vec::with_capacity(docs.len());
    let mut quarantined = 0usize;
    for doc in docs {
        let owner_did = match doc.owner_did.clone() {
            Some(owner) => owner,
            None if doc.source_resource.is_none() => nac_owner.clone(),
            None => {
                return Err(StoreMigrationError::MissingDocumentOwner {
                    collection: doc.collection_name,
                    doc_id: doc.old_doc_id,
                });
            }
        };
        let actor_class = classify_actor_class(&owner_did, nac_owner, node_did, derived_agents);
        let valid = actor_class != ActorClass::ExternalActor;
        let verdict = resolve_owner_custody(actor_class, user_custody_held, true, valid, valid);
        if verdict.admitted() {
            resolved.push(ResolvedDoc {
                doc,
                owner_did,
                actor_class,
            });
        } else if policy == UnreachableOwnerPolicy::QuarantineExternal
            && verdict == CustodyVerdict::RefuseExternalOwnerUnreachable
        {
            quarantined += 1;
        } else {
            return Err(StoreMigrationError::OwnerCustodyRefused {
                doc_id: doc.old_doc_id,
                verdict,
            });
        }
    }
    Ok((resolved, quarantined))
}

pub(super) fn resolve_custom_ownership(
    collections: Vec<ExportedCustomCollection>,
    nac_owner: &identity::Did,
    node_did: &str,
    derived_agents: &RapidHashMap<String, DerivedAgentEntry>,
    user_custody_held: bool,
    policy: UnreachableOwnerPolicy,
) -> Result<(Vec<ResolvedCustomCollection>, usize)> {
    let mut out = Vec::with_capacity(collections.len());
    let mut quarantined = 0usize;
    for col in collections {
        let mut docs = Vec::with_capacity(col.docs.len());
        for doc in col.docs {
            let owner_did = match doc.owner_did.clone() {
                Some(owner) => owner,
                None if doc.source_resource.is_none() => nac_owner.clone(),
                None => {
                    return Err(StoreMigrationError::MissingDocumentOwner {
                        collection: doc.collection_name,
                        doc_id: doc.old_doc_id,
                    });
                }
            };
            let actor_class = classify_actor_class(&owner_did, nac_owner, node_did, derived_agents);
            let valid = actor_class != ActorClass::ExternalActor;
            let verdict = resolve_owner_custody(actor_class, user_custody_held, true, valid, valid);
            if verdict.admitted() {
                docs.push(ResolvedCustomDoc {
                    doc,
                    owner_did,
                    actor_class,
                });
            } else if policy == UnreachableOwnerPolicy::QuarantineExternal
                && verdict == CustodyVerdict::RefuseExternalOwnerUnreachable
            {
                quarantined += 1;
            } else {
                return Err(StoreMigrationError::OwnerCustodyRefused {
                    doc_id: doc.old_doc_id,
                    verdict,
                });
            }
        }
        out.push(ResolvedCustomCollection {
            schema: col.schema,
            docs,
        });
    }
    Ok((out, quarantined))
}

pub(super) async fn grant_target_nac(
    staged: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    node_did: &str,
    derived_agents: &RapidHashMap<String, DerivedAgentEntry>,
    extra_nac_grants: &RapidHashMap<String, Vec<String>>,
) -> Result<()> {
    grant_node_runtime(staged, nac_owner, node_did).await?;
    let owner_ctx = RequestContext::default().with_identity(Some(nac_owner.to_string()));
    for agent_did in derived_agents.keys() {
        for permission in crate::identity::GrantSet::AgentBaseline.permissions() {
            staged
                .add_nac_actor_relationship_as(&owner_ctx, permission.as_str(), agent_did)
                .await
                .map_err(|error| {
                    StoreMigrationError::Replay(format!(
                        "granting agent baseline NAC {permission:?} to {agent_did}: {error}"
                    ))
                })?;
        }
    }
    for (actor, permissions) in extra_nac_grants {
        for permission in permissions {
            if permission == acp::nac::NodePermission::DacBypass.as_str() {
                continue;
            }
            staged
                .add_nac_actor_relationship_as(&owner_ctx, permission, actor)
                .await
                .map_err(|error| {
                    StoreMigrationError::Replay(format!(
                        "replaying NAC grant {permission} to {actor}: {error}"
                    ))
                })?;
        }
    }
    Ok(())
}

pub(super) async fn load_target_schemas(
    staged: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
) -> Result<RapidHashMap<String, CollectionVersion>> {
    let owner_ctx = RequestContext::default().with_identity(Some(nac_owner.to_string()));
    let collections = staged
        .get_collections_as(&owner_ctx, &schema::CollectionSelector::all())
        .await
        .map_err(|error| StoreMigrationError::Replay(error.to_string()))?;
    let mut map = RapidHashMap::new();
    for cv in collections {
        if cv.is_active {
            map.insert(cv.name.clone(), cv);
        }
    }
    Ok(map)
}
