//! The pack operations an actor performs on its own node: resolving a named
//! or local pack, deciding what an install grants and what blocks it,
//! installing it and removing it. A caller supplies the acting access and
//! renders the answers; the decisions are made here.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::pack::installation::PackSourceExt as _;
use anyhow::{Context, Result};
use gents_fs_runner::beneath::{Kind, Located};
use serde_json::{json, Value};

use super::archive::PackArchive;
use super::resolve::{ResolvedFrom, ResolvedNamedPack};
use super::store::PackStore;
use super::{
    authoring, local, plugin_lifecycle, registry, resolve, HomePackInstall, InstallReport,
    InstalledVia, PackInferenceBindingPreview, PackInferenceBindings, PackManifest, PackSource,
    PreparedDocumentPackInstall, RemoveReport,
};
use gents_documents::ConfigurationNodeBinding;
use gents_protocol::operations::pack::{PackActor, PackChangeInput};
use gents_store::config_client::{ConfigAccess, SchemaInstallPlan};

pub use super::plugin_lifecycle::InstallError;
pub use super::registry::split_pack_coordinate;
pub use super::wiring::PluginWiring;
pub use super::AgentProvisioner;
pub use super::{
    agent_binding_variable, installed_pack_documents, read_home_install, visible_plugin_selections,
};
pub use super::{DriftPolicy, PluginPinConflict, PluginSelection};

/// What a plugins-pack publication checks in its own transaction: the inputs
/// its admission read and the pins it moves.
#[derive(Clone, Default)]
pub struct PublicationGuards {
    pub pins: Option<super::PinPlan>,
    pub fence: Option<std::sync::Arc<dyn super::PublicationFence>>,
}

/// The file or directory `change` names. The caller admits it under its own
/// file authority before [`NodePacks::open_path`] reads it.
pub fn local_path(change: &PackChangeInput) -> Option<&Path> {
    match local::classify(change.package.trim()) {
        Some(local::LocalName::Path(path)) => Some(path),
        _ => None,
    }
}

/// `NAMESPACE/NAME` of `package`, whose version a removal does not take.
pub fn coordinate_of(package: &str, removal: bool) -> Result<String> {
    let spec = gents_documents::pack_spec::parse_pack_spec(package.trim())?;
    anyhow::ensure!(
        !removal || spec.version.is_none(),
        "pack remove takes a coordinate without a version; remove {}/{}",
        spec.namespace,
        spec.name
    );
    Ok(format!("{}/{}", spec.namespace, spec.name))
}

/// A resolved pack and the provenance its installation records.
pub struct Distribution {
    resolved: ResolvedNamedPack,
    source: PackSource,
}

impl Distribution {
    /// A pack the resolver found, recorded as coming from where it found it.
    pub fn resolved(resolved: ResolvedNamedPack) -> Self {
        let source = PackSource::of_resolution(&resolved);
        Self { resolved, source }
    }

    /// An archive the home's store holds, recorded as coming from `source`.
    pub fn stored(archive: PackArchive, source: PackSource) -> Self {
        Self {
            resolved: ResolvedNamedPack::stored(archive),
            source,
        }
    }

    pub fn archive(&self) -> &PackArchive {
        &self.resolved.archive
    }

    pub fn manifest(&self) -> &PackManifest {
        self.resolved.archive.manifest()
    }

    pub fn coordinate(&self) -> String {
        let manifest = self.manifest();
        format!("{}/{}", manifest.metadata.namespace, manifest.name)
    }

    /// Whether this is a documents pack; otherwise it installs into the home
    /// as a plugins or assets pack.
    pub fn is_documents(&self) -> bool {
        self.manifest().has_documents()
    }

    pub fn digest(&self) -> &str {
        self.resolved.archive.digest()
    }

    pub fn source(&self) -> &'static str {
        self.source.kind()
    }

    /// Pin the preview's resolution so applying it resolves the same pack
    /// again rather than whatever is newest by then.
    pub fn pinned_spec(&self, requested: &str) -> String {
        if local::classify(requested).is_some() {
            return self.digest().to_owned();
        }
        let manifest = self.manifest();
        if gents_documents::pack_spec::is_valid_index_version(&manifest.version) {
            format!(
                "{}/{}@{}",
                manifest.metadata.namespace, manifest.name, manifest.version
            )
        } else {
            requested.to_owned()
        }
    }

    pub fn registry_artifact_digest(&self) -> Option<&str> {
        match &self.resolved.from {
            ResolvedFrom::Registry {
                artifact_digest, ..
            } => Some(artifact_digest),
            _ => None,
        }
    }
}

