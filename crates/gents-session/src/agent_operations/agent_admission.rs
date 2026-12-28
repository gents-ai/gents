use anyhow::{anyhow, Result};
use serde_json::Value;

use super::agent_management::AgentApplyError;
use super::{agent, AgentLockoutGuard, ConfigureAgentParams, OperatorGrants};
use gents_documents::{Agent, DesiredStateApplyDocument};
use gents_protocol::agent_identity::AgentAdmissionFacts;
use gents_protocol::operations::agent::AgentOperationError;
use gents_store::config_client::ConfigAccess;

pub fn catalog_from_documents(
    refs: &gents_documents::ConfigReferences,
) -> Result<agent::AgentCatalogView> {
    let mut view = agent::AgentCatalogView::default();
    for ((collection, id), value) in refs.documents() {
        match collection {
            gents_store::collection::Collection::Agent => {
                let doc: Agent =
                    serde_json::from_value(gents_documents::strip_tenant_metadata(value))?;
                view.agents.insert(id.clone(), doc.enabled);
            }
            gents_store::collection::Collection::InferenceProfile => {
                view.published_profiles.insert(id.clone());
            }
            _ => {}
        }
    }
    Ok(view)
}

/// The one facts entry of the materializer. Embedded access with an actor
/// asks native ACP on its node directly; GraphQL access asks the runtime,
/// which answers for the endpoint's authenticated principal. Embedded access
/// that names no actor is refused (Lean `SelfConfig.observedGrants`).
pub async fn admission_facts(
    access: &ConfigAccess,
    node_did: &str,
    targets: &[String],
) -> Result<AgentAdmissionFacts, AgentApplyError> {
    #[cfg(feature = "embedded-node")]
    let facts = match (access, access.local_node(), access.actor_did()) {
        (ConfigAccess::Graphql(endpoint), _, _) => {
            gents_store::identity::observe_agent_admission_remote(endpoint, node_did, targets)
                .await
                .map_err(anyhow::Error::from)?
        }
        (_, Some(_), None) => return Err(AgentOperationError::AdmissionActorRequired.into()),
        (_, Some(node), Some(actor)) => {
            let actor = ::identity::Did::new(actor).map_err(anyhow::Error::from)?;
            gents_store::identity::observe_agent_admission(node, node_did, &actor, targets)
                .await
                .map_err(anyhow::Error::from)?
        }
        (_, None, _) => {
            return Err(anyhow!("agent admission requires embedded or GraphQL access").into())
        }
    };
    #[cfg(not(feature = "embedded-node"))]
    let facts = match access {
        ConfigAccess::Graphql(endpoint) => {
            gents_store::identity::observe_agent_admission_remote(endpoint, node_did, targets)
                .await
                .map_err(anyhow::Error::from)?
        }
    };
    Ok(facts)
}

/// Whether whoever `access` signs for holds the agent catalog
/// (`nodes manage_agents`) on `node_did`, as native ACP answers.
pub async fn holds_agent_catalog(access: &ConfigAccess, node_did: &str) -> Result<bool> {
    Ok(admission_facts(access, node_did, &[])
        .await
        .map_err(anyhow::Error::from)?
        .catalog)
}

/// Lean `SelfConfig.Actor` from the facts, and the catalog's default.
pub(super) fn admission_actor(
    facts: &AgentAdmissionFacts,
    actor_did: &str,
    view: &mut agent::AgentCatalogView,
) -> agent::AgentActor {
    view.default_id = facts.default_agent_did.clone();
    agent::AgentActor {
        did: actor_did.to_owned(),
        catalog: facts.catalog,
        configures: facts.configures.iter().cloned().collect(),
    }
}

/// What a materializer call carries besides its request: the caller's
/// held-grant bound and Node binding when the caller is an Agent, and the
/// invoking Agent's own no-lockout chain.
#[derive(Clone, Copy, Default)]
pub struct AgentCaller<'a> {
    pub held: Option<&'a OperatorGrants>,
    pub node_binding: Option<&'a gents_documents::ConfigurationNodeBinding>,
    pub lockout: Option<&'a dyn AgentLockoutGuard>,
}

pub(super) fn replacement_scoped(
    collection: gents_store::collection::Collection,
    value: impl serde::Serialize,
    tenant_id: Option<&str>,
) -> Result<DesiredStateApplyDocument> {
    let mut value = serde_json::to_value(value)?;
    if let Some(tid) = tenant_id.filter(|tid| !tid.is_empty()) {
        if gents_documents::collection_supports_tenant_id(collection) {
            if let Some(object) = value.as_object_mut() {
                if let Some(existing) = object.get("tenant_id").and_then(Value::as_str) {
                    anyhow::ensure!(
                        existing == tid,
                        "tenant-scoped actor in {tid:?} cannot author {} for tenant {existing:?}",
                        collection.graphql_type()
                    );
                }
                object.insert("tenant_id".to_owned(), Value::String(tid.to_owned()));
            }
        }
    }
    Ok(DesiredStateApplyDocument {
        collection,
        add: value.clone(),
        update: value,
    })
}

