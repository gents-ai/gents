use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result};
use identity::Did;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::plugin::authority::GrantError;
use gents_documents::PackConfig;
use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
use gents_store::collection::Collection;
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn};
use gents_store::graphql::escape_graphql_string;

mod catalog;
mod declared_access;
mod dependencies;
mod documents;
#[cfg(test)]
pub(crate) use documents::InstallationPause;
mod host_roots;
pub use host_roots::listed_root_agents;
mod hosted;
mod pin_migration;
mod publication_fence;
pub use documents::declared_collections;
pub(crate) use documents::{
    policy_paths, prepare_document_pack_archive_with_provisioner, sdl_paths, StageRecord,
};
pub use pin_migration::{
    move_pin, pin_handoff, plan_archive_pins, plan_pins, publication, publish_pin, FoundPin, Pin,
    PinMigrationError, PinObservation, PinOutcome, PinPlan, PinRefusal, PinsToMove, Publication,
};
pub use publication_fence::PublicationFence;
mod refusal;
mod removal;
pub use catalog::{installed_catalog, InstalledCatalogEntry};
pub use declared_access::declared_readers;
pub use documents::{
    apply_hosted_document_graph, apply_pack_graph_schemas_for_prepared,
    assemble_document_graph_report, document_pack_schema_paths, hosted_document_graph,
    install_prepared_document_graph, install_prepared_document_graph_with_finality,
    install_prepared_document_pack, install_prepared_document_pack_with_options,
    installer_tool_root, plugin_data_unique_keys, prepare_document_pack_archive,
    prepare_document_pack_archive_with_runtime, prepare_document_pack_install,
    prepare_hosted_document_pack_archive, tools_taking_installer_root, DependencyVariableOverrides,
    DocumentGraphGuard, DocumentGraphPolicy, DocumentPackInstallOptions, HostedDocumentGraph,
    HostedPackPreparation, InstallTarget, InstallerRootAgent, PackGraphInputs,
    PluginReferenceUnresolved, PreparedDependency, PreparedDocumentPackInstall,
};
pub use hosted::{
    stage_hosted_pack, HostedHomePublication, HostedPackApproval, HostedPackStage,
    HostedPackStageError, HostedRejection,
};
pub use refusal::{EditedDocumentRefusal, HostedRefusal, PackChangeSurface};
pub use removal::{
    decide_plugin_retirement, decide_plugin_update_retirement, dropped_plugin_names,
    ensure_plugins_unreferenced, hosted_documents_release_allowed, observe_home_node,
    plugin_pin_conflicts, visible_plugin_selections, PluginPinConflict, PluginRetirementDecision,
    PluginRetirementObservation, PluginSelection,
};
const RECORD: &str = "PackInstallation";
const HISTORY_LIMIT: usize = 32;

/// Portable description of how an operator obtained a pack archive.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PackSource {
    Local {
        file_name: Option<String>,
    },
    Installed,
    Store,
    Registry {
        namespace: String,
        name: String,
        version: String,
        artifact_digest: String,
    },
    /// A build of a source workspace, published by the install attempt its
    /// Node's install receipt names. The attempt is named before the
    /// publication and committed with it, so the receipt is written from this
    /// record (Lean `SourceInstall.Target`).
    Workspace {
        workspace: String,
        build_receipt: String,
        attempt: String,
    },
}