/// Why a pack named by digest or path was not opened.
#[derive(Debug, thiserror::Error)]
pub enum LocalPackError {
    #[error("{0} is not in this node's pack store")]
    NotStored(String),
    /// A directory whose plugins have source installs as the pack a build
    /// wrote; `built` is that pack when it exists.
    #[error("the pack directory has plugin source ({}), which a directory install does not compile", .sources.join(", "))]
    PluginSource {
        sources: Vec<String>,
        built: Option<PathBuf>,
    },
    #[error(fmt = gents_protocol::error_chain::held)]
    Other(#[from] anyhow::Error),
}

/// What a documents install or update will do, before anything is prepared.
pub struct DocumentsPlan {
    pub prior: Option<Value>,
    pub dependencies: Vec<Distribution>,
    pub missing_slots: BTreeSet<String>,
    pub inspected: Vec<PackInferenceBindingPreview>,
}

/// What a plugins or assets install or update will do.
pub struct PluginsPlan {
    pub coordinate: String,
    pub installed: Option<HomePackInstall>,
    pub inference: PackInferenceBindingPreview,
    pub missing_slots: Vec<String>,
    pub blockers: Vec<Value>,
    pub authority: Vec<Value>,
}

/// One page of the packs this node has installed or stored.
pub struct PackListing {
    pub total: usize,
    pub truncated: bool,
    pub next_cursor: Option<String>,
    pub items: Vec<Value>,
}

/// Why an assets or plugins pack was not removed.
#[derive(Debug, thiserror::Error)]
pub enum HomePackRemovalError {
    /// The pack's plugins were not retired: Tools the actor can read still
    /// select them. `selections` are those Tools, or `None` when reading
    /// them failed.
    #[error("{cause:#}")]
    PluginsNotRetired {
        plugins: BTreeSet<String>,
        selections: Option<Vec<PluginSelection>>,
        cause: anyhow::Error,
    },
    #[error(fmt = gents_protocol::error_chain::held)]
    Other(#[from] anyhow::Error),
}

/// An actor's pack operations on the node `node_did`, through its `access`.
/// The node is always the install owner: no caller selects another DID or
/// control-plane endpoint, and packs resolve from the registry the host
/// serves with (`gents server --registry`), never one an actor names.
pub struct NodePacks<'a> {
    pub access: &'a ConfigAccess,
    pub node_did: &'a str,
    pub registry_url: &'a str,
    /// The writer of the node's plugin home; `None` resolves from the
    /// registry in memory and installs no plugins.
    pub store: Option<&'a crate::plugin::store::StoreWriter>,
    /// Whether this actor's installs carry the operator's consent to what a
    /// pack's plugins ask for.
    pub grants_authority: bool,
    /// The node runtime this actor's operations hold, which derives a pack's
    /// identity; `None` reads the home's custody instead.
    pub runtime: Option<&'a dyn gents_store::identity::NodeIdentity>,
}

impl<'a> NodePacks<'a> {
    /// The node's plugin home, when this actor has one.
    pub fn home(&self) -> Option<&'a Path> {
        self.store.map(crate::plugin::store::StoreWriter::home)
    }

    /// The pack a coordinate or store digest names: the store first, then the
    /// registry. An update without a version takes the registry's newest.
    pub async fn resolve_named(
        &self,
        operation: &str,
        change: &PackChangeInput,
    ) -> Result<Distribution, LocalPackError> {
        crate::operations::pack::admit_input(change).map_err(anyhow::Error::new)?;
        let coordinate = change.package.trim();
        match local::classify(coordinate) {
            Some(local::LocalName::Digest(digest)) => {
                let home = self
                    .home()
                    .context("local packs require a runtime plugin home")?;
                if !PackStore::new(home).contains(digest)? {
                    return Err(LocalPackError::NotStored(digest.to_owned()));
                }
                let local = local::LocalName::Digest(digest);
                let source = PackSource::of_local_name(&local);
                return Ok(Distribution::stored(local::open(&local, home)?, source));
            }
            Some(local::LocalName::Path(_)) => {
                return Err(anyhow::anyhow!(
                    "{coordinate} names a path, which is admitted before it is opened"
                )
                .into());
            }
            None => {}
        }
        let registry_url = self.registry_url.to_owned();
        let spec = match gents_documents::pack_spec::parse_pack_spec(coordinate)? {
            parsed if operation == "update" && parsed.version.is_none() => {
                let client = registry::RegistryClient::new(registry_url.clone());
                let latest = registry::resolve_pack_coordinate(
                    &client,
                    parsed.namespace,
                    parsed.name,
                    None,
                )
                .await
                .with_context(|| {
                    format!(
                        "the newest version of {coordinate} could not be looked up on the registry at {registry_url}"
                    )
                })?;
                format!("{}/{}@{}", parsed.namespace, parsed.name, latest.version)
            }
            _ => coordinate.to_owned(),
        };
        let installed =
            super::installed_packs(self.home(), Some((self.access, self.node_did))).await?;
        let resolved = resolve::resolve_named(
            &spec,
            &resolve::ResolveOptions {
                home: self.home(),
                registry_url,
                installed: &installed,
            },
        )
        .await?;
        Ok(Distribution::resolved(resolved))
    }

    /// The pack at `admitted`, the path the caller's file authority resolved
    /// `requested` to. A directory install packs what is on disk, and a
    /// present artifact may predate its source, so plugin source installs as
    /// the pack a build wrote. The no-follow import carries the handle the
    /// admission validated, so a swap after admission cannot change which
    /// bytes are verified and stored.
    pub fn open_path(
        &self,
        requested: &Path,
        admitted: &Located,
    ) -> Result<Distribution, LocalPackError> {
        let home = self
            .home()
            .context("local packs require a runtime plugin home")?;
        if admitted.is_dir() {
            let manifest =
                authoring::read_manifest(&admitted.subroot().map_err(anyhow::Error::from)?)?;
            let sources = authoring::plugins_with_source(&manifest);
            if !sources.is_empty() {
                let name = authoring::built_pack_name(&manifest);
                let beside = admitted.parent_root();
                return Err(LocalPackError::PluginSource {
                    sources: sources.into_iter().map(Into::into).collect(),
                    built: beside.is_file(&name).then(|| beside.path().join(&name)),
                });
            }
        } else if !(admitted.kind().map_err(anyhow::Error::from)? == Kind::File
            && admitted
                .path()
                .extension()
                .is_some_and(|extension| extension == super::archive::EXTENSION))
        {
            return Err(anyhow::anyhow!(
                "{} is neither a pack directory nor a built .pack file",
                requested.display()
            )
            .into());
        }
        let source = PackSource::of_local_name(&local::LocalName::Path(requested));
        Ok(Distribution::stored(
            local::open_located(admitted, home)?,
            source,
        ))
    }