/// The Agents whose `update` grant the request's admission reads.
pub(super) fn admission_targets(args: &ConfigureAgentParams) -> Vec<String> {
    args.put
        .as_ref()
        .map(|agent| agent.agent_did.clone())
        .or_else(|| args.agent_did.clone())
        .into_iter()
        .collect()
}

#[cfg(all(test, feature = "embedded-node"))]
mod tests {
    use super::*;
    use gents_documents::test_support::SignedHome;
    use gents_lean_vocab::families::contracts_self_config_admission_observation::{
        cases, AdmissionObservationOutput,
    };
    use gents_protocol::operations::agent::AgentEdit;
    use gents_protocol::operations::StringUpdate;
    use gents_store::identity::NodeIdentity;
    use gents_store::node_extension::Extensions;

    async fn worker_home(name: &str) -> (SignedHome, String) {
        let home = SignedHome::start(name, Extensions::none()).await;
        let worker = home
            .create_agent("Worker", &gents_inference::resolved::ProviderProfilePolicy)
            .await;
        (home, worker.agent_did)
    }

    async fn worker_row(home: &SignedHome, worker: &str) -> Value {
        let worker = gents_store::graphql::escape_graphql_string(worker);
        home.user_access
            .execute(&format!(
                r#"{{ Agent(filter: {{ agent_did: {{ _eq: "{worker}" }} }}) {{ _docID description enabled }} DefaultAgentSelection {{ default_agent_did }} }}"#
            ))
            .await
            .unwrap()["data"]
            .clone()
    }

    #[nuclei::test]
    async fn admission_observes_the_grants_document_acp_gives_its_caller() {
        let (home, worker) = worker_home("admission-observation").await;
        let test_did = |name: &'static str| async move {
            let key = nuclei::task::spawn_blocking(move || {
                gents_store::test_support::test_identity(name)
            })
            .await;
            identity::Did::new(key.did()).unwrap()
        };
        let operator = test_did("admission-operator").await;
        let stranger = test_did("admission-stranger").await;
        let row = worker_row(&home, &worker).await;
        let worker_doc = row["Agent"][0]["_docID"].as_str().unwrap();
        home.user_access
            .add_actor_relationship("Agent", worker_doc, "administrator", &operator)
            .await
            .unwrap();
        home.user_access
            .grant_node_permission(
                &operator,
                gents_store::config_client::NodePermission::DocumentUpdate,
            )
            .await
            .unwrap();
        for case in cases() {
            let actor = match case.input.caller.as_deref() {
                Some("user") => Some(identity::Did::new(home.user.did()).unwrap()),
                Some("operator") => Some(operator.clone()),
                Some("worker") => Some(identity::Did::new(&worker).unwrap()),
                Some("stranger") => Some(stranger.clone()),
                Some(other) => panic!("unmodeled caller {other}"),
                None => None,
            };
            let access = match actor {
                Some(actor) => ConfigAccess::local_as(home.node.clone(), actor),
                None => ConfigAccess::local(home.node.clone()),
            };
            let observed = match admission_facts(
                &access,
                home.node_did(),
                std::slice::from_ref(&worker),
            )
            .await
            {
                Ok(facts) => AdmissionObservationOutput {
                    observed: true,
                    catalog: facts.catalog,
                    configures: facts.configures.contains(&worker),
                },
                Err(AgentApplyError::Operation(AgentOperationError::AdmissionActorRequired)) => {
                    AdmissionObservationOutput {
                        observed: false,
                        catalog: false,
                        configures: false,
                    }
                }
                Err(error) => panic!("{:?}: {error:?}", case.input.caller),
            };
            case.check(observed);
        }
    }

    #[nuclei::test]
    async fn access_without_an_actor_changes_no_agent_default_or_tools() {
        let (home, worker) = worker_home("admission-absent-actor").await;
        let before = worker_row(&home, &worker).await;
        let absent = ConfigAccess::local(home.node.clone());
        let node_did = home.node_did();
        let edit = AgentEdit {
            description: StringUpdate::Set("changed".to_owned()),
            ..Default::default()
        };
        for refused in [
            crate::operations::agent::edit(&absent, node_did, &worker, &edit).await,
            crate::operations::agent::disable(&absent, node_did, &worker).await,
            crate::operations::agent::choose_default(&absent, node_did, &worker, false).await,
        ] {
            assert!(
                matches!(refused, Err(AgentOperationError::AdmissionActorRequired)),
                "{refused:?}"
            );
        }
        assert!(holds_agent_catalog(&absent, node_did).await.is_err());
        assert_eq!(worker_row(&home, &worker).await, before);
    }
}
