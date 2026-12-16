use super::{DocumentRecord, DocumentRuntimeView, TenantScopedMap};
use anyhow::{Context, Result};
use defra_node::Node as EmbeddedNode;
use gents_documents::{config_projection, PlacementDocument, PlacementDocuments};
use gents_store::collection::Collection;
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn};
use gents_store::graphql::escape_graphql_string;
use rapidhash::{HashMapExt, RapidHashMap, RapidHashSet};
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
                let mut decode = ViewDecoder {
                    data: response.get("data"),
                    owner: &owner,
                    unknown_kind_backends: RapidHashMap::new(),
                    bodies: PlacementDocuments::new(),
                };
                let principal = decode
                    .records(Collection::Node)?
                    .remove(&owner)
                    .context("scoped principal is missing")?;
                let revision_query = {
                    use gents_protocol::document_query::{
                        fields::node as fields, Filter, Query, Selection,
                    };
                    Query::select(Selection::new().field(fields::WORKSPACE_ROOT_REVISION))
                        .filter(Filter::eq(fields::NODE_DID, &owner))
                        .limit(1)
                        .render()
                };
                let revision_response = txn.run(&revision_query).await?;
                let workspace_root_revision =
                    gents_protocol::graphql::graphql_rows_from_response(&revision_response, "Node")
                        .into_iter()
                        .next()
                        .and_then(|row| {
                            row.get("workspace_root_revision")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_owned)
                        });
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
                    unknown_kind_backends: decode.unknown_kind_backends,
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
                filter_unauthorized_node_tier_records(txn, &owner, &mut view).await?;
                let metadata_docs = view
                    .backends
                    .iter()
                    .map(|(backend_id, record)| (backend_id.clone(), record.doc_id.clone()))
                    .collect::<RapidHashMap<_, _>>();
                view.backend_observations =
                    gents_inference::backends::registry::decode_backend_observations_from_data(
                        decode.data,
                        &owner,
                        &metadata_docs,
                    )?;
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

struct ViewDecoder<'a> {
    data: Option<&'a serde_json::Value>,
    owner: &'a str,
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
    unknown_kinds: &mut RapidHashMap<String, String>,
) -> Result<TenantScopedMap<T>>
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
        let tenant_id = row
            .as_object_mut()
            .and_then(|obj| obj.remove("tenant_id"))
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_else(|| gents_store::identity::DEFAULT_TENANT_ID.to_owned());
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
            if tenant_id.is_empty() {
                bodies.insert(
                    (collection, id.clone()),
                    PlacementDocument {
                        doc_id: doc_id.clone(),
                        head: version.clone(),
                        value: canonical,
                    },
                );
            }
        }
        anyhow::ensure!(
            result
                .insert_scoped(
                    tenant_id.clone(),
                    id.clone(),
                    DocumentRecord {
                        doc_id,
                        tenant_id: tenant_id.clone(),
                        value,
                        version: Some(version)
                    }
                )
                .is_none(),
            "ambiguous {name} reference {id:?} for {owner:?} in tenant {tenant_id:?}"
        );
    }
    Ok(result)
}

