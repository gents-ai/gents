pub mod backend_protection;
#[cfg(test)]
mod backend_protection_tests;
pub mod crdt_extension;
#[cfg(test)]
mod crdt_extension_tests;
pub mod document_acp;
pub mod file_lock;
pub mod home;
pub mod pack_kv;
pub mod plugin_delete_source;
pub mod postponed_device_group;
mod projection_policy;
pub mod runtime_document_projection;
pub mod scratch;
pub mod storage_backend;
pub mod store_compat;
pub mod store_key;
pub mod store_migration;
pub mod tool_permission_projection;
pub(crate) mod tool_projection_index;
pub mod unserved;

pub use projection_policy::{
    ProjectedOperationSource, ProjectedPlugin, ProjectedPluginRef, ToolSourcePolicy,
};

/// Build the single native document projector for a held local peer identity.
/// The caller supplies the host's tool policy; transport publication remains
/// scoped to the native Node administrator of this store.
/// The document projector of a home whose built-in policies have `ids`.
pub fn document_projector(
    node: std::sync::Arc<dyn crate::identity::NodeIdentity>,
    policy: std::sync::Arc<dyn ToolSourcePolicy>,
    ids: &'static gents_protocol::schemas::HomePolicyIds,
) -> std::result::Result<std::sync::Arc<dyn db::DocumentMutationProjector>, identity::Error> {
    Ok(std::sync::Arc::new(
        runtime_document_projection::RuntimeDocumentProjector::new(node, policy, ids)?,
    ))
}

pub(crate) fn document_projector_with_installed_plugins(
    node: std::sync::Arc<dyn crate::identity::NodeIdentity>,
    policy: std::sync::Arc<dyn ToolSourcePolicy>,
    plugins: Vec<ProjectedPlugin>,
    transport: Option<crate::config_client::transport_replica::TransportGate>,
    ids: &'static gents_protocol::schemas::HomePolicyIds,
) -> std::result::Result<std::sync::Arc<dyn db::DocumentMutationProjector>, identity::Error> {
    Ok(std::sync::Arc::new(
        runtime_document_projection::RuntimeDocumentProjector::new(node, policy, ids)?
            .with_startup_plugins(plugins)
            .with_transport_gate(transport),
    ))
}
