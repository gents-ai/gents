use gents_documents::strip_tenant_metadata;
use gents_store::local::ProjectedOperationSource;
use serde_json::Value;
use std::collections::BTreeSet;

use acp::nac::NodePermission;
use gents_documents::{merge_datastore_tool_surfaces, DatastoreToolSurfaceDocument, Tools};

use super::selection::ResolvedToolSelection;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ToolNodeOperationPolicy {
    pub schema_management: bool,
    pub query_tools: bool,
    pub write_tools: bool,
    pub delete_tools: bool,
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
    pub fn covered_node_operation_sources(&self) -> Vec<ProjectedOperationSource> {
        let mut sources = Vec::new();
        let mut emit = |purpose, permissions: &[NodePermission]| {
            sources.extend(permissions.iter().copied().map(|permission| {
                ProjectedOperationSource {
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
        if self.delete_tools {
            emit(
                "datastore-delete",
                &[
                    NodePermission::CollectionGet,
                    NodePermission::DocumentDelete,
                ],
            );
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
        selection.delete_tools = merged.delete_tools;
    }
    Ok(selection)
}

pub fn selected_surfaces(node: &str, tools: &Value) -> Option<Vec<String>> {
    let mut ids =
        gents_documents::references_of(gents_store::collection::Collection::Tools, tools, node)
            .ok()?
            .into_iter()
            .filter(|reference| {
                reference.collection == gents_store::collection::Collection::DatastoreToolSurface
            })
            .map(|reference| reference.id)
            .filter(|id| !id.is_empty())
            .collect::<Vec<_>>();
    ids.sort();
    ids.dedup();
    Some(ids)
}

pub fn decode_selection(
    tools: &Value,
    surfaces: &[Value],
) -> anyhow::Result<(Tools, Vec<DatastoreToolSurfaceDocument>)> {
    let tools = serde_json::from_value::<Tools>(strip_tenant_metadata(tools))?;
    let surfaces = surfaces
        .iter()
        .filter_map(|surface| {
            serde_json::from_value::<DatastoreToolSurfaceDocument>(strip_tenant_metadata(surface))
                .ok()
        })
        .collect::<Vec<_>>();

    Ok((tools, surfaces))
}

pub fn configured_sources(
    tools: &Value,
    surfaces: &[Value],
) -> anyhow::Result<Vec<ProjectedOperationSource>> {
    let (tools, surfaces) = decode_selection(tools, surfaces)?;
    let selection = configured_tool_selection(&tools, &surfaces)?;
    gents_documents::AgentToolConfig::from_document(&tools)?;
    Ok(ToolNodeOperationPolicy::from_selection(&selection).covered_node_operation_sources())
}

impl ToolNodeOperationPolicy {
    pub fn from_selection(s: &ResolvedToolSelection) -> Self {
        let self_config_categories = if s.enable_self_config {
            match &s.self_config_categories {
                None => gents_documents::patch::DEFAULT_SELF_CONFIG_CATEGORIES
                    .iter()
                    .map(|c| c.to_string())
                    .collect(),
                Some(categories) => categories.iter().map(|c| c.trim().to_owned()).collect(),
            }
        } else {
            BTreeSet::new()
        };
        Self {
            schema_management: s.enable_schema_tool,
            query_tools: !s.query_tools.is_empty(),
            write_tools: !s.write_tools.is_empty()
                || !s.update_tools.is_empty()
                || !s.application_write_collections.is_empty(),
            delete_tools: !s.delete_tools.is_empty(),
            session_history: s.enable_session_history_tool,
            goal_tools: s.enable_goal_tools,
            goal_create: s.enable_goal_tools && s.enable_goal_creation,
            self_config: !self_config_categories.is_empty(),
            self_config_categories,
            pack_install: s.enable_pack_install,
            p2p_mutation: s.enable_p2p_tool && s.enable_p2p_mutations,
        }
    }
}