impl PackSource {
    /// Retain only the final path component, which is portable between nodes.
    pub fn local(path: &Path) -> Self {
        Self::Local {
            file_name: path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned()),
        }
    }

    /// A pack named by store digest came from the store; one named by path
    /// is local.
    pub fn of_local_name(name: &crate::pack::local::LocalName<'_>) -> Self {
        match name {
            crate::pack::local::LocalName::Digest(_) => Self::Store,
            crate::pack::local::LocalName::Path(path) => Self::local(path),
        }
    }

    /// Where the resolver found a named pack.
    pub fn of_resolution(resolved: &crate::pack::resolve::ResolvedNamedPack) -> Self {
        match &resolved.from {
            crate::pack::resolve::ResolvedFrom::Installed => Self::Installed,
            crate::pack::resolve::ResolvedFrom::Store => Self::Store,
            crate::pack::resolve::ResolvedFrom::Registry {
                artifact_digest,
                version,
            } => {
                let manifest = resolved.archive.manifest();
                Self::Registry {
                    namespace: manifest.metadata.namespace.clone(),
                    name: manifest.name.clone(),
                    version: version.clone(),
                    artifact_digest: artifact_digest.clone(),
                }
            }
        }
    }

    /// The serialized `kind` tag, which the model-facing installer reports
    /// as a pack's source.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Local { .. } => "local",
            Self::Installed => "installed",
            Self::Store => "store",
            Self::Registry { .. } => "registry",
            Self::Workspace { .. } => "workspace",
        }
    }

    pub fn validate(&self) -> Result<()> {
        if let Self::Local {
            file_name: Some(name),
        } = self
        {
            anyhow::ensure!(
                !name.is_empty()
                    && name.len() <= 255
                    && !name.contains(['/', '\\'])
                    && !name.chars().any(char::is_control)
                    && name != "."
                    && name != "..",
                "invalid local pack filename"
            );
        }
        if let Self::Registry {
            namespace,
            name,
            version,
            artifact_digest,
        } = self
        {
            anyhow::ensure!(
                gents_documents::pack_spec::is_valid_pack_name(namespace)
                    && gents_documents::pack_spec::is_valid_pack_name(name),
                "invalid registry pack coordinate"
            );
            anyhow::ensure!(
                gents_documents::pack_spec::is_valid_index_version(version),
                "invalid registry pack version"
            );
            anyhow::ensure!(
                artifact_digest.len() == 64
                    && artifact_digest.bytes().all(|b| b.is_ascii_hexdigit()),
                "invalid registry artifact digest"
            );
        }
        if let Self::Workspace {
            workspace,
            build_receipt,
            attempt,
        } = self
        {
            anyhow::ensure!(
                [workspace, build_receipt, attempt].iter().all(|field| {
                    !field.is_empty() && field.len() <= 255 && !field.chars().any(char::is_control)
                }),
                "invalid workspace pack source"
            );
        }
        Ok(())
    }

    pub(crate) fn validate_for(&self, coordinate: &str, installed_version: &str) -> Result<()> {
        self.validate()?;
        if let Self::Registry {
            namespace,
            name,
            version,
            ..
        } = self
        {
            anyhow::ensure!(
                coordinate == format!("{namespace}/{name}") && installed_version == version,
                "registry source does not match the installed pack"
            );
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct PackIdentity {
    /// An authored binding plan is conditional on this installation still existing.
    pub installation_doc_id: Option<String>,
    pub agent_bindings: super::PackAgentBindings,
    pub coordinate: String,
    pub version: String,
    pub digest: String,
    pub collections: Vec<super::collection_ownership::RecordedCollection>,
    pub plugins: Vec<InstalledPackPlugin>,
    pub dependencies: Vec<String>,
    /// False when this install is a dependency of another pack's install; an
    /// explicit install is sticky.
    pub explicit: bool,
}

impl PackIdentity {
    pub fn new(
        manifest: &super::PackManifest,
        digest: impl Into<String>,
        plugins: Vec<InstalledPackPlugin>,
    ) -> Self {
        Self {
            installation_doc_id: None,
            agent_bindings: BTreeMap::new(),
            coordinate: format!("{}/{}", manifest.metadata.namespace, manifest.name),
            version: manifest.version.clone(),
            digest: digest.into(),
            collections: Vec::new(),
            plugins,
            dependencies: Vec::new(),
            explicit: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstalledPackPlugin {
    pub name: String,
    pub digest: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DriftPolicy {
    #[default]
    Refuse,
    Overwrite,
    Keep,
}

impl DriftPolicy {
    /// The decision as its word on every surface that takes it.
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "overwrite" => Some(Self::Overwrite),
            "keep" => Some(Self::Keep),
            _ => None,
        }
    }
}

fn format_hidden_plugin_selections(counts: &BTreeMap<String, usize>) -> String {
    counts
        .iter()
        .map(|(plugin, count)| {
            let noun = if *count == 1 {
                "Tools document"
            } else {
                "Tools documents"
            };
            format!(
                "cannot remove plugin {plugin}: {count} {noun} you cannot read on this node still select it; ask a node administrator to unwire {plugin} before removing it"
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

#[derive(Debug, thiserror::Error)]
pub enum PackRemovalError {
    #[error("pack-owned {collection} {id:?} is unavailable to the removing actor")]
    OwnedDocumentUnavailable { collection: String, id: String },
    #[error("plugin retirement reads the node's Tools for selections, and this home's node configuration could not be observed; initialize or repair the home, then remove the plugin")]
    NodeUnobserved,
    #[error("{}", format_hidden_plugin_selections(.counts))]
    HiddenPluginSelections { counts: BTreeMap<String, usize> },
}

pub(super) fn removed_agent_and_tools_ids<'a>(
    reports: impl IntoIterator<Item = &'a RemoveReport>,
) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut agents = BTreeSet::new();
    let mut tools = BTreeSet::new();
    for report in reports {
        for removed in &report.documents.removed {
            if let Some(id) = removed.strip_prefix("Agent/") {
                agents.insert(id.to_owned());
            } else if let Some(id) = removed.strip_prefix("Tools/") {
                tools.insert(id.to_owned());
            }
        }
    }
    (agents, tools)
}

fn require_owned_document_visible(
    collection: &str,
    id: &str,
    visible: bool,
) -> std::result::Result<(), PackRemovalError> {
    if visible {
        return Ok(());
    }
    Err(PackRemovalError::OwnedDocumentUnavailable {
        collection: collection.to_owned(),
        id: id.to_owned(),
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct RecordedDocument {
    collection: String,
    id: String,
    digest: String,
    created: bool,
    /// A Tools document whose `host.root` this pack's install supplied: the
    /// pack named none as installed (it authored no root, or one that
    /// rendered empty), so the install gave it its installer's own
    /// ([`installer_tool_root`]). Tools whose root the pack names never
    /// carry it once that root renders to a path, including the installer's.
    /// Written by the install that fills the root, the only place that knows
    /// it, and read by [`pack_root_record`]; a record written before the
    /// field existed reads as false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    installer_root: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Record {
    agent_bindings: super::PackAgentBindings,
    doc_id: Option<String>,
    version: Option<String>,
    digest: Option<String>,
    documents: BTreeMap<String, RecordedDocument>,
    collections: Vec<super::collection_ownership::RecordedCollection>,
    /// A record written before install values were recorded reads as empty, so
    /// every variable it renders is an unknown prior binding that a dependent
    /// install refuses instead of guessing (Lean `resolvePackInstallVariable`).
    variables: BTreeMap<String, Option<String>>,
    plugins: Vec<InstalledPackPlugin>,
    history: Vec<String>,
    source: Option<PackSource>,
    source_history: Vec<PackSourceHistory>,
    required_by: BTreeSet<String>,
    /// Missing legacy records default to explicit ownership.
    explicit: bool,
    plugin_store: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PackSourceHistory {
    pub version: String,
    pub digest: String,
    pub source: Option<PackSource>,
}

#[derive(Debug, Clone, PartialEq)]
struct InstalledDependencySnapshot {
    record: Record,
    documents: BTreeMap<(Collection, String), (String, Value)>,
}

async fn dependency_snapshot_in_txn(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    coordinate: &str,
    digest: Option<&str>,
) -> Result<Option<InstalledDependencySnapshot>> {
    let record = read_record(txn, owner, coordinate).await?;
    if record.doc_id.is_none()
        || digest.is_some_and(|digest| record.digest.as_deref() != Some(digest))
    {
        return Ok(None);
    }
    let mut grouped: BTreeMap<Collection, Vec<&str>> = BTreeMap::new();
    for document in record.documents.values() {
        grouped
            .entry(collection_named(&document.collection)?)
            .or_default()
            .push(&document.id);
    }
    let mut documents = BTreeMap::new();
    for (collection, ids) in grouped {
        let live = gents_documents::read_desired_state_records_in_txn(txn, collection, owner, &ids)
            .await?;
        anyhow::ensure!(
            live.len() == ids.len(),
            "installed dependency {coordinate} has missing configuration; reinstall it explicitly"
        );
        for (id, value) in live {
            documents.insert((collection, id), value);
        }
    }
    Ok(Some(InstalledDependencySnapshot { record, documents }))
}

impl InstalledDependencySnapshot {
    fn config(&self) -> Result<PackConfig> {
        let mut bundle = serde_json::Map::new();
        for ((collection, _), (_, value)) in &self.documents {
            let field = collection
                .dir_name()
                .context("installed dependency cannot own a node document")?;
            bundle
                .entry(field.to_owned())
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .context("dependency configuration collection is not an array")?
                .push(value.clone());
        }
        serde_json::from_value(Value::Object(bundle))
            .context("decode installed dependency configuration")
    }
}

#[derive(Debug, Default, Serialize)]
pub struct InstallReport {
    pub agents: BTreeMap<String, String>,
    #[serde(flatten)]
    pub applied: gents_documents::DesiredStateApplyCounts,
    pub created: Vec<String>,
    pub replaced: Vec<String>,
    pub adopted: Vec<String>,
    pub kept: Vec<String>,
    pub removed: Vec<String>,
    pub plugins: Vec<InstalledPackPlugin>,
}

#[derive(Debug, Serialize)]
pub struct Retained {
    pub item: String,
    pub reason: String,
}

#[derive(Debug, Default, Serialize)]
pub struct RemoveReport {
    pub pack: String,
    #[serde(flatten)]
    pub documents: InstallReport,
    pub retained: Vec<Retained>,
    pub dependencies: Vec<RemoveReport>,
    pub digests: Vec<String>,
}

fn key(collection: &str, id: &str) -> String {
    format!("{collection}/{id}")
}

/// A record can name a collection this build no longer manages; callers
/// leave such documents dormant instead of failing.
fn managed_collection(name: &str) -> Option<Collection> {
    Collection::ALL
        .iter()
        .copied()
        .find(|collection| collection.graphql_type() == name)
}

fn collection_named(name: &str) -> Result<Collection> {
    managed_collection(name)
        .with_context(|| format!("installation record names unknown collection {name:?}"))
}

fn is_reserved(document: &RecordedDocument) -> bool {
    gents_protocol::canonical::is_retired_reserved_id(&document.id)
}

/// The sources the node's record of `coordinate` names, newest first: the
/// installed one and each replaced one its history kept.
pub async fn recorded_sources(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    coordinate: &str,
) -> Result<Vec<PackSource>> {
    let record = read_record(txn, owner, coordinate).await?;
    Ok(record
        .source
        .into_iter()
        .chain(
            record
                .source_history
                .into_iter()
                .filter_map(|entry| entry.source),
        )
        .collect())
}

async fn read_record(txn: &ConfigApplyTxn<'_>, owner: &str, coordinate: &str) -> Result<Record> {
    use gents_protocol::document_query::{
        fields::pack_installation as fields, Filter, Query, Selection,
    };
    let query = Query::select(
        Selection::doc_id()
            .field(fields::VERSION)
            .field(fields::DIGEST)
            .field(fields::AGENT_BINDINGS)
            .field(fields::DOCUMENTS)
            .field(fields::COLLECTIONS)
            .field(fields::VARIABLES)
            .field(fields::PLUGINS)
            .field(fields::HISTORY)
            .field(fields::SOURCE)
            .field(fields::SOURCE_HISTORY)
            .field(fields::REQUIRED_BY)
            .field(fields::EXPLICIT)
            .field(fields::PLUGIN_STORE),
    )
    .filter(Filter::eq(fields::NODE_DID, owner))
    .filter(Filter::eq(fields::COORDINATE, coordinate))
    .limit(2)
    .render();
    let response = txn.run(&query).await?;
    let rows = response["data"][RECORD]
        .as_array()
        .context("reading the pack installation record")?;
    anyhow::ensure!(
        rows.len() <= 1,
        "{coordinate} has more than one installation record for {owner}"
    );
    let Some(row) = rows.first() else {
        return Ok(Record::default());
    };
    let documents: Vec<RecordedDocument> =
        decode_record_field(row, "documents", owner, coordinate)?;
    let required_by: Vec<String> = decode_record_field(row, "required_by", owner, coordinate)?;
    Ok(Record {
        agent_bindings: decode_record_field(row, "agent_bindings", owner, coordinate)?,
        doc_id: row["_docID"].as_str().map(str::to_owned),
        version: row["version"].as_str().map(str::to_owned),
        digest: row["digest"].as_str().map(str::to_owned),
        documents: documents
            .into_iter()
            .map(|document| (key(&document.collection, &document.id), document))
            .collect(),
        collections: decode_record_field(row, "collections", owner, coordinate)?,
        variables: decode_record_field(row, "variables", owner, coordinate)?,
        plugins: decode_record_field(row, "plugins", owner, coordinate)?,
        history: decode_record_field(row, "history", owner, coordinate)?,
        source: decode_record_field(row, "source", owner, coordinate)?,
        source_history: decode_record_field(row, "source_history", owner, coordinate)?,
        required_by: required_by.into_iter().collect(),
        explicit: row.get("explicit").and_then(Value::as_bool).unwrap_or(true),
        plugin_store: row["plugin_store"].as_bool().unwrap_or(false),
    })
}

pub(super) async fn read_agent_bindings(
    access: &ConfigAccess,
    owner: &str,
    coordinate: &str,
) -> Result<(Option<String>, super::PackAgentBindings)> {
    access
        .transact_readonly("pack.agent_bindings", |txn| {
            Box::pin(async move {
                let record = read_record(txn, owner, coordinate).await?;
                Ok((record.doc_id, record.agent_bindings))
            })
        })
        .await
}

/// How an agent a pack installed came by the root its host tools run under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackAgentRoot {
    /// Its Tools are the pack's own and the pack's install supplied their
    /// root: the installer's.
    Installer,
    /// Its Tools are the pack's own and name their root themselves.
    Own,
    /// Its Tools are not a document of its pack.
    OtherPack,
}

/// What an installed pack's installation record says of its agents and the
/// roots their Tools run under: which Agent documents are the pack's, and
/// which of its Tools documents its install gave its installer's root
/// (`RecordedDocument::installer_root`). The record is the only source, so
/// nothing is inferred from what a document renders to. An install grants a
/// reader only to an agent whose Tools stand as [`PackAgentRoot::Installer`];
/// every other one is a step for a User.
pub struct PackRootRecord {
    pub coordinate: String,
    agent_bindings: super::PackAgentBindings,
    agents: Vec<String>,
    /// Each Tools document of the pack, with whether its root was supplied.
    tools: BTreeMap<String, bool>,
}

impl PackRootRecord {
    /// The DIDs of the Agent documents the pack installed.
    pub fn agents(&self) -> &[String] {
        &self.agents
    }

    /// The agent as an install's review names it: its slot, or its DID.
    pub fn agent_key(&self, agent_did: &str) -> String {
        documents::agent_slot_or_did(&self.agent_bindings, agent_did)
    }

    /// How an agent of the pack whose Context selects `tools` came by its
    /// root.
    pub fn standing(&self, tools: &str) -> PackAgentRoot {
        match self.tools.get(tools) {
            Some(true) => PackAgentRoot::Installer,
            Some(false) => PackAgentRoot::Own,
            None => PackAgentRoot::OtherPack,
        }
    }
}

/// [`PackRootRecord`] of the installed pack `coordinate`.
pub async fn pack_root_record(
    access: &ConfigAccess,
    owner: &str,
    coordinate: &str,
) -> Result<PackRootRecord> {
    let record = access
        .transact_readonly("pack.root_record", |txn| {
            Box::pin(async move { read_record(txn, owner, coordinate).await })
        })
        .await?;
    let of = |collection: Collection| {
        record
            .documents
            .values()
            .filter(move |document| document.collection == collection.graphql_type())
    };
    Ok(PackRootRecord {
        coordinate: coordinate.to_owned(),
        agents: of(Collection::Agent)
            .map(|document| document.id.clone())
            .collect(),
        tools: of(Collection::Tools)
            .map(|document| (document.id.clone(), document.installer_root))
            .collect(),
        agent_bindings: record.agent_bindings.clone(),
    })
}

fn decode_record_field<T>(row: &Value, field: &str, owner: &str, coordinate: &str) -> Result<T>
where
    T: serde::de::DeserializeOwned + Default,
{
    match row.get(field) {
        None | Some(Value::Null) => Ok(T::default()),
        Some(value) => serde_json::from_value(value.clone()).with_context(|| {
            format!(
                "installation record {coordinate:?} for {owner:?} has a malformed {field} field"
            )
        }),
    }
}

async fn live_digests<'a>(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    docs: impl IntoIterator<Item = (Collection, &'a str)>,
) -> Result<BTreeMap<(Collection, String), String>> {
    let mut grouped: BTreeMap<Collection, BTreeSet<&str>> = BTreeMap::new();
    for (collection, id) in docs {
        grouped.entry(collection).or_default().insert(id);
    }
    let mut out = BTreeMap::new();
    for (collection, ids) in grouped {
        let ids: Vec<&str> = ids.into_iter().collect();
        let records =
            gents_documents::read_desired_state_records_in_txn(txn, collection, owner, &ids)
                .await?;
        for (id, (_, live)) in records {
            out.insert(
                (collection, id),
                super::pack_artifact_document_digest(&live)?,
            );
        }
    }
    Ok(out)
}

async fn ensure_removal_origin(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    coordinate: &str,
    removals: &[(Collection, String, String)],
) -> Result<()> {
    let mut grouped: BTreeMap<Collection, BTreeSet<&str>> = BTreeMap::new();
    for (collection, _, id) in removals {
        grouped.entry(*collection).or_default().insert(id);
    }
    for (collection, ids) in grouped {
        let ids: Vec<&str> = ids.into_iter().collect();
        let records =
            gents_documents::read_desired_state_records_in_txn(txn, collection, owner, &ids)
                .await?;
        for (id, (_, live)) in records {
            let tags = live
                .get("tags")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|tag| {
                    tag.as_str()
                        .map(str::to_owned)
                        .context("live document tag must be a string")
                })
                .collect::<Result<Vec<_>>>()?;
            super::provenance::ensure_origin_owned(&tags, coordinate)
                .with_context(|| format!("cannot remove {} {id}", collection.graphql_type()))?;
        }
    }
    Ok(())
}

/// The documents `coordinate` installed whose live content is no longer what
/// the installation recorded: the ones an install, update or removal under
/// [`DriftPolicy::Refuse`] stops at. `removal` narrows them to the documents a
/// removal would delete. Empty when the pack is not installed.
pub async fn edited_installed_documents(
    access: &ConfigAccess,
    owner: &str,
    coordinate: &str,
    removal: bool,
) -> Result<Vec<String>> {
    access
        .transact_readonly("pack.edited_documents", |txn| {
            Box::pin(async move {
                let record = read_record(txn, owner, coordinate).await?;
                let recorded: Vec<(&String, &RecordedDocument, Collection)> = record
                    .documents
                    .iter()
                    .filter(|(_, document)| {
                        (document.created || !removal) && !is_reserved(document)
                    })
                    .filter_map(|(name, document)| {
                        Some((name, document, managed_collection(&document.collection)?))
                    })
                    .collect();
                let live = live_digests(
                    txn,
                    owner,
                    recorded
                        .iter()
                        .map(|(_, document, collection)| (*collection, document.id.as_str())),
                )
                .await?;
                Ok(recorded
                    .into_iter()
                    .filter(|(_, document, collection)| {
                        live.get(&(*collection, document.id.clone()))
                            .is_some_and(|digest| *digest != document.digest)
                    })
                    .map(|(name, _, _)| name.clone())
                    .collect())
            })
        })
        .await
}

fn select_install_source(
    same_digest: bool,
    prior: Option<&PackSource>,
    proposed: Option<&PackSource>,
) -> Option<PackSource> {
    if same_digest && matches!(proposed, None | Some(PackSource::Installed)) {
        prior.cloned()
    } else {
        proposed.cloned()
    }
}

/// The installation record a write publishes over the prior one: the pack
/// it records, the documents it installed, whether it was installed
/// explicitly, whether the plugin store owns the record, and where the pack
/// came from.
struct RecordWrite<'a> {
    pack: &'a PackIdentity,
    documents: Vec<RecordedDocument>,
    explicit: bool,
    plugin_store: bool,
    source: Option<&'a PackSource>,
}

async fn write_record_in_txn(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    prior: &Record,
    record: RecordWrite<'_>,
    node_binding: Option<&gents_documents::ConfigurationNodeBinding>,
) -> Result<()> {
    let RecordWrite {
        pack,
        documents,
        explicit,
        plugin_store,
        source,
    } = record;
    if let Some(source) = source {
        source.validate_for(&pack.coordinate, &pack.version)?;
    }
    if let (Some(source), Some(version)) = (&prior.source, &prior.version) {
        source.validate_for(&pack.coordinate, version)?;
    }
    for entry in &prior.source_history {
        if let Some(source) = &entry.source {
            source.validate_for(&pack.coordinate, &entry.version)?;
        }
    }
    let mut history = prior.history.clone();
    if let Some(previous) = prior
        .digest
        .clone()
        .filter(|previous| *previous != pack.digest)
    {
        history.insert(0, previous);
        history.truncate(HISTORY_LIMIT);
    }
    let required_by: Vec<&String> = prior.required_by.iter().collect();
    let source = select_install_source(
        prior.digest.as_deref() == Some(pack.digest.as_str()),
        prior.source.as_ref(),
        source,
    );
    let mut source_history = prior.source_history.clone();
    if let (Some(version), Some(digest)) = (&prior.version, &prior.digest) {
        if *version != pack.version || *digest != pack.digest || prior.source != source {
            source_history.insert(
                0,
                PackSourceHistory {
                    version: version.clone(),
                    digest: digest.clone(),
                    source: prior.source.clone(),
                },
            );
            source_history.truncate(HISTORY_LIMIT);
        }
    }
    let input = json!({
        "node_did": owner,
        "coordinate": pack.coordinate,
        "version": pack.version,
        "digest": pack.digest,
        "agent_bindings": if pack.agent_bindings.is_empty() { Value::Null } else { json!(pack.agent_bindings) },
        "documents": if documents.is_empty() { Value::Null } else { json!(documents) },
        "collections": if pack.collections.is_empty() { Value::Null } else { json!(pack.collections) },
        "variables": prior.variables,
        "plugins": if pack.plugins.is_empty() {
            Value::Null
        } else {
            json!(pack.plugins)
        },
        "history": if history.is_empty() { Value::Null } else { json!(history) },
        "source": source,
        "source_history": if source_history.is_empty() { Value::Null } else { json!(source_history) },
        // A remove immediately followed by a reinstall must not regenerate
        // the just-tombstoned record's content-addressed docID (see
        // `mint_recreate_identity_timestamp`).
        "installed_at": txn.pack_timestamp("pack_installation").await?,
        "required_by": if required_by.is_empty() { Value::Null } else { json!(required_by) },
        "explicit": prior.explicit || explicit,
        "plugin_store": plugin_store,
    });
    let mutation = match &prior.doc_id {
        Some(doc_id) => {
            let mut update = input;
            if let Some(object) = update.as_object_mut() {
                object.remove("node_did");
                object.remove("coordinate");
            }
            txn.execute_client_signed_update(
                &format!(
                    r#"mutation($input: {RECORD}MutationInputArg!) {{ update_{RECORD}(docID: "{}", input: $input) {{ _docID }} }}"#,
                    escape_graphql_string(doc_id)
                ),
                &json!({ "input": update }),
                gents_protocol::schemas::PACK_INSTALLATION,
            )
            .await?
        }
        None => {
            txn.execute_client_signed_create(
                &format!(
                    "mutation($input: {RECORD}MutationInputArg!) {{ create_{RECORD}(input: $input) {{ _docID }} }}"
                ),
                &json!({ "input": input }),
                gents_protocol::schemas::PACK_INSTALLATION,
            )
            .await?
        }
    };
    anyhow::ensure!(
        mutation.get("errors").is_none_or(Value::is_null),
        "writing the installation record failed: {}",
        mutation["errors"]
    );
    if prior.doc_id.is_none() {
        let doc_id = gents_store::graphql::created_doc_id(&mutation, RECORD)?;
        let node_doc = gents_documents::configuration_node_doc(txn, owner, node_binding).await?;
        txn.add_resource_relationship(RECORD, &doc_id, "parent", "nodes", &node_doc)
            .await?;
        gents_store::config_client::publish_node_managers_in_txn(
            txn,
            RECORD,
            &doc_id,
            "selection_manager",
            &node_doc,
        )
        .await?;
    }
    Ok(())
}

pub(crate) async fn install_in_txn(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    pack: &PackIdentity,
    documents: Vec<DesiredStateApplyDocument>,
    policy: DocumentGraphPolicy,
    node_binding: Option<&gents_documents::ConfigurationNodeBinding>,
    record: &StageRecord,
) -> Result<InstallReport, PackChangeError> {
    let DocumentGraphPolicy {
        drift: policy,
        profiles: profile_policy,
    } = policy;
    let source = record.source.as_ref();
    let variables = record.variables.as_ref();
    let installer_root_tools = record.installer_root_tools.as_slice();
    let mut prior = read_record(txn, owner, &pack.coordinate).await?;
    if let Some(variables) = variables {
        prior.variables.clone_from(variables);
    }
    super::agent_bindings::validate_bindings(&pack.agent_bindings)?;
    if !pack.agent_bindings.is_empty() && prior.doc_id != pack.installation_doc_id {
        return Err(anyhow::anyhow!(
            "pack installation changed after preparation; prepare the installation again"
        )
        .into());
    }
    for (slot, binding) in &prior.agent_bindings {
        if pack.agent_bindings.get(slot) != Some(binding) {
            return Err(anyhow::anyhow!(
                "pack agent bindings changed after preparation; prepare the installation again"
            )
            .into());
        }
    }
    for binding in pack.agent_bindings.values() {
        if let Some(agent) = documents.iter().find(|document| {
            document.collection == Collection::Agent
                && document.add["agent_did"].as_str() == Some(binding.agent_did.as_str())
        }) {
            if agent.add["creation_nonce"].as_str() != Some(binding.creation_nonce.as_str()) {
                return Err(anyhow::anyhow!(
                    "pack agent creation nonce does not match its installation binding"
                )
                .into());
            }
        }
    }
    let mut report = InstallReport {
        agents: pack
            .agent_bindings
            .iter()
            .filter(|(_, binding)| {
                documents.iter().any(|document| {
                    document.collection == Collection::Agent
                        && document.add["agent_did"].as_str() == Some(binding.agent_did.as_str())
                })
            })
            .map(|(slot, binding)| (slot.clone(), binding.agent_did.clone()))
            .collect(),
        ..InstallReport::default()
    };
    let mut recorded = BTreeMap::new();
    let mut edited = Vec::new();
    let mut differing = Vec::new();
    let mut keep = Vec::new();

    let document_ids: Vec<(Collection, &str)> = documents
        .iter()
        .map(|document| {
            let id = document.add[document.collection.unique_field()]
                .as_str()
                .context("pack document is missing its logical ID")?;
            Ok((document.collection, id))
        })
        .collect::<Result<_>>()?;
    let live_before = live_digests(txn, owner, document_ids).await?;

    for document in &documents {
        let collection = document.collection.graphql_type();
        let id = document.add[document.collection.unique_field()]
            .as_str()
            .context("pack document is missing its logical ID")?;
        let name = key(collection, id);
        let previous = prior.documents.get(&name);
        let live = live_before
            .get(&(document.collection, id.to_owned()))
            .cloned();
        let created = match (&live, previous) {
            (None, _) => {
                report.created.push(name.clone());
                true
            }
            (Some(live), Some(previous)) if *live != previous.digest => {
                match policy {
                    DriftPolicy::Refuse => edited.push(name.clone()),
                    DriftPolicy::Overwrite => report.replaced.push(name.clone()),
                    DriftPolicy::Keep => {
                        report.kept.push(name.clone());
                        keep.push(name.clone());
                        recorded.insert(name, previous.clone());
                        continue;
                    }
                }
                previous.created
            }
            (Some(_), Some(previous)) => {
                report.replaced.push(name.clone());
                previous.created
            }
            (Some(live), None) => {
                // A document the pack did not install is taken over only as
                // the pack ships it; any other content is the node's own.
                if *live != super::pack_artifact_document_digest(&document.add)? {
                    match policy {
                        DriftPolicy::Refuse => differing.push(name.clone()),
                        DriftPolicy::Overwrite => {}
                        DriftPolicy::Keep => {
                            report.kept.push(name.clone());
                            keep.push(name.clone());
                            continue;
                        }
                    }
                }
                report.adopted.push(name.clone());
                false
            }
        };
        recorded.insert(
            name,
            RecordedDocument {
                collection: collection.to_owned(),
                id: id.to_owned(),
                digest: String::new(),
                created,
                installer_root: document.collection == Collection::Tools
                    && installer_root_tools.iter().any(|tools| tools == id),
            },
        );
    }

    let stale: Vec<(Collection, &str)> = prior
        .documents
        .iter()
        .filter(|(name, previous)| !recorded.contains_key(*name) && previous.created)
        .filter_map(|(_, previous)| {
            Some((
                managed_collection(&previous.collection)?,
                previous.id.as_str(),
            ))
        })
        .collect();
    let live_stale = live_digests(txn, owner, stale).await?;

    let mut removals = Vec::new();
    for (name, previous) in &prior.documents {
        if recorded.contains_key(name) || !previous.created {
            continue;
        }
        let Some(collection) = managed_collection(&previous.collection) else {
            continue;
        };
        match live_stale.get(&(collection, previous.id.clone())).cloned() {
            None => {}
            Some(_) if is_reserved(previous) => {
                report.removed.push(name.clone());
                removals.push((collection, owner.to_owned(), previous.id.clone()));
            }
            Some(live) if live != previous.digest && policy == DriftPolicy::Refuse => {
                edited.push(name.clone());
            }
            Some(live) if live != previous.digest && policy == DriftPolicy::Keep => {
                report.kept.push(name.clone());
            }
            Some(_) => {
                report.removed.push(name.clone());
                removals.push((collection, owner.to_owned(), previous.id.clone()));
            }
        }
    }
    if !edited.is_empty() {
        return Err(PackChangeError::Edited {
            coordinate: pack.coordinate.clone(),
            edited,
        });
    }
    if !differing.is_empty() {
        return Err(PackChangeError::Differing {
            coordinate: pack.coordinate.clone(),
            differing,
        });
    }

    ensure_removal_origin(txn, owner, &pack.coordinate, &removals).await?;

    let applied: Vec<_> = documents
        .into_iter()
        .filter(|document| {
            let id = document.add[document.collection.unique_field()]
                .as_str()
                .unwrap_or_default();
            !keep.contains(&key(document.collection.graphql_type(), id))
        })
        .collect();
    let installer = txn.actor_did();
    declared_access::ensure_admissible(&applied, &pack.agent_bindings, installer)?;
    let plan = super::provenance::prepare_pack_plan_in_txn(txn, &applied)
        .await?
        .with_removals(removals)?;
    gents_documents::validate_desired_state_plan(txn, &plan, profile_policy).await?;
    report.applied = gents_documents::apply_desired_state_plan_with_node_binding(
        txn,
        &plan,
        node_binding,
        profile_policy,
    )
    .await?;
    report.plugins = pack.plugins.clone();
    let written: Vec<(Collection, &str)> = recorded
        .iter()
        .filter(|(name, _)| !keep.contains(name))
        .map(|(_, document)| {
            Ok((
                collection_named(&document.collection)?,
                document.id.as_str(),
            ))
        })
        .collect::<Result<_>>()?;
    let live_after = live_digests(txn, owner, written).await?;
    for (name, document) in recorded.iter_mut() {
        if keep.contains(name) {
            continue;
        }
        let collection = collection_named(&document.collection)?;
        document.digest = live_after
            .get(&(collection, document.id.clone()))
            .cloned()
            .with_context(|| format!("{name} is missing after install"))?;
    }

    write_record_in_txn(
        txn,
        owner,
        &prior,
        RecordWrite {
            pack,
            documents: recorded.into_values().collect(),
            explicit: pack.explicit,
            plugin_store: false,
            source,
        },
        node_binding,
    )
    .await?;
    dependencies::claim_in_txn(
        txn,
        owner,
        &pack.coordinate,
        &pack.dependencies,
        policy,
        profile_policy,
    )
    .await?;
    let (namespace, _) = crate::pack::registry::split_pack_coordinate(&pack.coordinate);
    let previous_plugins: Vec<String> = prior
        .plugins
        .iter()
        .map(|old| format!("{namespace}/{}", old.name))
        .collect();
    let next_plugins: Vec<String> = pack
        .plugins
        .iter()
        .map(|next| format!("{namespace}/{}", next.name))
        .collect();
    let dropped: BTreeSet<String> = removal::dropped_plugin_names(&previous_plugins, &next_plugins)
        .into_iter()
        .collect();
    if !dropped.is_empty() {
        let mut excluded_agents = BTreeSet::new();
        let mut excluded_tools = BTreeSet::new();
        for removed in &report.removed {
            if let Some(id) = removed.strip_prefix("Agent/") {
                excluded_agents.insert(id.to_owned());
            } else if let Some(id) = removed.strip_prefix("Tools/") {
                excluded_tools.insert(id.to_owned());
            }
        }
        removal::ensure_plugins_unreferenced_excluding(
            txn,
            owner,
            &dropped,
            &excluded_agents,
            &excluded_tools,
        )
        .await?;
    }
    Ok(report)
}

pub(crate) async fn validate_plugin_replacements_in_txn(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    packs: &[PackIdentity],
) -> Result<()> {
    if let Some(conflict) = plugin_replacement_conflict_in_txn(txn, owner, packs).await? {
        anyhow::bail!(conflict);
    }
    Ok(())
}

async fn plugin_replacement_conflict_in_txn(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    packs: &[PackIdentity],
) -> Result<Option<String>> {
    let mut replacements = BTreeMap::new();
    for pack in packs {
        let (namespace, _) = crate::pack::registry::split_pack_coordinate(&pack.coordinate);
        for plugin in &pack.plugins {
            let coordinate = format!("{namespace}/{}", plugin.name);
            if let Some(previous) = replacements.insert(coordinate.clone(), plugin.digest.clone()) {
                anyhow::ensure!(
                    previous == plugin.digest,
                    "pack graph replaces {coordinate} with conflicting digests"
                );
            }
        }
    }
    removal::ensure_replaced_plugins_match(txn, owner, &replacements).await
}

/// Local publication is restored only when the transaction owner proves no
/// attempt committed; otherwise the published artifacts remain available.
#[derive(Debug, thiserror::Error)]
pub enum PluginStoreChangeError {
    #[error("{0}")]
    PinConflict(String),
    #[error(fmt = gents_protocol::error_chain::held)]
    Rejected(#[source] anyhow::Error),
    #[error(fmt = gents_protocol::error_chain::held)]
    Unconfirmed(#[from] anyhow::Error),
}

impl From<gents_store::config_client::ConfigClientError> for PluginStoreChangeError {
    fn from(error: gents_store::config_client::ConfigClientError) -> Self {
        Self::Unconfirmed(error.into())
    }
}

impl gents_store::config_client::TransactionFailure for PluginStoreChangeError {
    fn config_client_error(&self) -> Option<&gents_store::config_client::ConfigClientError> {
        match self {
            Self::PinConflict(_) => None,
            Self::Rejected(error) | Self::Unconfirmed(error) => {
                gents_store::config_client::TransactionFailure::config_client_error(error)
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PackChangeError {
    #[error(
        "{}",
        refusal::document_change_message(coordinate, edited, 0, true, PackChangeSurface::Local)
    )]
    Edited {
        coordinate: String,
        edited: Vec<String>,
    },
    #[error(
        "{}",
        refusal::document_change_message(
            coordinate,
            differing,
            0,
            false,
            PackChangeSurface::Local
        )
    )]
    Differing {
        coordinate: String,
        differing: Vec<String>,
    },
    #[error(transparent)]
    Grant(#[from] GrantError),
    #[error(transparent)]
    Slots(#[from] super::SlotBindingError),
    #[error(transparent)]
    PluginReference(#[from] PluginReferenceUnresolved),
    #[error(transparent)]
    Hosted(#[from] HostedRefusal),
    #[error("{error}. Next: {next}")]
    Refused {
        error: gents_protocol::operations::pack::PackOperationError,
        next: String,
    },
    #[error(fmt = gents_protocol::error_chain::held)]
    Other(#[from] anyhow::Error),
}

impl PackChangeError {
    /// This refusal's text as `surface` reads it; only the document refusals
    /// name a step that differs by surface.
    pub fn message_for_surface(&self, surface: PackChangeSurface) -> String {
        match self {
            Self::Edited { coordinate, edited } => {
                refusal::document_change_message(coordinate, edited, 0, true, surface)
            }
            Self::Differing {
                coordinate,
                differing,
            } => refusal::document_change_message(coordinate, differing, 0, false, surface),
            Self::Hosted(refusal) => refusal.message_for_surface(surface),
            other => other.to_string(),
        }
    }

    /// Erasing through `anyhow::Error::from` would hide an access error at the
    /// top of `Other`: a transparent variant's `source()` skips its own inner
    /// error, so a transaction owner or classifier searching the chain could
    /// not find it.
    pub fn into_anyhow(self) -> anyhow::Error {
        match self {
            Self::Other(error) | Self::Grant(GrantError::Other(error)) => error,
            Self::Slots(error) => error.into_anyhow(),
            refusal => refusal.into(),
        }
    }

    /// This failure of a pack transaction whose plugins were staged, saying
    /// what became of the stage: restored when the transaction was confirmed
    /// `rejected`, left published otherwise.
    pub(crate) fn after_plugin_stage(self, rejected: bool) -> Self {
        match self {
            Self::Other(error) => Self::Other(error.context(if rejected {
                "pack document transaction was rejected; local plugin records were restored"
            } else {
                "pack document outcome was not confirmed; local plugins remain published"
            })),
            refusal => refusal,
        }
    }
}

impl From<gents_protocol::operations::pack::PackOperationError> for PackChangeError {
    fn from(error: gents_protocol::operations::pack::PackOperationError) -> Self {
        Self::Other(anyhow::Error::new(error))
    }
}

impl From<PackRemovalError> for PackChangeError {
    fn from(error: PackRemovalError) -> Self {
        Self::Other(error.into())
    }
}

impl From<gents_store::config_client::ConfigClientError> for PackChangeError {
    fn from(error: gents_store::config_client::ConfigClientError) -> Self {
        Self::Other(error.into())
    }
}

impl gents_store::config_client::TransactionFailure for PackChangeError {
    fn config_client_error(&self) -> Option<&gents_store::config_client::ConfigClientError> {
        match self {
            Self::Edited { .. }
            | Self::Differing { .. }
            | Self::Grant(GrantError::Ungranted { .. } | GrantError::PrivilegedTools { .. })
            | Self::Slots(super::SlotBindingError::Unbound { .. })
            | Self::PluginReference(_)
            | Self::Hosted(_)
            | Self::Refused { .. } => None,
            Self::Other(error)
            | Self::Grant(GrantError::Other(error))
            | Self::Slots(super::SlotBindingError::Other(error)) => {
                gents_store::config_client::TransactionFailure::config_client_error(error)
            }
        }
    }
}

pub async fn record_plugin_store_change(
    access: &ConfigAccess,
    owner: &str,
    home: &Path,
    coordinate: &str,
    installed: Option<&PackIdentity>,
    profile_policy: &'static dyn gents_documents::inference_backend::AdvertisedProfilePolicy,
) -> std::result::Result<(), PluginStoreChangeError> {
    record_plugin_store_change_as(
        access,
        owner,
        None,
        home,
        coordinate,
        installed,
        profile_policy,
    )
    .await
}

/// Model-facing callers pass the invoking DID; `owner` is document scope, not authentication.
pub async fn record_plugin_store_change_as(
    access: &ConfigAccess,
    owner: &str,
    identity: Option<Did>,
    home: &Path,
    coordinate: &str,
    installed: Option<&PackIdentity>,
    profile_policy: &'static dyn gents_documents::inference_backend::AdvertisedProfilePolicy,
) -> std::result::Result<(), PluginStoreChangeError> {
    record_plugin_store_change_as_with_node_binding(
        access,
        owner,
        identity,
        PluginStoreLocation { home, coordinate },
        installed,
        None,
        profile_policy,
    )
    .await
}

/// Tells the node that `coordinate`'s plugins were retired from `home` after
/// [`ensure_plugins_unreferenced`] allowed it: the record that listed them is
/// released, where a notice of files that merely disappeared keeps it.
pub async fn record_plugin_retirement_as(
    access: &ConfigAccess,
    owner: &str,
    identity: Option<Did>,
    home: &Path,
    coordinate: &str,
    profile_policy: &'static dyn gents_documents::inference_backend::AdvertisedProfilePolicy,
) -> std::result::Result<(), PluginStoreChangeError> {
    record_plugin_store_change_with_stage(
        access,
        owner,
        identity,
        PluginStoreLocation { home, coordinate },
        None,
        PluginStageContext {
            node_binding: None,
            changes: None,
            pin_migration: None,
            fence: None,
            retired: true,
        },
        profile_policy,
    )
    .await
}

pub async fn record_plugin_store_change_as_with_node_binding(
    access: &ConfigAccess,
    owner: &str,
    identity: Option<Did>,
    location: PluginStoreLocation<'_>,
    installed: Option<&PackIdentity>,
    node_binding: Option<&gents_documents::ConfigurationNodeBinding>,
    profile_policy: &'static dyn gents_documents::inference_backend::AdvertisedProfilePolicy,
) -> std::result::Result<(), PluginStoreChangeError> {
    record_plugin_store_change_with_stage(
        access,
        owner,
        identity,
        location,
        installed,
        PluginStageContext {
            node_binding,
            changes: None,
            pin_migration: None,
            fence: None,
            retired: false,
        },
        profile_policy,
    )
    .await
}

/// Publishes a trusted host stage inside the configuration transaction. The
/// staging owner retains the plugin store fence until transaction finality.
pub async fn record_staged_plugin_store_change(
    access: &ConfigAccess,
    owner: &str,
    location: PluginStoreLocation<'_>,
    installed: Option<&PackIdentity>,
    changes: &crate::pack::plugin_lifecycle::PluginStageChanges,
    move_pin_tools: &[String],
    profile_policy: &'static dyn gents_documents::inference_backend::AdvertisedProfilePolicy,
) -> std::result::Result<(), PluginStoreChangeError> {
    let migration = if move_pin_tools.is_empty() {
        None
    } else {
        let replacement = installed.ok_or_else(|| {
            PluginStoreChangeError::Rejected(anyhow::anyhow!(
                "moving pins requires a replacement pack"
            ))
        })?;
        pin_migration::prepare(access, owner, replacement, move_pin_tools)
            .await
            .map_err(|error| PluginStoreChangeError::Rejected(error.into()))?
    };
    record_plugin_store_change_with_stage(
        access,
        owner,
        None,
        location,
        installed,
        PluginStageContext {
            node_binding: None,
            changes: Some(changes),
            pin_migration: migration.as_ref(),
            fence: None,
            retired: false,
        },
        profile_policy,
    )
    .await
}

pub(crate) async fn record_staged_plugin_store_change_as_with_node_binding(
    access: &ConfigAccess,
    owner: &str,
    identity: Option<Did>,
    location: PluginStoreLocation<'_>,
    installed: Option<&PackIdentity>,
    stage: PluginStageContext<'_>,
    profile_policy: &'static dyn gents_documents::inference_backend::AdvertisedProfilePolicy,
) -> std::result::Result<(), PluginStoreChangeError> {
    record_plugin_store_change_with_stage(
        access,
        owner,
        identity,
        location,
        installed,
        stage,
        profile_policy,
    )
    .await
}

#[derive(Clone, Copy)]
pub struct PluginStoreLocation<'a> {
    pub home: &'a Path,
    pub coordinate: &'a str,
}

pub(crate) struct PluginStageContext<'a> {
    pub(crate) node_binding: Option<&'a gents_documents::ConfigurationNodeBinding>,
    pub(crate) changes: Option<&'a crate::pack::plugin_lifecycle::PluginStageChanges>,
    pub(crate) pin_migration: Option<&'a PinPlan>,
    /// Read again inside the publishing transaction before anything is
    /// written.
    pub(crate) fence: Option<&'a dyn PublicationFence>,
    /// The plugins were retired, so the node's record of them is released
    /// rather than kept as evidence (Lean `Configuration.retainPluginStoreRecord`).
    pub(crate) retired: bool,
}

async fn record_plugin_store_change_with_stage(
    access: &ConfigAccess,
    owner: &str,
    identity: Option<Did>,
    location: PluginStoreLocation<'_>,
    installed: Option<&PackIdentity>,
    stage: PluginStageContext<'_>,
    profile_policy: &'static dyn gents_documents::inference_backend::AdvertisedProfilePolicy,
) -> std::result::Result<(), PluginStoreChangeError> {
    if let Some(identity) = identity {
        if access.actor_did().as_deref() != Some(identity.as_str()) {
            return Err(PluginStoreChangeError::Rejected(
                gents_store::config_client::ConfigClientError::TransactionActorMismatch.into(),
            ));
        }
    }
    let result = pin_migration::transact_publication(
        access,
        "pack.record_plugin_store",
        stage.pin_migration,
        |txn| {
            let stage = &stage;
            Box::pin(async move {
                if let Some(fence) = stage.fence {
                    fence
                        .holds(txn)
                        .await
                        .map_err(|broken| PluginStoreChangeError::Rejected(broken.into()))?;
                }
                if let Some(changes) = stage.changes {
                    txn.stage_plugin_delete_roots(
                        &changes
                            .previous
                            .iter()
                            .map(|plugin| plugin.projected())
                            .collect::<Vec<_>>(),
                        &changes
                            .installed
                            .iter()
                            .map(|plugin| plugin.projected())
                            .collect::<Vec<_>>(),
                    )
                    .await?;
                }
                pin_migration::apply(stage.pin_migration, txn, owner, installed, profile_policy)
                    .await
                    .map_err(|error| PluginStoreChangeError::Rejected(error.into()))?;
                write_plugin_record(txn, owner, location, installed, stage, profile_policy).await
            })
        },
    )
    .await;
    result.map_err(|failure| classify_plugin_store_failure(failure.error, failure.unconfirmed))
}

fn classify_plugin_store_failure(
    error: PluginStoreChangeError,
    unconfirmed: bool,
) -> PluginStoreChangeError {
    if unconfirmed {
        PluginStoreChangeError::Unconfirmed(error.into())
    } else {
        match error {
            PluginStoreChangeError::Unconfirmed(error) => PluginStoreChangeError::Rejected(error),
            other => other,
        }
    }
}

/// Apply the reviewed plugin identity without replacing any existing pack documents.
async fn write_installed_plugin_identity(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    pack: &PackIdentity,
    node_binding: Option<&gents_documents::ConfigurationNodeBinding>,
    source: Option<&PackSource>,
) -> Result<()> {
    let prior = read_record(txn, owner, &pack.coordinate).await?;
    anyhow::ensure!(
        prior.doc_id == pack.installation_doc_id,
        "pack installation changed after preparation"
    );
    let documents = prior.documents.values().cloned().collect();
    if prior.doc_id.is_none() || prior.plugin_store {
        write_record_in_txn(
            txn,
            owner,
            &prior,
            RecordWrite {
                pack,
                documents,
                explicit: false,
                plugin_store: true,
                source,
            },
            node_binding,
        )
        .await?;
    } else {
        let mut plugins = prior.plugins.clone();
        for plugin in &pack.plugins {
            plugins.retain(|kept| kept.name != plugin.name);
            plugins.push(plugin.clone());
        }
        let identity = PackIdentity {
            installation_doc_id: prior.doc_id.clone(),
            agent_bindings: prior.agent_bindings.clone(),
            coordinate: pack.coordinate.clone(),
            version: prior.version.clone().unwrap_or_default(),
            digest: prior.digest.clone().unwrap_or_default(),
            collections: prior.collections.clone(),
            plugins,
            dependencies: Vec::new(),
            explicit: prior.explicit,
        };
        write_record_in_txn(
            txn,
            owner,
            &prior,
            RecordWrite {
                pack: &identity,
                documents,
                explicit: false,
                plugin_store: prior.plugin_store,
                source: None,
            },
            node_binding,
        )
        .await?;
    }
    Ok(())
}

async fn write_plugin_record(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    location: PluginStoreLocation<'_>,
    installed: Option<&PackIdentity>,
    stage: &PluginStageContext<'_>,
    profile_policy: &'static dyn gents_documents::inference_backend::AdvertisedProfilePolicy,
) -> std::result::Result<(), PluginStoreChangeError> {
    let PluginStoreLocation { home, coordinate } = location;
    let PluginStageContext {
        node_binding,
        changes,
        retired,
        ..
    } = *stage;
    let dropped: BTreeSet<String> = changes
        .map(|changes| {
            changes
                .dropped
                .iter()
                .map(|plugin| format!("{}/{}", plugin.namespace, plugin.name))
                .collect()
        })
        .unwrap_or_default();
    if !dropped.is_empty() {
        ensure_plugins_unreferenced(txn, owner, &dropped)
            .await
            .map_err(PluginStoreChangeError::Rejected)?;
    }
    if let Some(pack) = installed {
        if let Some(conflict) =
            plugin_replacement_conflict_in_txn(txn, owner, std::slice::from_ref(pack)).await?
        {
            return Err(PluginStoreChangeError::PinConflict(conflict));
        }
    }
    let current_home = super::read_home_install(home, coordinate)?;
    let current_source = current_home
        .as_ref()
        .and_then(|record| record.source.clone());
    let current_identity = current_home.map(|record| PackIdentity {
        installation_doc_id: None,
        agent_bindings: BTreeMap::new(),
        coordinate: record.coordinate,
        version: record.version,
        digest: record.digest,
        collections: Vec::new(),
        plugins: record.plugins,
        dependencies: Vec::new(),
        explicit: true,
    });
    let installed = current_identity.as_ref().or(installed);
    let retained = installed.is_none()
        && crate::plugin::store::list_records(home)?
            .iter()
            .any(|plugin| plugin.owner_pack_coordinate.as_deref() == Some(coordinate));
    let prior = read_record(txn, owner, coordinate).await?;
    let documents: Vec<RecordedDocument> = prior.documents.values().cloned().collect();
    let own = prior.doc_id.is_none() || prior.plugin_store;
    match installed {
        Some(pack)
            if own && pack.plugins.is_empty() && prior.doc_id.is_some() && !dropped.is_empty() =>
        {
            return remove_record_in_txn(
                txn,
                owner,
                coordinate,
                &prior,
                DriftPolicy::Refuse,
                profile_policy,
            )
            .await
            .map(|_| ())
            .map_err(|error| error.into_anyhow().into());
        }
        Some(pack) if own => {
            return write_record_in_txn(
                txn,
                owner,
                &prior,
                RecordWrite {
                    pack,
                    documents,
                    explicit: false,
                    plugin_store: true,
                    source: current_source.as_ref(),
                },
                node_binding,
            )
            .await
            .map_err(Into::into)
        }
        None if prior.doc_id.is_none() => return Ok(()),
        None if own && !retained && (retired || prior.plugins.is_empty()) => {
            return remove_record_in_txn(
                txn,
                owner,
                coordinate,
                &prior,
                DriftPolicy::Refuse,
                profile_policy,
            )
            .await
            .map(|_| ())
            .map_err(|error| error.into_anyhow().into());
        }
        _ => {}
    }
    let mut plugins = prior.plugins.clone();
    for plugin in installed.map_or(&[][..], |pack| &pack.plugins[..]) {
        plugins.retain(|kept| kept.name != plugin.name);
        plugins.push(plugin.clone());
    }
    let unchanged = PackIdentity {
        installation_doc_id: prior.doc_id.clone(),
        agent_bindings: prior.agent_bindings.clone(),
        coordinate: coordinate.to_owned(),
        version: prior.version.clone().unwrap_or_default(),
        digest: prior.digest.clone().unwrap_or_default(),
        collections: prior.collections.clone(),
        plugins,
        dependencies: Vec::new(),
        explicit: prior.explicit,
    };
    let plugin_store = prior.plugin_store;
    write_record_in_txn(
        txn,
        owner,
        &prior,
        RecordWrite {
            pack: &unchanged,
            documents,
            explicit: false,
            plugin_store,
            source: None,
        },
        node_binding,
    )
    .await
    .map_err(Into::into)
}

fn is_plugin_store_row(row: &Value) -> bool {
    row["plugin_store"].as_bool() == Some(true)
}

async fn remove_record_in_txn(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    coordinate: &str,
    record: &Record,
    policy: DriftPolicy,
    profile_policy: &'static dyn gents_documents::inference_backend::AdvertisedProfilePolicy,
) -> Result<RemoveReport, PackChangeError> {
    let doc_id = record
        .doc_id
        .clone()
        .with_context(|| format!("{coordinate} is not installed for {owner}"))?;

    let mut report = RemoveReport {
        pack: coordinate.to_owned(),
        documents: InstallReport {
            plugins: record.plugins.clone(),
            ..InstallReport::default()
        },
        retained: Vec::new(),
        dependencies: Vec::new(),
        digests: std::iter::once(record.digest.clone())
            .flatten()
            .chain(record.history.iter().cloned())
            .collect(),
    };
    let mut edited = Vec::new();
    let mut removals = Vec::new();

    let checked: Vec<(Collection, &str)> = record
        .documents
        .values()
        .filter(|document| document.created)
        .filter_map(|document| {
            Some((
                managed_collection(&document.collection)?,
                document.id.as_str(),
            ))
        })
        .collect();
    let live = live_digests(txn, owner, checked).await?;

    for (name, document) in &record.documents {
        if !document.created {
            report.documents.adopted.push(name.clone());
            continue;
        }
        let Some(collection) = managed_collection(&document.collection) else {
            report.retained.push(Retained {
                item: format!("{} {}", document.collection, document.id),
                reason: "collection is no longer managed; the document stays dormant".to_owned(),
            });
            continue;
        };
        let observed = live.get(&(collection, document.id.clone())).cloned();
        require_owned_document_visible(&document.collection, &document.id, observed.is_some())?;
        match observed {
            None => unreachable!("document visibility was checked"),
            Some(_) if is_reserved(document) => {}
            Some(live) if live != document.digest => match policy {
                DriftPolicy::Refuse => {
                    edited.push(name.clone());
                    continue;
                }
                DriftPolicy::Keep => {
                    report.documents.kept.push(name.clone());
                    continue;
                }
                DriftPolicy::Overwrite => {}
            },
            Some(_) => {}
        }
        report.documents.removed.push(name.clone());
        removals.push((collection, owner.to_owned(), document.id.clone()));
    }
    if !edited.is_empty() {
        return Err(PackChangeError::Edited {
            coordinate: coordinate.to_owned(),
            edited,
        });
    }
    ensure_removal_origin(txn, owner, coordinate, &removals).await?;

    let plan = DesiredStateApplyPlan::new(Vec::new())?.with_removals(removals)?;
    gents_documents::validate_desired_state_plan(txn, &plan, profile_policy).await?;
    report.documents.applied =
        gents_documents::apply_desired_state_plan(txn, &plan, profile_policy).await?;

    txn.delete_configuration_document(RECORD, &doc_id).await?;

    Ok(report)
}

pub async fn remove_pack(
    access: &ConfigAccess,
    owner: &str,
    coordinate: &str,
    policy: DriftPolicy,
    profile_policy: &'static dyn gents_documents::inference_backend::AdvertisedProfilePolicy,
) -> Result<RemoveReport, PackChangeError> {
    // The callback re-reads the installation record and plans every removal
    // from that read inside the transaction, so a confirmed conflict is rebuilt.
    access
        .transact_signed_conflict_rebuild("pack.remove", |txn| {
            Box::pin(async move {
                let record = read_record(txn, owner, coordinate).await?;
                if record.doc_id.is_none() {
                    return Err(
                        anyhow::anyhow!("{coordinate} is not installed for {owner}").into(),
                    );
                }
                if record.plugin_store {
                    return Err(anyhow::anyhow!(
                        "{coordinate} is not installed as a pack for {owner}: only its plugins \
                         are, through gents config pack plugin install; remove them with gents config pack plugin remove"
                    )
                    .into());
                }
                if !record.required_by.is_empty() {
                    let dependents: Vec<&str> =
                        record.required_by.iter().map(String::as_str).collect();
                    return Err(anyhow::anyhow!(
                        "{coordinate} is required by {}; remove {} first",
                        dependents.join(", "),
                        if dependents.len() == 1 { "it" } else { "them" }
                    )
                    .into());
                }
                let mut report =
                    remove_record_in_txn(txn, owner, coordinate, &record, policy, profile_policy).await?;
                report.dependencies =
                    dependencies::release_in_txn(txn, owner, coordinate, policy, profile_policy).await?;
                let released = std::iter::once(&report)
                    .chain(&report.dependencies)
                    .flat_map(|removed| {
                        let (namespace, _) =
                            crate::pack::registry::split_pack_coordinate(&removed.pack);
                        removed
                            .documents
                            .plugins
                            .iter()
                            .map(move |plugin| format!("{namespace}/{}", plugin.name))
                    })
                    .collect();
                let (excluded_agents, excluded_tools) = removed_agent_and_tools_ids(
                    std::iter::once(&report).chain(&report.dependencies),
                );
                removal::ensure_plugins_unreferenced_excluding(
                    txn,
                    owner,
                    &released,
                    &excluded_agents,
                    &excluded_tools,
                )
                .await?;
                Ok(report)
            })
        })
        .await
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct InstalledPack {
    pub coordinate: String,
    pub version: String,
    pub digest: String,
    pub source: Option<PackSource>,
}

fn installed_pack_row(row: crate::views::InstalledPackRow) -> Result<InstalledPack> {
    let required = |value: Option<String>, field: &str| {
        value.with_context(|| {
            format!(
                "installation record {} has a missing or malformed {field} field",
                row.doc_id
            )
        })
    };
    Ok(InstalledPack {
        coordinate: required(row.coordinate, "coordinate")?,
        version: required(row.version, "version")?,
        digest: required(row.digest, "digest")?,
        source: row.source,
    })
}

pub async fn list_installed_packs(
    access: &ConfigAccess,
    owner: &str,
) -> Result<Vec<InstalledPack>> {
    access
        .read_view(&crate::views::InstalledPacks::new(owner))
        .await?
        .into_iter()
        .filter(|row| row.plugin_store != Some(true))
        .map(installed_pack_row)
        .collect()
}

pub async fn read_installed_pack(
    access: &ConfigAccess,
    owner: &str,
    coordinate: &str,
) -> Result<Option<InstalledPack>> {
    let rows = access
        .read_view(&crate::views::InstalledPacks::new(owner).coordinate(coordinate))
        .await?;
    anyhow::ensure!(
        rows.len() <= 1,
        "{coordinate} has more than one installation record for its owner"
    );
    rows.into_iter()
        .next()
        .filter(|row| row.plugin_store != Some(true))
        .map(installed_pack_row)
        .transpose()
}

/// The `(collection, id)` pairs `coordinate`'s installation record for
/// `owner` lists, in record order. Empty when the pack has no node record
/// (an assets or plugins pack, or none installed).
pub async fn installed_pack_documents(
    access: &ConfigAccess,
    owner: &str,
    coordinate: &str,
) -> Result<Vec<(Collection, String)>> {
    Ok(installed_pack_record(access, owner, coordinate).await?.1)
}

/// [`installed_pack_documents`] with the pack digest the record names.
pub async fn installed_pack_record(
    access: &ConfigAccess,
    owner: &str,
    coordinate: &str,
) -> Result<(Option<String>, Vec<(Collection, String)>)> {
    use gents_protocol::document_query::{
        fields::pack_installation as fields, Filter, Query, Selection,
    };
    let query = Query::select(
        Selection::doc_id()
            .field(fields::DIGEST)
            .field(fields::DOCUMENTS)
            .field(fields::PLUGIN_STORE),
    )
    .filter(Filter::eq(fields::NODE_DID, owner))
    .filter(Filter::eq(fields::COORDINATE, coordinate))
    .limit(2)
    .render();
    let response = access.read(&query).await?;
    let rows = response["data"][RECORD]
        .as_array()
        .context("reading the pack installation record")?;
    anyhow::ensure!(
        rows.len() <= 1,
        "{coordinate} has more than one installation record for {owner}"
    );
    let Some(row) = rows.first().filter(|row| !is_plugin_store_row(row)) else {
        return Ok((None, Vec::new()));
    };
    Ok((
        row["digest"].as_str().map(str::to_owned),
        decode_record_field::<Vec<RecordedDocument>>(row, "documents", owner, coordinate)?
            .into_iter()
            .filter_map(|document| Some((managed_collection(&document.collection)?, document.id)))
            .collect(),
    ))
}

pub async fn installed_packs(
    home: Option<&Path>,
    node: Option<(&ConfigAccess, &str)>,
) -> Result<Vec<InstalledPack>> {
    let mut packs = BTreeMap::new();
    if let Some(home) = home {
        for record in super::list_home_installs(home)? {
            packs.insert(
                record.coordinate.clone(),
                InstalledPack {
                    coordinate: record.coordinate,
                    version: record.version,
                    digest: record.digest,
                    source: record.source,
                },
            );
        }
    }
    if let Some((access, owner)) = node {
        for pack in list_installed_packs(access, owner).await? {
            packs.insert(pack.coordinate.clone(), pack);
        }
    }
    Ok(packs.into_values().collect())
}

pub async fn referenced_pack_digests(
    home: &Path,
    node: Option<&ConfigAccess>,
) -> Result<BTreeSet<String>> {
    let home_owned = home.to_owned();
    let installs = nuclei::task::spawn_blocking(move || super::list_home_installs(&home_owned))
        .join()
        .await
        .map_err(|error| anyhow::anyhow!("listing home pack installs failed: {error}"))??;
    let mut digests = BTreeSet::new();
    for record in installs {
        digests.insert(record.digest);
    }
    if let Some(access) = node {
        use gents_protocol::document_query::{
            fields::pack_installation as fields, Query, Selection,
        };
        let query = Query::select(
            Selection::new()
                .field(fields::DIGEST)
                .field(fields::HISTORY),
        )
        .render();
        let response = access.read(&query).await?;
        for row in response["data"][RECORD]
            .as_array()
            .context("reading the pack installation records")?
        {
            if let Some(digest) = row.get("digest").and_then(Value::as_str) {
                digests.insert(digest.to_owned());
            }
            let history: Vec<String> = decode_record_field(row, "history", "*", "*")?;
            digests.extend(history);
        }
    }
    Ok(digests)
}

fn required_record_field_str<'a>(row: &'a Value, field: &str) -> Result<&'a str> {
    row.get(field).and_then(Value::as_str).with_context(|| {
        let doc_id = row.get("_docID").and_then(Value::as_str).unwrap_or("?");
        format!("installation record {doc_id} has a missing or malformed {field} field")
    })
}

pub(crate) fn installable_documents(config: &PackConfig) -> Result<Vec<DesiredStateApplyDocument>> {
    Ok(DesiredStateApplyPlan::from_pack_config(config)?
        .documents()
        .iter()
        .filter(|document| !document.collection.keyed_by_owner())
        .cloned()
        .collect())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod pushdown_tests;
