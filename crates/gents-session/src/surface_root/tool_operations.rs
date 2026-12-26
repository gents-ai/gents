use std::collections::BTreeSet;

use acp::nac::NodePermission;
use gents_documents::{merge_datastore_tool_surfaces, DatastoreToolSurfaceDocument, Tools};

use super::selection::ResolvedToolSelection;

/// A native node operation attributable to one independently removable tool
/// source. Document ACP and native grant authorization remain independent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolNodeOperationSource {
    pub purpose: &'static str,
    pub permission: NodePermission,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ToolNodeOperationPolicy {
    pub schema_management: bool,
    pub query_tools: bool,
    pub write_tools: bool,
    pub session_history: bool,
    pub goal_tools: bool,
    pub goal_create: bool,
    pub self_config: bool,
    pub self_config_categories: BTreeSet<String>,
    pub pack_install: bool,
    pub p2p_mutation: bool,
}

impl ToolNodeOperationPolicy {
    /// Project the native operations required by configured tools after the
    /// stable ceiling is applied.
    /// For self-config and pack this covers selection-replacement DAC removal
    /// and document deletion; other operations need separate mappings.
    /// Transient service availability does not revoke standing native authority.
    pub fn covered_node_operation_sources(&self) -> Vec<ToolNodeOperationSource> {
        let mut sources = Vec::new();
        let mut emit =
            |purpose, permissions: &[NodePermission]| {
                sources.extend(permissions.iter().copied().map(|permission| {
                    ToolNodeOperationSource {
                        purpose,
                        permission,
                    }
                }));
            };
        if self.schema_management {
            emit(
                "schema",
                &[
                    NodePermission::CollectionGet,
                    NodePermission::CollectionPatch,
                    NodePermission::CollectionTruncate,
                    NodePermission::MigrationSet,
                    NodePermission::ViewAdd,
                    NodePermission::LensCreate,
                ],
            );
        }
        if self.query_tools {
            emit("datastore-query", &[NodePermission::CollectionGet]);
        }
        if self.write_tools {
            emit("datastore-write", &[NodePermission::CollectionGet]);
        }
        if self.session_history {
            emit("session-history", &[NodePermission::DocumentRead]);
        }
        if self.goal_tools {
            emit(
                "goal",
                &[NodePermission::DocumentRead, NodePermission::DocumentUpdate],
            );
        }
        if self.goal_create {
            emit(
                "goal-create",
                &[
                    NodePermission::DocumentRead,
                    NodePermission::DocumentUpdate,
                    NodePermission::DacRelationAdd,
                    NodePermission::DocumentDelete,
                ],
            );
        }
        if self.self_config {
            for (purpose, category) in [
                ("self-config:agent", "agent"),
                ("self-config:node", "node"),
                ("self-config:tools", "tools"),
                ("self-config:profile", "profile"),
            ] {
                if self.self_config_categories.contains(category) {
                    emit(purpose, &[NodePermission::DacRelationDelete]);
                }
            }
            for (purpose, category) in [
                ("self-config:node", "node"),
                ("self-config:tools", "tools"),
                ("self-config:profile", "profile"),
                ("self-config:backend", "backend"),
                ("self-config:mcp-service", "mcp_service"),
                ("self-config:automation", "automation"),
            ] {
                if self.self_config_categories.contains(category) {
                    emit(purpose, &[NodePermission::DocumentDelete]);
                }
            }
            if self.pack_install {
                emit(
                    "pack-install",
                    &[
                        NodePermission::DacRelationDelete,
                        NodePermission::DocumentDelete,
                    ],
                );
            }
        }
        if self.p2p_mutation {
            emit(
                gents_protocol::peer_schema::P2P_PAIRING_SOURCE_PURPOSE,
                &[NodePermission::DocumentDelete],
            );
        }
        sources
    }
}

pub fn configured_tool_selection(
    tools: &Tools,
    surfaces: &[DatastoreToolSurfaceDocument],
) -> anyhow::Result<ResolvedToolSelection> {
    let mut selection = ResolvedToolSelection::from_document(tools)?;
    if let Ok(merged) = merge_datastore_tool_surfaces(tools, surfaces) {
        selection.query_tools = merged.query_tools;
        selection.write_tools = merged.write_tools;
        selection.update_tools = merged.update_tools;
    }
    Ok(selection)
}
