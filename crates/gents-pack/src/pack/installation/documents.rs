use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::pack::archive::PackArchive;
use gents_documents::PackConfig;
use gents_store::config_client::ConfigAccess;

use super::super::home_install::materialize_asset_pack;
use super::super::{
    HomePackInstall, InstalledVia, PackInferenceBindingPreview, PackInferenceBindings,
    PackInstallOptions,
};
use super::host_roots::default_host_tool_roots;
use super::{DriftPolicy, InstallReport, InstalledPackPlugin, PackChangeError, PackIdentity};

pub(crate) fn sdl_paths(manifest: &super::super::PackManifest) -> std::collections::BTreeSet<&str> {
    let mut paths: std::collections::BTreeSet<&str> = manifest
        .metadata
        .assets
        .iter()
        .map(String::as_str)
        .filter(|path| {
            path.starts_with("schemas/") && (path.ends_with(".graphql") || path.ends_with(".gql"))
        })
        .collect();
    paths.extend(manifest.schemas.iter().map(String::as_str));
    paths
}

pub(crate) fn policy_paths(
    manifest: &super::super::PackManifest,
) -> std::collections::BTreeSet<&str> {
    let mut paths: std::collections::BTreeSet<&str> = manifest
        .metadata
        .assets
        .iter()
        .map(String::as_str)
        .filter(|path| path.starts_with("policies/") && path.ends_with(".json"))
        .collect();
    paths.extend(manifest.policies.iter().map(String::as_str));
    paths
}

pub fn document_pack_schema_paths(manifest: &super::super::PackManifest) -> Result<Vec<&str>> {
    for path in manifest
        .metadata
        .assets
        .iter()
        .filter(|path| path.starts_with("schemas/"))
    {
        anyhow::ensure!(
            !path.ends_with(".patch.json") && !path.ends_with(".json-patch"),
            "document packs containing schema patches require the CLI installer"
        );
    }
    Ok(sdl_paths(manifest).into_iter().collect())
}

/// The collections the SDL of the stored pack `digest` declares.
pub fn declared_collections(
    home: &Path,
    digest: &str,
) -> Result<std::collections::BTreeSet<String>> {
    match crate::pack::store::PackStore::new(home).open(digest) {
        Ok(archive) => archive_declared_collections(&archive),
        Err(store_error) => {
            for (_, bytes) in gents_core_packs::archives() {
                if let Ok(header) = crate::pack::archive::peek_header(
                    *bytes,
                    crate::pack::archive::Bounds::default(),
                ) {
                    if header.digest == digest {
                        let archive = PackArchive::from_bytes(bytes)?;
                        return archive_declared_collections(&archive);
                    }
                }
            }
            Err(store_error)
        }
    }
}

fn archive_declared_collections(
    archive: &PackArchive,
) -> Result<std::collections::BTreeSet<String>> {
    let mut declared = std::collections::BTreeSet::new();
    for path in sdl_paths(archive.manifest()) {
        let sdl = std::str::from_utf8(archive.asset(path)?)
            .with_context(|| format!("pack schema {path:?} is not UTF-8"))?;
        declared.extend(query::parse_sdl(sdl)?.into_iter().map(|schema| schema.name));
    }
    Ok(declared)
}

/// The fields of a declared collection and the field sets of its unique
/// indexes, as DefraDB's SDL parser reads them.
#[derive(Default)]
struct SdlType {
    fields: std::collections::BTreeSet<String>,
    unique: Vec<Vec<String>>,
}

fn sdl_types(sdl: &str) -> Result<BTreeMap<String, SdlType>> {
    let named = |value: &serde_json::Value| {
        value
            .get("Name")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    let list = |value: &serde_json::Value, key: &str| -> Vec<serde_json::Value> {
        value
            .get(key)
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let mut types = BTreeMap::new();
    for collection in query::parse_sdl(sdl)? {
        let collection = serde_json::to_value(&collection)?;
        let mut declared = SdlType {
            fields: list(&collection, "Fields")
                .iter()
                .filter_map(named)
                .collect(),
            ..SdlType::default()
        };
        for index in list(&collection, "Indexes") {
            if index.get("Unique").and_then(serde_json::Value::as_bool) == Some(true) {
                declared
                    .unique
                    .push(list(&index, "Fields").iter().filter_map(named).collect());
            }
        }
        types.insert(
            named(&collection).context("collection is missing Name")?,
            declared,
        );
    }
    Ok(types)
}

/// Unique key field sets per declared collection.
pub type UniqueKeySets = BTreeMap<String, Vec<Vec<String>>>;
/// Field names per declared collection.
pub type CollectionFields = BTreeMap<String, Vec<String>>;
/// Each data collection a pack schema file declares alone, with that file's SDL.
pub type CollectionSchemas = BTreeMap<String, String>;

/// Checks `plugin`'s `data` against the pack that ships it
/// and returns each declared collection's unique key field sets and field
/// names. Every path that installs a pack plugin goes through this check.
pub fn plugin_data_unique_keys<'a>(
    manifest: &super::super::PackManifest,
    plugin: &super::super::PackPlugin,
    asset: &dyn Fn(&str) -> Result<&'a [u8]>,
) -> Result<(UniqueKeySets, CollectionFields, CollectionSchemas)> {
    let name = &plugin.name;
    let Some(data) = &plugin.data else {
        return Ok((BTreeMap::new(), BTreeMap::new(), BTreeMap::new()));
    };
    let mut types = BTreeMap::new();
    // A data collection one schema file declares alone keeps that file's
    // exact SDL: the trusted schema a client-signed write signs against.
    let mut schemas = BTreeMap::new();
    for path in sdl_paths(manifest) {
        let sdl = std::str::from_utf8(asset(path)?)?;
        let declared = sdl_types(sdl)?;
        if let [collection] = declared.keys().collect::<Vec<_>>().as_slice() {
            if data.collections.contains(collection) {
                schemas.insert((*collection).clone(), sdl.to_owned());
            }
        }
        types.extend(declared);
    }
    let mut keys = BTreeMap::new();
    let mut fields = BTreeMap::new();
    for collection in &data.collections {
        let declared = types.get(collection).with_context(|| {
            format!(
                "plugin {name:?} data.collections names {collection:?}, which no schemas/*.graphql \
                 in the pack declares; add the type to the pack's SDL or drop it"
            )
        })?;
        keys.insert(collection.clone(), declared.unique.clone());
        fields.insert(
            collection.clone(),
            declared.fields.iter().cloned().collect(),
        );
    }
    for field in data.stamped.keys() {
        anyhow::ensure!(
            data.collections
                .iter()
                .any(|collection| types[collection].fields.contains(field)),
            "plugin {name:?} data.stamped field {field:?} is not a field of any collection in \
             data.collections; stamp a field the pack's SDL declares — see config {{\"argv\":[\"help\",\"source\",\"plugin\"]}}"
        );
    }
    Ok((keys, fields, schemas))
}

/// A dependency prepared for the install of its dependent, installed like
/// the root but flagged non-explicit. `manifest`, `digest` and `assets` hold
/// what its install reads: the manifest, the pack digest, and the schema and
/// plugin files.
pub struct PreparedDependency {
    pub(crate) installation_doc_id: Option<String>,
    pub(crate) agent_bindings: super::super::PackAgentBindings,
    pub(crate) coordinate: String,
    pub config: PackConfig,
    pub inference: PackInferenceBindingPreview,
    pub(crate) collections: Vec<super::super::collection_ownership::RecordedCollection>,
    pub declared_collections: Vec<super::super::collection_ownership::PackDeclaredCollectionStatus>,
    pub(crate) manifest: super::super::PackManifest,
    pub(crate) digest: String,
    pub(crate) assets: BTreeMap<String, Vec<u8>>,
    pub(super) snapshot: Option<super::InstalledDependencySnapshot>,
    variables: BTreeMap<String, Option<String>>,
    reconfigure: bool,
    installer_root_tools: Vec<String>,
}

pub struct PreparedDocumentPackInstall {
    pub installation_doc_id: Option<String>,
    pub agent_bindings: super::super::PackAgentBindings,
    pub(crate) node_binding: Option<gents_documents::ConfigurationNodeBinding>,
    pub config: PackConfig,
    pub inference: PackInferenceBindingPreview,
    pub dependency_inference: BTreeMap<String, PackInferenceBindingPreview>,
    pub dependencies: Vec<PreparedDependency>,
    pub(crate) collections: Vec<super::super::collection_ownership::RecordedCollection>,
    pub declared_collections: Vec<super::super::collection_ownership::PackDeclaredCollectionStatus>,
    pub sources: BTreeMap<String, super::PackSource>,
    pub(super) root_snapshot: Option<super::InstalledDependencySnapshot>,
    pub(super) pin_migration: Option<super::PinPlan>,
    pub(super) variables: BTreeMap<String, Option<String>>,
    /// The root pack's Tools this install gives its installer's root.
    pub(super) installer_root_tools: Vec<String>,
}

/// One agent an install runs under its installer's root: an agent of the
/// pack `coordinate` whose Context selects Tools of that same pack that the
/// install gives the root. A preview lists these from the install's own
/// plan, and the installed record yields the same rows
/// ([`super::pack_root_record`]), so a consent and a grant name one thing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallerRootAgent {
    pub coordinate: String,
    /// The slot the pack authored the agent under, which names it before
    /// and after its install binds it; its DID when it has no slot.
    pub agent: String,
    pub name: Option<String>,
    pub tools: String,
}

fn installer_root_agents_of(
    coordinate: &str,
    config: &PackConfig,
    bindings: &super::super::PackAgentBindings,
    installer_root_tools: &[String],
) -> Vec<InstallerRootAgent> {
    config
        .agents
        .iter()
        .filter_map(|agent| {
            let context = agent.context_id.as_ref()?;
            let context = config
                .contexts
                .iter()
                .find(|candidate| candidate.context_id == *context)?;
            let tools = context.tools_id.as_ref()?;
            installer_root_tools
                .contains(tools)
                .then(|| InstallerRootAgent {
                    coordinate: coordinate.to_owned(),
                    agent: agent_slot_or_did(bindings, &agent.agent_did),
                    name: agent.display_name.clone(),
                    tools: tools.clone(),
                })
        })
        .collect()
}

/// The slot `bindings` binds to `agent_did`, or the DID itself.
pub(super) fn agent_slot_or_did(
    bindings: &super::super::PackAgentBindings,
    agent_did: &str,
) -> String {
    bindings
        .iter()
        .find(|(_, binding)| binding.agent_did == agent_did)
        .map_or_else(|| agent_did.to_owned(), |(slot, _)| slot.clone())
}

impl PreparedDocumentPackInstall {
    pub fn materialized_ids(&self) -> Result<BTreeMap<String, Vec<String>>> {
        let mut materialized = BTreeMap::<String, Vec<String>>::new();
        for (collection, mut id) in super::super::pack_document_digests(&self.config)?.into_keys() {
            if collection == gents_store::collection::Collection::Agent.graphql_type() {
                id = agent_slot_or_did(&self.agent_bindings, &id);
            } else {
                for (slot, binding) in &self.agent_bindings {
                    if binding
                        .agent_did
                        .starts_with(super::super::agent_bindings::SLOT_STAND_IN)
                    {
                        id =
                            id.replace(&binding.agent_did, &super::super::agent_did_variable(slot));
                    }
                }
            }
            materialized.entry(collection).or_default().push(id);
        }
        Ok(materialized)
    }

    pub async fn prepare_pin_migration(
        &mut self,
        access: &ConfigAccess,
        owner: &str,
        archive: &PackArchive,
        tools: &[String],
    ) -> Result<(), PackChangeError> {
        self.prepare_pin_migration_for_home(access, owner, archive, None, tools)
            .await
    }

