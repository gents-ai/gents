use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

mod agent_bindings;
pub use agent_bindings::{
    load_pack_install_config_with_provisioner, rewrite_references as bind_agent_references,
    AgentProvisioner,
};
pub mod approvals;
pub mod archive;
pub use agent_bindings::{
    agent_binding_variable, agent_did_variable, agent_slot_reference, decode_pack_authoring_config,
    is_agent_binding_variable, load_pack_authoring_config, load_pack_install_config,
    AuthoredPackConfig, BoundPackConfig, PackAgentBindings, AGENT_SLOT_REFERENCE_PREFIX,
};
pub mod authoring;
pub mod collection_ownership;
pub mod collection_policy;
pub mod command_authority;
pub mod core_packs;
pub mod home_install;
pub mod home_removal;
mod inference;
pub mod install_flow;
pub mod install_review;
mod installation;
pub mod installation_roots;
pub mod interpolate;
pub mod job_admission;
mod loader;
pub mod local;
mod manifest_validation;
pub use manifest_validation::is_valid_pack_link;
pub mod materialize;
pub mod node_packs;
mod plugin;
pub mod plugin_lifecycle;
mod plugin_validation;
pub mod plugin_wire;
mod plugin_wiring;
mod provenance;
#[cfg(test)]
mod publication_contract_tests;
pub mod registry;
pub mod resolve;
pub mod resolved_pack;
pub mod rooted_paths;
pub mod store;
pub mod wire_preview;
pub mod wire_subject;
pub mod wiring;
pub use gents_documents::{is_valid_ux_data_tool_name, UxDataSurface, MAX_UX_DATA_SURFACE_ID_LEN};
pub use home_install::{
    forget_home_install, installer_provenance, list_home_installs, list_home_installs_with_skips,
    list_readable_home_installs, read_home_install, read_home_install_record, record_after_install,
    write_home_install, HomePackInstall, InstalledVia, SkippedHomeInstall,
};
pub mod install_identity;
pub use inference::{
    bind_pack_install_config, inference_profile_options, inspect_pack_inference_bindings,
    install_pack_documents, install_pack_documents_with_expectations,
    install_pack_documents_with_plugins, preview_pack_inference_bindings,
    PackInferenceBindingPreview, ShippedPlugins, SlotBindingError,
};
pub(crate) use inference::{
    inspect_pack_inference_bindings_with_node_binding,
    preview_pack_inference_bindings_with_node_binding,
};
pub use install_identity::{decide_install_identity, InstallationIdentity, PackResources};
pub use installation::data::PackDataGrant;
pub use installation::declared_collections;
#[cfg(any(test, feature = "test-fixtures"))]
pub use installation::record_plugin_store_change_as_with_node_binding;
pub use installation::{
    apply_hosted_document_graph, apply_pack_graph_schemas_for_prepared,
    assemble_document_graph_report, decide_plugin_retirement, decide_plugin_update_retirement,
    declared_readers, document_pack_schema_paths, dropped_plugin_names, edited_installed_documents,
    ensure_plugins_unreferenced, hosted_document_graph, hosted_documents_release_allowed,
    install_prepared_document_graph, install_prepared_document_graph_with_finality,
    install_prepared_document_pack_with_options, installed_catalog, installed_pack_documents,
    installed_pack_record, installed_packs, installer_tool_root, listed_root_agents,
    observe_home_node, pack_root_record, plugin_data_unique_keys, plugin_pin_conflicts,
    prepare_document_pack_archive, prepare_document_pack_archive_with_runtime,
    prepare_document_pack_install, prepare_hosted_document_pack_archive, read_installed_pack,
    readable_pack_installations, record_plugin_retirement_as, record_plugin_store_change,
    record_plugin_store_change_as, record_staged_plugin_store_change, recorded_sources,
    referenced_pack_digests, remove_pack, tools_taking_installer_root, visible_plugin_selections,
    will_keep_live_document_in_txn, DependencyVariableOverrides, DocumentGraphGuard,
    DocumentGraphPolicy, DocumentPackInstallOptions, DriftPolicy, EditedDocumentRefusal,
    HostedDocumentGraph, HostedPackPreparation, HostedRefusal, InstallReport, InstallTarget,
    InstalledCatalogEntry, InstalledPackPlugin, InstallerRootAgent, PackAgentRoot, PackChangeError,
    PackChangeSurface, PackGraphInputs, PackIdentity, PackRemovalError, PackRootRecord,
    PackSourceHistory, PluginPinConflict, PluginReferenceUnresolved, PluginRetirementDecision,
    PluginRetirementObservation, PluginSelection, PluginStoreChangeError, PluginStoreLocation,
    PreparedDependency, PreparedDocumentPackInstall, ReadablePackInstallation, RemoveReport,
    Retained,
};
pub use installation::{
    dangling_pin_tools, move_pin, pin_handoff, plan_archive_pins, plan_archive_pins_for_home,
    plan_pins, prepare_archive_for_home, publication, publish_pin, FoundPin, Pin,
    PinMigrationError, PinObservation, PinOutcome, PinPlan, PinRefusal, PinsToMove, Publication,
    PublicationFence,
};
pub(crate) use installation::{
    prepare_document_pack_archive_with_provisioner,
    record_staged_plugin_store_change_as_with_node_binding, sdl_paths, PluginStageContext,
};
pub use installation::{
    stage_hosted_pack, HostedHomePublication, HostedPackApproval, HostedPackStage,
    HostedPackStageError, HostedRejection,
};
pub(crate) use installation::{InstalledPack, PackSource};
#[cfg(feature = "schema-gen")]
pub use loader::live_prebaked_schemas;
pub use loader::{
    authored_document_schema, authored_node_export_config_schema, authored_pack_config_schema,
    decode_node_export_config, decode_pack_config, document_id, load_pack_config,
    pack_manifest_schema, pin_callback_plugins, pin_pack_plugins, DependencyVariableResolver,
};
pub use manifest_validation::{is_valid_pack_version, validate_manifest, validate_pack_manifest};
pub(crate) use plugin::BindAccess;
pub use plugin::{
    admit_actor_declaration, is_valid_actor_protocol, tool_instructions, ActorAdmissionInput,
    HostImport, PackPlugin, PluginActorDeclaration, PluginDirBinding, PluginLimits, PluginService,
    MAX_TOOL_INSTRUCTIONS_BYTES, MIN_ACTOR_TICK_MS, PLUGIN_ARTIFACT_PREFIX,
    SUPPORTED_PLUGIN_LANGUAGES,
};
pub use plugin_wiring::{
    consent_tool_calls, dynamic_enabled, operator_enable_dynamic, unwire_plugin, wire_plugin,
    DynamicEnableReceipt, NoJobBlock, PolicyWarning, PolicyWarningCode, RemedySurface, WireReport,
};
pub use provenance::pack_document_digests;
pub(crate) use provenance::{
    pack_artifact_document_digest, pack_origin_from_tags, pack_origin_tag,
};

