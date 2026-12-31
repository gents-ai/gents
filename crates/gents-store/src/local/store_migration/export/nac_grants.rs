use std::collections::BTreeSet;
use std::sync::Arc;

use defra_core::RequestContext;
use defra_node::Node as EmbeddedNode;
use rapidhash::{HashMapExt, RapidHashMap};
use serde_json::{Map, Value};

use crate::local::store_migration::Result;
use crate::node_scope::ContextCalls as _;

const IDENTITY_DID_FIELDS: &[&str] = &[
    "requester_did",
    "admin_did",
    "member_did",
    "subject_did",
    "actor_did",
    "peer_did",
    "node_did",
    "agent_did",
    "owner_did",
    "granted_by_did",
    "revoked_by_did",
    "admission_signer_did",
    "enrollment_admin_did",
    "creator_did",
    "asker_did",
    "addressee_did",
    "reply_agent_did",
    "answerer_did",
    "writer_principal",
    "integrator_principal",
];

pub(super) fn harvest_actor_dids(
    fields: &Map<String, Value>,
    owner_did: &Option<identity::Did>,
    relationships: &[acp::DocumentRelationship],
    observed_actors: &mut BTreeSet<String>,
) {
    if let Some(owner) = owner_did {
        observed_actors.insert(owner.as_str().to_owned());
    }
    for rel in relationships {
        if rel.subject.starts_with("did:") {
            observed_actors.insert(rel.subject.clone());
        }
    }
    for key in IDENTITY_DID_FIELDS {
        if let Some(did) = fields.get(*key).and_then(Value::as_str) {
            if did.starts_with("did:") {
                observed_actors.insert(did.to_owned());
            }
        }
    }
}

pub(super) async fn collect_extra_nac_grants(
    node: &Arc<EmbeddedNode>,
    owner_ctx: &RequestContext,
    nac_owner: &identity::Did,
    node_did: &str,
    observed_actors: &BTreeSet<String>,
) -> Result<RapidHashMap<String, Vec<String>>> {
    let mut grants: RapidHashMap<String, Vec<String>> = RapidHashMap::new();
    for actor in observed_actors {
        if actor == nac_owner.as_str() || actor == node_did {
            continue;
        }
        let Ok(provenance) = node.explain_nac_subject_as(owner_ctx, actor).await else {
            continue;
        };
        let mut perms: BTreeSet<String> = BTreeSet::new();
        for entry in provenance {
            perms.insert(entry.permission.as_str().to_owned());
        }
        if !perms.is_empty() {
            grants.insert(actor.clone(), perms.into_iter().collect());
        }
    }
    Ok(grants)
}