    pub async fn prepare_pin_migration_for_home(
        &mut self,
        access: &ConfigAccess,
        owner: &str,
        archive: &PackArchive,
        plugin_home: Option<&std::path::Path>,
        tools: &[String],
    ) -> Result<(), PackChangeError> {
        if tools.is_empty() {
            return Ok(());
        }
        let manifest = archive.manifest();
        let plugins = manifest
            .metadata
            .plugins
            .iter()
            .map(|plugin| {
                Ok(InstalledPackPlugin {
                    name: plugin.name.clone(),
                    digest: artifact_digest(archive.asset(&plugin.artifact)?),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let root = PackIdentity::new(manifest, archive.digest(), plugins);
        self.pin_migration =
            super::pin_migration::prepare_for_home(access, owner, &root, plugin_home, tools)
                .await
                .map_err(anyhow::Error::from)?;
        Ok(())
    }

    /// The agents this install runs under its installer's root, of the root
    /// pack `root` and of each dependency it renders. A dependency it keeps
    /// as installed is not among them: its record holds its own
    /// ([`Self::kept_dependencies`]).
    pub fn installer_root_agents(
        &self,
        root: &super::super::PackManifest,
    ) -> Vec<InstallerRootAgent> {
        let mut agents = installer_root_agents_of(
            &format!("{}/{}", root.metadata.namespace, root.name),
            &self.config,
            &self.agent_bindings,
            &self.installer_root_tools,
        );
        for dependency in &self.dependencies {
            agents.extend(installer_root_agents_of(
                &dependency.coordinate,
                &dependency.config,
                &dependency.agent_bindings,
                &dependency.installer_root_tools,
            ));
        }
        agents
    }

    /// The dependencies this install keeps as the node has them.
    pub fn kept_dependencies(&self) -> Vec<&str> {
        self.dependencies
            .iter()
            .filter(|dependency| dependency.snapshot.is_some() && !dependency.reconfigure)
            .map(|dependency| dependency.coordinate.as_str())
            .collect()
    }
}

/// Public facts from the staged host, checked against the reviewed archives.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostedPackPreparation {
    pub agent_bindings: BTreeMap<String, super::super::PackAgentBindings>,
    pub plugin_digests: BTreeMap<String, String>,
}

impl PreparedDocumentPackInstall {
    pub fn hosted_preparation(
        &self,
        root: &super::super::PackManifest,
        home: &Path,
    ) -> Result<HostedPackPreparation> {
        let mut agent_bindings = BTreeMap::new();
        agent_bindings.insert(
            format!("{}/{}", root.metadata.namespace, root.name),
            self.agent_bindings.clone(),
        );
        for dependency in &self.dependencies {
            agent_bindings.insert(
                dependency.coordinate.clone(),
                dependency.agent_bindings.clone(),
            );
        }
        let shipped = std::iter::once(root)
            .chain(self.dependencies.iter().map(|d| &d.manifest))
            .flat_map(|manifest| {
                manifest
                    .metadata
                    .plugins
                    .iter()
                    .map(|plugin| format!("{}/{}", manifest.metadata.namespace, plugin.name))
            })
            .collect::<std::collections::BTreeSet<_>>();
        let mut plugin_digests = BTreeMap::new();
        for reference in std::iter::once(&self.config)
            .chain(self.dependencies.iter().map(|d| &d.config))
            .flat_map(|config| &config.tools)
            .flat_map(|tools| {
                tools
                    .integrations
                    .as_ref()
                    .and_then(|i| i.plugins.as_ref())
                    .into_iter()
                    .flatten()
            })
        {
            if !shipped.contains(&reference.plugin) {
                let (namespace, name) =
                    gents_documents::plugin_coordinate::parse_coordinate(&reference.plugin)?;
                let record = installed_plugin_record(home, namespace, name)?;
                plugin_digests.insert(reference.plugin.clone(), record.digest);
            }
        }
        Ok(HostedPackPreparation {
            agent_bindings,
            plugin_digests,
        })
    }
}

impl PreparedDocumentPackInstall {
    pub fn preserves_root_values(&self) -> bool {
        self.root_snapshot.is_some()
    }
    pub fn sync_applied_collections(
        &mut self,
        root_coordinate: &str,
        applied: &super::super::collection_ownership::AppliedPackGraphSchemas,
    ) {
        if let Some(recorded) = applied.plan.pack_collections.get(root_coordinate) {
            self.collections = recorded.clone();
        }
        if let Some(declared) = applied.plan.declared_collections.get(root_coordinate) {
            self.declared_collections = declared.clone();
        }
        for dependency in &mut self.dependencies {
            if let Some(recorded) = applied.plan.pack_collections.get(&dependency.coordinate) {
                dependency.collections = recorded.clone();
            }
            if let Some(declared) = applied
                .plan
                .declared_collections
                .get(&dependency.coordinate)
            {
                dependency.declared_collections = declared.clone();
            }
        }
    }
    pub(crate) fn resolved_variables(&self) -> &BTreeMap<String, Option<String>> {
        &self.variables
    }
}

impl PreparedDependency {
    pub fn coordinate(&self) -> &str {
        &self.coordinate
    }
    pub fn writes_documents(&self) -> bool {
        self.snapshot.is_none() || self.reconfigure
    }
    pub(crate) fn resolved_variables(&self) -> &BTreeMap<String, Option<String>> {
        &self.variables
    }
    pub(crate) fn was_installed(&self) -> bool {
        self.snapshot.is_some()
    }
    pub(crate) fn installs_plugins(&self) -> bool {
        self.snapshot.is_none() || self.reconfigure
    }
}

/// The record a plugin installation left in the node's local plugin home.
fn installed_plugin_record(
    home: &Path,
    namespace: &str,
    name: &str,
) -> Result<crate::plugin::store::InstalledPlugin> {
    crate::plugin::store::read_record(home, namespace, name)
}

/// The inference profiles an installed dependency already uses, read from its
/// slot-bound Agents and its plugins' recorded model bindings.
pub(super) fn installed_dependency_bindings(
    manifest: &super::super::PackManifest,
    agent_bindings: &super::super::PackAgentBindings,
    config: &PackConfig,
    home: Option<&Path>,
    owner: &str,
) -> Result<PackInferenceBindings> {
    let mut bindings = PackInferenceBindings::new();
    for slot in &manifest.metadata.inference_slots {
        let mut profiles = std::collections::BTreeSet::new();
        for id in &slot.agents {
            let did = &agent_bindings
                .get(id)
                .with_context(|| format!("installed dependency agent slot {id:?} is unbound"))?
                .agent_did;
            let agent = config
                .agents
                .iter()
                .find(|agent| &agent.agent_did == did)
                .with_context(|| format!("installed dependency agent {id:?} is missing"))?;
            profiles.insert(agent.inference_profile_id.clone());
        }
        for plugin in manifest
            .metadata
            .plugins
            .iter()
            .filter(|plugin| plugin.model_slot.as_deref() == Some(slot.name.as_str()))
        {
            let home = home.context("installed dependency plugin requires its local home")?;
            let record = installed_plugin_record(home, &manifest.metadata.namespace, &plugin.name)?;
            let binding = record
                .model_binding
                .context("installed dependency plugin has no model binding")?;
            anyhow::ensure!(
                binding.node_did == owner,
                "installed dependency plugin has a different model owner"
            );
            profiles.insert(binding.profile_id);
        }
        anyhow::ensure!(
            profiles.len() <= 1,
            "installed dependency slot {:?} has inconsistent bindings",
            slot.name
        );
        if let Some(profile) = profiles.into_iter().next() {
            bindings.insert(slot.name.clone(), profile);
        } else {
            anyhow::ensure!(
                slot.optional,
                "installed dependency slot {:?} has no recoverable binding",
                slot.name
            );
        }
    }
    Ok(bindings)
}

/// The node a pack installs on: its configuration store `access`, its DID
/// `owner`, and the writer of its local home `plugin_home` (absent when the
/// install has none to read plugins from, as on a remote or hosted node).
#[derive(Clone, Copy)]
pub struct InstallTarget<'a> {
    pub access: &'a ConfigAccess,
    pub owner: &'a str,
    pub plugin_home: Option<&'a crate::plugin::store::StoreWriter>,
}

/// The pack graph an install prepares beside its root, and the installer's
/// answers for it: the dependency archives, the inference profiles chosen
/// for declared slots, the environment install variables resolve from, and
/// the per-dependency variable overrides.
#[derive(Clone, Copy)]
pub struct PackGraphInputs<'a> {
    pub dependencies: &'a [&'a PackArchive],
    pub requested: &'a PackInferenceBindings,
    pub environment: &'a (dyn Fn(&str) -> Option<String> + Sync),
    pub overrides: &'a DependencyVariableOverrides,
}

pub async fn prepare_document_pack_install(
    target: &InstallTarget<'_>,
    manifest: &super::super::PackManifest,
    config: &PackConfig,
    root_archive: Option<&PackArchive>,
    graph: &PackGraphInputs<'_>,
    installed_via: InstalledVia,
) -> Result<PreparedDocumentPackInstall, PackChangeError> {
    let InstallTarget { access, owner, .. } = *target;
    let environment = graph.environment;
    // The caller renders `config`; this records the values it used, with an
    // installed root keeping its recorded values for omitted variables.
    let root = async {
        Ok::<_, anyhow::Error>(match root_archive {
            Some(archive) => {
                let root = root_install_variables(access, owner, manifest).await?;
                let path = manifest.config.as_deref().context("pack has no config")?;
                let authored: serde_json::Value = serde_json::from_slice(archive.asset(path)?)?;
                let captured = std::sync::Mutex::new(BTreeMap::new());
                let resolve = |name: &str| {
                    if name == "GENTS_PACK_NODE_DID" {
                        return Some(owner.to_owned());
                    }
                    capture_variable(&captured, name, || root.resolve(name, environment))
                };
                super::super::interpolate::inspect_install_variables(&authored, &resolve)?;
                capture_plugin_variables(manifest, &resolve)?;
                let variables = captured.into_inner().unwrap_or_else(|e| e.into_inner());
                root.with_variables(variables)
            }
            None => RootInstallVariables::default(),
        })
    }
    .await?;
    prepare_document_pack_install_inner(
        target,
        graph,
        LoadedGraph {
            manifest,
            config,
            root_archive,
            installation_doc_id: None,
            agent_bindings: BTreeMap::new(),
            root,
            preloaded: BTreeMap::new(),
            node_binding: None,
        },
        installed_via,
        installed_via,
        None,
    )
    .await
}

pub async fn prepare_document_pack_archive(
    target: &InstallTarget<'_>,
    archive: &PackArchive,
    graph: &PackGraphInputs<'_>,
    installed_via: InstalledVia,
) -> Result<PreparedDocumentPackInstall, PackChangeError> {
    prepare_document_pack_archive_inputs(
        target,
        archive,
        graph,
        installed_via,
        false,
        Preparation::Install(None),
    )
    .await
}

/// Prepare a local operator install with the held Node identity used for slots.
fn require_documents_dependency(dependency: &super::super::PackManifest) -> Result<()> {
    anyhow::ensure!(
        dependency.has_documents(),
        "dependency {}/{} carries no config documents and cannot be installed as a dependency; \
         install it with `gents config pack install` or `gents config pack plugin install`, then remove it from `dependencies`",
        dependency.metadata.namespace, dependency.name
    );
    anyhow::ensure!(
        dependency.metadata.dependencies.is_empty(),
        "dependency {}/{} declares dependencies of its own; dependencies are one level: \
         install it with `gents config pack install`, then remove it from `dependencies`",
        dependency.metadata.namespace,
        dependency.name
    );
    Ok(())
}

