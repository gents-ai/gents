//! Configuration closure over the authenticated actor's transaction snapshot.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{ensure, Context, Result};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::config_projection;
use gents_store::collection::Collection;
use gents_store::config_client::ConfigApplyTxn;
use gents_store::graphql::escape_graphql_string;

use super::*;

#[derive(Debug, thiserror::Error)]
#[error(
    "{} {id} field {field} references missing {} {target_id:?} within node_did {node_did}",
    collection.graphql_type(),
    target.graphql_type()
)]
pub struct MissingReference {
    pub collection: Collection,
    pub id: String,
    pub field: String,
    pub target: Collection,
    pub target_id: String,
    pub node_did: String,
}

impl MissingReference {
    /// The missing reference an erased error carries as its root or as a context value.
    pub fn in_error(error: &anyhow::Error) -> Option<&Self> {
        error.downcast_ref::<Self>()
    }
}

/// Documents within one snapshot that reference an application collection.
#[derive(Debug, Default)]
pub struct ApplicationCollectionUsers {
    pub surfaces: SurfaceTools,
    pub sources: Vec<String>,
    pub pages: Vec<(String, Vec<String>)>,
}

/// Canonical configuration visible for one node; observations are never selected.
#[derive(Debug, Clone, Default)]
pub struct ConfigReferences {
    node_did: String,
    documents: BTreeMap<(Collection, String), Value>,
    scoped_documents: BTreeMap<(Collection, String, String), Value>,
}

/// One canonical reference edge: `field` of the source document names `id` in
/// `collection`. Blank IDs are reported so callers can reject them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequiredReference {
    pub collection: Collection,
    pub id: String,
    pub field: &'static str,
}

/// Tool names by the `DatastoreToolSurface` that holds them.
pub(crate) type SurfaceTools = BTreeMap<String, Vec<String>>;

impl ConfigReferences {
    pub fn documents(&self) -> impl Iterator<Item = (&(Collection, String), &Value)> {
        self.documents.iter()
    }

    /// Returns the non-empty `tenant_id` for `(collection, id)` from the
    /// scoped document table (before tenant metadata was stripped from the
    /// canonical document body), or `None` for node-tier / absent records.
    pub fn tenant_id_for(&self, collection: Collection, id: &str) -> Option<&str> {
        let mut found: Option<&str> = None;
        for (col, tenant_id, doc_id) in self.scoped_documents.keys() {
            if *col == collection && doc_id == id {
                if !tenant_id.is_empty() {
                    found = Some(tenant_id.as_str());
                } else if found.is_none() {
                    found = Some("");
                }
            }
        }
        found.filter(|tid| !tid.is_empty())
    }

    pub fn from_documents(
        node_did: &str,
        documents: impl IntoIterator<Item = (Collection, Value)>,
    ) -> Result<Self> {
        ensure!(
            !node_did.trim().is_empty(),
            "configuration requires node_did"
        );
        let mut snapshot = Self {
            node_did: node_did.to_owned(),
            documents: BTreeMap::new(),
            scoped_documents: BTreeMap::new(),
        };
        for (collection, value) in documents {
            let value = config_projection(collection, Some(&value))?
                .1
                .context("missing canonical projection")?;
            ensure!(
                value["node_did"].as_str() == Some(node_did),
                "{} configuration owner does not match {node_did:?}",
                collection.graphql_type()
            );
            let id = value[collection.unique_field()]
                .as_str()
                .filter(|id| !id.trim().is_empty())
                .context("configuration requires logical ID")?
                .to_owned();
            let tenant_id =
                if crate::desired_state::projection::collection_supports_tenant_id(collection) {
                    value
                        .get("tenant_id")
                        .and_then(Value::as_str)
                        .unwrap_or(gents_store::identity::DEFAULT_TENANT_ID)
                        .to_owned()
                } else {
                    gents_store::identity::DEFAULT_TENANT_ID.to_owned()
                };
            let value = crate::desired_state::projection::strip_tenant_metadata(&value);
            ensure!(
                snapshot
                    .scoped_documents
                    .insert((collection, tenant_id.clone(), id.clone()), value.clone())
                    .is_none(),
                "multiple live {} documents share owner {node_did:?}, tenant {tenant_id:?}, and ID {id:?}",
                collection.graphql_type()
            );
            if tenant_id.is_empty() || !snapshot.documents.contains_key(&(collection, id.clone())) {
                snapshot.documents.insert((collection, id), value);
            }
        }
        Ok(snapshot)
    }

