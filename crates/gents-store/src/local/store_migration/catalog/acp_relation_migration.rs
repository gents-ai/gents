use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};
use serde::{Deserialize, Serialize};

use crate::local::store_migration::LINEAGE_VERSION;

const NODE_KEY_RELATIONS: [&str; 3] = ["runtime_reader", "attestor", "tenant_creator"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpRelationDisposition {
    Keep,
    SkipNativeOwner,
    DropRetired,
    RefuseUndeclared,
}

pub(crate) struct HouseholdRelationIndex {
    admitted: RapidHashMap<String, RapidHashMap<String, RapidHashSet<String>>>,
    node_create_gate_key_relations: Vec<String>,
}

impl HouseholdRelationIndex {
    pub(crate) fn load() -> Self {
        let parsed =
            acp::policy_yaml::parse_policy_yaml(gents_protocol::schemas::AGENT_OWNERSHIP_POLICY)
                .expect("built-in AGENT_OWNERSHIP_POLICY YAML must parse");
        let mut admitted: RapidHashMap<String, RapidHashMap<String, RapidHashSet<String>>> =
            RapidHashMap::with_capacity(parsed.resources.len());
        let mut node_create_gate_key_relations = Vec::new();
        for res in &parsed.resources {
            let mut rels = RapidHashMap::with_capacity(res.relations.len());
            for rel in &res.relations {
                let mut types = RapidHashSet::with_capacity(rel.types.len());
                for ty in &rel.types {
                    types.insert(ty.clone());
                }
                rels.insert(rel.name.clone(), types);
            }
            if res.name == "nodes" {
                for &candidate in &NODE_KEY_RELATIONS {
                    let declared = rels.contains_key(candidate);
                    let only_create_gates = res.permissions.iter().all(|perm| {
                        let mentions = perm.expr.split('+').any(|term| term.trim() == candidate);
                        !mentions || matches!(perm.name.as_str(), "create_tenant" | "attest")
                    });
                    if declared && only_create_gates {
                        node_create_gate_key_relations.push(candidate.to_owned());
                    }
                }
            }
            admitted.insert(res.name.clone(), rels);
        }
        Self {
            admitted,
            node_create_gate_key_relations,
        }
    }

    pub(crate) fn migrate_relation(
        &self,
        target_resource: &str,
        relation: &str,
        subject_type: &str,
    ) -> AcpRelationDisposition {
        if relation == "owner" {
            return AcpRelationDisposition::SkipNativeOwner;
        }
        if is_retired_household_relation(target_resource, relation, subject_type) {
            return AcpRelationDisposition::DropRetired;
        }
        let is_admitted = self
            .admitted
            .get(target_resource)
            .and_then(|rels| rels.get(relation))
            .is_some_and(|types| types.contains(subject_type));
        if is_admitted {
            AcpRelationDisposition::Keep
        } else {
            AcpRelationDisposition::RefuseUndeclared
        }
    }

    pub(crate) fn backfill_node_key_relations(
        &self,
        from_lineage: u64,
        existing_node_key_rels: &[String],
    ) -> Vec<String> {
        if from_lineage >= LINEAGE_VERSION {
            return Vec::new();
        }
        self.node_create_gate_key_relations
            .iter()
            .filter(|rel| !existing_node_key_rels.iter().any(|cur| cur == *rel))
            .cloned()
            .collect()
    }
}

pub fn subject_policy_type(raw_subject: &str) -> Option<String> {
    if raw_subject == "*" || raw_subject.starts_with("did:") {
        return Some("actor".to_owned());
    }
    let (resource, rest) = raw_subject.split_once(':')?;
    if resource.is_empty() || rest.is_empty() {
        return None;
    }
    if rest == "*" {
        return Some(resource.to_owned());
    }
    match rest.split_once('#') {
        Some((_, rel)) if !rel.is_empty() => Some(format!("{resource}->{rel}")),
        _ => Some(resource.to_owned()),
    }
}

fn is_retired_household_relation(
    target_resource: &str,
    relation: &str,
    subject_type: &str,
) -> bool {
    matches!(
        (target_resource, relation, subject_type),
        ("tenants", "mailbox_recipient", _)
            | (
                "agent_children",
                "working_agent" | "reader" | "replier" | "archive" | "reader_manager",
                _,
            )
            | ("agent_children", "parent", "sessions")
            | (
                "session_access_grants",
                "parent" | "reader_manager" | "local_publication" | "pending_parent",
                _,
            )
    )
}

pub fn migrate_household_relation(
    target_resource: &str,
    relation: &str,
    subject_type: &str,
) -> AcpRelationDisposition {
    HouseholdRelationIndex::load().migrate_relation(target_resource, relation, subject_type)
}

pub fn backfill_node_key_relations(
    from_lineage: u64,
    existing_node_key_rels: &[String],
) -> Vec<String> {
    HouseholdRelationIndex::load().backfill_node_key_relations(from_lineage, existing_node_key_rels)
}
