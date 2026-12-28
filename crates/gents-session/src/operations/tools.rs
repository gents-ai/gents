//! Tools operations as every front end calls them (Lean
//! `SelfConfig.ToolsSave`). The actor is whoever `access` signs for: a person
//! here, since an Agent saves through its config tool.

use crate::agent_operations::tools_operation::{finish, save_tools, ToolsActor};
use crate::agent_operations::OperatorGrants;
use gents_protocol::operations::document::OperationActor;
use gents_protocol::operations::tools::{ToolsOperationError, ToolsSaveInput};
use gents_store::config_client::ConfigAccess;

pub use crate::agent_operations::tools_operation::{
    document_patch, InstalledPlugins, ToolsReceipt,
};

async fn run(
    access: &ConfigAccess,
    owner: &str,
    input: &ToolsSaveInput,
    installed: Option<InstalledPlugins<'_>>,
    commit: bool,
) -> Result<ToolsReceipt, ToolsOperationError> {
    let holds_catalog = crate::agent_operations::holds_agent_catalog(access, owner)
        .await
        .map_err(|error| {
            gents_protocol::operations::document::DocumentOperationError::Passthrough(
                gents_protocol::error_chain::PassedThrough::new(error),
            )
        })?;
    let actor = ToolsActor {
        actor: OperationActor::User,
        agent_held: OperatorGrants::default(),
        holds_catalog,
        installed,
    };
    save_tools(access, owner, input, &actor, commit)
        .await
        .map_err(finish)
}

/// Saves one Tools document of `owner` as the person `access` signs for.
pub async fn save(
    access: &ConfigAccess,
    owner: &str,
    input: &ToolsSaveInput,
    installed: Option<InstalledPlugins<'_>>,
) -> Result<ToolsReceipt, ToolsOperationError> {
    run(access, owner, input, installed, true).await
}

pub async fn preview_save(
    access: &ConfigAccess,
    owner: &str,
    input: &ToolsSaveInput,
    installed: Option<InstalledPlugins<'_>>,
) -> Result<ToolsReceipt, ToolsOperationError> {
    run(access, owner, input, installed, false).await
}
