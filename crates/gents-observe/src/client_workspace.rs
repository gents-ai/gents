use anyhow::Result;
use gents_protocol::operations::workspace_root::{
    AgentWorkspaceRoot, AgentWorkspaceRootError, WorkspaceRootError, WorkspaceRootVerb,
};
use gents_protocol::operations::NextCall;
use gents_store::config_client::ConfigAccess;

pub async fn select_agent_workspace_root(
    access: &ConfigAccess,
    node_did: &str,
    agent_did: &str,
    root_path: &str,
) -> Result<AgentWorkspaceRoot> {
    gents_session::surface_root::root_selection::select_agent_workspace_root(
        access, node_did, agent_did, root_path,
    )
    .await
    .map_err(selection_failure)
}

pub fn selection_failure(error: AgentWorkspaceRootError) -> anyhow::Error {
    match error {
        AgentWorkspaceRootError::Publication(error) => refusal(error),
        error @ AgentWorkspaceRootError::Retarget { .. } => {
            let message = gents_protocol::error_chain::ErrorChain(&error).to_string();
            let mut classified =
                gents_store::client_error::BridgeError::classify_transport_error(error.into());
            classified.message = message;
            classified.into()
        }
        error => error.into(),
    }
}

/// A refused publication as the message the UI shows: what happened, then
/// the next step in desktop terms for the call the operation names.
fn refusal(error: WorkspaceRootError) -> anyhow::Error {
    let next = match error.recovery(WorkspaceRootVerb::Publish) {
        NextCall::List { resource: "agent" } => "Choose an enabled agent of this node.",
        NextCall::List { .. } => "Choose a folder that no other node has published.",
        NextCall::Inspect { .. } => {
            "Ask the node's owner or an administrator to choose the folder."
        }
        NextCall::VerbHelp { .. }
        | NextCall::ResourceHelp { .. }
        | NextCall::Preview { .. }
        | NextCall::Verb { .. } => "Choose the folder by its full path.",
    };
    let message = format!(
        "{}. {next}",
        gents_protocol::error_chain::ErrorChain(&error)
            .to_string()
            .trim_end_matches('.')
    );
    anyhow::Error::new(error).context(message)
}
