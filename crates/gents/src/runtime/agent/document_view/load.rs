use super::{DocumentRecord, DocumentRuntimeView};
use anyhow::{Context, Result};
use defra_node::Node as EmbeddedNode;
use gents_documents::{config_projection, PlacementDocument, PlacementDocuments};
use gents_store::collection::Collection;
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn};
use gents_store::graphql::escape_graphql_string;
use rapidhash::{HashMapExt, RapidHashMap};
use serde::de::DeserializeOwned;

pub(crate) async fn load_document_runtime_view_as(
    node: &std::sync::Arc<EmbeddedNode>,
    node_did: &str,
    reader_did: &str,
) -> Result<DocumentRuntimeView> {
    anyhow::ensure!(
        !node_did.trim().is_empty(),
        "runtime view requires an owner DID"
    );
    let reader = identity::Did::new(reader_did.to_owned()).context("invalid runtime reader DID")?;
    let owner = node_did.to_owned();
    let mut view = ConfigAccess::transact_local_readonly(
        node,
        Some(reader.clone()),
        "load_runtime_document_view",
        move |txn| {
            let owner = owner.clone();
            Box::pin(async move {
                let mut reader = RuntimeReader {
                    txn,
                    owner: &owner,
                    bodies: PlacementDocuments::new(),
                };
                let mut principals = reader.load(Collection::Node).await?;
                let principal = principals
                    .remove(&owner)
                    .context("scoped principal is missing")?;
                let mut unknown_kind_backends = RapidHashMap::new();
                let mut view = DocumentRuntimeView {
                    node: principal,
                    default_selection: reader
                        .load(Collection::DefaultAgentSelection)
                        .await?
                        .remove(&owner),
                    agents: reader.load(Collection::Agent).await?,
                    contexts: reader.load(Collection::AgentContext).await?,
                    compactions: reader.load(Collection::Compaction).await?,
                    tools: reader.load(Collection::Tools).await?,
                    agent_targets: reader.load(Collection::AgentTarget).await?,
                    skills: reader.load(Collection::Skill).await?,
                    datastore_tool_surfaces: reader.load(Collection::DatastoreToolSurface).await?,
                    inference_profiles: reader.load(Collection::InferenceProfile).await?,
                    inference_sampling: reader.load(Collection::InferenceSampling).await?,
                    inference_execution: reader.load(Collection::InferenceExecution).await?,
                    inference_retry_policies: reader.load(Collection::InferenceRetryPolicy).await?,
                    backends: reader
                        .load_skipping(Collection::InferenceBackend, &mut unknown_kind_backends)
                        .await?,
                    tasks: reader.load(Collection::Task).await?,
                    schedules: reader.load(Collection::Schedule).await?,
                    triggers: reader.load(Collection::Trigger).await?,
                    event_sources: reader.load(Collection::EventSource).await?,
                    tool_services: reader.load(Collection::ToolServiceRegistry).await?,
                    backend_observations: RapidHashMap::new(),
                    unknown_kind_backends,
                    oauth_accounts: gents_inference::auth::credential::NodeOAuthAccounts::default(),
                    placement_floors:
                        gents_store::config_client::assignment_receiver::placement_floors(
                            txn, &owner,
                        )
                        .await?,
                    placement_bodies: Default::default(),
                };
                let visible = |id: &str| !gents_protocol::canonical::is_retired_reserved_id(id);
                macro_rules! retain_visible {
                    ($($field:ident),+ $(,)?) => { $(view.$field.retain(|id, _| visible(id));)+ };
                }
                retain_visible!(
                    agents,
                    contexts,
                    compactions,
                    tools,
                    agent_targets,
                    skills,
                    datastore_tool_surfaces,
                    inference_profiles,
                    inference_sampling,
                    inference_execution,
                    inference_retry_policies,
                    backends,
                    unknown_kind_backends,
                    tasks,
                    schedules,
                    triggers,
                    event_sources,
                    tool_services,
                );
                for backend_id in view.backends.keys() {
                    if let Some(observation) =
                        gents_inference::backends::registry::lookup_backend_observation_in_txn(
                            txn, &owner, backend_id,
                        )
                        .await?
                    {
                        view.backend_observations
                            .insert(backend_id.clone(), observation);
                    }
                }
                let agents = view
                    .agents
                    .iter()
                    .map(|(agent_did, record)| (agent_did.clone(), record.doc_id.clone()))
                    .collect::<Vec<_>>();
                view.placement_bodies =
                    gents_documents::placement_bodies(txn, &owner, &agents, &reader.bodies).await?;
                Ok::<_, anyhow::Error>(view)
            })
        },
    )
    .await?;
    let access = ConfigAccess::local_as(node.clone(), reader);
    view.oauth_accounts =
        gents_inference::auth::credential::NodeOAuthAccounts::load(&access, node_did).await?;
    Ok(view)
}