pub async fn prepare_document_pack_archive_with_runtime(
    target: &InstallTarget<'_>,
    archive: &PackArchive,
    graph: &PackGraphInputs<'_>,
    runtime: &dyn gents_store::identity::NodeIdentity,
) -> Result<PreparedDocumentPackInstall, PackChangeError> {
    let owner = target.owner;
    let node = target
        .access
        .local_node()
        .context("local pack preparation requires an embedded Node")?;
    if runtime.did() != owner || node.node_identity_did() != Some(owner) {
        return Err(
            anyhow::anyhow!("held runtime identity does not match the selected Node").into(),
        );
    }
    let provisioner = super::super::agent_bindings::AgentProvisioner {
        node,
        runtime,
        actor: None,
        selected_agent_did: None,
        node_binding: None,
    };
    prepare_document_pack_archive_inputs(
        target,
        archive,
        graph,
        InstalledVia::Operator,
        false,
        Preparation::Install(Some(&provisioner)),
    )
    .await
}

pub(in crate::pack) async fn prepare_document_pack_review(
    target: &InstallTarget<'_>,
    archive: &PackArchive,
    graph: &PackGraphInputs<'_>,
) -> Result<PreparedDocumentPackInstall, PackChangeError> {
    prepare_document_pack_archive_inputs(
        target,
        archive,
        graph,
        InstalledVia::Operator,
        false,
        Preparation::Review(None),
    )
    .await
}

/// Rebuild the installation from locally reviewed archive bytes and staged host facts.
pub async fn prepare_hosted_document_pack_archive(
    access: &ConfigAccess,
    owner: &str,
    archive: &PackArchive,
    graph: &PackGraphInputs<'_>,
    hosted: &HostedPackPreparation,
) -> Result<PreparedDocumentPackInstall> {
    let expected = std::iter::once(archive)
        .chain(graph.dependencies.iter().copied())
        .map(|archive| {
            format!(
                "{}/{}",
                archive.manifest().metadata.namespace,
                archive.manifest().name
            )
        })
        .collect::<std::collections::BTreeSet<_>>();
    anyhow::ensure!(
        hosted
            .agent_bindings
            .keys()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>()
            == expected,
        "hosted pack bindings do not match reviewed archives"
    );
    prepare_document_pack_archive_inputs(
        &InstallTarget {
            access,
            owner,
            plugin_home: None,
        },
        archive,
        graph,
        InstalledVia::Operator,
        false,
        Preparation::Hosted(hosted),
    )
    .await
    .map_err(PackChangeError::into_anyhow)
}

pub(in crate::pack) enum Preparation<'a, 'b> {
    Review(Option<&'a super::super::agent_bindings::AgentProvisioner<'b>>),
    Install(Option<&'a super::super::agent_bindings::AgentProvisioner<'b>>),
    Hosted(&'a HostedPackPreparation),
}

pub(in crate::pack) async fn prepare_document_pack_archive_inputs(
    target: &InstallTarget<'_>,
    archive: &PackArchive,
    graph: &PackGraphInputs<'_>,
    installed_via: InstalledVia,
    grant_authority: bool,
    preparation: Preparation<'_, '_>,
) -> Result<PreparedDocumentPackInstall, PackChangeError> {
    let (commit, provisioner, hosted) = match preparation {
        Preparation::Review(provisioner) => (false, provisioner, None),
        Preparation::Install(provisioner) => (true, provisioner, None),
        Preparation::Hosted(hosted) => (true, None, Some(hosted)),
    };
    let InstallTarget { access, owner, .. } = *target;
    let PackGraphInputs {
        dependencies,
        environment,
        overrides,
        ..
    } = *graph;
    for archive in std::iter::once(archive).chain(dependencies.iter().copied()) {
        refuse_authored_host_roots(archive)?;
    }
    let declared = super::super::agent_bindings::declared_dependencies(archive.manifest());
    validate_dependency_overrides(dependencies, overrides)?;
    let mut preloaded = BTreeMap::new();
    let mut available = BTreeMap::new();
    for dependency in dependencies {
        let manifest = dependency.manifest();
        let coordinate = format!("{}/{}", manifest.metadata.namespace, manifest.name);
        if !declared.contains(&coordinate) {
            return Err(anyhow::anyhow!(
                "prepared dependency {coordinate:?} is not declared by the root pack"
            )
            .into());
        }
        require_documents_dependency(manifest)?;
        let loaded = load_dependency(
            access,
            owner,
            dependency,
            overrides.get(&coordinate),
            environment,
            installed_via,
            super::super::agent_bindings::PackBindingInputs {
                commit,
                available: &BTreeMap::new(),
                provisioner,
                hosted: hosted.and_then(|facts| facts.agent_bindings.get(&coordinate)),
            },
        )
        .await?;
        available.insert(coordinate.clone(), loaded.bound.agent_bindings.clone());
        if preloaded.insert(coordinate, loaded).is_some() {
            return Err(anyhow::anyhow!("duplicate prepared dependency").into());
        }
    }
    let root = root_install_variables(access, owner, archive.manifest()).await?;
    let captured = std::sync::Mutex::new(BTreeMap::new());
    let resolve =
        |name: &str| capture_variable(&captured, name, || root.resolve(name, environment));
    let loaded = super::super::agent_bindings::load_pack_install_config_with_dependencies(
        access,
        archive.manifest(),
        &PackInstallOptions {
            node_did: owner.to_owned(),
        },
        &|path| archive.asset(path).map(<[u8]>::to_vec),
        &resolve,
        installed_via,
        super::super::agent_bindings::PackBindingInputs {
            commit,
            available: &available,
            provisioner,
            hosted: hosted.and_then(|facts| {
                facts.agent_bindings.get(&format!(
                    "{}/{}",
                    archive.manifest().metadata.namespace,
                    archive.manifest().name
                ))
            }),
        },
    )
    .await?;
    capture_plugin_variables(archive.manifest(), &resolve)?;
    let mut root = root.with_variables(super::super::agent_bindings::recorded_variables(
        captured.into_inner().unwrap_or_else(|e| e.into_inner()),
    ));
    let mut config = loaded.config;
    root.installer_root_tools = default_host_tool_roots(
        access,
        owner,
        provisioner.and_then(|context| context.selected_agent_did),
        &mut config,
        root.snapshot.as_ref(),
    )
    .await?;
    prepare_document_pack_install_inner(
        target,
        graph,
        LoadedGraph {
            manifest: archive.manifest(),
            config: &config,
            root_archive: Some(archive),
            installation_doc_id: loaded.installation_doc_id,
            agent_bindings: loaded.agent_bindings,
            root,
            preloaded,
            node_binding: provisioner.and_then(|context| context.node_binding),
        },
        installed_via,
        super::super::installer_provenance(installed_via, grant_authority),
        hosted,
    )
    .await
}

/// Authored Tools that require a host root but leave it unset. Installation
/// retains their live host configuration before considering an installer default.
pub(super) fn host_tools_without_root(tools: &[gents_documents::Tools]) -> Result<Vec<usize>> {
    let mut rootless = Vec::new();
    for (index, tools) in tools.iter().enumerate() {
        let unset = tools.host.as_ref().is_some_and(|host| {
            host.root
                .as_deref()
                .is_none_or(|root| root.trim().is_empty())
        });
        if unset && {
            tools.validate()?;
            tools.requires_filesystem_root()
        } {
            rootless.push(index);
        }
    }
    Ok(rootless)
}

/// Authored Tools eligible for installer-root defaulting, by `tools_id`.
/// Install preparation excludes roots retained from its live snapshot.
pub fn tools_taking_installer_root(tools: &[gents_documents::Tools]) -> Result<Vec<String>> {
    Ok(host_tools_without_root(tools)?
        .into_iter()
        .map(|index| tools[index].tools_id.clone())
        .collect())
}

/// Refuses an archive whose Tools author a literal `host.root`, as
/// `pack export` refuses to write one: a pack cannot know a folder of the
/// node it is installed on, so a literal names one its author chose, and the
/// agent it ships would ask for the User's reader grant there. A root given
/// only through an install variable is the installer's to set, is listed with
/// the preview's install variables, and is never granted automatically.
fn refuse_authored_host_roots(archive: &PackArchive) -> Result<()> {
    let Some(path) = archive.manifest().config.as_deref() else {
        return Ok(());
    };
    let authored: serde_json::Value = serde_json::from_slice(archive.asset(path)?)?;
    let literal: Vec<String> = authored["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tools| {
            let root = tools["host"]["root"].as_str()?.trim();
            (!root.is_empty() && !root.contains("${")).then(|| {
                format!(
                    "Tools {} (host.root {root})",
                    tools["tools_id"].as_str().unwrap_or("without a tools_id")
                )
            })
        })
        .collect();
    anyhow::ensure!(
        literal.is_empty(),
        "pack {}/{} ships a host tool root, a path on the node it was written on, which a pack cannot carry: {}. Nothing was installed. Its author leaves host.root unset, so the Tools run under the installer's own root",
        archive.manifest().metadata.namespace,
        archive.manifest().name,
        literal.join(", ")
    );
    Ok(())
}

/// The root an install supplies to pack Tools that select host tools without
/// one: the tool root of the installing agent `installer`, or of the node's
/// default agent when the node's User installs. `None` when that agent has no
/// root.
pub async fn installer_tool_root(
    access: &ConfigAccess,
    owner: &str,
    installer: Option<&str>,
) -> Result<Option<String>> {
    access
        .transact_readonly("pack.default_tool_root", |txn| {
            Box::pin(async move {
                let agent = match installer {
                    Some(agent) => Some(agent.to_owned()),
                    None => gents_documents::load_default_agent_did_in_txn(txn, owner).await?,
                };
                let Some(agent) = agent else {
                    return Ok::<_, anyhow::Error>(None);
                };
                Ok(gents_documents::load_agent_tools_in_txn(txn, owner, &agent)
                    .await?
                    .and_then(|tools| tools.host)
                    .and_then(|host| host.root)
                    .filter(|root| !root.trim().is_empty()))
            })
        })
        .await
}

/// The installed root's live configuration, read before an upgrade so the
/// commit can refuse a concurrent edit, and the recorded values omitted
/// variables keep (Lean `Configuration.resolvePackUpgradeVariable`).
#[derive(Default)]
pub(super) struct RootInstallVariables {
    snapshot: Option<super::InstalledDependencySnapshot>,
    variables: BTreeMap<String, Option<String>>,
    /// The root pack's Tools this install gave its installer's root.
    installer_root_tools: Vec<String>,
}

impl RootInstallVariables {
    fn resolve(
        &self,
        name: &str,
        environment: &(dyn Fn(&str) -> Option<String> + Sync),
    ) -> Option<String> {
        match &self.snapshot {
            Some(snapshot) => super::super::interpolate::resolve_upgrade_variable(
                snapshot.record.variables.get(name).cloned().flatten(),
                environment(name),
            ),
            None => environment(name),
        }
    }

    fn with_variables(self, variables: BTreeMap<String, Option<String>>) -> Self {
        Self {
            snapshot: self.snapshot,
            variables,
            installer_root_tools: self.installer_root_tools,
        }
    }
}

async fn root_install_variables(
    access: &ConfigAccess,
    owner: &str,
    manifest: &super::super::PackManifest,
) -> Result<RootInstallVariables> {
    let coordinate = format!("{}/{}", manifest.metadata.namespace, manifest.name);
    let snapshot = access
        .transact_readonly("pack.root.snapshot", |txn| {
            let coordinate = &coordinate;
            Box::pin(async move {
                super::dependency_snapshot_in_txn(txn, owner, coordinate, None).await
            })
        })
        .await?;
    Ok(RootInstallVariables {
        snapshot,
        variables: BTreeMap::new(),
        installer_root_tools: Vec::new(),
    })
}

