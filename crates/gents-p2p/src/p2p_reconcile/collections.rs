use gents_protocol::peer_schema::{
    decide_app_collection, is_managed_collection, AppCollectionFacts, AppCollectionRefusal,
    ReplicatedCollectionIdentity, ReplicatedSchema,
};
use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

pub use p2p::ReplicationFilter as FilterPredicate;

pub fn equality_filter(field: impl Into<String>, value: impl Into<String>) -> FilterPredicate {
    FilterPredicate::eq(field, Value::String(value.into()))
}

/// The conjunction of two predicates as one `_and` condition map, flattening
/// nested conjunctions and dropping repeated conjuncts. Native replication
/// filters have no conjunction variant, and an ACP filter has no condition
/// map, so a conjunction involving one is `None`.
pub fn combine_filters(left: FilterPredicate, right: FilterPredicate) -> Option<FilterPredicate> {
    let mut unique: Vec<Map<String, Value>> = Vec::new();
    for filter in [left, right] {
        let FilterPredicate::Predicate(conditions) = filter else {
            return None;
        };
        for conjunct in conjuncts(conditions) {
            if !unique.contains(&conjunct) {
                unique.push(conjunct);
            }
        }
    }
    Some(if unique.len() == 1 {
        FilterPredicate::Predicate(unique.pop().expect("one filter"))
    } else {
        let mut conditions = Map::new();
        conditions.insert(
            "_and".to_string(),
            Value::Array(unique.into_iter().map(Value::Object).collect()),
        );
        FilterPredicate::Predicate(conditions)
    })
}

fn conjuncts(conditions: Map<String, Value>) -> Vec<Map<String, Value>> {
    if conditions.len() == 1 {
        if let Some(Value::Array(items)) = conditions.get("_and") {
            if let Some(objects) = items
                .iter()
                .map(|item| item.as_object().cloned())
                .collect::<Option<Vec<_>>>()
            {
                return objects;
            }
        }
    }
    vec![conditions]
}

pub fn filter_conditions(filter: &FilterPredicate) -> Option<Map<String, Value>> {
    match filter {
        FilterPredicate::Predicate(conditions) => Some(conditions.clone()),
        FilterPredicate::Acp { .. } => None,
    }
}

pub fn to_replication_filters(
    filters: &PairingFilters,
) -> Result<defra_p2p_adapter::ReplicationFilters, String> {
    filters
        .iter()
        .map(|(collection, filter)| {
            let conditions = filter_conditions(filter).ok_or_else(|| {
                format!("ACP filter for {collection} is not supported by the replication API")
            })?;
            Ok((
                collection.clone(),
                defra_p2p_adapter::ReplicationFilter::predicate(conditions),
            ))
        })
        .collect()
}

/// The predicate a live replicator filter stands for: the transport reports an
/// equality scope either as a bare field and value or as a condition map.
pub fn live_filter_predicate(
    filter: &defra_p2p_adapter::ReplicationFilter,
) -> Option<FilterPredicate> {
    if let Some(conditions) = &filter.conditions {
        return Some(FilterPredicate::Predicate(conditions.clone()));
    }
    (!filter.field.is_empty()).then(|| {
        let mut operation = Map::new();
        operation.insert("_eq".to_owned(), filter.value.clone());
        let mut conditions = Map::new();
        conditions.insert(filter.field.clone(), Value::Object(operation));
        FilterPredicate::Predicate(conditions)
    })
}

pub type PairingFilters = BTreeMap<String, FilterPredicate>;

/// The profile every enrollment offer names.
pub const CLIENT_PROFILE: &str = "client";

/// The schema of the collections an enrollment exchanges; an offer signs its
/// digest and a candidate enrolls only when its own matches.
pub async fn read_client_replicated_schema(
    node: std::sync::Arc<defra_node::Node>,
) -> anyhow::Result<ReplicatedSchema> {
    read_replicated_schema(
        node,
        gents_protocol::schemas::REPLICATED_PROTOCOL_COLLECTION_NAMES,
    )
    .await
}