    pub async fn load_in_txn(txn: &ConfigApplyTxn<'_>, node_did: &str) -> Result<Self> {
        ensure!(
            !node_did.trim().is_empty(),
            "configuration requires node_did"
        );
        let escaped = escape_graphql_string(node_did);
        let mut selections = Vec::with_capacity(Collection::ALL.len());
        for collection in Collection::ALL {
            let name = collection.graphql_type();
            let fields = if collection == Collection::InferenceBackend {
                super::backend_metadata_fields()?
            } else {
                config_projection(collection, None)?.0
            }
            .join(" ");
            let tenant_field =
                if crate::desired_state::projection::collection_supports_tenant_id(collection) {
                    "tenant_id "
                } else {
                    ""
                };
            selections.push(format!(
                r#"{name}(filter: {{ node_did: {{ _eq: "{escaped}" }} }}) {{ _docID {tenant_field}{fields} }}"#
            ));
        }
        let names = Collection::ALL.map(|collection| collection.graphql_type());
        let (mut response, contained) = txn
            .admitted_configuration(node_did, &format!("{{ {} }}", selections.join(" ")), &names)
            .await?;
        let data = response
            .get_mut("data")
            .context("configuration query did not return data")?;
        let mut documents = Vec::new();
        for collection in Collection::ALL {
            let name = collection.graphql_type();
            let rows = data
                .get_mut(name)
                .and_then(Value::as_array_mut)
                .with_context(|| format!("{name} configuration query did not return rows"))?;
            crate::desired_state::read::keep_own_twins(txn, collection, rows).await?;
            for row in rows {
                let doc_id = row
                    .as_object_mut()
                    .and_then(|row| row.remove("_docID"))
                    .and_then(|doc_id| doc_id.as_str().map(str::to_owned));
                if doc_id.is_some_and(|doc_id| contained.contains(&doc_id))
                    && !names_its_document(collection, row)
                {
                    tracing::warn!(
                        collection = name,
                        "leaving out an unreadable configuration row"
                    );
                    continue;
                }
                let value = if collection == Collection::InferenceBackend {
                    let metadata: InferenceBackendMetadata = serde_json::from_value(row.clone())
                        .context("decoding backend metadata in configuration references")?;
                    serde_json::to_value(metadata.into_backend()?)?
                } else {
                    row.clone()
                };
                documents.push((collection, value));
            }
        }
        Self::from_documents(node_did, documents)
    }

    pub(crate) fn from_scoped_documents(
        node_did: &str,
        documents: impl IntoIterator<Item = ((Collection, String, String), Value)>,
    ) -> Result<Self> {
        let mut snapshot = Self {
            node_did: node_did.to_owned(),
            documents: BTreeMap::new(),
            scoped_documents: BTreeMap::new(),
        };
        for ((collection, tenant_id, id), value) in documents {
            let value = crate::desired_state::projection::strip_tenant_metadata(&value);
            ensure!(
                snapshot
                    .scoped_documents
                    .insert((collection, tenant_id.clone(), id.clone()), value.clone())
                    .is_none(),
                "multiple live {} documents share owner {node_did:?}, tenant {tenant_id:?}, and ID {id:?}",
                collection.graphql_type()
            );
            if tenant_id.is_empty() || !snapshot.documents.contains_key(&(collection, id.clone())) {
                snapshot.documents.insert((collection, id), value);
            }
        }
        Ok(snapshot)
    }

    pub fn scoped_documents(
        &self,
    ) -> impl Iterator<Item = (&(Collection, String, String), &Value)> {
        self.scoped_documents.iter()
    }

    pub fn profile_with_backend(
        &self,
        profile_id: &str,
    ) -> Result<Option<(InferenceProfile, InferenceBackend)>> {
        let Some(profile) = self
            .documents
            .get(&(Collection::InferenceProfile, profile_id.to_owned()))
        else {
            return Ok(None);
        };
        let profile: InferenceProfile = decode(profile)?;
        let backend = self
            .documents
            .get(&(Collection::InferenceBackend, profile.backend_id.clone()))
            .with_context(|| format!("profile {profile_id} references a missing backend"))?;
        Ok(Some((profile, decode(backend)?)))
    }

    pub(crate) fn profiles_on_backend(&self, backend_id: &str) -> Vec<String> {
        self.documents
            .iter()
            .filter(|((collection, _), value)| {
                *collection == Collection::InferenceProfile
                    && value["backend_id"].as_str() == Some(backend_id)
            })
            .map(|((_, id), _)| id.clone())
            .collect()
    }

    pub fn agent_profiles(&self, agent_did: &str) -> Vec<String> {
        let get = |collection: Collection, id: Option<&str>| {
            self.documents.get(&(collection, id?.to_owned()))
        };
        let Some(agent) = get(Collection::Agent, Some(agent_did)) else {
            return Vec::new();
        };
        let compaction = get(Collection::AgentContext, agent["context_id"].as_str())
            .and_then(|context| get(Collection::Compaction, context["compaction_id"].as_str()))
            .and_then(|compaction| compaction["inference_profile_id"].as_str());
        let mut profiles: Vec<String> = agent["inference_profile_id"]
            .as_str()
            .into_iter()
            .map(str::to_owned)
            .collect();
        if let Some(compaction) = compaction.filter(|id| !profiles.iter().any(|own| own == id)) {
            profiles.push(compaction.to_owned());
        }
        profiles
    }