#[cfg(test)]
pub(crate) async fn load_document_runtime_view(
    node: &std::sync::Arc<EmbeddedNode>,
    node_did: &str,
) -> Result<DocumentRuntimeView> {
    load_document_runtime_view_as(node, node_did, node_did).await
}

pub(super) fn decode_record<T>(name: &str, id: &str, canonical: &serde_json::Value) -> Result<T>
where
    T: DeserializeOwned,
{
    T::deserialize(canonical).with_context(|| format!("decoding {name} {id:?}"))
}

struct RuntimeReader<'txn, 'node> {
    txn: &'txn ConfigApplyTxn<'node>,
    owner: &'txn str,
    bodies: PlacementDocuments,
}

impl RuntimeReader<'_, '_> {
    async fn load<T>(
        &mut self,
        collection: Collection,
    ) -> Result<RapidHashMap<String, DocumentRecord<T>>>
    where
        T: DeserializeOwned,
    {
        self.load_skipping(collection, &mut RapidHashMap::new())
            .await
    }

    async fn load_skipping<T>(
        &mut self,
        collection: Collection,
        unknown_kinds: &mut RapidHashMap<String, String>,
    ) -> Result<RapidHashMap<String, DocumentRecord<T>>>
    where
        T: DeserializeOwned,
    {
        let owner = self.owner;
        let name = collection.graphql_type();
        let fields = if collection == Collection::InferenceBackend {
            gents_documents::backend_metadata_fields()?
        } else {
            config_projection(collection, None)?.0
        };
        let response = self.txn
        .execute(&format!(
            "{{ {name}(filter: {{node_did: {{_eq: \"{}\"}}}}) {{ _docID _version {{ cid height fieldName }} {} }} }}",
            escape_graphql_string(owner),
            fields.join(" ")
        ))
        .await?;
        let rows = response
            .get("data")
            .and_then(|data| data.get(name))
            .and_then(serde_json::Value::as_array)
            .with_context(|| format!("{name} query did not return rows"))?;
        let mut result = RapidHashMap::new();
        for row in rows {
            let version =
                gents_store::graphql::document_composite_version(row, "runtime configuration")?
                    .context("runtime configuration has no composite version")?
                    .cid;
            let mut row = row.clone();
            row.as_object_mut()
                .context("config row is not an object")?
                .remove("_version");
            let doc_id = row
                .as_object_mut()
                .context("config row is not an object")?
                .remove("_docID")
                .and_then(|id| id.as_str().map(str::to_owned))
                .context("config row missing physical ID")?;
            anyhow::ensure!(!doc_id.is_empty(), "config row has empty physical ID");
            anyhow::ensure!(
                row.get("node_did").and_then(serde_json::Value::as_str) == Some(owner),
                "foreign {name} row escaped owner filter"
            );
            let id = row
                .get(collection.unique_field())
                .and_then(serde_json::Value::as_str)
                .filter(|id| !id.trim().is_empty())
                .with_context(|| format!("{name} missing logical key"))?
                .to_owned();
            if collection == Collection::InferenceBackend {
                if let Some(kind) = gents_inference::backends::registry::unknown_provider_kind(&row)
                {
                    tracing::warn!(
                        backend_id = id,
                        provider_kind = kind,
                        "skipping backend of a provider kind this build does not know"
                    );
                    unknown_kinds.insert(id, kind.to_owned());
                    continue;
                }
            }
            if collection == Collection::InferenceBackend {
                let metadata: gents_documents::InferenceBackendMetadata =
                    serde_json::from_value(row)?;
                row = serde_json::to_value(metadata.into_backend()?)?;
            }
            let (_, canonical) = config_projection(collection, Some(&row))?;
            let canonical = canonical.context("missing canonical config")?;
            let value = decode_record(name, &id, &canonical)?;
            self.bodies.insert(
                (collection, id.clone()),
                PlacementDocument {
                    doc_id: doc_id.clone(),
                    head: version.clone(),
                    value: canonical,
                },
            );
            anyhow::ensure!(
                result
                    .insert(
                        id.clone(),
                        DocumentRecord {
                            doc_id,
                            value,
                            version: Some(version)
                        }
                    )
                    .is_none(),
                "ambiguous {name} reference {id:?} for {owner:?}"
            );
        }
        Ok(result)
    }
}