pub async fn read_replicated_schema(
    node: std::sync::Arc<defra_node::Node>,
    collections: &[&str],
) -> anyhow::Result<ReplicatedSchema> {
    let access = gents_store::config_client::ConfigAccess::local(node);
    let mut schema = ReplicatedSchema::new();
    for name in collections {
        let (identity, _) = local_collection_facts(&access, name)
            .await?
            .ok_or_else(|| anyhow::anyhow!("collection {name} is not registered"))?;
        schema.insert((*name).to_string(), identity);
    }
    Ok(schema)
}

async fn local_collection_facts(
    access: &gents_store::config_client::ConfigAccess,
    name: &str,
) -> Result<
    Option<(ReplicatedCollectionIdentity, bool)>,
    gents_store::config_client::ConfigClientError,
> {
    Ok(access.collection_version(name).await?.and_then(|version| {
        let is_view = version.get("Query").is_some_and(|query| !query.is_null());
        ReplicatedCollectionIdentity::from_collection_version(&version)
            .map(|identity| (identity, is_view))
    }))
}

#[derive(Debug, thiserror::Error)]
pub enum AppCollectionAdmissionError {
    #[error("collection {collection:?}: {refusal}")]
    Refused {
        collection: String,
        refusal: AppCollectionRefusal,
    },
    #[error("collection {collection:?} is not registered on this node")]
    NotRegistered { collection: String },
    #[error("collection {collection:?} could not be read")]
    Unreadable {
        collection: String,
        #[source]
        source: gents_store::config_client::ConfigClientError,
    },
}

pub async fn admit_app_collections(
    node: std::sync::Arc<defra_node::Node>,
    requested: &BTreeSet<String>,
) -> Result<ReplicatedSchema, AppCollectionAdmissionError> {
    admit_app_collections_with(
        &gents_store::config_client::ConfigAccess::local(node),
        requested,
    )
    .await
}

pub async fn admit_app_collections_with(
    access: &gents_store::config_client::ConfigAccess,
    requested: &BTreeSet<String>,
) -> Result<ReplicatedSchema, AppCollectionAdmissionError> {
    let mut schema = ReplicatedSchema::new();
    for collection in requested {
        if is_managed_collection(collection) {
            return Err(AppCollectionAdmissionError::Refused {
                collection: collection.clone(),
                refusal: AppCollectionRefusal::Managed,
            });
        }
        let (identity, is_view) = local_collection_facts(access, collection)
            .await
            .map_err(|source| AppCollectionAdmissionError::Unreadable {
                collection: collection.clone(),
                source,
            })?
            .ok_or_else(|| AppCollectionAdmissionError::NotRegistered {
                collection: collection.clone(),
            })?;
        decide_app_collection(AppCollectionFacts {
            managed: false,
            is_view,
        })
        .map_err(|refusal| AppCollectionAdmissionError::Refused {
            collection: collection.clone(),
            refusal,
        })?;
        schema.insert(collection.clone(), identity);
    }
    Ok(schema)
}

#[cfg(test)]
mod tests {
    use super::*;
    use acp::{DocumentACP, DocumentPermission, Identity};
    use identity::Did;
    use std::sync::Arc;

    #[test]
    fn unsupported_acp_filter_is_rejected() {
        let filters = [(
            "AgentRequest".to_string(),
            FilterPredicate::Acp {
                relation: "reader".to_string(),
            },
        )]
        .into_iter()
        .collect();

        assert!(to_replication_filters(&filters).is_err());
    }

    #[nuclei::test]
    async fn replicated_schema_reads_require_registered_collections() {
        let node = std::sync::Arc::new(
            gents_store::test_support::node_builder()
                .build()
                .await
                .unwrap(),
        );
        gents_store::config_client::ConfigAccess::local(node.clone())
            .add_collection("type GameState @branchable { turn: String }")
            .await
            .unwrap();
        let app_schema = read_replicated_schema(node.clone(), &["GameState"])
            .await
            .unwrap();
        assert_eq!(app_schema.len(), 1);
        assert!(app_schema["GameState"].branchable);
        assert!(!app_schema["GameState"].version_id.is_empty());
        let missing_app = read_replicated_schema(node.clone(), &["GameState", "MissingGame"])
            .await
            .unwrap_err();
        assert!(missing_app.to_string().contains("MissingGame"));
    }