    /// The installation record of `manifest`'s pack, when it is installed.
    pub async fn status(&self, manifest: &PackManifest) -> Result<Option<Value>> {
        let coordinate = format!("{}/{}", manifest.metadata.namespace, manifest.name);
        if !manifest.has_documents() {
            return self
                .home()
                .map(|home| super::read_home_install(home, &coordinate))
                .transpose()?
                .flatten()
                .map(serde_json::to_value)
                .transpose()
                .map_err(Into::into);
        }
        super::read_installed_pack(self.access, self.node_did, &coordinate)
            .await?
            .map(serde_json::to_value)
            .transpose()
            .map_err(Into::into)
    }

    /// The installation record `coordinate` would be removed through: the
    /// home's for an assets or plugins pack, the node's otherwise.
    pub async fn installed(&self, coordinate: &str) -> Result<Option<Value>> {
        if let Some(record) = self.home_pack(coordinate)? {
            return Ok(Some(serde_json::to_value(record)?));
        }
        super::read_installed_pack(self.access, self.node_did, coordinate)
            .await?
            .map(serde_json::to_value)
            .transpose()
            .map_err(Into::into)
    }

    /// The home record of `coordinate` when it is an assets or plugins pack.
    pub fn home_pack(&self, coordinate: &str) -> Result<Option<HomePackInstall>> {
        Ok(match self.home() {
            Some(home) => {
                super::read_home_install(home, coordinate)?.filter(|record| !record.has_documents)
            }
            None => None,
        })
    }

    /// The pack's slots and the owner's profiles, checking only `requested`.
    pub async fn inference(
        &self,
        manifest: &PackManifest,
        requested: &PackInferenceBindings,
        node_binding: Option<&ConfigurationNodeBinding>,
    ) -> Result<PackInferenceBindingPreview> {
        super::inspect_pack_inference_bindings_with_node_binding(
            self.access,
            manifest,
            self.node_did,
            requested,
            node_binding,
        )
        .await
    }