    pub fn agents_on_profile(&self, profile_id: &str) -> Vec<String> {
        self.documents
            .keys()
            .filter(|(collection, id)| {
                *collection == Collection::Agent
                    && self.agent_profiles(id).iter().any(|own| own == profile_id)
            })
            .map(|(_, id)| id.clone())
            .collect()
    }

    /// Unresolvable links are omitted here; publication validates the full
    /// retained candidate before this snapshot is read.
    pub(crate) fn outcome_event_deliveries(&self) -> Vec<(String, String, String, String, bool)> {
        self.documents
            .iter()
            .filter(|((collection, _), _)| *collection == Collection::Trigger)
            .filter_map(|(_, value)| {
                let trigger: Trigger = decode(value).ok()?;
                let TriggerSource::Event { event_source_id } = &trigger.source else {
                    return None;
                };
                let task: Task = decode(
                    self.documents
                        .get(&(Collection::Task, trigger.task_id.clone()))?,
                )
                .ok()?;
                let source: EventSource = decode(
                    self.documents
                        .get(&(Collection::EventSource, event_source_id.clone()))?,
                )
                .ok()?;
                let per_document = source.group.is_none();
                task.emit_outcome.then(|| {
                    (
                        trigger.trigger_id.clone(),
                        task.task_id.clone(),
                        event_source_id.clone(),
                        source.source_collection,
                        per_document,
                    )
                })
            })
            .collect()
    }

    /// The retained documents that name application collection `name`: each
    /// `DatastoreToolSurface` holding an entry on it (with those entries' tool
    /// names), each `EventSource` reading it, and each `Page` whose `data`
    /// grants reference one of those surface tools.
    pub fn application_collection_users(&self, name: &str) -> Result<ApplicationCollectionUsers> {
        let mut surfaces = BTreeMap::new();
        let mut sources = Vec::new();
        for ((collection, id), value) in &self.documents {
            match collection {
                Collection::DatastoreToolSurface => {
                    let tools: Vec<String> = decode::<DatastoreToolSurfaceDocument>(value)?
                        .entries
                        .unwrap_or_default()
                        .iter()
                        .filter(|entry| entry.collection() == name)
                        .map(|entry| entry.tool_name().to_owned())
                        .collect();
                    if !tools.is_empty() {
                        surfaces.insert(id.clone(), tools);
                    }
                }
                Collection::EventSource
                    if decode::<EventSource>(value)?.source_collection == name =>
                {
                    sources.push(id.clone());
                }
                _ => {}
            }
        }
        let mut pages = Vec::new();
        if !surfaces.is_empty() {
            for ((collection, id), value) in &self.documents {
                if *collection != Collection::Page {
                    continue;
                }
                let page: PageDocument = decode(value)?;
                let mut grants = Vec::new();
                for grant in page.data.as_deref().unwrap_or(&[]) {
                    if let Some(tools) = surfaces.get(&grant.surface) {
                        let matched: Vec<_> = grant
                            .tools
                            .iter()
                            .filter(|tool| tools.iter().any(|used| used == *tool))
                            .cloned()
                            .collect();
                        if !matched.is_empty() {
                            grants.push(format!("{}: {matched:?}", grant.surface));
                        }
                    }
                }
                if !grants.is_empty() {
                    pages.push((id.clone(), grants));
                }
            }
        }
        Ok(ApplicationCollectionUsers {
            surfaces,
            sources,
            pages,
        })
    }

    pub fn validate(&self) -> Result<()> {
        for ((collection, tenant_id, _), document) in &self.scoped_documents {
            self.validate_document_as_in_tenant(*collection, tenant_id, document, true)?;
        }
        Ok(())
    }

    /// Validate changed documents and their visible direct consumers. Native
    /// actor-scoped reads do not establish whether hidden consumers exist.
    pub(crate) fn validate_affected(&self, changed: &BTreeSet<(Collection, String)>) -> Result<()> {
        let changed_collections: rapidhash::RapidHashSet<Collection> =
            changed.iter().map(|(collection, _)| *collection).collect();
        for ((collection, tenant_id, id), document) in &self.scoped_documents {
            let is_changed = changed.contains(&(*collection, id.clone()));
            if is_changed {
                self.validate_document_as_in_tenant(*collection, tenant_id, document, true)?;
                continue;
            }
            if !referenced_collections(*collection)
                .iter()
                .any(|target| changed_collections.contains(target))
            {
                continue;
            }
            let references = self.required_references(*collection, document)?;
            if references
                .iter()
                .any(|reference| changed.contains(&(reference.collection, reference.id.clone())))
            {
                self.validate_document_as_in_tenant(*collection, tenant_id, document, false)?;
            }
        }
        Ok(())
    }