fn capture_plugin_variables(
    manifest: &super::super::PackManifest,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<()> {
    for plugin in &manifest.metadata.plugins {
        let _ = crate::plugin::authority::resolve_plugin_variables(plugin, lookup)?;
    }
    Ok(())
}

/// A repeated variable resolves once, so one installation cannot observe two values.
fn capture_variable(
    captured: &std::sync::Mutex<BTreeMap<String, Option<String>>>,
    name: &str,
    resolve: impl FnOnce() -> Option<String>,
) -> Option<String> {
    let mut captured = captured.lock().unwrap_or_else(|e| e.into_inner());
    captured
        .entry(name.to_owned())
        .or_insert_with(resolve)
        .clone()
}

fn validate_dependency_overrides(
    dependencies: &[&PackArchive],
    overrides: &DependencyVariableOverrides,
) -> Result<()> {
    for coordinate in overrides.keys() {
        anyhow::ensure!(
            dependencies.iter().any(|archive| format!(
                "{}/{}",
                archive.manifest().metadata.namespace,
                archive.manifest().name
            ) == *coordinate),
            "variable override names undeclared dependency {coordinate:?}"
        );
    }
    for selected in overrides.values() {
        anyhow::ensure!(
            !selected.contains_key("GENTS_PACK_NODE_DID"),
            "GENTS_PACK_NODE_DID is supplied by the runtime and cannot be overridden"
        );
    }
    Ok(())
}

/// A dependency as its dependent installs it: an installed dependency at the
/// same digest keeps its live configuration unless the operator overrides one
/// of its variables, which re-renders it from its recorded values.
pub(super) struct LoadedDependency {
    bound: super::super::BoundPackConfig,
    snapshot: Option<super::InstalledDependencySnapshot>,
    variables: BTreeMap<String, Option<String>>,
    reconfigure: bool,
    /// The Tools this install gave its installer's root: none for an
    /// installed dependency it keeps, whose record already says.
    installer_root_tools: Vec<String>,
}

async fn load_dependency(
    access: &ConfigAccess,
    owner: &str,
    archive: &PackArchive,
    selected: Option<&BTreeMap<String, Option<String>>>,
    environment: &(dyn Fn(&str) -> Option<String> + Sync),
    installed_via: InstalledVia,
    bindings: super::super::agent_bindings::PackBindingInputs<'_, '_>,
) -> Result<LoadedDependency> {
    let manifest = archive.manifest();
    let coordinate = format!("{}/{}", manifest.metadata.namespace, manifest.name);
    let (snapshot, record) = access
        .transact_readonly("pack.dependency.snapshot", |txn| {
            let coordinate = &coordinate;
            Box::pin(async move {
                let record = super::read_record(txn, owner, coordinate).await?;
                anyhow::ensure!(record.doc_id.is_none() || record.digest.as_deref() == Some(archive.digest()) || selected.is_some(),
                    "installed dependency {coordinate} has a different artifact; update it explicitly before installing its dependent");
                let snapshot = super::dependency_snapshot_in_txn(txn, owner, coordinate, if selected.is_some() { None } else { Some(archive.digest()) }).await?;
                Ok::<_, anyhow::Error>((snapshot, record))
            })
        })
        .await?;
    if let (Some(snapshot), None) = (&snapshot, selected) {
        if let Some(hosted) = bindings.hosted {
            anyhow::ensure!(
                *hosted == snapshot.record.agent_bindings,
                "hosted agent bindings differ from the installed dependency {coordinate}"
            );
        }
        return Ok(LoadedDependency {
            bound: super::super::BoundPackConfig {
                installation_doc_id: snapshot.record.doc_id.clone(),
                config: snapshot.config()?,
                agent_bindings: snapshot.record.agent_bindings.clone(),
            },
            variables: snapshot.record.variables.clone(),
            snapshot: Some(snapshot.clone()),
            reconfigure: false,
            installer_root_tools: Vec::new(),
        });
    }
    let installer = bindings
        .provisioner
        .and_then(|context| context.selected_agent_did);
    let environment = super::super::agent_bindings::without_agent_bindings(environment);
    let resolver = super::super::loader::DependencyVariableResolver::new(
        record.doc_id.is_some(),
        &record.variables,
        selected,
        &environment,
    );
    let bound = super::super::agent_bindings::load_pack_install_config_with_dependencies(
        access,
        manifest,
        &PackInstallOptions {
            node_did: owner.to_owned(),
        },
        &|path| archive.asset(path).map(<[u8]>::to_vec),
        &|name| resolver.resolve(name),
        installed_via,
        bindings,
    )
    .await;
    let plugin_vars = capture_plugin_variables(manifest, &|name| resolver.resolve(name));
    let variables = super::super::agent_bindings::recorded_variables(
        resolver
            .finish()
            .with_context(|| format!("preparing dependency {coordinate}"))?,
    );
    let mut bound = bound?;
    plugin_vars?;
    let installer_root_tools = default_host_tool_roots(
        access,
        owner,
        installer,
        &mut bound.config,
        snapshot.as_ref(),
    )
    .await?;
    Ok(LoadedDependency {
        installer_root_tools,
        bound,
        reconfigure: selected.is_some() && snapshot.is_some(),
        snapshot,
        variables,
    })
}

pub type DependencyVariableOverrides = BTreeMap<String, BTreeMap<String, Option<String>>>;

/// What loading a document-pack graph found before binding it: the root's
/// manifest and rendered config, its archive when the caller holds one, the
/// installation it updates with that installation's agent bindings and
/// recorded variables, the dependencies already loaded, and the Node
/// binding they were provisioned under.
struct LoadedGraph<'a> {
    manifest: &'a super::super::PackManifest,
    config: &'a PackConfig,
    root_archive: Option<&'a PackArchive>,
    installation_doc_id: Option<String>,
    agent_bindings: super::super::PackAgentBindings,
    root: RootInstallVariables,
    preloaded: BTreeMap<String, LoadedDependency>,
    node_binding: Option<&'a gents_documents::ConfigurationNodeBinding>,
}

async fn prepare_document_pack_install_inner(
    target: &InstallTarget<'_>,
    graph: &PackGraphInputs<'_>,
    loaded: LoadedGraph<'_>,
    installed_via: InstalledVia,
    recorded_via: InstalledVia,
    hosted: Option<&HostedPackPreparation>,
) -> Result<PreparedDocumentPackInstall, PackChangeError> {
    let InstallTarget {
        access,
        owner,
        plugin_home,
        ..
    } = *target;
    let plugin_home = plugin_home.map(crate::plugin::store::StoreWriter::home);
    let PackGraphInputs {
        dependencies,
        requested,
        environment,
        overrides,
    } = *graph;
    let LoadedGraph {
        manifest,
        config,
        root_archive,
        installation_doc_id,
        agent_bindings,
        root,
        mut preloaded,
        node_binding,
    } = loaded;
    if let Some(archive) = root_archive {
        if serde_json::to_value(archive.manifest()).map_err(anyhow::Error::from)?
            != serde_json::to_value(manifest).map_err(anyhow::Error::from)?
        {
            return Err(
                anyhow::anyhow!("prepared pack manifest does not match the archive").into(),
            );
        }
    }
    for dependency in dependencies {
        require_documents_dependency(dependency.manifest())?;
    }
    validate_dependency_overrides(dependencies, overrides)?;
    for slot in requested.keys() {
        if !std::iter::once(manifest)
            .chain(dependencies.iter().map(|p| p.manifest()))
            .any(|m| {
                m.metadata
                    .inference_slots
                    .iter()
                    .any(|declared| &declared.name == slot)
            })
        {
            return Err(anyhow::anyhow!(
                "pack {} and its dependencies have no inference slot {slot:?}",
                manifest.name
            )
            .into());
        }
    }
    let selected = |manifest: &super::super::PackManifest| {
        requested
            .iter()
            .filter(|(slot, _)| {
                manifest
                    .metadata
                    .inference_slots
                    .iter()
                    .any(|declared| &declared.name == *slot)
            })
            .map(|(slot, profile)| (slot.clone(), profile.clone()))
            .collect()
    };
    let inference = super::super::preview_pack_inference_bindings_with_node_binding(
        access,
        manifest,
        owner,
        &selected(manifest),
        node_binding,
    )
    .await?;
    let bound_manifest =
        super::super::agent_bindings::manifest_with_agent_bindings(manifest, &agent_bindings);
    let config =
        super::super::bind_pack_install_config(&bound_manifest, config, &inference.bindings)?;
    let mut dependency_inference = BTreeMap::new();
    let mut prepared_dependencies = Vec::new();
    for archive in dependencies {
        let coordinate = format!(
            "{}/{}",
            archive.manifest().metadata.namespace,
            archive.manifest().name
        );
        let loaded = match preloaded.remove(&coordinate) {
            Some(loaded) => loaded,
            None => {
                load_dependency(
                    access,
                    owner,
                    archive,
                    overrides.get(&coordinate),
                    environment,
                    installed_via,
                    super::super::agent_bindings::PackBindingInputs {
                        commit: true,
                        available: &BTreeMap::new(),
                        provisioner: None,
                        hosted: None,
                    },
                )
                .await?
            }
        };
        let requested_dependency = selected(archive.manifest());
        let preview = if let Some(snapshot) = &loaded.snapshot {
            let bindings = installed_dependency_bindings(
                archive.manifest(),
                &snapshot.record.agent_bindings,
                &snapshot.config()?,
                plugin_home,
                owner,
            )?;
            for (slot, profile) in &requested_dependency {
                if bindings.get(slot) != Some(profile) {
                    return Err(anyhow::anyhow!("installed dependency {coordinate} already uses a different profile for {slot:?}; update it explicitly before installing its dependent").into());
                }
            }
            let mut preview = super::super::inspect_pack_inference_bindings_with_node_binding(
                access,
                archive.manifest(),
                owner,
                &BTreeMap::new(),
                node_binding,
            )
            .await?;
            preview.bindings = bindings;
            preview
        } else {
            super::super::preview_pack_inference_bindings_with_node_binding(
                access,
                archive.manifest(),
                owner,
                &requested_dependency,
                node_binding,
            )
            .await?
        };
        let prepared = {
            let LoadedDependency {
                bound,
                snapshot,
                variables,
                reconfigure,
                installer_root_tools,
            } = loaded;
            let config = if snapshot.is_some() && !reconfigure {
                bound.config
            } else {
                let bound_manifest = super::super::agent_bindings::manifest_with_agent_bindings(
                    archive.manifest(),
                    &bound.agent_bindings,
                );
                super::super::bind_pack_install_config(
                    &bound_manifest,
                    &bound.config,
                    &preview.bindings,
                )?
            };
            let mut assets = BTreeMap::new();
            for path in document_pack_schema_paths(archive.manifest())? {
                let sdl = archive.asset(path)?;
                assets.insert(path.to_owned(), sdl.to_vec());
            }
            for path in policy_paths(archive.manifest()) {
                let policy = archive.asset(path)?;
                assets.insert(path.to_owned(), policy.to_vec());
            }
            for plugin in &archive.manifest().metadata.plugins {
                for path in std::iter::once(&plugin.artifact).chain(&plugin.instructions) {
                    assets.insert(path.clone(), archive.asset(path)?.to_vec());
                }
            }
            PreparedDependency {
                installation_doc_id: bound.installation_doc_id,
                agent_bindings: bound.agent_bindings,
                coordinate: format!(
                    "{}/{}",
                    archive.manifest().metadata.namespace,
                    archive.manifest().name
                ),
                config,
                inference: preview.clone(),
                collections: Vec::new(),
                declared_collections: Vec::new(),
                manifest: archive.manifest().clone(),
                digest: archive.digest().to_owned(),
                assets,
                snapshot,
                variables,
                reconfigure,
                installer_root_tools,
            }
        };
        dependency_inference.insert(archive.manifest().name.clone(), preview);
        prepared_dependencies.push(prepared);
    }
    let coordinate = format!("{}/{}", manifest.metadata.namespace, manifest.name);
    let graph: Vec<_> = std::iter::once((coordinate.as_str(), &manifest.metadata, &config))
        .chain(prepared_dependencies.iter().map(|dependency| {
            (
                dependency.coordinate.as_str(),
                &dependency.manifest.metadata,
                &dependency.config,
            )
        }))
        .collect();
    crate::pack::job_admission::graph_job_blocks_admissible(&graph, recorded_via)?;
    let mut shipped_digests = BTreeMap::new();
    let pinned = std::iter::once(&config)
        .chain(
            prepared_dependencies
                .iter()
                .map(|dependency| &dependency.config),
        )
        .flat_map(|config| &config.tools)
        .flat_map(|tools| {
            tools
                .integrations
                .as_ref()
                .and_then(|i| i.plugins.as_ref())
                .into_iter()
                .flatten()
        })
        .filter(|reference| reference.digest.is_some())
        .map(|reference| reference.plugin.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    for (shipper, archive) in std::iter::once((manifest, root_archive)).chain(
        dependencies
            .iter()
            .map(|archive| (archive.manifest(), Some(*archive))),
    ) {
        for plugin in &shipper.metadata.plugins {
            let coordinate = format!("{}/{}", shipper.metadata.namespace, plugin.name);
            if pinned.contains(coordinate.as_str()) {
                let archive =
                    archive.context("a pinned shipped plugin requires its pack archive")?;
                let digest = format!(
                    "sha256:{}",
                    crate::plugin::store::content_digest_hex(archive.asset(&plugin.artifact)?)
                );
                if let Some(previous) = shipped_digests.insert(coordinate.clone(), digest.clone()) {
                    if previous != digest {
                        return Err(anyhow::anyhow!(
                            "pack graph ships conflicting artifacts for plugin {coordinate}"
                        )
                        .into());
                    }
                }
            }
        }
    }
    plugin_references_resolve(
        &std::iter::once((manifest, &config))
            .chain(
                prepared_dependencies
                    .iter()
                    .map(|dependency| (&dependency.manifest, &dependency.config)),
            )
            .collect::<Vec<_>>(),
        plugin_home,
        &shipped_digests,
        hosted.map(|facts| &facts.plugin_digests),
    )?
    .map_err(PackChangeError::PluginReference)?;
    let mut schema_inputs = Vec::new();
    for dependency in &prepared_dependencies {
        let mut sdl_files = Vec::new();
        for path in document_pack_schema_paths(&dependency.manifest)? {
            let sdl = std::str::from_utf8(&dependency.assets[path])
                .map_err(anyhow::Error::from)?
                .to_owned();
            sdl_files.push((path.to_owned(), sdl));
        }
        let mut policy_files = Vec::new();
        for path in policy_paths(&dependency.manifest) {
            let policy = std::str::from_utf8(&dependency.assets[path])
                .map_err(anyhow::Error::from)?
                .to_owned();
            policy_files.push((path.to_owned(), policy));
        }
        schema_inputs.push(super::super::collection_ownership::PackSchemaInput {
            coordinate: dependency.coordinate.clone(),
            sdl_files,
            patch_files: Vec::new(),
            policy_files,
        });
    }
    if let Some(archive) = root_archive {
        schema_inputs
            .push(super::super::collection_ownership::PackSchemaInput::from_archive(archive)?);
    }
    let schema_plan =
        super::super::collection_ownership::plan_pack_graph_schemas(access, owner, &schema_inputs)
            .await?;
    for dependency in &mut prepared_dependencies {
        dependency.collections = schema_plan
            .pack_collections
            .get(&dependency.coordinate)
            .cloned()
            .unwrap_or_default();
        dependency.declared_collections = schema_plan
            .declared_collections
            .get(&dependency.coordinate)
            .cloned()
            .unwrap_or_default();
    }
    let root_collections = schema_plan
        .pack_collections
        .get(&coordinate)
        .cloned()
        .unwrap_or_default();
    let root_declared_collections = schema_plan
        .declared_collections
        .get(&coordinate)
        .cloned()
        .unwrap_or_default();
    Ok(PreparedDocumentPackInstall {
        installation_doc_id,
        agent_bindings,
        node_binding: node_binding.cloned(),
        config,
        inference,
        dependency_inference,
        dependencies: prepared_dependencies,
        collections: root_collections,
        declared_collections: root_declared_collections,
        sources: BTreeMap::new(),
        root_snapshot: root.snapshot,
        pin_migration: None,
        variables: root.variables,
        installer_root_tools: root.installer_root_tools,
    })
}

/// Refuses unresolved Tools references before any pack writes. A missing
/// `plugin_home` cannot establish remote file availability: GraphQL installation
/// records are not a plugin inventory and this interface cannot publish bytes
/// to that host. Only plugin-free content can be prepared without a local home.
pub(super) fn ensure_plugin_references_resolve(
    packs: &[(&super::super::PackManifest, &PackConfig)],
    plugin_home: Option<&Path>,
    shipped_digests: &BTreeMap<String, String>,
) -> Result<()> {
    plugin_references_resolve(packs, plugin_home, shipped_digests, None)?.map_err(Into::into)
}

/// A Tools document's plugin reference that does not resolve on the
/// installing node. It names identifiers only: the pack, the Tools id, the
/// plugin coordinate and digests.
#[derive(Debug, Clone, thiserror::Error)]
pub enum PluginReferenceUnresolved {
    #[error(
        "pack {pack} Tools {tools:?} names plugin {plugin}, which neither the pack nor its \
         dependencies ship and this node has not installed; install the pack that ships {plugin} \
         first (`gents config pack install <namespace>/<pack>`), or declare that pack as a \
         dependency of {root}"
    )]
    NotInstalled {
        pack: String,
        tools: String,
        plugin: String,
        root: String,
    },
    #[error(
        "pack {pack} Tools {tools:?} pins plugin {plugin} to {pin}, but the installed artifact is \
         {installed}; install the matching plugin or update the pin"
    )]
    PinMismatch {
        pack: String,
        tools: String,
        plugin: String,
        pin: String,
        installed: String,
    },
}