    fn household_subject(
        subject: &gents_lean_vocab::families::household_policy_trace::TraceSubject,
    ) -> anyhow::Result<acp::Subject> {
        Ok(
            match (
                &subject.actor,
                &subject.resource,
                &subject.id,
                &subject.target_relation,
            ) {
                (Some(actor), _, _, _) => acp::Subject::Entity(Did::new(actor)?),
                (None, Some(resource), Some(id), Some(target_relation)) => {
                    acp::Subject::entity_set(resource, id, target_relation)
                }
                (None, Some(resource), Some(id), None) => {
                    acp::Subject::entity_set(resource, id, "")
                }
                _ => anyhow::bail!("unmodeled relationship subject {subject:?}"),
            },
        )
    }

    async fn household_relationship(
        acp: &acp::ZanzibarDocumentACP,
        policy_id: &str,
        trace: &gents_lean_vocab::families::household_policy_trace::PolicyTraceInput,
        relation: &gents_lean_vocab::families::household_policy_trace::TraceRelation,
        grant: bool,
    ) -> anyhow::Result<()> {
        use anyhow::Context;
        let object = trace
            .objects
            .iter()
            .find(|object| object.resource == relation.resource && object.id == relation.id)
            .context("modeled relationship has no registered object")?;
        let owner = Did::new(&object.owner)?;
        let subject = household_subject(&relation.subject)?;
        let changed = if grant {
            acp.add_relationship(
                &owner,
                subject,
                policy_id,
                &relation.resource,
                &relation.id,
                &relation.relation,
                &[],
            )
            .await?
        } else {
            acp.delete_relationship(
                &owner,
                subject,
                policy_id,
                &relation.resource,
                &relation.id,
                &relation.relation,
                &[],
            )
            .await?
        };
        anyhow::ensure!(
            changed,
            "{}: modeled relationship action was not applied",
            trace.name
        );
        Ok(())
    }