    /// The profile's dictionaries in the order it names them, resolved into
    /// the script a conversation would run. Every one must be present: a write
    /// that leaves one out is refused by the reference check first.
    fn voice_script(&self, profile: &VoiceProfile) -> Result<Option<VoiceScript>> {
        if profile.dictionary_ids.is_empty() {
            return Ok(None);
        }
        let mut layered = Vec::with_capacity(profile.dictionary_ids.len());
        for id in &profile.dictionary_ids {
            let value = self
                .documents
                .get(&(Collection::VoiceDictionary, id.clone()))
                .with_context(|| {
                    format!(
                        "voice profile {} names dictionary {id:?}",
                        profile.voice_profile_id
                    )
                })?;
            layered.push(decode::<VoiceDictionary>(value)?);
        }
        Ok(Some(VoiceScript::resolve(&layered)?))
    }

    /// Refuses a profile whose layered script a conversation could not run.
    fn validate_layered_voice(&self, profile: &VoiceProfile) -> Result<()> {
        if let Some(script) = self.voice_script(profile)? {
            script.compile()?;
            return Ok(());
        }
        ensure!(
            !profile.dictionary_ids.is_empty(),
            "voice profile {} names no dictionaries",
            profile.voice_profile_id
        );
        Ok(())
    }

    fn required_references(
        &self,
        collection: Collection,
        value: &Value,
    ) -> Result<Vec<RequiredReference>> {
        references_of(collection, value, &self.node_did)
    }

    /// The first retained document that requires one of `removed`.
    pub fn referrer_of_removed(
        &self,
        removed: &BTreeSet<(Collection, String)>,
    ) -> Result<Option<MissingReference>> {
        for ((collection, id), document) in &self.documents {
            if removed.contains(&(*collection, id.clone())) {
                continue;
            }
            for reference in self.required_references(*collection, document)? {
                if removed.contains(&(reference.collection, reference.id.clone())) {
                    return Ok(Some(MissingReference {
                        collection: *collection,
                        id: id.clone(),
                        field: reference.field.to_owned(),
                        target: reference.collection,
                        target_id: reference.id,
                        node_did: self.node_did.clone(),
                    }));
                }
            }
        }
        Ok(None)
    }

    pub fn validate_removal(&self, collection: Collection, id: &str) -> Result<()> {
        let mut candidate = self.clone();
        ensure!(
            candidate
                .documents
                .remove(&(collection, id.to_owned()))
                .is_some(),
            "configuration selected for removal does not exist"
        );
        candidate.scoped_documents.remove(&(
            collection,
            gents_store::identity::DEFAULT_TENANT_ID.to_owned(),
            id.to_owned(),
        ));
        for ((kind, tenant_id, _), document) in &self.scoped_documents {
            candidate.validate_document_as_in_tenant(*kind, tenant_id, document, false)?;
        }
        Ok(())
    }

    pub fn validate_document(&self, collection: Collection, value: &Value) -> Result<()> {
        let doc_tenant =
            if crate::desired_state::projection::collection_supports_tenant_id(collection) {
                value
                    .get("tenant_id")
                    .and_then(Value::as_str)
                    .unwrap_or(gents_store::identity::DEFAULT_TENANT_ID)
            } else {
                gents_store::identity::DEFAULT_TENANT_ID
            };
        let stripped = crate::desired_state::projection::strip_tenant_metadata(value);
        self.validate_document_as_in_tenant(collection, doc_tenant, &stripped, true)
    }

