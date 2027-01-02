use super::admission::admit_view;
use super::{DocumentRecord, DocumentRuntimeView, TenantScopedMap};
use anyhow::{Context, Result};
use defra_node::Node as EmbeddedNode;
use gents_documents::{
    config_projection, InferenceBackend, InferenceBackendObservation, PlacementDocument,
    PlacementDocuments,
};
use gents_store::collection::Collection;
use gents_store::config_client::configuration_admission::{observation_fault, ObservationFault};
use gents_store::config_client::{ConfigAccess, ConfigurationRows};
use gents_store::graphql::escape_graphql_string;
use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};
use serde::de::DeserializeOwned;

pub(super) const VIEW_COLLECTIONS: [Collection; 19] = [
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
                let mut response = txn.execute(&query).await?;
                let nothing_contained = RapidHashSet::new();
                let principal: DocumentRecord<gents_documents::Node> = ViewDecoder {
                    data: response.get("data"),
                    owner: &owner,
                    contained: &nothing_contained,
                    unknown_kind_backends: RapidHashMap::new(),
                    bodies: PlacementDocuments::new(),
                }
                .records(Collection::Node)?
                .remove(&owner)
                .context("scoped principal is missing")?;
                let mut admission =
                    ConfigurationRows::begin(txn, &owner, &principal.doc_id).await?;
                let contained = match response.get_mut("data") {
                    Some(data) => admit_view(&mut admission, data).await?,
                    None => RapidHashSet::new(),
                };
                let mut decode = ViewDecoder {
                    data: response.get("data"),
                    owner: &owner,
                    contained: &contained,
                    unknown_kind_backends: RapidHashMap::new(),
                    bodies: PlacementDocuments::new(),
                };
                let workspace_root_revision =
                    gents_session::surface_root::root_publication::read_workspace_root_revision_in_txn(
                        txn, &owner,
                    )
                    .await?
                    .flatten();
                let mut view = DocumentRuntimeView {
                    node: principal,
                    workspace_root_revision,
                    default_selection: decode
                        .scoped_records(Collection::DefaultAgentSelection)?
                        .remove_scoped(gents_store::identity::DEFAULT_TENANT_ID, &owner),
                    agents: decode.records(Collection::Agent)?,
                    contexts: decode.scoped_records(Collection::AgentContext)?,
                    compactions: decode.scoped_records(Collection::Compaction)?,
                    tools: decode.scoped_records(Collection::Tools)?,
                    agent_targets: decode.scoped_records(Collection::AgentTarget)?,
                    skills: decode.scoped_records(Collection::Skill)?,
                    datastore_tool_surfaces: decode
                        .scoped_records(Collection::DatastoreToolSurface)?,
                    inference_profiles: decode.scoped_records(Collection::InferenceProfile)?,
                    inference_sampling: decode.scoped_records(Collection::InferenceSampling)?,
                    inference_execution: decode.scoped_records(Collection::InferenceExecution)?,
                    inference_retry_policies: decode
                        .scoped_records(Collection::InferenceRetryPolicy)?,
                    backends: decode.records(Collection::InferenceBackend)?,
                    tasks: decode.scoped_records(Collection::Task)?,
                    schedules: decode.scoped_records(Collection::Schedule)?,
                    triggers: decode.scoped_records(Collection::Trigger)?,
                    event_sources: decode.scoped_records(Collection::EventSource)?,
                    tool_services: decode.records(Collection::ToolServiceRegistry)?,
                    backend_observations: RapidHashMap::new(),
                    unobservable_backends: RapidHashMap::new(),
                    contained_backends: RapidHashSet::new(),
                    unknown_kind_backends: decode.unknown_kind_backends,
                    oauth_accounts: gents_inference::auth::credential::NodeOAuthAccounts::default(),
                    has_oauth_broker: gents_inference::auth::credential::node_oauth_broker(node)
                        .is_some(),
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
                view.contained_backends = view
                    .backends
                    .values()
                    .map(|record| &record.doc_id)
                    .filter(|doc_id| contained.contains(*doc_id))
                    .cloned()
                    .collect();
                (view.backend_observations, view.unobservable_backends) =
                    backend_observations(decode.data, &owner, &contained, &mut view.backends)?;
                let agents = view
                    .agents
                    .iter()
                    .map(|(agent_did, record)| (agent_did.clone(), record.doc_id.clone()))
                    .collect::<Vec<_>>();
                view.placement_bodies =
                    gents_documents::placement_bodies(txn, &owner, &agents, &decode.bodies).await?;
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

type BackendRecords = RapidHashMap<String, DocumentRecord<InferenceBackend>>;

/// The observation of each backend, and the backends left out because of
/// theirs (Lean `Identity.ConfigurationAdmission.observationFault`).
pub(super) fn backend_observations(
    data: Option<&serde_json::Value>,
    owner: &str,
    contained: &RapidHashSet<String>,
    backends: &mut BackendRecords,
) -> Result<(
    RapidHashMap<String, InferenceBackendObservation>,
    BackendRecords,
)> {
    let name = gents_protocol::schemas::INFERENCE_BACKEND_OBSERVATION_NAME;
    let rows = data
        .and_then(|data| data.get(name))
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let is_contained = |row: &serde_json::Value| {
        row["_docID"]
            .as_str()
            .is_some_and(|doc_id| contained.contains(doc_id))
    };
    let mut observations = RapidHashMap::new();
    let mut unreadable = Vec::new();
    for (backend_id, record) in backends.iter() {
        let metadata_doc = RapidHashMap::from_iter([(backend_id.clone(), record.doc_id.clone())]);
        let decode = |data: Option<&serde_json::Value>| {
            gents_inference::backends::registry::decode_backend_observations_from_data(
                data,
                owner,
                &metadata_doc,
            )
        };
        let of_backend =
            |row: &&serde_json::Value| row["backend_id"].as_str() == Some(backend_id.as_str());
        let backend_contained = contained.contains(&record.doc_id);
        let mut found = decode(data);
        if let Err(error) = &found {
            let observation_contained = rows.iter().filter(of_backend).any(is_contained);
            if observation_fault(observation_contained, backend_contained)
                == ObservationFault::LeaveObservation
            {
                tracing::warn!(%error, backend_id, "leaving out an observation that does not describe its backend");
                let kept = rows
                    .iter()
                    .filter(|row| of_backend(row) && !is_contained(row))
                    .collect::<Vec<_>>();
                found = decode(Some(&serde_json::json!({ name: kept })));
            }
        }
        match found {
            Ok(found) => observations.extend(found),
            Err(error)
                if observation_fault(false, backend_contained)
                    == ObservationFault::LeaveBackend =>
            {
                tracing::warn!(%error, backend_id, "leaving out a backend with an unreadable observation");
                unreadable.push(backend_id.clone());
            }
            Err(error) => return Err(error),
        }
    }
    let left_out = unreadable
        .into_iter()
        .filter_map(|backend_id| backends.remove_entry(&backend_id))
        .collect();
    Ok((observations, left_out))
}

struct ViewDecoder<'a> {
    data: Option<&'a serde_json::Value>,
    owner: &'a str,
    contained: &'a RapidHashSet<String>,
    unknown_kind_backends: RapidHashMap<String, String>,
    bodies: PlacementDocuments,
}

impl ViewDecoder<'_> {
    fn records<T>(
        &mut self,
        collection: Collection,
    ) -> Result<RapidHashMap<String, DocumentRecord<T>>>
    where
        T: DeserializeOwned,
    {
        let scoped = decode_collection_records_with_bodies(
            self.data,
            self.owner,
            collection,
            self.contained,
            &mut self.unknown_kind_backends,
            Some(&mut self.bodies),
        )?;
        let mut out = RapidHashMap::new();
        for ((_, id), record) in scoped.0 {
            anyhow::ensure!(
                out.insert(id.clone(), record).is_none(),
                "ambiguous {} reference {id:?} for {:?}",
                collection.graphql_type(),
                self.owner
            );
        }
        Ok(out)
    }

    fn scoped_records<T>(&mut self, collection: Collection) -> Result<TenantScopedMap<T>>
    where
        T: DeserializeOwned,
    {
        decode_collection_records_with_bodies(
            self.data,
            self.owner,
            collection,
            self.contained,
            &mut self.unknown_kind_backends,
            Some(&mut self.bodies),
        )
    }
}