fn plugin_references_resolve(
    packs: &[(&super::super::PackManifest, &PackConfig)],
    plugin_home: Option<&Path>,
    shipped_digests: &BTreeMap<String, String>,
    inventory: Option<&BTreeMap<String, String>>,
) -> Result<std::result::Result<(), PluginReferenceUnresolved>> {
    let root = format!("{}/{}", packs[0].0.metadata.namespace, packs[0].0.name);
    let shipped = packs
        .iter()
        .flat_map(|(shipper, _)| {
            shipper
                .metadata
                .plugins
                .iter()
                .map(|plugin| format!("{}/{}", shipper.metadata.namespace, plugin.name))
        })
        .collect::<std::collections::BTreeSet<_>>();
    for (manifest, config) in packs {
        for tools in &config.tools {
            let references = tools
                .integrations
                .as_ref()
                .and_then(|integrations| integrations.plugins.as_deref())
                .unwrap_or_default();
            for reference in references {
                if plugin_home.is_none() && inventory.is_none() {
                    anyhow::bail!("pack {} Tools {:?} names plugin {}; remote GraphQL installation cannot verify plugin files on the node; run `gents config pack install {} --home <node-home>` on that node without --graphql", manifest.name, tools.tools_id, reference.plugin, root);
                }
                if shipped.contains(&reference.plugin) {
                    if let Some(pin) = &reference.digest {
                        let actual = shipped_digests.get(&reference.plugin).with_context(|| {
                            format!("cannot verify shipped plugin {} digest", reference.plugin)
                        })?;
                        anyhow::ensure!(pin == actual,
                            "pack {} Tools {:?} pins plugin {} to {}, but the shipped artifact is {}; update the pin or the pack",
                            manifest.name, tools.tools_id, reference.plugin, pin, actual);
                    }
                    continue;
                }
                let (namespace, name) =
                    gents_documents::plugin_coordinate::parse_coordinate(&reference.plugin)?;
                if let Some(inventory) = inventory {
                    let digest = inventory.get(&reference.plugin).with_context(|| {
                        format!("hosted plugin {} is unavailable", reference.plugin)
                    })?;
                    if let Some(pin) = &reference.digest {
                        anyhow::ensure!(
                            pin == digest,
                            "hosted plugin {} does not match its pinned digest",
                            reference.plugin
                        );
                    }
                    continue;
                }
                let home = plugin_home.context("plugin home is unavailable")?;
                match installed_plugin_record(home, namespace, name) {
                    Ok(record) => {
                        if let Some(pin) = reference
                            .digest
                            .as_ref()
                            .filter(|pin| **pin != record.digest)
                        {
                            return Ok(Err(PluginReferenceUnresolved::PinMismatch {
                                pack: manifest.name.clone(),
                                tools: tools.tools_id.clone(),
                                plugin: reference.plugin.clone(),
                                pin: pin.clone(),
                                installed: record.digest.clone(),
                            }));
                        }
                    }
                    Err(error) if crate::plugin::store::is_not_found(&error) => {
                        return Ok(Err(PluginReferenceUnresolved::NotInstalled {
                            pack: manifest.name.clone(),
                            tools: tools.tools_id.clone(),
                            plugin: reference.plugin.clone(),
                            root: root.clone(),
                        }))
                    }
                    Err(error) => {
                        return Err(error).with_context(|| {
                            format!("reading installed plugin {}", reference.plugin)
                        })
                    }
                }
            }
        }
    }
    if plugin_home.is_none() && inventory.is_none() {
        if let Some(plugin) = shipped.first() {
            anyhow::bail!(
                "pack {root} ships plugin {plugin}; remote GraphQL installation cannot publish plugin files on the node; run `gents config pack install {root} --home <node-home>` on that node without --graphql"
            );
        }
    }
    Ok(Ok(()))
}

/// Pre-commit validation hook executed inside the document-graph publication
/// transaction (including on conflict rebuilds).
pub trait DocumentGraphGuard: Send + Sync {
    fn check_in_txn<'a>(
        &'a self,
        txn: &'a gents_store::config_client::ConfigApplyTxn<'a>,
        declared_collections: &'a BTreeMap<
            String,
            Vec<super::super::collection_ownership::PackDeclaredCollectionStatus>,
        >,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>>;
}

/// Options controlling an install of a prepared document pack graph.
pub struct DocumentPackInstallOptions<'a> {
    pub grant_authority: bool,
    pub installed_via: InstalledVia,
    pub policy: DocumentGraphPolicy,
    pub guard: Option<std::sync::Arc<dyn DocumentGraphGuard>>,
    /// The runtime whose key decides the pack's identity; `None` reads the
    /// home's custody instead.
    pub held: Option<&'a dyn gents_store::identity::NodeIdentity>,
}