    /// `written` holds a document to the rules only a create or an edit
    /// meets; a stored consumer re-checked beside it is held to its shape.
    fn validate_document_as_in_tenant(
        &self,
        collection: Collection,
        doc_tenant: &str,
        value: &Value,
        written: bool,
    ) -> Result<()> {
        ensure!(
            value["node_did"].as_str() == Some(&self.node_did),
            "{} configuration owner does not match reference scope",
            collection.graphql_type()
        );
        let id = value[collection.unique_field()]
            .as_str()
            .filter(|id| !id.trim().is_empty())
            .context("configuration requires logical ID")?;
        for reference in self.required_references(collection, value)? {
            let target = reference.collection;
            let target_id = &reference.id;
            let field = reference.field;
            ensure!(
                !target_id.trim().is_empty(),
                "{} {id} field {field} has a blank reference ID",
                collection.graphql_type()
            );
            let target_present = self.scoped_documents.contains_key(&(
                target,
                doc_tenant.to_owned(),
                target_id.to_owned(),
            )) || (matches!(
                target,
                Collection::InferenceBackend | Collection::ToolServiceRegistry
            ) && self.scoped_documents.contains_key(&(
                target,
                gents_store::identity::DEFAULT_TENANT_ID.to_owned(),
                target_id.to_owned(),
            )));
            if !target_present {
                return Err(MissingReference {
                    collection,
                    id: id.to_owned(),
                    field: field.to_owned(),
                    target,
                    target_id: target_id.to_owned(),
                    node_did: self.node_did.clone(),
                }
                .into());
            }
        }
        match collection {
            Collection::Node => {
                let doc: crate::Node = decode(value)?;
                crate::memory_chunking::MemoryCuts::resolve(doc.memory_chunking.as_ref())?;
            }
            Collection::DefaultAgentSelection => {
                let doc: DefaultAgentSelection = decode(value)?;
                if let Some(default) = doc.selected() {
                    let agent: Agent = decode(
                        self.scoped_documents
                            .get(&(Collection::Agent, doc_tenant.to_owned(), default.to_owned()))
                            .with_context(|| {
                                format!("default agent {default:?} of {} missing", self.node_did)
                            })?,
                    )?;
                    ensure!(
                        agent.enabled,
                        "Agent {default:?} is the default agent of {} and must be \
                         enabled; enable it or choose another default first",
                        self.node_did
                    );
                }
            }
            Collection::Agent => decode::<Agent>(value)?.validate()?,
            Collection::AgentContext => {}
            Collection::Compaction => {
                let doc: CompactionConfig = decode(value)?;
                doc.validate()?;
            }
            Collection::Tools => {
                let doc: Tools = decode(value)?;
                if written {
                    doc.validate()?;
                } else {
                    doc.validate_stored()?;
                }
                let surfaces = self
                    .scoped_documents
                    .iter()
                    .filter(|((collection, t, _), _)| {
                        *collection == Collection::DatastoreToolSurface && t == doc_tenant
                    })
                    .map(|(_, value)| decode::<DatastoreToolSurfaceDocument>(value))
                    .collect::<Result<Vec<_>>>()?;
                let merged = merge_datastore_tool_surfaces(&doc, &surfaces)?;
                let cli_names = doc
                    .host
                    .as_ref()
                    .into_iter()
                    .flat_map(|host| host.cli.iter().map(|tool| tool.name.clone()))
                    .collect::<Vec<_>>();
                validate_surface_tool_names(
                    &merged.write_tools,
                    &merged.update_tools,
                    &merged.delete_tools,
                    &merged.query_tools,
                    &cli_names,
                    &[],
                )?;
                let targets = self
                    .scoped_documents
                    .iter()
                    .filter(|((collection, t, _), _)| {
                        *collection == Collection::AgentTarget && t == doc_tenant
                    })
                    .map(|(_, value)| decode::<AgentTargetDocument>(value))
                    .collect::<Result<Vec<_>>>()?;
                AgentToolConfig::from_document_with_targets(&doc, &targets)?;
            }
            Collection::AgentTarget => {
                let doc: AgentTargetDocument = decode(value)?;
                ensure!(
                    !doc.target_node_did.trim().is_empty() && !doc.agent_did.trim().is_empty(),
                    "AgentTarget {id} requires target_node_did and agent_did"
                );
            }
            Collection::InferenceProfile => {
                let doc: InferenceProfile = decode(value)?;
                doc.validate()?;
            }
            Collection::InferenceExecution => {
                let doc: InferenceExecution = decode(value)?;
                doc.validate()?;
            }
            Collection::InferenceBackend => decode::<InferenceBackend>(value)?.validate()?,
            Collection::InferenceSampling => decode::<InferenceSampling>(value)?.validate()?,
            Collection::InferenceRetryPolicy => {
                decode::<InferenceRetryPolicy>(value)?.validate()?
            }
            Collection::DatastoreToolSurface => {
                for entry in decode::<DatastoreToolSurfaceDocument>(value)?
                    .entries
                    .unwrap_or_default()
                {
                    entry.validate()?;
                }
            }
            Collection::ProjectionAcpBinding => {
                let doc: ProjectionAcpBinding = decode(value)?;
                doc.validate()?;
            }
            Collection::Task => {
                let task: Task = decode(value)?;
                task.validate()?;
            }
            Collection::Trigger => {
                let doc: Trigger = decode(value)?;
                let task: Task = decode(
                    self.scoped_documents
                        .get(&(Collection::Task, doc_tenant.to_owned(), doc.task_id.clone()))
                        .context("trigger task missing")?,
                )?;
                doc.validate_options(task.command.is_some())?;
                if task.command.is_some() {
                    let kind = match &doc.source {
                        TriggerSource::Schedule { .. } => {
                            crate::task_delivery::TriggerKind::Schedule
                        }
                        TriggerSource::Event { .. } => crate::task_delivery::TriggerKind::Event,
                    };
                    crate::task_delivery::validate_command_delivery(
                        kind,
                        doc.session_id_template.is_some(),
                    )
                    .with_context(|| {
                        format!(
                            "trigger {} fires command Task {}",
                            doc.trigger_id, task.task_id
                        )
                    })?;
                }
                let forbidden: &[&str] = match &doc.source {
                    TriggerSource::Schedule { .. } => {
                        // The fire-time owner, so publication refuses exactly
                        // what every schedule fire would error on.
                        crate::task_delivery::validate_task_delivery_options(
                            crate::task_delivery::TriggerKind::Schedule,
                            task.emit_outcome,
                            doc.concurrency.unwrap_or_default(),
                            doc.session_id_template.is_some(),
                        )
                        .with_context(|| {
                            format!(
                                "trigger {} has a schedule source; use an event source or remove the option",
                                doc.trigger_id
                            )
                        })?;
                        &["doc", "args", "group"]
                    }
                    TriggerSource::Event { event_source_id } => {
                        let source: EventSource = decode(
                            self.scoped_documents
                                .get(&(
                                    Collection::EventSource,
                                    doc_tenant.to_owned(),
                                    event_source_id.clone(),
                                ))
                                .context("trigger event source missing")?,
                        )?;
                        ensure!(
                            super::event_trigger::outcome_source_allowed(
                                &source.source_collection,
                                task.emit_outcome,
                            ),
                            "trigger {} sources FireOutcome but task {} enables emit_outcome",
                            doc.trigger_id,
                            task.task_id
                        );
                        if source.group.is_some() {
                            &["args"]
                        } else {
                            &["args", "group"]
                        }
                    }
                };
                for (field, template) in
                    std::iter::once(("prompt_template", task.prompt_template.as_str()))
                        .chain(
                            task.goal_objective_template
                                .as_deref()
                                .map(|value| ("goal_objective_template", value)),
                        )
                        .chain(
                            doc.session_id_template
                                .as_deref()
                                .map(|value| ("session_id_template", value)),
                        )
                {
                    for reference in crate::template::parse_template_for_validation(template)? {
                        ensure!(
                            !reference
                                .root()
                                .is_some_and(|root| forbidden.contains(&root)),
                            "trigger {} task {} {field} references unavailable source scope {}",
                            doc.trigger_id,
                            task.task_id,
                            reference.path.join(".")
                        );
                    }
                }
            }
            Collection::Callback => match decode::<Callback>(value)?.handler {
                CallbackHandler::Module { .. } => {}
                CallbackHandler::Plugin {
                    plugin,
                    digest,
                    correlation_field,
                    outputs,
                    ..
                } => crate::callback_plugin_handler::validate_handler(
                    &plugin,
                    &digest,
                    correlation_field.as_deref(),
                    &outputs,
                )?,
                CallbackHandler::BuiltIn { .. } => {}
            },
            Collection::CallbackBinding => {
                let doc: CallbackBinding = decode(value)?;
                doc.projected_fields()?;
                let source: EventSource = decode(
                    self.documents
                        .get(&(Collection::EventSource, doc.event_source_id.clone()))
                        .context("callback event source missing")?,
                )?;
                crate::callback_secret_fields::reject_secret_bearing_callback_fields(
                    &doc.binding_id,
                    source.filter.as_deref(),
                    None,
                )?;
            }
            Collection::Schedule => decode::<Schedule>(value)?.cadence.validate()?,
            Collection::EventSource => decode::<EventSource>(value)?.validate()?,
            Collection::ToolServiceRegistry => decode::<ToolServiceRegistry>(value)?.validate()?,
            Collection::RepositoryPlacement => decode::<RepositoryPlacement>(value)?.validate()?,
            Collection::EvalDefinition => decode::<EvalDefinition>(value)?.validate()?,
            Collection::Page => decode::<PageDocument>(value)?.validate()?,
            Collection::VoiceProfile => {
                let doc: VoiceProfile = decode(value)?;
                doc.validate()?;
                // A profile is its dictionaries layered: overlapping yes, no
                // and rest phrases, a missing key or a stacked cap only shows
                // once they are resolved, so a write is refused here rather
                // than the conversation failing to start later.
                self.validate_layered_voice(&doc)?;
            }
            Collection::VoiceDictionary => {
                let doc: VoiceDictionary = decode(value)?;
                doc.validate()?;
                // A dictionary installed into a profile already naming it can
                // make that profile unusable; each such profile is resolved
                // again and refused if the layering no longer holds.
                for ((kind, _), other) in &self.documents {
                    if *kind != Collection::VoiceProfile {
                        continue;
                    }
                    let profile: VoiceProfile = decode(other)?;
                    if profile
                        .dictionary_ids
                        .iter()
                        .any(|id| id == &doc.dictionary_id)
                    {
                        self.validate_layered_voice(&profile)?;
                    }
                }
            }
            Collection::Skill | Collection::CallbackModule => {}
        }
        Ok(())
    }
}