fn collection_query_root(owner: &str, collection: Collection) -> Result<String> {
    let name = collection.graphql_type();
    let fields = if collection == Collection::InferenceBackend {
        gents_documents::backend_metadata_fields()?
    } else {
        config_projection(collection, None)?.0
    };
    let tenant_field = if gents_documents::collection_supports_tenant_id(collection) {
        "tenant_id "
    } else {
        ""
    };
    Ok(format!(
        "{name}(filter: {{node_did: {{_eq: \"{}\"}}}}) {{ _docID _version {{ cid height fieldName }} {tenant_field}{} }}",
        escape_graphql_string(owner),
        fields.join(" ")
    ))
}

pub(super) fn decode_collection_records<T>(
    data: Option<&serde_json::Value>,
    owner: &str,
    collection: Collection,
    contained: &RapidHashSet<String>,
    unknown_kinds: &mut RapidHashMap<String, String>,
) -> Result<TenantScopedMap<T>>
where
    T: DeserializeOwned,
{
    decode_collection_records_with_bodies(data, owner, collection, contained, unknown_kinds, None)
}

fn decode_collection_records_with_bodies<T>(
    data: Option<&serde_json::Value>,
    owner: &str,
    collection: Collection,
    contained: &RapidHashSet<String>,
    unknown_kinds: &mut RapidHashMap<String, String>,
    mut bodies: Option<&mut PlacementDocuments>,
) -> Result<TenantScopedMap<T>>
where
    T: DeserializeOwned,
{
    let name = collection.graphql_type();
    let rows = data
        .and_then(|data| data.get(name))
        .and_then(serde_json::Value::as_array)
        .with_context(|| format!("{name} query did not return rows"))?;
    let mut result = TenantScopedMap::new();
    for row in rows {
        let doc_id = row
            .get("_docID")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let decoded = match decode_row::<T>(row, owner, collection, unknown_kinds) {
            Ok(Some(decoded)) => decoded,
            Ok(None) => continue,
            Err(error) if contained.contains(doc_id) => {
                tracing::warn!(
                    collection = name,
                    doc_id,
                    %error,
                    "leaving out a configuration row that cannot be decoded"
                );
                continue;
            }
            Err(error) => return Err(error),
        };
        let DecodedRow {
            id,
            record,
            canonical,
        } = decoded;
        let tenant_id = record.tenant_id.clone();
        if let Some(existing) = result.get_for_tenant(&tenant_id, &id) {
            if contained.contains(&record.doc_id) {
                tracing::warn!(
                    collection = name,
                    doc_id,
                    "leaving out a repeated configuration row"
                );
                continue;
            }
            anyhow::ensure!(
                contained.contains(&existing.doc_id),
                "ambiguous {name} reference {id:?} for {owner:?} in tenant {tenant_id:?}"
            );
        }
        if let Some(bodies) = bodies.as_deref_mut() {
            if tenant_id.is_empty() {
                bodies.insert(
                    (collection, id.clone()),
                    PlacementDocument {
                        doc_id: record.doc_id.clone(),
                        head: record.version.clone().unwrap_or_default(),
                        value: canonical,
                    },
                );
            }
        }
        result.insert_scoped(tenant_id, id, record);
    }
    Ok(result)
}