    async fn household_relationship_as(
        acp: &acp::ZanzibarDocumentACP,
        policy_id: &str,
        actor: &str,
        relation: &gents_lean_vocab::families::household_policy_trace::TraceRelation,
        grant: bool,
    ) -> anyhow::Result<bool> {
        let actor = Did::new(actor)?;
        let subject = household_subject(&relation.subject)?;
        let result = if grant {
            acp.add_relationship(
                &actor,
                subject,
                policy_id,
                &relation.resource,
                &relation.id,
                &relation.relation,
                &[],
            )
            .await
        } else {
            acp.delete_relationship(
                &actor,
                subject,
                policy_id,
                &relation.resource,
                &relation.id,
                &relation.relation,
                &[],
            )
            .await
        };
        match result {
            Ok(changed) => Ok(changed),
            Err(acp::Error::NotOwner { .. } | acp::Error::NotManager { .. }) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    #[test]
    fn household_policy_is_the_production_policy() {
        gents_lean_vocab::families::household_policy_definition::replay(|_| {
            gents_protocol::schemas::AGENT_OWNERSHIP_POLICY.to_owned()
        });
    }

    #[nuclei::test]
    async fn household_policy_registrations_follow_native_policy_ids() -> anyhow::Result<()> {
        use acp::policy_yaml::{build_policy, parse_policy_yaml};
        use acp::ZanzibarStore;
        let policy = build_policy(
            &parse_policy_yaml(gents_protocol::schemas::AGENT_OWNERSHIP_POLICY)
                .map_err(anyhow::Error::msg)?,
            0,
        )?;
        for registration in gents_lean_vocab::families::household_policy_registration::cases() {
            let candidate = build_policy(
                &parse_policy_yaml(&registration.input.candidate_yaml)
                    .map_err(anyhow::Error::msg)?,
                0,
            )?;
            let registry = acp::PersistentZanzibarStore::from_store(Arc::new(
                storage::RegolithStore::in_memory()?,
            ));
            registry.store_policy(&policy).await?;
            let result = registry.store_policy(&candidate).await;
            let retained = registry
                .get_policy(&policy.id)
                .await?
                .expect("registered policy");
            assert_eq!(
                serde_json::to_value(retained)?,
                serde_json::to_value(&policy)?,
                "{}: registration must retain the original definition",
                registration.input.name
            );
            registration.check(
                gents_lean_vocab::families::household_policy_registration::PolicyRegistration {
                    same_id: policy.id == candidate.id,
                    accepted: result.is_ok(),
                },
            );
        }
        Ok(())
    }

    #[nuclei::test]
    async fn household_policy_actions_drive_native_acp() -> anyhow::Result<()> {
        use acp::{
            policy_yaml::{build_policy, parse_policy_yaml},
            MemoryZanzibarStore, ZanzibarDocumentACP, ZanzibarStore,
        };
        let parsed = parse_policy_yaml(gents_protocol::schemas::AGENT_OWNERSHIP_POLICY)
            .map_err(anyhow::Error::msg)?;
        let policy = build_policy(&parsed, 0)?;
        for case in gents_lean_vocab::families::household_policy_trace::cases() {
            let outcomes = async {
                let trace = &case.input;
                let store = Arc::new(MemoryZanzibarStore::new());
                store.store_policy(&policy).await?;
                let acp = ZanzibarDocumentACP::new(store.clone());
                let mut engine = acp::PermissionEngine::new(store.clone());
                engine.add_policy(&policy);
                for object in &trace.objects {
                    acp.register_doc_object(
                        &Did::new(&object.owner)?,
                        &policy.id,
                        &object.resource,
                        &object.id,
                        &[],
                    )
                    .await?;
                }
                // The trace starts with existing relationships. Replaying their creation
                // would require historical authority that the initial state need not retain.
                for relation in &trace.relations {
                    let edge = acp::Relationship::new(
                        relation.resource.as_str(),
                        relation.id.as_str(),
                        relation.relation.as_str(),
                        household_subject(&relation.subject)?,
                    );
                    edge.validate(&policy)?;
                    store.store_relationship(&policy.id, &edge).await?;
                }
                for enrolled in &trace.enrolled {
                    Did::new(enrolled)?;
                }
                let mut outcomes = Vec::new();
                for step in &trace.steps {
                    let outcome = match (step.action.as_str(), &step.relation, &step.actor) {
                        ("grant", Some(relation), _) => {
                            household_relationship(&acp, &policy.id, trace, relation, true).await?;
                            None
                        }
                        ("revoke", Some(relation), _) => {
                            household_relationship(&acp, &policy.id, trace, relation, false)
                                .await?;
                            None
                        }
                        ("grant_as", Some(relation), Some(actor)) => Some(
                            household_relationship_as(&acp, &policy.id, actor, relation, true)
                                .await?,
                        ),
                        ("revoke_as", Some(relation), Some(actor)) => Some(
                            household_relationship_as(&acp, &policy.id, actor, relation, false)
                                .await?,
                        ),
                        ("check", _, Some(actor)) => {
                            let (Some(resource), Some(id), Some(permission)) =
                                (&step.resource, &step.id, &step.permission)
                            else {
                                anyhow::bail!("incomplete modeled check {step:?}");
                            };
                            let actor = Did::new(actor)?;
                            Some(match permission.as_str() {
                                "read" | "update" | "delete" => {
                                    let native = match permission.as_str() {
                                        "read" => DocumentPermission::Read,
                                        "update" => DocumentPermission::Update,
                                        _ => DocumentPermission::Delete,
                                    };
                                    acp.check_doc_access(
                                        &Identity::Authenticated(actor),
                                        native,
                                        &policy.id,
                                        resource,
                                        id,
                                    )
                                    .await?
                                }
                                "invoke" => {
                                    engine
                                        .check(&policy.id, resource, id, permission, &actor)
                                        .await?
                                }
                                other => anyhow::bail!("unknown modeled native permission {other}"),
                            })
                        }
                        _ => anyhow::bail!("unmodeled household step {step:?}"),
                    };
                    outcomes.push(outcome);
                }
                Ok::<_, anyhow::Error>(outcomes)
            }
            .await
            .expect("replay household policy actions");
            case.check(outcomes);
        }
        Ok(())
    }
}