pub async fn install_prepared_document_pack_with_options(
    target: &InstallTarget<'_>,
    archive: &PackArchive,
    dependency_archives: &[&PackArchive],
    prepared: &PreparedDocumentPackInstall,
    options: DocumentPackInstallOptions<'_>,
) -> Result<InstallReport> {
    let DocumentPackInstallOptions {
        grant_authority,
        installed_via,
        policy,
        guard,
        held,
    } = options;
    let InstallTarget {
        access,
        owner,
        plugin_home,
        ..
    } = *target;
    let plugin_home = plugin_home.map(crate::plugin::store::StoreWriter::home);
    let coordinate = format!(
        "{}/{}",
        archive.manifest().metadata.namespace,
        archive.manifest().name
    );
    let install_identity = crate::pack::install_identity::decide_install_identity(
        plugin_home,
        held,
        &coordinate,
        crate::pack::install_identity::PackResources::of(archive),
    )
    .map_err(anyhow::Error::new)?;
    crate::pack::command_authority::require_command_task_grant(
        access,
        owner,
        &coordinate,
        prepared,
        grant_authority,
    )
    .await?;
    crate::operations::pack::require_privileged_tools_grant(
        &coordinate,
        archive.digest(),
        prepared,
        grant_authority,
    )?;
    for plugin in &archive.manifest().metadata.plugins {
        plugin_data_unique_keys(archive.manifest(), plugin, &|path| archive.asset(path))?;
    }
    for dependency in dependency_archives {
        for plugin in &dependency.manifest().metadata.plugins {
            plugin_data_unique_keys(dependency.manifest(), plugin, &|path| {
                dependency.asset(path)
            })?;
        }
    }
    let all = std::iter::once((archive.manifest(), &prepared.variables)).chain(
        prepared
            .dependencies
            .iter()
            .filter(|dependency| dependency.snapshot.is_none() || dependency.reconfigure)
            .map(|dependency| (&dependency.manifest, &dependency.variables)),
    );
    for (manifest, variables) in all {
        for plugin in &manifest.metadata.plugins {
            let home = plugin_home.context("pack plugins require the node's local plugin home")?;
            let resolved = crate::plugin::authority::resolve_plugin_variables(plugin, &|name| {
                variables.get(name).cloned().flatten()
            })?;
            crate::plugin::store::grant_on_install_with_variables(
                home,
                &manifest.metadata.namespace,
                plugin,
                &resolved,
                grant_authority,
            )?;
        }
    }
    // The leases are held until the install's home record is written.
    let mut leases = Vec::new();
    let mut assets = String::new();
    let mut dependency_assets = Vec::new();
    if let Some(home) = plugin_home {
        for dependency in dependency_archives {
            if let Some((root, lease)) = materialize_asset_pack(home, dependency)? {
                dependency_assets.push((
                    format!(
                        "{}/{}",
                        dependency.manifest().metadata.namespace,
                        dependency.manifest().name
                    ),
                    root,
                ));
                leases.push(lease);
            }
        }
        if let Some((root, lease)) = materialize_asset_pack(home, archive)? {
            assets = root;
            leases.push(lease);
        }
    }
    // Validate that the root pack carries no schema patches (CLI-only) and build
    // document stages before applying any schemas across the graph so no `?` can
    // exit between schema publication and document commit without rollback.
    document_pack_schema_paths(archive.manifest())?;
    let mut stages = document_graph_stages(archive, prepared, true)?;
    let applied_schemas =
        apply_pack_graph_schemas_for_prepared(access, owner, archive, prepared).await?;
    let root_coordinate = format!(
        "{}/{}",
        archive.manifest().metadata.namespace,
        archive.manifest().name
    );
    let created_collections = applied_schemas.plan.owned_collections_for(&root_coordinate);
    let dependency_coordinates = prepared
        .dependencies
        .iter()
        .map(|dependency| dependency.coordinate.clone())
        .collect::<Vec<_>>();
    for stage in &mut stages {
        let coordinate = format!(
            "{}/{}",
            stage.manifest.metadata.namespace, stage.manifest.name
        );
        if let Some(recorded) = applied_schemas.plan.pack_collections.get(&coordinate) {
            stage.collections = recorded.clone();
        }
    }
    let (reports, plugins) = match install_document_graph_with_finality(
        target,
        stages,
        policy,
        grant_authority,
        prepared.node_binding.clone(),
        guard,
        applied_schemas.plan.declared_collections.clone(),
    )
    .await
    {
        Ok(done) => done,
        Err((error, rejected)) => {
            if rejected {
                if let Err(rollback_err) = applied_schemas.rollback(access).await {
                    tracing::warn!(
                        error = %gents_protocol::error_chain::ErrorChain(rollback_err.as_ref()),
                        collections = ?applied_schemas.published_collections,
                        "failed to roll back newly published pack collections after rejected document transaction"
                    );
                }
            }
            return Err((*error).into_anyhow());
        }
    };
    let report = assemble_document_graph_report(prepared, reports)?;
    let mut identity = PackIdentity::new(
        archive.manifest(),
        archive.digest(),
        plugins
            .iter()
            .filter(|plugin| {
                plugin.owner_pack_coordinate.as_deref() == Some(root_coordinate.as_str())
            })
            .map(|plugin| InstalledPackPlugin {
                name: plugin.name.clone(),
                digest: plugin.digest.clone(),
            })
            .collect(),
    );
    identity.dependencies = dependency_coordinates;
    if let Some(home) = plugin_home {
        record_home_install(
            home,
            archive.manifest(),
            &identity,
            HomeInstallContents {
                assets,
                dependency_assets,
                created_collections,
                pack_identity: install_identity,
            },
            super::super::installer_provenance(installed_via, grant_authority),
            true,
        )?;
    }
    Ok(report)
}

/// What one install left in the home: its asset root, its dependencies' asset
/// roots, the collections it created, and the identity it decided.
#[derive(Default)]
pub(super) struct HomeInstallContents {
    pub assets: String,
    pub dependency_assets: Vec<(String, String)>,
    pub created_collections: Vec<String>,
    pub pack_identity: crate::pack::install_identity::InstallationIdentity,
}

/// Writes the home record of an install through
/// [`record_after_install`](super::super::record_after_install), which decides
/// the provenance.
pub(super) fn record_home_install(
    home: &Path,
    manifest: &super::super::PackManifest,
    identity: &PackIdentity,
    contents: HomeInstallContents,
    installed_via: InstalledVia,
    explicit: bool,
) -> Result<()> {
    let HomeInstallContents {
        assets,
        dependency_assets,
        created_collections,
        pack_identity,
    } = contents;
    super::super::record_after_install(
        home,
        HomePackInstall {
            coordinate: identity.coordinate.clone(),
            version: identity.version.clone(),
            digest: identity.digest.clone(),
            has_documents: manifest.has_documents(),
            assets,
            dependency_assets,
            plugins: identity.plugins.clone(),
            installed_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            installed_via: Some(installed_via),
            source: None,
            source_history: Vec::new(),
            created_collections,
            pack_identity,
        },
        installed_via,
        explicit,
    )
}

#[cfg(test)]
#[derive(Clone)]
pub(crate) struct InstallationPause {
    pub coordinate: String,
    pub reached: std::sync::Arc<nuclei::sync::Notify>,
    pub release: std::sync::Arc<nuclei::sync::Notify>,
    pub completed: std::sync::Arc<nuclei::sync::Notify>,
}

#[cfg(test)]
impl InstallationPause {
    pub(crate) fn arm(self) {
        INSTALLATION_PAUSES.lock().unwrap().push(self);
    }

    /// Takes the armed pause naming one of `coordinates`.
    pub(crate) fn claim(mut coordinates: impl Iterator<Item = String>) -> Option<Self> {
        let mut armed = INSTALLATION_PAUSES.lock().unwrap();
        let claimed = coordinates.find_map(|coordinate| {
            armed
                .iter()
                .position(|pause| pause.coordinate == coordinate)
        })?;
        Some(armed.swap_remove(claimed))
    }

    pub(crate) async fn hold(&self) {
        self.reached.notify_one();
        self.release.notified().await;
    }
}

#[cfg(test)]
static INSTALLATION_PAUSES: std::sync::Mutex<Vec<InstallationPause>> =
    std::sync::Mutex::new(Vec::new());

/// Collects every schema SDL across `prepared`'s dependencies and `root` and
/// validates and publishes them through the single collection ownership owner.
pub async fn apply_pack_graph_schemas_for_prepared(
    access: &ConfigAccess,
    owner: &str,
    root: &PackArchive,
    prepared: &PreparedDocumentPackInstall,
) -> Result<super::super::collection_ownership::AppliedPackGraphSchemas> {
    let mut inputs = Vec::new();
    for dependency in &prepared.dependencies {
        let mut sdl_files = Vec::new();
        for path in document_pack_schema_paths(&dependency.manifest)? {
            let sdl = std::str::from_utf8(&dependency.assets[path])?.to_owned();
            sdl_files.push((path.to_owned(), sdl));
        }
        let mut policy_files = Vec::new();
        for path in policy_paths(&dependency.manifest) {
            let policy = std::str::from_utf8(&dependency.assets[path])?.to_owned();
            policy_files.push((path.to_owned(), policy));
        }
        inputs.push(super::super::collection_ownership::PackSchemaInput {
            coordinate: dependency.coordinate.clone(),
            sdl_files,
            patch_files: Vec::new(),
            policy_files,
        });
    }
    inputs.push(super::super::collection_ownership::PackSchemaInput::from_archive(root)?);
    super::super::collection_ownership::apply_pack_graph_schemas(access, owner, &inputs).await
}

pub async fn install_prepared_document_graph(
    target: &InstallTarget<'_>,
    archive: &PackArchive,
    prepared: &PreparedDocumentPackInstall,
    policy: DocumentGraphPolicy,
    consent: bool,
    explicit: bool,
) -> Result<(InstallReport, Vec<crate::plugin::store::InstalledPlugin>), PackChangeError> {
    install_prepared_document_graph_with_finality(
        target, archive, prepared, policy, consent, explicit,
    )
    .await
    .map_err(|(error, _)| *error)
}

pub async fn install_prepared_document_graph_with_finality(
    target: &InstallTarget<'_>,
    archive: &PackArchive,
    prepared: &PreparedDocumentPackInstall,
    policy: DocumentGraphPolicy,
    consent: bool,
    explicit: bool,
) -> std::result::Result<
    (InstallReport, Vec<crate::plugin::store::InstalledPlugin>),
    (Box<PackChangeError>, bool),
> {
    crate::operations::pack::require_privileged_tools_grant(
        &format!(
            "{}/{}",
            archive.manifest().metadata.namespace,
            archive.manifest().name
        ),
        archive.digest(),
        prepared,
        consent,
    )
    .map_err(|error| (Box::new(PackChangeError::from(error)), true))?;
    let stages = document_graph_stages(archive, prepared, explicit)
        .map_err(|error| (Box::new(PackChangeError::from(error)), true))?;
    let (reports, plugins) = install_document_graph_with_finality(
        target,
        stages,
        policy,
        consent,
        prepared.node_binding.clone(),
        None,
        BTreeMap::new(),
    )
    .await?;
    let report = assemble_document_graph_report(prepared, reports)
        .map_err(|error| (Box::new(PackChangeError::from(error)), false))?;
    Ok((report, plugins))
}

pub fn assemble_document_graph_report(
    prepared: &PreparedDocumentPackInstall,
    mut reports: Vec<InstallReport>,
) -> Result<InstallReport> {
    let mut report = reports.pop().context("pack graph has no root report")?;
    for (dependency, installed) in prepared.dependencies.iter().zip(reports) {
        for (slot, did) in installed.agents {
            report
                .agents
                .insert(format!("{}#{slot}", dependency.coordinate), did);
        }
    }
    Ok(report)
}

pub(super) fn document_graph_stages(
    archive: &PackArchive,
    prepared: &PreparedDocumentPackInstall,
    explicit: bool,
) -> Result<Vec<DocumentPackStage>> {
    let mut stages = Vec::new();
    for dependency in &prepared.dependencies {
        stages.push(DocumentPackStage {
            installation_doc_id: dependency.installation_doc_id.clone(),
            agent_bindings: dependency.agent_bindings.clone(),
            manifest: dependency.manifest.clone(),
            digest: dependency.digest.clone(),
            collections: dependency.collections.clone(),
            config: dependency.config.clone(),
            assets: dependency.assets.clone(),
            bindings: dependency.inference.bindings.clone(),
            dependencies: Vec::new(),
            explicit: false,
            source: prepared.sources.get(&dependency.coordinate).cloned(),
            snapshot: dependency.snapshot.clone(),
            variables: Some(dependency.variables.clone()),
            reconfigure: dependency.reconfigure,
            reuse_plugins: dependency.snapshot.is_some() && !dependency.reconfigure,
            pin_migration: None,
            installer_root_tools: dependency.installer_root_tools.clone(),
        });
    }
    let mut assets = BTreeMap::new();
    for path in crate::plugin::install::stage_asset_paths(archive.manifest())? {
        assets.insert(path.to_owned(), archive.asset(path)?.to_vec());
    }
    stages.push(DocumentPackStage {
        installation_doc_id: prepared.installation_doc_id.clone(),
        agent_bindings: prepared.agent_bindings.clone(),
        manifest: archive.manifest().clone(),
        digest: archive.digest().to_owned(),
        collections: prepared.collections.clone(),
        config: prepared.config.clone(),
        assets,
        bindings: prepared.inference.bindings.clone(),
        dependencies: prepared
            .dependencies
            .iter()
            .map(|d| d.coordinate.clone())
            .collect(),
        explicit,
        source: prepared
            .sources
            .get(&format!(
                "{}/{}",
                archive.manifest().metadata.namespace,
                archive.manifest().name
            ))
            .cloned(),
        snapshot: prepared.root_snapshot.clone(),
        variables: Some(prepared.variables.clone()),
        reconfigure: prepared.root_snapshot.is_some(),
        reuse_plugins: false,
        pin_migration: prepared.pin_migration.clone(),
        installer_root_tools: prepared.installer_root_tools.clone(),
    });
    Ok(stages)
}

