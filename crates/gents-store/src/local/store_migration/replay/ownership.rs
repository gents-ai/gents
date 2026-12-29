use std::sync::Arc;

use defra_core::RequestContext;
use defra_node::Node as EmbeddedNode;
use gents_protocol::agent_identity::AgentIdentityBinding;
use rapidhash::{HashMapExt, RapidHashMap};
use schema::CollectionVersion;
use serde_json::Value;

use super::{DerivedAgentEntry, ResolvedDoc};
use crate::identity::{is_valid_agent_creation_nonce, resolve_agent_identity, NodeIdentity};
use crate::local::store_migration::catalog::Collection;
use crate::local::store_migration::deployment::{
    resolve_owner_custody, ActorClass, CustodyVerdict, UnreachableOwnerPolicy,
};
use crate::local::store_migration::export::{ExportedDocument, SourceSnapshot};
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
                derived.insert(agent_did.to_owned(), DerivedAgentEntry { signer });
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
        let owner_did = doc.owner_did.clone().unwrap_or_else(|| nac_owner.clone());
        let (actor_class, valid_nonce, derived_matches) = if owner_did == *nac_owner {
            (ActorClass::User, true, true)
        } else if owner_did.as_str() == node_did {
            (ActorClass::Node, true, true)
        } else if derived_agents.contains_key(owner_did.as_str()) {
            (ActorClass::ManagedAgent, true, true)
        } else {
            (ActorClass::ExternalActor, false, false)
        };
        let verdict = resolve_owner_custody(
            actor_class,
            user_custody_held,
            true,
            valid_nonce,
            derived_matches,
        );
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

pub(super) async fn grant_target_nac(
    staged: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    node_did: &str,
    derived_agents: &RapidHashMap<String, DerivedAgentEntry>,
    extra_nac_grants: &RapidHashMap<String, Vec<String>>,
) -> Result<()> {
    let owner_ctx = RequestContext::default().with_identity(Some(nac_owner.to_string()));
    for permission in crate::identity::node_runtime_permissions() {
        staged
            .add_nac_actor_relationship_as(&owner_ctx, permission.as_str(), node_did)
            .await
            .map_err(|error| StoreMigrationError::Replay(error.to_string()))?;
    }
    for agent_did in derived_agents.keys() {
        for permission in crate::identity::GrantSet::AgentBaseline.permissions() {
            let _ = staged
                .add_nac_actor_relationship_as(&owner_ctx, permission.as_str(), agent_did)
                .await;
        }
    }
    for (actor, permissions) in extra_nac_grants {
        for permission in permissions {
            if permission == acp::nac::NodePermission::DacBypass.as_str() {
                continue;
            }
            let _ = staged
                .add_nac_actor_relationship_as(&owner_ctx, permission, actor)
                .await;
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