mod asset_path;
pub use asset_path::{is_canonical_asset_file_name, CANONICAL_ASSET_FILE_NAMES};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
pub struct PackMetadata {
    #[serde(default = "default_namespace")]
    pub namespace: String,
    pub authors: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    #[serde(
        default,
        deserialize_with = "gents_documents::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "schema-gen", schemars(transform = gents_documents::accepts_null))]
    pub tags: Vec<String>,
    pub assets: Vec<String>,
    #[serde(
        default,
        deserialize_with = "gents_documents::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "schema-gen", schemars(transform = gents_documents::accepts_null))]
    pub dependencies: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inference_slots: Vec<PackInferenceSlot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugins: Vec<PackPlugin>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PackInferenceSlot {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub agents: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
}

pub type PackInferenceBindings = BTreeMap<String, String>;

pub const INFERENCE_SLOT_REFERENCE_PREFIX: &str = "gents:inference-slot:";

pub fn inference_slot_reference(name: &str) -> String {
    format!("{INFERENCE_SLOT_REFERENCE_PREFIX}{name}")
}

fn default_namespace() -> String {
    gents_documents::pack_spec::DEFAULT_NAMESPACE.to_owned()
}

#[derive(Clone, Debug, Serialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PackManifest {
    pub manifest_version: u32,
    pub name: String,
    pub version: String,
    pub description: String,
    #[serde(flatten)]
    pub metadata: PackMetadata,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<String>,
    #[serde(
        default,
        deserialize_with = "gents_documents::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "schema-gen", schemars(transform = gents_documents::accepts_null))]
    pub schemas: Vec<String>,
    #[serde(
        default,
        deserialize_with = "gents_documents::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "schema-gen", schemars(transform = gents_documents::accepts_null))]
    pub policies: Vec<String>,
    /// The Gents release the pack was built for, `MAJOR.MINOR.PATCH` or
    /// `MAJOR.MINOR.PATCH-rcN` (Lean `Pack.CorePacks.builtFor`): absent counts
    /// as `core_packs::Release::BASELINE`. `gents config pack build` stamps the
    /// building CLI's release when the source does not declare one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gents_version: Option<String>,
}