#[derive(Clone)]
pub(super) struct DocumentPackStage {
    pub(super) installation_doc_id: Option<String>,
    pub(super) agent_bindings: super::super::PackAgentBindings,
    pub(super) manifest: super::super::PackManifest,
    pub(super) digest: String,
    pub(super) collections: Vec<super::super::collection_ownership::RecordedCollection>,
    pub(super) config: PackConfig,
    pub(super) assets: BTreeMap<String, Vec<u8>>,
    pub(super) bindings: PackInferenceBindings,
    pub(super) dependencies: Vec<String>,
    pub(super) explicit: bool,
    pub(super) source: Option<super::PackSource>,
    pub(super) snapshot: Option<super::InstalledDependencySnapshot>,
    pub(super) variables: Option<BTreeMap<String, Option<String>>>,
    pub(super) reconfigure: bool,
    pub(super) reuse_plugins: bool,
    pub(super) pin_migration: Option<super::PinPlan>,
    pub(super) installer_root_tools: Vec<String>,
}

impl DocumentPackStage {
    fn record(&self) -> StageRecord {
        StageRecord {
            source: self.source.clone(),
            snapshot: self.snapshot.clone(),
            variables: self.variables.clone(),
            reconfigure: self.reconfigure,
            pin_migration: self.pin_migration.clone(),
            installer_root_tools: self.installer_root_tools.clone(),
        }
    }
}

/// What a stage's installation record keeps: its source, the installed
/// configuration it was prepared against, and the variable values it records.
/// A reused stage only verifies its snapshot; a reconfigured one also writes.
#[derive(Clone, Default)]
pub(crate) struct StageRecord {
    pub(super) source: Option<super::PackSource>,
    snapshot: Option<super::InstalledDependencySnapshot>,
    pub(super) variables: Option<BTreeMap<String, Option<String>>>,
    reconfigure: bool,
    pin_migration: Option<super::PinPlan>,
    /// The stage's Tools this install gave its installer's root, which its
    /// record marks.
    pub(super) installer_root_tools: Vec<String>,
}

/// The same document graph reconstructed by the host and the client.
#[derive(Clone)]
pub struct HostedDocumentGraph {
    identities: Vec<PackIdentity>,
    documents: Vec<Vec<gents_documents::DesiredStateApplyDocument>>,
    records: Vec<StageRecord>,
    node_binding: Option<gents_documents::ConfigurationNodeBinding>,
    plugin_root: bool,
}

impl HostedDocumentGraph {
    pub(super) fn sync_applied_collections(
        &mut self,
        applied: &super::super::collection_ownership::AppliedPackGraphSchemas,
    ) {
        for identity in &mut self.identities {
            if let Some(recorded) = applied.plan.pack_collections.get(&identity.coordinate) {
                identity.collections = recorded.clone();
            }
        }
    }
}

pub fn hosted_document_graph(
    archive: &PackArchive,
    prepared: &PreparedDocumentPackInstall,
    explicit: bool,
) -> Result<HostedDocumentGraph> {
    let mut stages = document_graph_stages(archive, prepared, explicit)?;
    if archive.manifest().has_documents() {
        let root_coordinate = format!(
            "{}/{}",
            archive.manifest().metadata.namespace,
            archive.manifest().name
        );
        let mut planned_publishes: BTreeMap<&str, std::collections::BTreeSet<&str>> =
            BTreeMap::new();
        for dep in &prepared.dependencies {
            planned_publishes.insert(
                dep.coordinate(),
                dep.declared_collections
                    .iter()
                    .filter(|col| col.published_by_this_pack)
                    .map(|col| col.name.as_str())
                    .collect(),
            );
        }
        planned_publishes.insert(
            root_coordinate.as_str(),
            prepared
                .declared_collections
                .iter()
                .filter(|col| col.published_by_this_pack)
                .map(|col| col.name.as_str())
                .collect(),
        );
        for stage in &mut stages {
            let coord = format!(
                "{}/{}",
                stage.manifest.metadata.namespace, stage.manifest.name
            );
            if let Some(published) = planned_publishes.get(coord.as_str()) {
                for entry in &mut stage.collections {
                    if published.contains(entry.name.as_str()) {
                        entry.introduced_by_pack = true;
                    }
                }
            }
        }
    }
    hosted_document_graph_from_stages(&stages, prepared)
}

pub(super) fn hosted_document_graph_from_stages(
    stages: &[DocumentPackStage],
    prepared: &PreparedDocumentPackInstall,
) -> Result<HostedDocumentGraph> {
    let mut identities = Vec::new();
    let mut documents = Vec::new();
    let mut records = Vec::new();
    for stage in stages {
        let mut plugins = Vec::new();
        for plugin in &stage.manifest.metadata.plugins {
            let bytes = stage
                .assets
                .get(&plugin.artifact)
                .with_context(|| format!("missing reviewed plugin artifact {}", plugin.artifact))?;
            plugins.push(InstalledPackPlugin {
                name: plugin.name.clone(),
                digest: artifact_digest(bytes),
            });
        }
        let plugins = match &stage.snapshot {
            Some(snapshot) if stage.reuse_plugins => snapshot.record.plugins.clone(),
            _ => plugins,
        };
        let mut identity = PackIdentity::new(&stage.manifest, &stage.digest, plugins);
        identity.installation_doc_id = stage.installation_doc_id.clone();
        identity.agent_bindings = stage.agent_bindings.clone();
        identity.collections = stage.collections.clone();
        identity.dependencies = stage.dependencies.clone();
        identity.explicit = stage.explicit;
        identities.push(identity);
        documents.push(super::installable_documents(&stage.config)?);
        records.push(stage.record());
    }
    Ok(HostedDocumentGraph {
        identities,
        documents,
        records,
        node_binding: prepared.node_binding.clone(),
        plugin_root: stages
            .last()
            .is_some_and(|stage| !stage.manifest.has_documents()),
    })
}

fn artifact_digest(bytes: &[u8]) -> String {
    format!("sha256:{}", crate::plugin::store::content_digest_hex(bytes))
}

pub async fn apply_hosted_document_graph(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    owner: &str,
    graph: &HostedDocumentGraph,
    policy: DriftPolicy,
    profile_policy: &'static dyn gents_documents::inference_backend::AdvertisedProfilePolicy,
) -> std::result::Result<Vec<InstallReport>, PackChangeError> {
    if !graph.plugin_root {
        return apply_document_graph_in_txn(
            txn,
            owner,
            &graph.identities,
            graph.documents.clone(),
            &graph.records,
            DocumentGraphPolicy {
                drift: policy,
                profiles: profile_policy,
            },
            graph.node_binding.as_ref(),
        )
        .await;
    }
    let (root, dependencies) = graph
        .identities
        .split_last()
        .context("hosted plugin root missing")?;
    let (root_documents, dependency_documents) = graph
        .documents
        .split_last()
        .context("hosted plugin graph missing")?;
    let (root_record, dependency_records) = graph
        .records
        .split_last()
        .context("hosted plugin graph missing")?;
    let migration = root_record.pin_migration.as_ref();
    super::pin_migration::verify(migration, txn, owner)
        .await
        .map_err(anyhow::Error::from)?;
    if !root_documents.is_empty() {
        return Err(anyhow::anyhow!("plugin root cannot replace pack documents").into());
    }
    let mut reports = apply_document_graph_in_txn(
        txn,
        owner,
        dependencies,
        dependency_documents.to_vec(),
        dependency_records,
        DocumentGraphPolicy {
            drift: policy,
            profiles: profile_policy,
        },
        graph.node_binding.as_ref(),
    )
    .await?;
    super::pin_migration::publish(migration, txn, owner, profile_policy)
        .await
        .map_err(anyhow::Error::from)?;
    super::validate_plugin_replacements_in_txn(txn, owner, std::slice::from_ref(root)).await?;
    super::write_installed_plugin_identity(
        txn,
        owner,
        root,
        graph.node_binding.as_ref(),
        root_record.source.as_ref(),
    )
    .await?;
    super::dependencies::claim_in_txn(
        txn,
        owner,
        &root.coordinate,
        &root.dependencies,
        policy,
        profile_policy,
    )
    .await?;
    reports.push(super::InstallReport {
        plugins: root.plugins.clone(),
        ..Default::default()
    });
    Ok(reports)
}

pub(super) async fn stage_document_plugins(
    stages: &[DocumentPackStage],
    home: Option<&crate::plugin::store::StoreWriter>,
    consent: bool,
    owner: &str,
    cleanup: gents_store::drop_cleanup::DropCleanup,
) -> Result<Option<crate::plugin::install::StagedPluginInstall>> {
    let owned_packs: std::collections::BTreeSet<String> = match home {
        Some(writer) => {
            let home_path = writer.home().to_owned();
            nuclei::task::spawn_blocking(move || crate::plugin::store::list_records(&home_path))
                .join()
                .await
                .map_err(|error| anyhow::anyhow!("{error}"))??
                .into_iter()
                .filter_map(|record| record.owner_pack_coordinate)
                .collect()
        }
        None => std::collections::BTreeSet::new(),
    };
    let input = stages
        .iter()
        .filter(|stage| {
            !stage.reuse_plugins
                && (!stage.manifest.metadata.plugins.is_empty()
                    || owned_packs.contains(&format!(
                        "{}/{}",
                        stage.manifest.metadata.namespace, stage.manifest.name
                    )))
        })
        .map(|stage| crate::plugin::install::PluginStageInput {
            manifest: stage.manifest.clone(),
            digest: stage.digest.clone(),
            assets: stage.assets.clone(),
            bindings: stage.bindings.clone(),
            variables: stage.variables.clone().unwrap_or_default(),
        })
        .collect::<Vec<_>>();
    let has_references = stages.iter().any(|stage| {
        (stage.reuse_plugins && !stage.manifest.metadata.plugins.is_empty())
            || stage.config.tools.iter().any(|tools| {
                tools
                    .integrations
                    .as_ref()
                    .and_then(|integrations| integrations.plugins.as_ref())
                    .is_some_and(|references| !references.is_empty())
            })
    });
    if input.is_empty() && !has_references {
        return Ok(None);
    }
    Ok(Some(
        crate::plugin::install::stage_pack_graph(
            home.context("pack plugins require the node's local plugin home")?,
            input,
            consent,
            owner,
            cleanup,
        )
        .await?,
    ))
}

/// How an install applies a pack graph's documents: what it does with
/// documents edited since they were installed, and which inference profiles
/// the node advertises.
#[derive(Clone, Copy)]
pub struct DocumentGraphPolicy {
    pub drift: DriftPolicy,
    pub profiles: &'static dyn gents_documents::inference_backend::AdvertisedProfilePolicy,
}