struct DecodedRow<T> {
    id: String,
    record: DocumentRecord<T>,
    canonical: serde_json::Value,
}

/// `None` for a backend of a provider kind this build does not know.
fn decode_row<T>(
    row: &serde_json::Value,
    owner: &str,
    collection: Collection,
    unknown_kinds: &mut RapidHashMap<String, String>,
) -> Result<Option<DecodedRow<T>>>
where
    T: DeserializeOwned,
{
    let name = collection.graphql_type();
    let version = gents_store::graphql::document_composite_version(row, "runtime configuration")?
        .context("runtime configuration has no composite version")?
        .cid;
    let mut row = row.clone();
    let fields = row.as_object_mut().context("config row is not an object")?;
    fields.remove("_version");
    let doc_id = fields
        .remove("_docID")
        .and_then(|id| id.as_str().map(str::to_owned))
        .context("config row missing physical ID")?;
    let tenant_id = fields
        .remove("tenant_id")
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| gents_store::identity::DEFAULT_TENANT_ID.to_owned());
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
            return Ok(None);
        }
        let metadata: gents_documents::InferenceBackendMetadata = serde_json::from_value(row)?;
        row = serde_json::to_value(metadata.into_backend()?)?;
    }
    let (_, canonical) = config_projection(collection, Some(&row))?;
    let canonical = canonical.context("missing canonical config")?;
    let value = decode_record(name, &id, &canonical)?;
    Ok(Some(DecodedRow {
        id,
        record: DocumentRecord {
            doc_id,
            tenant_id,
            value,
            version: Some(version),
        },
        canonical,
    }))
}
