use std::collections::BTreeSet;
use std::sync::Arc;

use defra_core::RequestContext;
use defra_node::Node as EmbeddedNode;
use gents_protocol::agent_identity::AgentIdentityBinding;
use rapidhash::{HashMapExt, RapidHashMap};
use schema::CollectionVersion;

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
use crate::local::store_migration::{AcpProvider, Result, StoreMigrationError};
use crate::node_scope::ContextCalls as _;

pub(super) const TEMP_EXTERNAL_PERMS: &[acp::nac::NodePermission] = &[
    acp::nac::NodePermission::CollectionGet,
    acp::nac::NodePermission::DocumentRead,
    acp::nac::NodePermission::DocumentUpdate,
];

pub(super) fn derive_managed_agents(
    snapshot: &SourceSnapshot,
    node_identity: &dyn NodeIdentity,
) -> Result<RapidHashMap<String, DerivedAgentEntry>> {
    let mut derived = RapidHashMap::new();
    for doc in &snapshot.durable_docs {
        if doc.collection != Collection::Agent {
            continue;
        }
        let doc_node_did = doc.meta.get("node_did").unwrap_or_default();
        if !doc_node_did.is_empty() && doc_node_did != node_identity.did() {
            continue;
        }
        let Some(agent_did) = doc.meta.get("agent_did").filter(|s| !s.is_empty()) else {
            return Err(StoreMigrationError::OwnerCustodyRefused {
                collection: doc.collection_name.clone(),
                doc_id: doc.old_doc_id.clone(),
                owner_did: String::new(),
                verdict: CustodyVerdict::RefuseAgentDerivationMismatch,
            });
        };
        let nonce = doc.meta.get("creation_nonce").unwrap_or_default();
        if !is_valid_agent_creation_nonce(nonce) {
            return Err(StoreMigrationError::OwnerCustodyRefused {
                collection: doc.collection_name.clone(),
                doc_id: doc.old_doc_id.clone(),
                owner_did: agent_did.to_owned(),
                verdict: resolve_owner_custody(
                    AcpProvider::Local,
                    ActorClass::ManagedAgent,
                    true,
                    true,
                    false,
                    false,
                ),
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
                        collection: doc.collection_name.clone(),
                        doc_id: doc.old_doc_id.clone(),
                        owner_did: agent_did.to_owned(),
                        verdict: CustodyVerdict::RefuseNodeKeyUnavailable,
                    });
                };
                derived.insert(agent_did.to_owned(), DerivedAgentEntry { identity, signer });
            }
            Err(_) => {
                return Err(StoreMigrationError::OwnerCustodyRefused {
                    collection: doc.collection_name.clone(),
                    doc_id: doc.old_doc_id.clone(),
                    owner_did: agent_did.to_owned(),
                    verdict: resolve_owner_custody(
                        AcpProvider::Local,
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
    provider: AcpProvider,
    docs: Vec<ExportedDocument>,
    nac_owner: &identity::Did,
    node_did: &str,
    derived_agents: &RapidHashMap<String, DerivedAgentEntry>,
    user_custody_held: bool,
    policy: UnreachableOwnerPolicy,
) -> Result<(Vec<ResolvedDoc>, usize, RapidHashMap<String, usize>)> {
    let mut resolved = Vec::with_capacity(docs.len());
    let mut quarantined = 0usize;
    let mut quarantined_by_collection: RapidHashMap<String, usize> = RapidHashMap::new();
    let mut external_preserved = 0usize;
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
        let verdict =
            resolve_owner_custody(provider, actor_class, user_custody_held, true, valid, valid);
        if verdict.admitted() {
            if verdict == CustodyVerdict::PreserveLocalOwner {
                external_preserved += 1;
            }
            resolved.push(ResolvedDoc {
                doc,
                owner_did,
                actor_class,
            });
        } else if policy == UnreachableOwnerPolicy::QuarantineExternal
            && verdict == CustodyVerdict::RefuseExternalOwnerUnreachable
        {
            quarantined += 1;
            *quarantined_by_collection
                .entry(doc.collection.sdl_name().to_owned())
                .or_default() += 1;
        } else {
            return Err(StoreMigrationError::OwnerCustodyRefused {
                collection: doc.collection_name,
                doc_id: doc.old_doc_id,
                owner_did: owner_did.as_str().to_owned(),
                verdict,
            });
        }
    }
    tracing::info!(
        resolved = resolved.len(),
        external_preserved,
        quarantined,
        "resolved durable document ownership custody"
    );
    Ok((resolved, quarantined, quarantined_by_collection))
}

pub(super) fn resolve_custom_ownership(
    provider: AcpProvider,
    collections: Vec<ExportedCustomCollection>,
    nac_owner: &identity::Did,
    node_did: &str,
    derived_agents: &RapidHashMap<String, DerivedAgentEntry>,
    user_custody_held: bool,
    policy: UnreachableOwnerPolicy,
) -> Result<(
    Vec<ResolvedCustomCollection>,
    usize,
    RapidHashMap<String, usize>,
)> {
    let mut out = Vec::with_capacity(collections.len());
    let mut quarantined = 0usize;
    let mut quarantined_by_collection: RapidHashMap<String, usize> = RapidHashMap::new();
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
            let verdict =
                resolve_owner_custody(provider, actor_class, user_custody_held, true, valid, valid);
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
                *quarantined_by_collection
                    .entry(col.schema.name.clone())
                    .or_default() += 1;
            } else {
                return Err(StoreMigrationError::OwnerCustodyRefused {
                    collection: doc.collection_name,
                    doc_id: doc.old_doc_id,
                    owner_did: owner_did.as_str().to_owned(),
                    verdict,
                });
            }
        }
        out.push(ResolvedCustomCollection {
            schema: col.schema,
            docs,
        });
    }
    Ok((out, quarantined, quarantined_by_collection))
}