    /// What installing `manifests` grants each plugin that asks for anything:
    /// a successful install grants exactly what the plugin declares.
    pub fn authority_asked<'m>(
        &self,
        manifests: impl IntoIterator<Item = &'m PackManifest>,
    ) -> Result<Vec<Value>> {
        let mut asked = Vec::new();
        for manifest in manifests {
            asked.extend(plugin_lifecycle::authority_asked(manifest)?);
        }
        Ok(asked)
    }

    /// What installing a prepared documents pack and its dependencies grants
    /// each plugin, with install-time plugin variables resolved.
    pub fn authority_asked_for_prepared(
        &self,
        manifest: &PackManifest,
        prepared: &PreparedDocumentPackInstall,
    ) -> Result<Vec<Value>> {
        let mut asked = plugin_lifecycle::authority_asked_with_variables(
            manifest,
            prepared.resolved_variables(),
        )?;
        for dependency in &prepared.dependencies {
            asked.extend(plugin_lifecycle::authority_asked_with_variables(
                &dependency.manifest,
                dependency.resolved_variables(),
            )?);
        }
        let coordinate = format!("{}/{}", manifest.metadata.namespace, manifest.name);
        for entry in
            crate::operations::pack::privileged_tools_in_prepared(&coordinate, "", prepared)
        {
            asked.push(json!({
                "coordinate": entry.coordinate,
                "tools": entry.tools_id,
                "asks": format!("privileged Tools fields: {}", entry.fields.join(", ")),
            }));
        }
        let pack_scopes = prepared
            .dependencies
            .iter()
            .filter(|dep| dep.writes_documents())
            .map(|dep| {
                (
                    dep.coordinate(),
                    &dep.config,
                    dep.declared_collections.as_slice(),
                )
            })
            .chain(std::iter::once((
                coordinate.as_str(),
                &prepared.config,
                prepared.declared_collections.as_slice(),
            )));
        for (pack_coord, config, declared) in pack_scopes {
            let declared_names: std::collections::BTreeSet<&str> = declared
                .iter()
                .map(|col| col.name.as_str())
                .filter(|name| !gents_documents::is_protected_or_managed_collection(name))
                .collect();
            for tools in &config.tools {
                let mut collections: Vec<String> = tools
                    .datastore
                    .as_ref()
                    .and_then(|datastore| datastore.write_collections.as_ref())
                    .into_iter()
                    .flatten()
                    .filter(|col| declared_names.contains(col.as_str()))
                    .cloned()
                    .collect();
                collections.sort();
                collections.dedup();
                if !collections.is_empty() {
                    asked.push(json!({
                        "coordinate": pack_coord,
                        "tools": tools.tools_id,
                        "write_collections": collections,
                        "asks": format!("datastore.write_collections: {}", collections.join(", ")),
                    }));
                }
            }
        }
        Ok(asked)
    }

    /// Why `manifest`'s plugins cannot be installed with this actor's consent.
    pub fn install_blockers(&self, manifest: &PackManifest) -> Vec<Value> {
        plugin_lifecycle::install_blockers(self.home(), manifest, self.grants_authority)
    }

    /// Why a prepared documents pack's plugins cannot be installed with this
    /// actor's consent, checked against their resolved install variables.
    pub fn install_blockers_for_prepared(
        &self,
        manifest: &PackManifest,
        pack_digest: &str,
        prepared: &PreparedDocumentPackInstall,
    ) -> Vec<Value> {
        let mut blockers = plugin_lifecycle::install_blockers_with_variables(
            self.home(),
            manifest,
            prepared.resolved_variables(),
            self.grants_authority,
        );
        for dependency in &prepared.dependencies {
            if dependency.installs_plugins() {
                blockers.extend(plugin_lifecycle::install_blockers_with_variables(
                    self.home(),
                    &dependency.manifest,
                    dependency.resolved_variables(),
                    self.grants_authority,
                ));
            }
        }
        let coordinate = format!("{}/{}", manifest.metadata.namespace, manifest.name);
        for entry in crate::operations::pack::unadmitted_privileged_tools(
            &coordinate,
            pack_digest,
            prepared,
            self.grants_authority,
        ) {
            blockers.push(json!({
                "coordinate": entry.coordinate,
                "tools": entry.tools_id,
                "asks": format!("privileged Tools fields: {}", entry.fields.join(", ")),
                "reason": "privileged Tools fields require operator authorization (pack authority grant)",
            }));
        }
        blockers
    }

    /// The documents of `coordinate` edited since it was installed, which an
    /// install, update or removal meets.
    pub async fn edited_documents(&self, coordinate: &str, removal: bool) -> Result<Vec<String>> {
        super::edited_installed_documents(self.access, self.node_did, coordinate, removal).await
    }

    /// The selections whose pins refuse the plugins `distribution` publishes.
    pub async fn pin_conflicts(
        &self,
        distribution: &Distribution,
    ) -> Result<Vec<PluginPinConflict>> {
        let replacements = plugin_lifecycle::published_digests(distribution.archive())?;
        super::plugin_pin_conflicts(self.access, self.node_did, &replacements).await
    }

    /// Resolves a documents pack's dependencies and inspects every slot the
    /// pack and they declare against `change`'s bindings.
    pub async fn plan_documents(
        &self,
        operation: &str,
        change: &PackChangeInput,
        distribution: &Distribution,
        node_binding: Option<&ConfigurationNodeBinding>,
    ) -> Result<DocumentsPlan> {
        let prior = self.status(distribution.manifest()).await?;
        anyhow::ensure!(
            operation != "update" || prior.is_some(),
            "pack {:?} is not installed; use pack install",
            distribution.manifest().name
        );
        let mut dependencies = Vec::new();
        for coordinate in &distribution.manifest().metadata.dependencies {
            dependencies.push(
                self.resolve_named(
                    "get",
                    &PackChangeInput {
                        variables: change.variables.clone(),
                        ..PackChangeInput::of(coordinate)
                    },
                )
                .await
                .map_err(anyhow::Error::from)?,
            );
        }
        let manifests = || {
            std::iter::once(distribution.manifest())
                .chain(dependencies.iter().map(Distribution::manifest))
        };
        for slot in change.inference_slots.keys() {
            anyhow::ensure!(
                manifests().any(|manifest| manifest
                    .metadata
                    .inference_slots
                    .iter()
                    .any(|declared| &declared.name == slot)),
                "pack and its dependencies have no inference slot {slot:?}"
            );
        }
        let mut missing_slots = BTreeSet::new();
        let mut inspected = Vec::new();
        for manifest in manifests() {
            let requested = change
                .inference_slots
                .iter()
                .filter(|(slot, _)| {
                    manifest
                        .metadata
                        .inference_slots
                        .iter()
                        .any(|declared| &declared.name == *slot)
                })
                .map(|(slot, profile)| (slot.clone(), profile.clone()))
                .collect();
            let preview = self.inference(manifest, &requested, node_binding).await?;
            for slot in &preview.slots {
                if !slot.optional && !change.inference_slots.contains_key(&slot.name) {
                    missing_slots.insert(slot.name.clone());
                }
            }
            inspected.push(preview);
        }
        Ok(DocumentsPlan {
            prior,
            dependencies,
            missing_slots,
            inspected,
        })
    }

    /// Binds and materializes a documents pack and its dependencies for this
    /// node, recording where each archive came from. Nothing is written.
    pub async fn prepare_documents(
        &self,
        change: &PackChangeInput,
        distribution: &Distribution,
        dependencies: &[Distribution],
        provisioner: Option<&AgentProvisioner<'_>>,
    ) -> Result<PreparedDocumentPackInstall> {
        let environment = |name: &str| {
            crate::operations::pack::install_value(
                PackActor::Agent,
                &change.variables,
                &crate::operations::pack::InstallEnvironment::Installer,
                name,
            )
        };
        let mut prepared = super::prepare_document_pack_archive_with_provisioner(
            &crate::pack::InstallTarget {
                access: self.access,
                owner: self.node_did,
                plugin_home: self.store,
            },
            distribution.archive(),
            &crate::pack::PackGraphInputs {
                dependencies: &dependencies
                    .iter()
                    .map(Distribution::archive)
                    .collect::<Vec<_>>(),
                requested: &change.inference_slots,
                environment: &environment,
                overrides: &crate::operations::pack::dependency_overrides(&change.variables),
            },
            InstalledVia::SelfConfig,
            self.grants_authority,
            provisioner,
        )
        .await?;
        for source in std::iter::once(distribution).chain(dependencies) {
            prepared
                .sources
                .insert(source.coordinate(), source.source.clone());
        }
        Ok(prepared)
    }

    /// What installing `distribution`'s SDL does to this node's collections.
    pub async fn schema_previews(
        &self,
        distribution: &Distribution,
    ) -> Result<Vec<SchemaInstallPlan>> {
        let mut schemas = Vec::new();
        let input =
            super::collection_ownership::PackSchemaInput::from_archive(distribution.archive())?;
        let declared_policies = super::collection_policy::DeclaredPackPolicies::parse_for_access(
            self.access,
            Some(self.node_did),
            &input.coordinate,
            &input.policy_files,
        )
        .await?;
        super::collection_ownership::plan_pack_graph_schemas(self.access, self.node_did, &[input])
            .await?;
        for path in super::document_pack_schema_paths(distribution.manifest())? {
            let raw_sdl = std::str::from_utf8(distribution.archive().asset(path)?)?;
            let sdl = if declared_policies.is_empty() {
                raw_sdl.to_owned()
            } else {
                declared_policies.render_sdl(raw_sdl)
            };
            schemas
                .push(gents_store::config_client::preview_schema_install(self.access, &sdl).await?);
        }
        Ok(schemas)
    }

    /// The logical IDs `prepared` materializes, by collection.
    pub fn materialized_ids(
        prepared: &PreparedDocumentPackInstall,
    ) -> Result<BTreeMap<String, Vec<String>>> {
        let mut materialized = BTreeMap::<String, Vec<String>>::new();
        for (collection, id) in super::pack_document_digests(&prepared.config)?.into_keys() {
            materialized.entry(collection).or_default().push(id);
        }
        Ok(materialized)
    }

    /// Installs a prepared documents pack and returns its receipt and the
    /// installation record the node now holds for it.
    pub async fn install_documents(
        &self,
        distribution: &Distribution,
        dependencies: &[Distribution],
        prepared: &PreparedDocumentPackInstall,
        edited: DriftPolicy,
        profile_policy: &'static dyn gents_documents::inference_backend::AdvertisedProfilePolicy,
    ) -> Result<(InstallReport, Value)> {
        self.install_documents_with_guard(
            distribution,
            dependencies,
            prepared,
            edited,
            profile_policy,
            None,
        )
        .await
    }

    pub async fn install_documents_with_guard(
        &self,
        distribution: &Distribution,
        dependencies: &[Distribution],
        prepared: &PreparedDocumentPackInstall,
        edited: DriftPolicy,
        profile_policy: &'static dyn gents_documents::inference_backend::AdvertisedProfilePolicy,
        guard: Option<std::sync::Arc<dyn super::DocumentGraphGuard>>,
    ) -> Result<(InstallReport, Value)> {
        let receipt = super::install_prepared_document_pack_with_options(
            &crate::pack::InstallTarget {
                access: self.access,
                owner: self.node_did,
                plugin_home: self.store,
            },
            distribution.archive(),
            &dependencies
                .iter()
                .map(Distribution::archive)
                .collect::<Vec<_>>(),
            prepared,
            super::DocumentPackInstallOptions {
                grant_authority: self.grants_authority,
                installed_via: InstalledVia::SelfConfig,
                policy: crate::pack::DocumentGraphPolicy {
                    drift: edited,
                    profiles: profile_policy,
                },
                guard,
                held: self.runtime,
            },
        )
        .await?;
        let effective = self
            .status(distribution.manifest())
            .await?
            .context("installed document pack is not discoverable")?;
        anyhow::ensure!(
            effective["digest"].as_str() == Some(distribution.digest()),
            "installed document pack digest does not match requested artifact"
        );
        Ok((receipt, effective))
    }

    /// What installing or updating a plugins or assets pack will do, and
    /// what blocks it.
    pub async fn plan_plugins(
        &self,
        operation: &str,
        change: &PackChangeInput,
        distribution: &Distribution,
        node_binding: Option<&ConfigurationNodeBinding>,
    ) -> Result<PluginsPlan> {
        let home = self
            .home()
            .context("plugins and assets packs require a runtime plugin home")?;
        let manifest = distribution.manifest();
        let coordinate = distribution.coordinate();
        let installed = super::read_home_install(home, &coordinate)?;
        anyhow::ensure!(
            operation != "update" || installed.is_some(),
            "pack {coordinate:?} is not installed; use pack preview install"
        );
        anyhow::ensure!(
            change.variables.is_empty(),
            "plugins and assets packs do not consume document variables"
        );
        let inference = self
            .inference(manifest, &change.inference_slots, node_binding)
            .await?;
        let missing_slots = inference
            .slots
            .iter()
            .filter(|slot| !slot.optional && !change.inference_slots.contains_key(&slot.name))
            .map(|slot| slot.name.clone())
            .collect();
        let mut blockers = self.install_blockers(manifest);
        if let Some(previous) = &installed {
            anyhow::ensure!(
                previous.has_documents == manifest.has_documents(),
                "the existing home install of {coordinate} {} documents, while the new version {}",
                if previous.has_documents {
                    "carries"
                } else {
                    "carries no"
                },
                if manifest.has_documents() {
                    "does"
                } else {
                    "does not"
                },
            );
            let previous_plugins: Vec<String> = previous
                .plugins
                .iter()
                .map(|old| format!("{}/{}", manifest.metadata.namespace, old.name))
                .collect();
            let next_plugins: Vec<String> = manifest
                .metadata
                .plugins
                .iter()
                .map(|plugin| format!("{}/{}", manifest.metadata.namespace, plugin.name))
                .collect();
            let dropped: BTreeSet<String> =
                super::dropped_plugin_names(&previous_plugins, &next_plugins)
                    .into_iter()
                    .collect();
            if !dropped.is_empty() {
                if let Err(cause) =
                    super::ensure_plugins_unreferenced(self.access, self.node_did, &dropped).await
                {
                    let selections =
                        super::visible_plugin_selections(self.access, self.node_did, &dropped)
                            .await
                            .ok()
                            .unwrap_or_default();
                    if selections.is_empty() {
                        blockers.push(json!({"reason": format!("{cause:#}")}));
                    } else {
                        for selection in selections {
                            blockers.push(json!({
                                "plugin": selection.plugin,
                                "agent": selection.agent,
                                "tools": selection.tools,
                                "reason": format!(
                                    "dropped plugin {} is still selected by Tools {:?} of agent {}; remove the selection first with pack wire {} --remove",
                                    selection.plugin, selection.tools, selection.agent, coordinate
                                ),
                            }));
                        }
                    }
                }
            }
        }
        blockers.extend(plugin_lifecycle::admission_blockers(
            home,
            distribution.archive(),
        )?);
        Ok(PluginsPlan {
            coordinate,
            installed,
            inference,
            missing_slots,
            blockers,
            authority: self.authority_asked([manifest])?,
        })
    }

    /// The bindings a plugins or assets install applies: every required slot
    /// bound, or refused.
    pub async fn bound_inference(
        &self,
        manifest: &PackManifest,
        requested: &PackInferenceBindings,
        node_binding: Option<&ConfigurationNodeBinding>,
    ) -> Result<PackInferenceBindingPreview> {
        super::preview_pack_inference_bindings_with_node_binding(
            self.access,
            manifest,
            self.node_did,
            requested,
            node_binding,
        )
        .await
        .map_err(super::SlotBindingError::into_anyhow)
    }

    /// Installs a plugins or assets pack into the home and tells the node as
    /// `actor`. Local plugin records are the publication boundary; later
    /// failures do not roll them back.
    pub async fn install_plugins(
        &self,
        distribution: &Distribution,
        bindings: &PackInferenceBindings,
        actor: Option<::identity::Did>,
        node_binding: Option<ConfigurationNodeBinding>,
        profile_policy: &'static dyn gents_documents::inference_backend::AdvertisedProfilePolicy,
    ) -> Result<plugin_lifecycle::InstalledHomePack, InstallError> {
        self.install_plugins_moving_pins(
            distribution,
            bindings,
            actor,
            node_binding,
            profile_policy,
            PublicationGuards::default(),
        )
        .await
    }

    /// [`Self::install_plugins`] under `guards`: the publishing transaction
    /// reads the fence again and decides the plan's pins by Lean
    /// `PackPinMigration.publication`, moving every staged pin with the
    /// publication or publishing nothing.
    pub async fn install_plugins_moving_pins(
        &self,
        distribution: &Distribution,
        bindings: &PackInferenceBindings,
        actor: Option<::identity::Did>,
        node_binding: Option<ConfigurationNodeBinding>,
        profile_policy: &'static dyn gents_documents::inference_backend::AdvertisedProfilePolicy,
        guards: PublicationGuards,
    ) -> Result<plugin_lifecycle::InstalledHomePack, InstallError> {
        let writer = self
            .store
            .context("plugins and assets packs require a runtime plugin home")?;
        let notify_access = self.access.clone();
        let notify_node = self.node_did.to_owned();
        let notify_home = writer.home().to_owned();
        let (record, plugins) = plugin_lifecycle::install_final(
            writer,
            distribution.archive(),
            self.grants_authority,
            crate::pack::plugin_lifecycle::PluginSlotBindings {
                owner: Some(self.node_did),
                bindings,
            },
            crate::pack::plugin_lifecycle::PluginInstallOrigin {
                installed_via: super::installer_provenance(
                    InstalledVia::SelfConfig,
                    self.grants_authority,
                ),
                source: distribution.source.clone(),
                lease_wait: crate::plugin::store::LEASE_WAIT,
                held: self.runtime,
            },
            move |identity, changes| async move {
                super::record_staged_plugin_store_change_as_with_node_binding(
                    &notify_access,
                    &notify_node,
                    Some(actor.ok_or_else(|| {
                        super::PluginStoreChangeError::Rejected(anyhow::anyhow!(
                            "node DID is not ACP-addressable"
                        ))
                    })?),
                    super::PluginStoreLocation {
                        home: &notify_home,
                        coordinate: &identity.coordinate,
                    },
                    Some(&identity),
                    super::PluginStageContext {
                        node_binding: node_binding.as_ref(),
                        changes: Some(&changes),
                        pin_migration: guards.pins.as_ref(),
                        fence: guards.fence.as_deref(),
                        retired: false,
                    },
                    profile_policy,
                )
                .await
            },
        )
        .await?;
        Ok(plugin_lifecycle::InstalledHomePack { record, plugins })
    }

    /// Caller-ACP-scoped pack listing for non-Node-admin callers: enumerates
    /// strictly the caller-readable `PackInstallation` rows from DefraDB ACP
    /// with ZERO unfiltered disk `PackStore::names()` or `list_home_installs()`
    /// reads (`Identity.Tenant.blob_cache` / non-admin catalog isolation).
    pub async fn list_acp_scoped(&self, limit: usize, cursor: Option<&str>) -> Result<PackListing> {
        anyhow::ensure!(
            (1..=100).contains(&limit),
            "--limit must be between 1 and 100"
        );
        let readable = super::readable_pack_installations(self.access, self.node_did).await?;
        let total = readable.len();
        let mut selected = readable
            .into_iter()
            .filter(|entry| cursor.is_none_or(|cursor| entry.coordinate.as_str() > cursor))
            .take(limit + 1)
            .collect::<Vec<_>>();
        let truncated = selected.len() > limit;
        selected.truncate(limit);
        let next_cursor = truncated
            .then(|| selected.last().map(|entry| entry.coordinate.clone()))
            .flatten();
        let items = selected
            .into_iter()
            .map(|entry| {
                json!({
                    "name": entry.coordinate,
                    "version": entry.version,
                    "versions": [entry.version],
                    "available_version": entry.version,
                    "other_stored_versions": [],
                    "has_documents": !entry.plugin_store,
                    "artifact_digest": entry.digest,
                    "installed_digest": entry.digest,
                    "installable": false,
                    "installed": entry.record,
                })
            })
            .collect();
        Ok(PackListing {
            total,
            truncated,
            next_cursor,
            items,
        })
    }

    /// One page of the packs installed on this node or held by its store.
    pub async fn list(&self, limit: usize, cursor: Option<&str>) -> Result<PackListing> {
        anyhow::ensure!(
            (1..=100).contains(&limit),
            "--limit must be between 1 and 100"
        );
        let store = self.home().map(PackStore::new);
        let mut names: BTreeMap<_, _> = match &store {
            Some(store) => store.names()?.into_iter().collect(),
            None => BTreeMap::new(),
        };
        let installed = super::installed_catalog(self.access, self.node_did, self.home()).await?;
        for coordinate in installed.keys() {
            names.entry(coordinate.clone()).or_default();
        }
        let total = names.len();
        let mut selected = names
            .into_iter()
            .filter(|(coordinate, _)| cursor.is_none_or(|cursor| coordinate.as_str() > cursor))
            .take(limit + 1)
            .collect::<Vec<_>>();
        let truncated = selected.len() > limit;
        selected.truncate(limit);
        let next_cursor = truncated
            .then(|| selected.last().map(|(coordinate, _)| coordinate.clone()))
            .flatten();
        let mut items = Vec::with_capacity(selected.len());
        for (coordinate, versions) in selected {
            let current = installed.get(&coordinate);
            let listing = super::store::list_pack_versions(
                &versions,
                current.map(|entry| entry.stored.clone()),
            );
            let preferred = versions.first();
            let display = listing.installed.as_ref().or(preferred);
            let archive = match (&store, display) {
                (Some(store), Some(entry)) => store.open(&entry.digest).map(Some),
                _ => Ok(None),
            };
            let (manifest, error) = match &archive {
                Ok(Some(archive)) => (Some(archive.manifest()), None),
                Ok(None) => (None, None),
                Err(error) => (None, Some(stored_archive_open_error(error))),
            };
            let has_documents = current
                .map(|entry| entry.has_documents)
                .or_else(|| manifest.map(PackManifest::has_documents));
            let installable = manifest.is_some();
            items.push(json!({
                "name": coordinate,
                "version": listing.installed.as_ref().map(|entry| &entry.version),
                "versions": versions.iter().map(|stored| stored.version.as_str()).collect::<Vec<_>>(),
                "available_version": preferred.map(|entry| &entry.version),
                "other_stored_versions": listing.other_stored.iter().map(|entry| json!({"version": entry.version, "digest": entry.digest})).collect::<Vec<_>>(),
                "description": manifest.map(|manifest| &manifest.description),
                "repository": manifest.and_then(|manifest| manifest.metadata.repository.as_ref()),
                "homepage": manifest.and_then(|manifest| manifest.metadata.homepage.as_ref()),
                "has_documents": has_documents,
                "artifact_digest": display.map(|entry| &entry.digest),
                "installed_digest": listing.installed.as_ref().map(|entry| &entry.digest),
                "inference_slots": manifest.map(|manifest| &manifest.metadata.inference_slots),
                "installable": installable,
                "installed": current.map(|entry| &entry.record),
                "error": error,
            }));
        }
        Ok(PackListing {
            total,
            truncated,
            next_cursor,
            items,
        })
    }

    /// One page of the answer of the registry at `registry_url` to `query`.
    pub async fn search(registry_url: &str, query: &str, page: u32) -> Result<Value> {
        registry::RegistryClient::new(registry_url.to_owned())
            .search(query, page)
            .await
    }

    /// Removes an assets or plugins pack under the plugin store lock: its
    /// plugins retire unless a Tools the actor can read still selects one
    /// ([`super::ensure_plugins_unreferenced`]), then the home record, the
    /// plugin records it owns, its asset cache and the plugin bytes and
    /// archive nothing else references are released
    /// ([`super::home_removal::remove_checked`]). The node is told as `actor`
    /// that the plugins retired before their bytes are released: a retirement
    /// it did not record is an error, and the bytes it still lists stay.
    pub async fn remove_home_pack(
        &self,
        coordinate: &str,
        record: HomePackInstall,
        actor: Option<::identity::Did>,
        profile_policy: &'static dyn gents_documents::inference_backend::AdvertisedProfilePolicy,
    ) -> Result<super::home_removal::HomeRemoval, HomePackRemovalError> {
        let writer = self
            .store
            .context("assets and plugins packs live in the node home")?;
        let home = writer.home();
        let guard = writer
            .lock_until(nuclei::time::Instant::now() + crate::plugin::store::LEASE_WAIT)
            .await?;
        let (namespace, _) = registry::split_pack_coordinate(coordinate);
        let plugins: BTreeSet<String> = record
            .plugins
            .iter()
            .map(|plugin| format!("{namespace}/{}", plugin.name))
            .collect();
        if let Err(cause) =
            super::ensure_plugins_unreferenced(self.access, self.node_did, &plugins).await
        {
            drop(guard);
            let selections = super::visible_plugin_selections(self.access, self.node_did, &plugins)
                .await
                .ok();
            return Err(HomePackRemovalError::PluginsNotRetired {
                plugins,
                selections,
                cause,
            });
        }
        let mut removal = super::home_removal::remove_checked_keeping_bytes(
            guard,
            home,
            coordinate,
            record,
            Some(self.access),
        )
        .await?;
        if removal.plugins.is_empty() {
            return Ok(removal);
        }
        // The node drops the plugins from its record before their bytes go:
        // a retirement that is not recorded leaves the bytes the node still
        // lists. The home record is released by then, so a repeated removal
        // finds no pack here; the bytes are content-addressed, and installing
        // the pack again takes them back for its own removal to release.
        super::record_plugin_retirement_as(
            self.access,
            self.node_did,
            actor,
            home,
            coordinate,
            profile_policy,
        )
        .await
        .map_err(anyhow::Error::from)?;
        let bytes_writer = writer.clone();
        let removal = nuclei::task::spawn_blocking(move || {
            super::home_removal::release_removed_plugin_bytes(&bytes_writer, &mut removal)
                .map(|()| removal)
        })
        .join()
        .await
        .map_err(|error| anyhow::anyhow!("plugin byte release task did not finish: {error}"))??;
        Ok(removal)
    }

    /// Removes an installed documents pack's `PackInstallation` record and
    /// everything it lists, then releases what it held in the node home
    /// ([`super::home_removal::release_documents_pack`]). Nothing is
    /// resolved: no store or registry lookup.
    pub async fn remove_documents(
        &self,
        coordinate: &str,
        edited: DriftPolicy,
        profile_policy: &'static dyn gents_documents::inference_backend::AdvertisedProfilePolicy,
    ) -> Result<(RemoveReport, super::home_removal::DocumentsRelease)> {
        let report = super::remove_pack(
            self.access,
            self.node_did,
            coordinate,
            edited,
            profile_policy,
        )
        .await?;
        let released = match self.store {
            Some(writer) => {
                super::home_removal::release_documents_pack(writer, Some(self.access), &report)
                    .await?
            }
            None => Default::default(),
        };
        Ok((report, released))
    }
}

