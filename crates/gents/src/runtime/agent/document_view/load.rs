use super::{DocumentRecord, DocumentRuntimeView};
use anyhow::{Context, Result};
use defra_node::Node as EmbeddedNode;
use gents_documents::{config_projection, PlacementDocument, PlacementDocuments};
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;
use rapidhash::{HashMapExt, RapidHashMap};
use serde::de::DeserializeOwned;

const VIEW_COLLECTIONS: [Collection; 19] = [
    Collection::Node,
    Collection::DefaultAgentSelection,
    Collection::Agent,
    Collection::AgentContext,
    Collection::Compaction,
    Collection::Tools,
    Collection::AgentTarget,
    Collection::Skill,
    Collection::DatastoreToolSurface,
    Collection::InferenceProfile,
    Collection::InferenceSampling,
    Collection::InferenceExecution,
    Collection::InferenceRetryPolicy,
    Collection::InferenceBackend,
    Collection::Task,
    Collection::Schedule,
    Collection::Trigger,
    Collection::EventSource,
    Collection::ToolServiceRegistry,
];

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
    let mut roots = Vec::with_capacity(VIEW_COLLECTIONS.len() + 2);
    for collection in VIEW_COLLECTIONS {
        roots.push(collection_query_root(&owner, collection)?);
    }
    roots
        .push(gents_store::config_client::assignment_receiver::placement_floors_query_root(&owner));
    roots.push(gents_inference::backends::registry::backend_observations_query_root(&owner)?);
    let query = format!("{{ {} }}", roots.join(" "));

    let mut view = ConfigAccess::transact_local_readonly(
        node,
        Some(reader.clone()),
        "load_runtime_document_view",
        move |txn| {
            let owner = owner.clone();
            let query = query.clone();
            Box::pin(async move {
                let response = txn.execute(&query).await?;
                let data = response.get("data");
                let mut bodies = PlacementDocuments::new();
                let mut ignored_unknown_kinds = RapidHashMap::new();
                let mut principals = decode_collection_records_with_bodies(
                    data,
                    &owner,
                    Collection::Node,
                    &mut ignored_unknown_kinds,
                    Some(&mut bodies),
                )?;
                let principal = principals
                    .remove(&owner)
                    .context("scoped principal is missing")?;
                let mut unknown_kind_backends = RapidHashMap::new();
                let mut view = DocumentRuntimeView {
                    node: principal,
                    default_selection: decode_collection_records_with_bodies(
                        data,
                        &owner,
                        Collection::DefaultAgentSelection,
                        &mut ignored_unknown_kinds,
                        Some(&mut bodies),
                    )?
                    .remove(&owner),
                    agents: decode_collection_records_with_bodies(
                        data,
                        &owner,
                        Collection::Agent,
                        &mut ignored_unknown_kinds,
                        Some(&mut bodies),
                    )?,
                    contexts: decode_collection_records_with_bodies(
                        data,
                        &owner,
                        Collection::AgentContext,
                        &mut ignored_unknown_kinds,
                        Some(&mut bodies),
                    )?,
                    compactions: decode_collection_records_with_bodies(
                        data,
                        &owner,
                        Collection::Compaction,
                        &mut ignored_unknown_kinds,
                        Some(&mut bodies),
                    )?,
                    tools: decode_collection_records_with_bodies(
                        data,
                        &owner,
                        Collection::Tools,
                        &mut ignored_unknown_kinds,
                        Some(&mut bodies),
                    )?,
                    agent_targets: decode_collection_records_with_bodies(
                        data,
                        &owner,
                        Collection::AgentTarget,
                        &mut ignored_unknown_kinds,
                        Some(&mut bodies),
                    )?,
                    skills: decode_collection_records_with_bodies(
                        data,
                        &owner,
                        Collection::Skill,
                        &mut ignored_unknown_kinds,
                        Some(&mut bodies),
                    )?,
                    datastore_tool_surfaces: decode_collection_records_with_bodies(
                        data,
                        &owner,
                        Collection::DatastoreToolSurface,
                        &mut ignored_unknown_kinds,
                        Some(&mut bodies),
                    )?,
                    inference_profiles: decode_collection_records_with_bodies(
                        data,
                        &owner,
                        Collection::InferenceProfile,
                        &mut ignored_unknown_kinds,
                        Some(&mut bodies),
                    )?,
                    inference_sampling: decode_collection_records_with_bodies(
                        data,
                        &owner,
                        Collection::InferenceSampling,
                        &mut ignored_unknown_kinds,
                        Some(&mut bodies),
                    )?,
                    inference_execution: decode_collection_records_with_bodies(
                        data,
                        &owner,
                        Collection::InferenceExecution,
                        &mut ignored_unknown_kinds,
                        Some(&mut bodies),
                    )?,
                    inference_retry_policies: decode_collection_records_with_bodies(
                        data,
                        &owner,
                        Collection::InferenceRetryPolicy,
                        &mut ignored_unknown_kinds,
                        Some(&mut bodies),
                    )?,
                    backends: decode_collection_records_with_bodies(
                        data,
                        &owner,
                        Collection::InferenceBackend,
                        &mut unknown_kind_backends,
                        Some(&mut bodies),
                    )?,
                    tasks: decode_collection_records_with_bodies(
                        data,
                        &owner,
                        Collection::Task,
                        &mut ignored_unknown_kinds,
                        Some(&mut bodies),
                    )?,
                    schedules: decode_collection_records_with_bodies(
                        data,
                        &owner,
                        Collection::Schedule,
                        &mut ignored_unknown_kinds,
                        Some(&mut bodies),
                    )?,
                    triggers: decode_collection_records_with_bodies(
                        data,
                        &owner,
                        Collection::Trigger,
                        &mut ignored_unknown_kinds,
                        Some(&mut bodies),
                    )?,
                    event_sources: decode_collection_records_with_bodies(
                        data,
                        &owner,
                        Collection::EventSource,
                        &mut ignored_unknown_kinds,
                        Some(&mut bodies),
                    )?,
                    tool_services: decode_collection_records_with_bodies(
                        data,
                        &owner,
                        Collection::ToolServiceRegistry,
                        &mut ignored_unknown_kinds,
                        Some(&mut bodies),
                    )?,
                    backend_observations: RapidHashMap::new(),
                    unknown_kind_backends,
                    oauth_accounts: gents_inference::auth::credential::NodeOAuthAccounts::default(),
                    placement_floors: gents_store::config_client::assignment_receiver::parse_placement_floors_response(&response)?,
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
                let metadata_docs = view
                    .backends
                    .iter()
                    .map(|(backend_id, record)| (backend_id.clone(), record.doc_id.clone()))
                    .collect::<RapidHashMap<_, _>>();
                view.backend_observations =
                    gents_inference::backends::registry::decode_backend_observations_from_data(
                        data,
                        &owner,
                        &metadata_docs,
                    )?;
                let agents = view
                    .agents
                    .iter()
                    .map(|(agent_did, record)| (agent_did.clone(), record.doc_id.clone()))
                    .collect::<Vec<_>>();
                view.placement_bodies =
                    gents_documents::placement_bodies(txn, &owner, &agents, &bodies).await?;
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

fn collection_query_root(owner: &str, collection: Collection) -> Result<String> {
    let name = collection.graphql_type();
    let fields = if collection == Collection::InferenceBackend {
        gents_documents::backend_metadata_fields()?
    } else {
        config_projection(collection, None)?.0
    };
    Ok(format!(
        "{name}(filter: {{node_did: {{_eq: \"{}\"}}}}) {{ _docID _version {{ cid height fieldName }} {} }}",
        escape_graphql_string(owner),
        fields.join(" ")
    ))
}

pub(super) fn decode_collection_records<T>(
    data: Option<&serde_json::Value>,
    owner: &str,
    collection: Collection,
    unknown_kinds: &mut RapidHashMap<String, String>,
) -> Result<RapidHashMap<String, DocumentRecord<T>>>
where
    T: DeserializeOwned,
{
    decode_collection_records_with_bodies(data, owner, collection, unknown_kinds, None)
}

fn decode_collection_records_with_bodies<T>(
    data: Option<&serde_json::Value>,
    owner: &str,
    collection: Collection,
    unknown_kinds: &mut RapidHashMap<String, String>,
    mut bodies: Option<&mut PlacementDocuments>,
) -> Result<RapidHashMap<String, DocumentRecord<T>>>
where
    T: DeserializeOwned,
{
    let name = collection.graphql_type();
    let rows = data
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
            if let Some(kind) = gents_inference::backends::registry::unknown_provider_kind(&row) {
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
            let metadata: gents_documents::InferenceBackendMetadata = serde_json::from_value(row)?;
            row = serde_json::to_value(metadata.into_backend()?)?;
        }
        let (_, canonical) = config_projection(collection, Some(&row))?;
        let canonical = canonical.context("missing canonical config")?;
        let value = decode_record(name, &id, &canonical)?;
        if let Some(bodies) = bodies.as_deref_mut() {
            bodies.insert(
                (collection, id.clone()),
                PlacementDocument {
                    doc_id: doc_id.clone(),
                    head: version.clone(),
                    value: canonical,
                },
            );
        }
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