pub(super) async fn apply_document_graph_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    owner: &str,
    identities: &[PackIdentity],
    documents: Vec<Vec<gents_documents::DesiredStateApplyDocument>>,
    records: &[StageRecord],
    policy: DocumentGraphPolicy,
    node_binding: Option<&gents_documents::ConfigurationNodeBinding>,
) -> Result<Vec<InstallReport>, PackChangeError> {
    if records.len() != identities.len() {
        return Err(anyhow::anyhow!("pack stage records do not match the document graph").into());
    }
    let migration = records
        .last()
        .and_then(|record| record.pin_migration.as_ref());
    super::pin_migration::verify(migration, txn, owner)
        .await
        .map_err(anyhow::Error::from)?;
    let mut reports = Vec::new();
    for ((identity, documents), record) in identities.iter().zip(documents).zip(records) {
        if let Some(snapshot) = &record.snapshot {
            let current = super::dependency_snapshot_in_txn(
                txn,
                owner,
                &identity.coordinate,
                snapshot.record.digest.as_deref(),
            )
            .await?;
            if current.as_ref() != Some(snapshot) {
                return Err(anyhow::anyhow!(
                    "installed dependency {} changed during preparation; retry the install",
                    identity.coordinate
                )
                .into());
            }
            if !record.reconfigure {
                reports.push(InstallReport::default());
                continue;
            }
        }
        reports.push(
            super::install_in_txn(
                txn,
                owner,
                identity,
                documents,
                policy,
                node_binding,
                record,
            )
            .await?,
        );
    }
    super::pin_migration::publish(migration, txn, owner, policy.profiles)
        .await
        .map_err(anyhow::Error::from)?;
    super::validate_plugin_replacements_in_txn(txn, owner, identities).await?;
    Ok(reports)
}

#[cfg(test)]
pub(super) async fn install_document_graph(
    access: &ConfigAccess,
    owner: &str,
    stages: Vec<DocumentPackStage>,
    policy: DocumentGraphPolicy,
    home: Option<&crate::plugin::store::StoreWriter>,
    consent: bool,
    node_binding: Option<gents_documents::ConfigurationNodeBinding>,
) -> Result<
    (
        Vec<InstallReport>,
        Vec<crate::plugin::store::InstalledPlugin>,
    ),
    PackChangeError,
> {
    install_document_graph_with_finality(
        &InstallTarget {
            access,
            owner,
            plugin_home: home,
        },
        stages,
        policy,
        consent,
        node_binding,
        None,
        BTreeMap::new(),
    )
    .await
    .map_err(|(error, _)| *error)
}

pub(super) async fn install_document_graph_with_finality(
    target: &InstallTarget<'_>,
    stages: Vec<DocumentPackStage>,
    policy: DocumentGraphPolicy,
    consent: bool,
    node_binding: Option<gents_documents::ConfigurationNodeBinding>,
    guard: Option<std::sync::Arc<dyn DocumentGraphGuard>>,
    declared_collections: BTreeMap<
        String,
        Vec<super::super::collection_ownership::PackDeclaredCollectionStatus>,
    >,
) -> std::result::Result<
    (
        Vec<InstallReport>,
        Vec<crate::plugin::store::InstalledPlugin>,
    ),
    (Box<PackChangeError>, bool),
> {
    let access = target.access.clone();
    let owner = target.owner.to_owned();
    let home = target.plugin_home.cloned();
    type InstallAttemptOutcome = std::result::Result<
        (
            Vec<InstallReport>,
            Vec<crate::plugin::store::InstalledPlugin>,
        ),
        (Box<PackChangeError>, bool),
    >;
    let (done_tx, done_rx) = nuclei::sync::oneshot::channel();
    nuclei::spawn(async move {
        let outcome: InstallAttemptOutcome = async move {
            let documents = stages
            .iter()
            .map(|stage| super::installable_documents(&stage.config))
            .collect::<Result<Vec<_>>>()
            .map_err(|error| (Box::new(PackChangeError::from(error)), true))?;
        let plugin_stage = stage_document_plugins(
            &stages,
            home.as_ref(),
            consent,
            &owner,
            gents_store::drop_cleanup::DropCleanup::for_access(&access),
        )
            .await
            .map_err(|error| (Box::new(PackChangeError::from(error)), true))?;
        #[cfg(test)]
        let pause = InstallationPause::claim(stages.iter().map(|stage| {
            format!(
                "{}/{}",
                stage.manifest.metadata.namespace, stage.manifest.name
            )
        }));
        #[cfg(test)]
        if let Some(pause) = &pause {
            pause.hold().await;
        }
        let plugins = plugin_stage
            .as_ref()
            .map(|stage| stage.installed.clone())
            .unwrap_or_default();
        let previous_plugins = plugin_stage
            .as_ref()
            .map(|stage| stage.previous_plugins())
            .unwrap_or_default();
        let reference_packs = stages
            .iter()
            .rev()
            .map(|stage| (stage.manifest.clone(), stage.config.clone()))
            .collect::<Vec<_>>();
        let reused_plugins = stages
            .iter()
            .filter(|stage| stage.reuse_plugins && !stage.manifest.metadata.plugins.is_empty())
            .filter_map(|stage| {
                let snapshot = stage.snapshot.as_ref()?;
                Some((
                    stage.manifest.clone(),
                    stage.agent_bindings.clone(),
                    stage.digest.clone(),
                    stage.config.clone(),
                    stage.bindings.clone(),
                    snapshot.record.plugins.clone(),
                ))
            })
            .collect::<Vec<_>>();
        let identities = stages
            .iter()
            .map(|stage| {
                let coordinate = format!(
                    "{}/{}",
                    stage.manifest.metadata.namespace, stage.manifest.name
                );
                let recorded_plugins = stage.snapshot.as_ref().filter(|_| stage.reuse_plugins).map(|snapshot| snapshot.record.plugins.clone());
                let mut identity = PackIdentity::new(
                    &stage.manifest,
                    &stage.digest,
                    recorded_plugins.unwrap_or_else(|| plugins
                        .iter()
                        .filter(|plugin| {
                            plugin.owner_pack_coordinate.as_deref() == Some(coordinate.as_str())
                        })
                        .map(|plugin| InstalledPackPlugin {
                            name: plugin.name.clone(),
                            digest: plugin.digest.clone(),
                        })
                        .collect()),
                );
                identity.installation_doc_id = stage.installation_doc_id.clone();
                identity.agent_bindings = stage.agent_bindings.clone();
                identity.collections = stage.collections.clone();
                identity.dependencies = stage.dependencies.clone();
                identity.explicit = stage.explicit;
                identity
            })
            .collect::<Vec<_>>();
        let records = stages.iter().map(DocumentPackStage::record).collect::<Vec<_>>();
        let migration = records
            .last()
            .and_then(|record| record.pin_migration.as_ref());
        let result = super::pin_migration::transact_publication(
            &access,
            "pack.document_graph.install",
            migration,
            |txn| {
                let documents = documents.clone();
                let identities = &identities;
                let records = &records;
                let owner = &owner;
                let reference_packs = reference_packs.clone();
                let home = home.clone();
                let plugins = plugins.clone();
                let staged_plugins = plugins.clone();
                let previous_plugins = previous_plugins.clone();
                let node_binding = node_binding.clone();
                let reused_plugins = reused_plugins.clone();
                let node_owner = owner.to_owned();
                let guard = guard.clone();
                let declared_collections = declared_collections.clone();
                Box::pin(async move {
                    if let Some(guard) = &guard {
                        guard.check_in_txn(txn, &declared_collections).await?;
                    }
                    txn.stage_plugin_delete_roots(
                        &previous_plugins
                            .iter()
                            .map(|plugin| plugin.projected())
                            .collect::<Vec<_>>(),
                        &staged_plugins
                            .iter()
                            .map(|plugin| plugin.projected())
                            .collect::<Vec<_>>(),
                    )
                    .await?;
                    nuclei::task::spawn_blocking(move || {
                        for (manifest, agent_bindings, digest, config, bindings, recorded) in &reused_plugins {
                            let home = home.as_ref().map(crate::plugin::store::StoreWriter::home).context("installed dependency plugins require the local home")?;
                            anyhow::ensure!(installed_dependency_bindings(manifest, agent_bindings, config, Some(home), &node_owner)? == *bindings,
                                "installed dependency plugin bindings changed during preparation; retry the install");
                            for plugin in &manifest.metadata.plugins {
                                let expected = recorded.iter().find(|entry| entry.name == plugin.name)
                                    .context("installed dependency plugin is absent from its installation record")?;
                                let current = installed_plugin_record(home, &manifest.metadata.namespace, &plugin.name)?;
                                anyhow::ensure!(current.digest == expected.digest && current.owner_pack_digest.as_deref() == Some(digest.as_str()),
                                    "installed dependency plugin changed during preparation; retry the install");
                            }
                        }
                        let packs = reference_packs
                            .iter()
                            .map(|(manifest, config)| (manifest, config))
                            .collect::<Vec<_>>();
                        let digests = plugins
                            .iter()
                            .map(|plugin| {
                                (
                                    format!("{}/{}", plugin.namespace, plugin.name),
                                    plugin.digest.clone(),
                                )
                            })
                            .collect();
                        ensure_plugin_references_resolve(&packs, home.as_ref().map(crate::plugin::store::StoreWriter::home), &digests)
                    })
                    .join()
                    .await
                    .map_err(|error| anyhow::anyhow!("{error}"))??;
                    apply_document_graph_in_txn(
                        txn,
                        owner,
                        identities,
                        documents,
                        records,
                        policy,
                        node_binding.as_ref(),
                    )
                    .await
                })
            },
        )
        .await;
        let rejected = result
            .as_ref()
            .err()
            .is_some_and(|error| !error.unconfirmed);
        if let Some(stage) = plugin_stage {
            if let Err(cleanup) = stage.finish(!rejected).await {
                return Err((
                    Box::new(
                        match result {
                            Err(failure) => anyhow::Error::from(failure.error)
                                .context(format!("plugin store cleanup failed: {cleanup:#}")),
                            Ok(_) => cleanup.context(
                                "plugin store cleanup failed after committed pack transaction",
                            ),
                        }
                        .into(),
                    ),
                    rejected,
                ));
            }
        }
        #[cfg(test)]
        if let Some(pause) = &pause {
            pause.completed.notify_one();
        }
            result
                .map(|reports| (reports, plugins))
                .map_err(|failure| (Box::new(failure.error.after_plugin_stage(rejected)), rejected))
        }
        .await;
        let _ = done_tx.send(outcome);
    })
    .detach();
    done_rx.await.map_err(|_| {
        (
            Box::new(PackChangeError::from(anyhow::anyhow!(
                "owned pack installation task did not complete"
            ))),
            false,
        )
    })?
}

#[cfg(test)]
pub async fn install_documents_with_plugins(
    target: &InstallTarget<'_>,
    manifest: &super::super::PackManifest,
    digest: &str,
    config: &PackConfig,
    policy: DriftPolicy,
    assets: BTreeMap<String, Vec<u8>>,
    bindings: &PackInferenceBindings,
) -> Result<(InstallReport, Vec<crate::plugin::store::InstalledPlugin>)> {
    let stage = DocumentPackStage {
        installation_doc_id: None,
        agent_bindings: BTreeMap::new(),
        manifest: manifest.clone(),
        digest: digest.into(),
        collections: Vec::new(),
        config: config.clone(),
        assets,
        bindings: bindings.clone(),
        dependencies: Vec::new(),
        explicit: true,
        source: None,
        snapshot: None,
        variables: None,
        reconfigure: false,
        reuse_plugins: false,
        pin_migration: None,
        installer_root_tools: Vec::new(),
    };
    let (mut reports, plugins) = install_document_graph(
        target.access,
        target.owner,
        vec![stage],
        DocumentGraphPolicy {
            drift: policy,
            profiles: &gents_inference::resolved::ProviderProfilePolicy,
        },
        target.plugin_home,
        false,
        None,
    )
    .await?;
    Ok((
        reports.pop().context("pack graph has no root report")?,
        plugins,
    ))
}