fn stored_archive_open_error(error: &anyhow::Error) -> String {
    format!(
        "the stored archive could not be opened: {error:#}; repair or reinstall it with `pack install ./dir` or a built `.pack` path (build with `pack build` first if the pack has plugin source)"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_removal_names_a_coordinate_and_a_path_is_admitted_before_it_opens() {
        assert_eq!(coordinate_of(" acme/demo ", true).unwrap(), "acme/demo");
        assert_eq!(
            coordinate_of("acme/demo@1.2.0", false).unwrap(),
            "acme/demo"
        );
        let versioned = coordinate_of("acme/demo@1.2.0", true).unwrap_err();
        assert!(format!("{versioned:#}").contains("remove acme/demo"));

        assert_eq!(
            local_path(&PackChangeInput::of("./demo")),
            Some(Path::new("./demo"))
        );
        assert_eq!(local_path(&PackChangeInput::of("acme/demo")), None);
        assert_eq!(local_path(&PackChangeInput::of("sha256:00")), None);
    }

    #[test]
    fn stored_archive_open_error_gives_actionable_next_step() {
        let error = anyhow::anyhow!("pack sha256:00 is not in the store: os error 2");
        let message = stored_archive_open_error(&error);
        assert!(
            message.contains("the stored archive could not be opened")
                && message.contains("pack install ./dir")
                && message.contains(".pack")
                && message.contains("pack build"),
            "{message}"
        );
    }
}