/// Every reference edge of one canonical document, decoded through its typed
/// configuration struct. `node_did` is the owner whose AgentTargets are local.
pub fn references_of(
    collection: Collection,
    value: &Value,
    node_did: &str,
) -> Result<Vec<RequiredReference>> {
    let declared = referenced_collections(collection);
    let mut references = Vec::new();
    let mut push = |target, id: &str, field| -> Result<()> {
        ensure!(
            declared.contains(&target),
            "{collection:?} emitted undeclared reference target {target:?} (field {field}); update referenced_collections"
        );
        references.push(RequiredReference {
            collection: target,
            id: id.to_owned(),
            field,
        });
        Ok(())
    };
    match collection {
        Collection::DefaultAgentSelection => {
            let doc: DefaultAgentSelection = decode(value)?;
            if let Some(id) = doc.selected() {
                push(Collection::Agent, id, "default_agent_did")?;
            }
        }
        Collection::Agent => {
            let doc: Agent = decode(value)?;
            if let Some(id) = doc.context_id.as_deref() {
                push(Collection::AgentContext, id, "context_id")?;
            }
            push(
                Collection::InferenceProfile,
                &doc.inference_profile_id,
                "inference_profile_id",
            )?;
        }
        Collection::AgentContext => {
            let doc: AgentContext = decode(value)?;
            if let Some(id) = doc.tools_id.as_deref() {
                push(Collection::Tools, id, "tools_id")?;
            }
            if let Some(id) = doc.compaction_id.as_deref() {
                push(Collection::Compaction, id, "compaction_id")?;
            }
            for id in &doc.skill_ids {
                push(Collection::Skill, id, "skill_ids")?;
            }
        }
        Collection::Compaction => {
            let doc: CompactionConfig = decode(value)?;
            if let Some(id) = doc.inference_profile_id.as_deref() {
                push(Collection::InferenceProfile, id, "inference_profile_id")?;
            }
        }
        Collection::Tools => {
            let doc: Tools = decode(value)?;
            if let Some(remote) = &doc.remote {
                for service in &remote.services {
                    push(
                        Collection::ToolServiceRegistry,
                        &service.mcp_service_id,
                        "remote.services.mcp_service_id",
                    )?;
                }
            }
            if let Some(agents) = &doc.agents {
                for id in &agents.target_ids {
                    push(Collection::AgentTarget, id, "agents.target_ids")?;
                }
            }
            if let Some(datastore) = &doc.datastore {
                for id in datastore.datastore_tool_surface_ids.iter().flatten() {
                    push(
                        Collection::DatastoreToolSurface,
                        id,
                        "datastore.datastore_tool_surface_ids",
                    )?;
                }
            }
        }
        Collection::AgentTarget => {
            let doc: AgentTargetDocument = decode(value)?;
            if doc.target_node_did == node_did {
                push(Collection::Agent, &doc.agent_did, "agent_did")?;
            }
        }
        Collection::InferenceProfile => {
            let doc: InferenceProfile = decode(value)?;
            push(Collection::InferenceBackend, &doc.backend_id, "backend_id")?;
            if let Some(id) = doc.sampling_id.as_deref() {
                push(Collection::InferenceSampling, id, "sampling_id")?;
            }
            if let Some(id) = doc.execution_id.as_deref() {
                push(Collection::InferenceExecution, id, "execution_id")?;
            }
        }
        Collection::InferenceExecution => {
            let doc: InferenceExecution = decode(value)?;
            if let Some(id) = doc.retry_policy_id.as_deref() {
                push(Collection::InferenceRetryPolicy, id, "retry_policy_id")?;
            }
        }
        Collection::ProjectionAcpBinding => {
            let doc: ProjectionAcpBinding = decode(value)?;
            if let Some(id) = doc.agent_did.as_deref() {
                push(Collection::Agent, id, "agent_did")?;
            }
        }
        Collection::Task => {
            let doc: Task = decode(value)?;
            if doc.command.is_none() {
                push(Collection::Agent, &doc.agent_did, "agent_did")?;
            }
            for reader in &doc.outcome_readers {
                push(
                    Collection::Agent,
                    &reader.agent_did,
                    "outcome_readers.agent_did",
                )?;
            }
        }
        Collection::RepositoryPlacement => {
            let doc: RepositoryPlacement = decode(value)?;
            for reader in &doc.readers {
                push(Collection::Agent, &reader.agent_did, "readers.agent_did")?;
            }
        }
        Collection::Trigger => {
            let doc: Trigger = decode(value)?;
            push(Collection::Task, &doc.task_id, "task_id")?;
            match &doc.source {
                TriggerSource::Schedule { schedule_id } => {
                    push(Collection::Schedule, schedule_id, "source.schedule_id")?
                }
                TriggerSource::Event { event_source_id } => push(
                    Collection::EventSource,
                    event_source_id,
                    "source.event_source_id",
                )?,
            }
        }
        Collection::Callback => {
            let doc: Callback = decode(value)?;
            if let CallbackHandler::Module { module_id, .. } = &doc.handler {
                push(Collection::CallbackModule, module_id, "handler.module_id")?;
            }
            let selection = match &doc.handler {
                CallbackHandler::BuiltIn {
                    workspace_agents, ..
                }
                | CallbackHandler::Module {
                    workspace_agents, ..
                } => workspace_agents.as_ref(),
                CallbackHandler::Plugin { .. } => None,
            };
            if let Some(selection) = selection {
                push(
                    Collection::Agent,
                    &selection.writer_agent_did,
                    "handler.workspace_agents.writer_agent_did",
                )?;
                push(
                    Collection::Agent,
                    &selection.integrator_agent_did,
                    "handler.workspace_agents.integrator_agent_did",
                )?;
                for reader in &selection.readers {
                    push(
                        Collection::Agent,
                        &reader.agent_did,
                        "handler.workspace_agents.readers.agent_did",
                    )?;
                }
            }
        }
        Collection::CallbackBinding => {
            let doc: CallbackBinding = decode(value)?;
            push(Collection::Agent, &doc.agent_did, "agent_did")?;
            push(
                Collection::EventSource,
                &doc.event_source_id,
                "event_source_id",
            )?;
            push(Collection::Callback, &doc.callback_id, "callback_id")?;
        }
        Collection::VoiceProfile => {
            let doc: VoiceProfile = decode(value)?;
            if let Some(id) = doc.agent_did.as_deref() {
                push(Collection::Agent, id, "agent_did")?;
            }
            for dictionary in &doc.dictionary_ids {
                push(Collection::VoiceDictionary, dictionary, "dictionary_ids")?;
            }
        }
        Collection::VoiceDictionary
        | Collection::Node
        | Collection::InferenceBackend
        | Collection::InferenceSampling
        | Collection::InferenceRetryPolicy
        | Collection::DatastoreToolSurface
        | Collection::Schedule
        | Collection::EventSource
        | Collection::ToolServiceRegistry
        | Collection::EvalDefinition
        | Collection::Skill
        | Collection::Page
        | Collection::CallbackModule => {}
    }
    Ok(references)
}