pub(super) async fn grant_target_nac(
    staged: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    node_did: &str,
    derived_agents: &RapidHashMap<String, DerivedAgentEntry>,
    extra_nac_grants: &RapidHashMap<String, Vec<String>>,
    external_owners: &BTreeSet<String>,
) -> Result<Vec<(String, acp::nac::NodePermission)>> {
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
    let nac = staged.nac_manager();
    let mut temp_grants = Vec::new();
    for actor in external_owners {
        let actor_did = identity::Did::new(actor).map_err(|error| {
            StoreMigrationError::Replay(format!("invalid external owner DID {actor}: {error}"))
        })?;
        for &perm in TEMP_EXTERNAL_PERMS {
            let already = nac
                .check_permission(&actor_did, perm)
                .await
                .map_err(|error| {
                    StoreMigrationError::Replay(format!(
                        "checking NAC permission {perm:?} for {actor}: {error}"
                    ))
                })?;
            if already {
                continue;
            }
            let existed = staged
                .add_nac_actor_relationship_as(&owner_ctx, perm.as_str(), actor)
                .await
                .map_err(|error| {
                    StoreMigrationError::Replay(format!(
                        "granting temporary migration NAC {perm:?} to {actor}: {error}"
                    ))
                })?;
            if !existed {
                temp_grants.push((actor.clone(), perm));
            }
        }
    }
    Ok(temp_grants)
}

pub(super) async fn revoke_temp_migration_nac(
    staged: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    temp_grants: &[(String, acp::nac::NodePermission)],
) -> Result<()> {
    let owner_ctx = RequestContext::default().with_identity(Some(nac_owner.to_string()));
    for (actor, perm) in temp_grants {
        staged
            .delete_nac_actor_relationship_as(&owner_ctx, perm.as_str(), actor)
            .await
            .map_err(|error| {
                StoreMigrationError::Replay(format!(
                    "revoking temporary migration NAC {perm:?} from {actor}: {error}"
                ))
            })?;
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
