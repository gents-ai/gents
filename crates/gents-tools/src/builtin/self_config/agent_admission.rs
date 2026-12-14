use super::agent_management::AgentApplyError;
use super::*;
use gents_documents::{Agent, DesiredStateApplyDocument};
use gents_protocol::agent_identity::AgentAdmissionFacts;
use gents_store::config_client::ConfigAccess;

pub(super) fn catalog_from_documents(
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

pub async fn load_agent_catalog(core: &SelfConfigCore) -> Result<agent::AgentCatalogView> {
    let node = core.node_handle();
    let owner = core.node_did();
    ConfigAccess::transact_local_readonly(
        &node,
        Some(core.identity()?),
        "self_config.agent_catalog",
        |txn| {
            Box::pin(async move {
                catalog_from_documents(
                    &gents_documents::ConfigReferences::load_in_txn(txn, owner).await?,
                )
            })
        },
    )
    .await
}

/// Lean `SelfConfig.ActorGrants` and the Node's current default, for one
/// materializer call.
pub(super) enum AdmissionFacts {
    Observed(AgentAdmissionFacts),
    /// Identity-less embedded access. DefraDB evaluates no document ACP for
    /// an operation without an identity, so such access holds every grant the
    /// admission reads; the default is read in the materializer's transaction.
    Unrestricted,
}

/// The one facts entry of the materializer. Embedded access with an actor
/// asks native ACP on its node directly; GraphQL access asks the runtime,
/// which answers for the endpoint's authenticated principal; identity-less
/// embedded access is [`AdmissionFacts::Unrestricted`].
pub(super) async fn admission_facts(
    access: &ConfigAccess,
    node_did: &str,
    targets: &[String],
) -> Result<AdmissionFacts, AgentApplyError> {
    let facts = match (access, access.local_node(), access.actor_did()) {
        (ConfigAccess::Graphql(endpoint), _, _) => {
            gents_store::identity::observe_agent_admission_remote(endpoint, node_did, targets)
                .await
                .map_err(anyhow::Error::from)?
        }
        (_, Some(_), None) => return Ok(AdmissionFacts::Unrestricted),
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
    Ok(AdmissionFacts::Observed(facts))
}

/// Whether whoever `access` signs for holds the agent catalog
/// (`nodes manage_agents`) on `node_did`, as native ACP answers.
pub async fn holds_agent_catalog(access: &ConfigAccess, node_did: &str) -> Result<bool> {
    Ok(
        match admission_facts(access, node_did, &[])
            .await
            .map_err(anyhow::Error::from)?
        {
            AdmissionFacts::Observed(facts) => facts.catalog,
            AdmissionFacts::Unrestricted => true,
        },
    )
}

/// Lean `SelfConfig.Actor` from the facts, and the catalog's default.
pub(super) async fn admission_actor(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    owner: &str,
    facts: &AdmissionFacts,
    actor_did: &str,
    view: &mut agent::AgentCatalogView,
) -> Result<agent::AgentActor, AgentApplyError> {
    Ok(match facts {
        AdmissionFacts::Observed(facts) => {
            view.default_id = facts.default_agent_did.clone();
            agent::AgentActor {
                did: actor_did.to_owned(),
                catalog: facts.catalog,
                configures: facts.configures.iter().cloned().collect(),
            }
        }
        AdmissionFacts::Unrestricted => {
            view.default_id = gents_documents::load_default_agent_did_in_txn(txn, owner).await?;
            agent::AgentActor {
                did: actor_did.to_owned(),
                catalog: true,
                configures: view.agents.keys().cloned().collect(),
            }
        }
    })
}

/// What a materializer call carries besides its request: the caller's
/// held-grant bound and Node binding when the caller is an Agent, and the
/// invoking Agent's own no-lockout chain.
#[derive(Clone, Copy, Default)]
pub(super) struct AgentCaller<'a> {
    pub held: Option<&'a ops::OperatorGrants>,
    pub node_binding: Option<&'a gents_documents::ConfigurationNodeBinding>,
    pub lockout: Option<&'a SelfConfigCore>,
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