/// Drops any node-tier (`tenant_id == ""`) record in a tenant-scoped
/// collection whose cryptographic DefraDB `owner` is neither the hosting
/// Node DID, a `nodes#update` holder (`owner`/`administrator`), nor (for
/// non-`Agent`/non-`DefaultAgentSelection`/non-host-command config rows) a
/// verified node-tier `Agent`. Prevents a tenant actor from injecting raw
/// GraphQL documents with `tenant_id: ""` into node-tier runtime views.
async fn filter_unauthorized_node_tier_records(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    view: &mut DocumentRuntimeView,
) -> Result<()> {
    let node_doc_id = view.node.doc_id.clone();
    let node_owners = txn
        .document_owners("Node", std::slice::from_ref(&node_doc_id))
        .await?;
    let node_has_acp = node_owners.iter().any(|obs| obs.owner.is_some());
    if !node_has_acp {
        return Ok(());
    }

    let mut admin_cache: RapidHashMap<String, bool> = RapidHashMap::new();
    fn owner_is_node_admin(
        node_did: &str,
        admin_cache: &RapidHashMap<String, bool>,
        owner_did: Option<&identity::Did>,
    ) -> bool {
        let Some(did) = owner_did else {
            return false;
        };
        if did.as_str() == node_did {
            return true;
        }
        admin_cache.get(did.as_str()).copied().unwrap_or(false)
    }

    // Helper: populate `admin_cache` for every distinct owner DID observed in a batch.
    async fn resolve_owners_admin_standing<'a, I>(
        txn: &ConfigApplyTxn<'_>,
        node_did: &str,
        node_doc_id: &str,
        owners: I,
        admin_cache: &mut RapidHashMap<String, bool>,
    ) -> Result<()>
    where
        I: Iterator<Item = &'a identity::Did>,
    {
        let node_doc = node_doc_id.to_owned();
        for did in owners {
            if did.as_str() == node_did || admin_cache.contains_key(did.as_str()) {
                continue;
            }
            let allowed = txn
                .actor_holds_document_permission(
                    did,
                    "Node",
                    std::slice::from_ref(&node_doc),
                    defra_node::DocumentAccessMode::Named {
                        permission: "update".to_owned(),
                        node_permission: defra_node::NodePermission::DocumentUpdate,
                    },
                )
                .await
                .unwrap_or(false);
            admin_cache.insert(did.as_str().to_owned(), allowed);
        }
        Ok(())
    }

    // DefraDB caps each `document_owners` observation batch at 64 doc IDs.
    const OWNER_OBSERVATION_BATCH_SIZE: usize = 64;
    async fn observe_owners_batched(
        txn: &ConfigApplyTxn<'_>,
        collection: &str,
        doc_ids: &[String],
    ) -> Result<RapidHashMap<String, Option<identity::Did>>> {
        let mut by_doc = RapidHashMap::with_capacity(doc_ids.len());
        for chunk in doc_ids.chunks(OWNER_OBSERVATION_BATCH_SIZE) {
            let obs = txn.document_owners(collection, chunk).await?;
            for entry in obs {
                by_doc.insert(entry.doc_id, entry.owner);
            }
        }
        Ok(by_doc)
    }

    // 1. Filter `Agent` (`tenant_id == ""` requires node admin or hosting node).
    let node_agent_doc_ids: Vec<String> = view
        .agents
        .values()
        .filter(|r| r.tenant_id.is_empty())
        .map(|r| r.doc_id.clone())
        .collect();
    if !node_agent_doc_ids.is_empty() {
        let owner_by_doc =
            observe_owners_batched(txn, Collection::Agent.graphql_type(), &node_agent_doc_ids)
                .await?;
        resolve_owners_admin_standing(
            txn,
            node_did,
            &node_doc_id,
            owner_by_doc.values().filter_map(|o| o.as_ref()),
            &mut admin_cache,
        )
        .await?;
        view.agents.retain(|agent_did, record| {
            if !record.tenant_id.is_empty() {
                return true;
            }
            let allowed = owner_is_node_admin(
                node_did,
                &admin_cache,
                owner_by_doc
                    .get(record.doc_id.as_str())
                    .and_then(Option::as_ref),
            );
            if !allowed {
                tracing::warn!(
                    agent_did = %agent_did,
                    doc_id = %record.doc_id,
                    "dropping node-tier Agent owned by non-Node-admin actor"
                );
            }
            allowed
        });
    }

    let authorized_node_agents: RapidHashSet<String> = view
        .agents
        .iter()
        .filter(|(_, record)| record.tenant_id.is_empty())
        .map(|(agent_did, _)| agent_did.clone())
        .collect();

    // 2. Filter `DefaultAgentSelection` (`tenant_id == ""` requires node admin or hosting node).
    if let Some(selection) = view.default_selection.as_ref() {
        if selection.tenant_id.is_empty() {
            let obs = txn
                .document_owners(
                    "DefaultAgentSelection",
                    std::slice::from_ref(&selection.doc_id),
                )
                .await?;
            resolve_owners_admin_standing(
                txn,
                node_did,
                &node_doc_id,
                obs.iter().filter_map(|o| o.owner.as_ref()),
                &mut admin_cache,
            )
            .await?;
            let owner = obs.first().and_then(|o| o.owner.as_ref());
            if !owner_is_node_admin(node_did, &admin_cache, owner) {
                tracing::warn!(
                    doc_id = %selection.doc_id,
                    "dropping node-tier DefaultAgentSelection owned by non-Node-admin actor"
                );
                view.default_selection = None;
            }
        }
    }

    // 3. Filter remaining tenant-scoped collections.
    struct NodeTierFilter<'a, 't> {
        txn: &'a ConfigApplyTxn<'t>,
        node_did: &'a str,
        node_doc_id: &'a str,
        authorized_node_agents: &'a RapidHashSet<String>,
        admin_cache: &'a mut RapidHashMap<String, bool>,
    }

    impl NodeTierFilter<'_, '_> {
        async fn retain_authorized<T, F>(
            &mut self,
            collection: Collection,
            map: &mut TenantScopedMap<T>,
            require_node_admin: F,
        ) -> Result<()>
        where
            F: Fn(&T) -> bool,
        {
            let collection_name = collection.graphql_type();
            let doc_ids: Vec<String> = map
                .values()
                .filter(|r| r.tenant_id.is_empty())
                .map(|r| r.doc_id.clone())
                .collect();
            if doc_ids.is_empty() {
                return Ok(());
            }
            let owner_by_doc = observe_owners_batched(self.txn, collection_name, &doc_ids).await?;
            resolve_owners_admin_standing(
                self.txn,
                self.node_did,
                self.node_doc_id,
                owner_by_doc.values().filter_map(|o| o.as_ref()),
                self.admin_cache,
            )
            .await?;
            map.retain(|id, record| {
                if !record.tenant_id.is_empty() {
                    return true;
                }
                let owner = owner_by_doc
                    .get(record.doc_id.as_str())
                    .and_then(Option::as_ref);
                let allowed = match owner {
                    None => false,
                    Some(did) if did.as_str() == self.node_did => true,
                    Some(did) if self.admin_cache.get(did.as_str()).copied().unwrap_or(false) => {
                        true
                    }
                    Some(did) if !require_node_admin(&record.value) => {
                        self.authorized_node_agents.contains(did.as_str())
                    }
                    Some(_) => false,
                };
                if !allowed {
                    tracing::warn!(
                        collection = %collection_name,
                        logical_id = %id,
                        doc_id = %record.doc_id,
                        "dropping node-tier config document owned by unauthorized actor"
                    );
                }
                allowed
            });
            Ok(())
        }
    }

    let mut filter = NodeTierFilter {
        txn,
        node_did,
        node_doc_id: &node_doc_id,
        authorized_node_agents: &authorized_node_agents,
        admin_cache: &mut admin_cache,
    };
    filter
        .retain_authorized(Collection::AgentContext, &mut view.contexts, |_| false)
        .await?;
    filter
        .retain_authorized(Collection::Compaction, &mut view.compactions, |_| false)
        .await?;
    filter
        .retain_authorized(Collection::Tools, &mut view.tools, |_| false)
        .await?;
    filter
        .retain_authorized(Collection::AgentTarget, &mut view.agent_targets, |_| false)
        .await?;
    filter
        .retain_authorized(Collection::Skill, &mut view.skills, |_| false)
        .await?;
    filter
        .retain_authorized(
            Collection::DatastoreToolSurface,
            &mut view.datastore_tool_surfaces,
            |_| false,
        )
        .await?;
    filter
        .retain_authorized(
            Collection::InferenceProfile,
            &mut view.inference_profiles,
            |_| false,
        )
        .await?;
    filter
        .retain_authorized(
            Collection::InferenceSampling,
            &mut view.inference_sampling,
            |_| false,
        )
        .await?;
    filter
        .retain_authorized(
            Collection::InferenceExecution,
            &mut view.inference_execution,
            |_| false,
        )
        .await?;
    filter
        .retain_authorized(
            Collection::InferenceRetryPolicy,
            &mut view.inference_retry_policies,
            |_| false,
        )
        .await?;
    filter
        .retain_authorized(Collection::Task, &mut view.tasks, |task| {
            task.command.is_some() || !task.hooks.is_empty()
        })
        .await?;
    filter
        .retain_authorized(Collection::Schedule, &mut view.schedules, |_| false)
        .await?;
    filter
        .retain_authorized(Collection::Trigger, &mut view.triggers, |_| false)
        .await?;
    filter
        .retain_authorized(Collection::EventSource, &mut view.event_sources, |_| false)
        .await?;
    Ok(())
}
