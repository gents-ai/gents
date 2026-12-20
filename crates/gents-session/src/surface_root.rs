use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use gents_documents::{BashMode, FileToolMode};

pub mod presets;
pub mod root_admission;
pub mod root_publication;
pub mod root_selection;
pub mod selection;
pub mod tenant_ceiling;
pub mod timeouts;
pub mod tool_operations;

pub use root_admission::{
    admit_authored_root, agent_tool_root_reader, agents_tool_root_readers, canonicalize_tools_root,
    ensure_root_published_for_node, load_workspace_root_policy_in_txn,
    project_workspace_root_policy, published_root_docs_covering_in_txn, reader_grant_step,
    reader_grant_step_for, refuse_too_broad_root, tool_root_reader, tool_root_refusal,
    tool_surface_reason, tools_root_reader_in_txn, RootAccessVisibility, RootDenialKind,
    RootExecutionGuard, RootPublishing, TooBroadRoot, ToolRootReader, ToolRootRefusal,
    WorkspaceRootDocument, WorkspaceRootPolicy,
};
#[cfg(feature = "embedded-node")]
pub use root_admission::{
    ensure_configured_root_published, load_workspace_root_policy, node_command_root,
};
pub use root_publication::{
    change_workspace_root_reader, delete_workspace_root,
    ensure_workspace_root_if_absent_with_readers, grant_workspace_root_reader,
    list_workspace_roots, list_workspace_roots_with_readers, publish_workspace_root,
    remove_workspace_root, revoke_workspace_root_reader, set_workspace_root,
    set_workspace_root_with_readers, show_workspace_root, show_workspace_root_with_readers,
    WorkspaceRootWriteError,
};
pub use root_selection::select_agent_workspace_root;
pub use selection::{
    resolve_goal_capabilities, BackgroundToolConfig, CustomToolFactory, ResolvedToolSelection,
};
pub use tenant_ceiling::{
    clamp_selection_to_tenant_ceiling, clamp_tools_to_tenant_ceiling,
    validate_tools_against_tenant_ceiling, ALLOWED_TENANT_SELF_CONFIG_CATEGORIES,
    NODE_ONLY_SELF_CONFIG_CATEGORIES,
};
pub use timeouts::{BackgroundTimeoutPolicy, BackgroundTimeouts, BoundedTimeout, ToolTimeouts};
pub use tool_operations::{
    configured_node_operation_sources, configured_tool_selection, ToolNodeOperationPolicy,
    ToolNodeOperationSource,
};

#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize)]
pub struct SelfConfigProcessCeiling {
    pub file_mode: FileToolMode,
    pub bash_mode: BashMode,
    pub root: Option<PathBuf>,
}

pub fn resolve_effective_tool_root(
    agent_name: &str,
    selection_root: Option<&Path>,
    ceiling_root: Option<&Path>,
) -> Result<Option<PathBuf>> {
    match (selection_root, ceiling_root) {
        (Some(selection_root), Some(ceiling_root)) => {
            let decision = crate::workspace::root_resolution::resolve_admitted_tool_root(
                selection_root,
                [ceiling_root],
            )
            .with_context(|| {
                format!(
                    "resolving agent {agent_name} file tool root {}",
                    selection_root.display()
                )
            })?;
            match decision {
                crate::workspace::root_resolution::RootAdmission::Admitted(root) => Ok(Some(root)),
                denied @ crate::workspace::root_resolution::RootAdmission::Denied { .. } => {
                    // The operator root moves independently of the authored
                    // grant: a grant that still contains the narrowed operator
                    // root clamps to it, only a disjoint grant is refused.
                    let operator_narrowed =
                        crate::workspace::root_resolution::resolve_admitted_tool_root(
                            ceiling_root,
                            [selection_root],
                        )
                        .ok()
                        .and_then(|decision| decision.admitted());
                    match operator_narrowed {
                        Some(_) => {
                            tracing::warn!(
                                agent_did = %agent_name,
                                selection_root = %selection_root.display(),
                                operator_root = %ceiling_root.display(),
                                "clamping file tool root to the narrowed operator tool root"
                            );
                            crate::workspace::root_resolution::resolve_configured_tool_root(
                                ceiling_root,
                            )
                            .map(Some)
                        }
                        None => Err(anyhow!(
                            "agent {agent_name} file tool root {} escapes operator tool root {}: {}",
                            selection_root.display(),
                            ceiling_root.display(),
                            denied.denial_reason().expect("denied outcome has a reason")
                        )),
                    }
                }
            }
        }
        (Some(selection_root), None) => {
            crate::workspace::root_resolution::resolve_configured_tool_root(selection_root)
                .with_context(|| {
                    format!(
                        "resolving agent {agent_name} file tool root {}",
                        selection_root.display()
                    )
                })
                .map(Some)
        }
        (None, Some(ceiling_root)) => {
            crate::workspace::root_resolution::resolve_configured_tool_root(ceiling_root).map(Some)
        }
        (None, None) => Ok(None),
    }
}