/// Flat wire representation without `#[serde(flatten)]` so `deny_unknown_fields`
/// reliably refuses removed or unknown fields (`kind`, `ux`, `external_dependencies`).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PackManifestWire {
    manifest_version: u32,
    name: String,
    version: String,
    description: String,
    #[serde(default = "default_namespace")]
    namespace: String,
    authors: Vec<String>,
    #[serde(default)]
    repository: Option<String>,
    #[serde(default)]
    homepage: Option<String>,
    #[serde(
        default,
        deserialize_with = "gents_documents::deserialize_default_on_null"
    )]
    tags: Vec<String>,
    assets: Vec<String>,
    #[serde(
        default,
        deserialize_with = "gents_documents::deserialize_default_on_null"
    )]
    dependencies: Vec<String>,
    #[serde(default)]
    inference_slots: Vec<PackInferenceSlot>,
    #[serde(default)]
    plugins: Vec<PackPlugin>,
    #[serde(default)]
    config: Option<String>,
    #[serde(
        default,
        deserialize_with = "gents_documents::deserialize_default_on_null"
    )]
    schemas: Vec<String>,
    #[serde(
        default,
        deserialize_with = "gents_documents::deserialize_default_on_null"
    )]
    policies: Vec<String>,
    #[serde(default)]
    gents_version: Option<String>,
}

impl<'de> Deserialize<'de> for PackManifest {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let wire = PackManifestWire::deserialize(deserializer)?;
        Ok(Self {
            manifest_version: wire.manifest_version,
            name: wire.name,
            version: wire.version,
            description: wire.description,
            metadata: PackMetadata {
                namespace: wire.namespace,
                authors: wire.authors,
                repository: wire.repository,
                homepage: wire.homepage,
                tags: wire.tags,
                assets: wire.assets,
                dependencies: wire.dependencies,
                inference_slots: wire.inference_slots,
                plugins: wire.plugins,
            },
            config: wire.config,
            schemas: wire.schemas,
            policies: wire.policies,
            gents_version: wire.gents_version,
        })
    }
}

impl PackManifest {
    pub fn from_slice(bytes: &[u8]) -> Result<Self> {
        Ok(serde_json::from_slice(bytes)?)
    }

    /// Whether this pack installs node-side documents (`config` is declared).
    pub fn has_documents(&self) -> bool {
        self.config.is_some()
    }

    /// Whether this pack installs WASM plugins (`plugins[]` is non-empty).
    pub fn has_plugins(&self) -> bool {
        !self.metadata.plugins.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackInstallOptions {
    pub node_did: String,
}

pub fn is_distributable_asset_path(path: &str) -> bool {
    asset_path::is_distributable_asset(path) && asset_path::has_canonical_asset_spelling(path)
}

pub(crate) fn open_pack_asset(
    root: &gents_fs_runner::beneath::RootDir,
    path: &str,
) -> Result<std::fs::File> {
    asset_path::open_pack_asset(root, path)
}

pub fn declared_paths(manifest: &PackManifest) -> Vec<String> {
    let mut paths = manifest.metadata.assets.clone();
    paths.push("manifest.json".to_owned());
    paths.sort();
    paths.dedup();
    paths
}

pub fn digest_declared_assets<'a>(
    manifest: &PackManifest,
    asset: impl Fn(&str) -> Result<&'a [u8]>,
) -> Result<String> {
    let mut digest = PackDigester::default();
    for path in declared_paths(manifest) {
        let bytes =
            asset(&path).with_context(|| format!("pack references missing asset {path:?}"))?;
        digest.begin_entry(&path, bytes.len() as u64);
        digest.update(bytes);
    }
    Ok(digest.finish())
}

#[derive(Default)]
pub struct PackDigester(sha2::Sha256);

impl PackDigester {
    pub fn begin_entry(&mut self, path: &str, len: u64) {
        use sha2::Digest;
        self.0.update((path.len() as u64).to_be_bytes());
        self.0.update(path.as_bytes());
        self.0.update(len.to_be_bytes());
    }

    pub fn update(&mut self, bytes: &[u8]) {
        sha2::Digest::update(&mut self.0, bytes);
    }

    pub fn finish(self) -> String {
        format!(
            "sha256:{}",
            gents_protocol::digest::lower_hex(sha2::Digest::finalize(self.0))
        )
    }
}

#[cfg(test)]
mod tests;