fn referenced_collections(collection: Collection) -> &'static [Collection] {
    match collection {
        Collection::DefaultAgentSelection => &[Collection::Agent],
        Collection::Agent => &[Collection::AgentContext, Collection::InferenceProfile],
        Collection::AgentContext => &[Collection::Tools, Collection::Compaction, Collection::Skill],
        Collection::Compaction => &[Collection::InferenceProfile],
        Collection::Tools => &[
            Collection::ToolServiceRegistry,
            Collection::AgentTarget,
            Collection::DatastoreToolSurface,
        ],
        Collection::AgentTarget => &[Collection::Agent],
        Collection::InferenceProfile => &[
            Collection::InferenceBackend,
            Collection::InferenceSampling,
            Collection::InferenceExecution,
        ],
        Collection::InferenceExecution => &[Collection::InferenceRetryPolicy],
        Collection::ProjectionAcpBinding => &[Collection::Agent],
        Collection::Task => &[Collection::Agent],
        Collection::RepositoryPlacement => &[Collection::Agent],
        Collection::Trigger => &[
            Collection::Task,
            Collection::Schedule,
            Collection::EventSource,
        ],
        Collection::Callback => &[Collection::CallbackModule, Collection::Agent],
        Collection::CallbackBinding => &[
            Collection::Agent,
            Collection::EventSource,
            Collection::Callback,
        ],
        Collection::VoiceProfile => &[Collection::Agent, Collection::VoiceDictionary],
        Collection::VoiceDictionary => &[],
        Collection::Node
        | Collection::InferenceBackend
        | Collection::InferenceSampling
        | Collection::InferenceRetryPolicy
        | Collection::DatastoreToolSurface
        | Collection::Schedule
        | Collection::EventSource
        | Collection::ToolServiceRegistry
        | Collection::EvalDefinition
        | Collection::Skill
        | Collection::Page
        | Collection::CallbackModule => &[],
    }
}

fn decode<T>(value: &Value) -> Result<T>
where
    T: DeserializeOwned,
{
    Ok(crate::decode_desired_state_document(value)?)
}

#[cfg(test)]
mod tests;

/// Whether `row` decodes as a `collection` document with a logical ID.
fn names_its_document(collection: Collection, row: &Value) -> bool {
    let decoded = if collection == Collection::InferenceBackend {
        serde_json::from_value::<InferenceBackendMetadata>(row.clone())
            .ok()
            .and_then(|metadata| metadata.into_backend().ok())
            .and_then(|backend| serde_json::to_value(backend).ok())
    } else {
        config_projection(collection, Some(row))
            .ok()
            .and_then(|(_, value)| value)
    };
    decoded.is_some_and(|value| {
        value[collection.unique_field()]
            .as_str()
            .is_some_and(|id| !id.trim().is_empty())
    })
}
