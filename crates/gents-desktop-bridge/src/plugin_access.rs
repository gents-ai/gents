use gents_documents::plugin_allowed as allowed;
use gents_protocol::operations::pack::BindAccess;
use gents_session::plugin_approval as approval;
use serde::Serialize;

use gents_store::client_error::BridgeError;
use gents_store::client_error::BridgeErrorCode;

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct AllowedFoldersView {
    pub dirs: Vec<allowed::AllowedDir>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct PluginApprovalsView {
    pub requests: Vec<PluginApprovalView>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct PluginApprovalView {
    pub id: String,
    pub prompt: String,
    pub subject: ApprovalSubjectView,
    pub answers: Vec<approval::Answer>,
    pub session_id: Option<String>,
    #[cfg_attr(feature = "typegen", ts(type = "number"))]
    pub expires_at_ms: u64,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ApprovalSubjectView {
    Filesystem {
        path: std::path::PathBuf,
        folder: std::path::PathBuf,
        #[serde(rename = "isDir")]
        is_dir: bool,
        access: BindAccess,
    },
    Command {
        argv: Vec<String>,
        cwd: std::path::PathBuf,
        root: std::path::PathBuf,
        #[serde(rename = "executionMode")]
        execution_mode: gents_loop::tool_policy::CommandExecutionMode,
        #[serde(rename = "networkMode")]
        network_mode: gents_loop::tool_policy::CommandNetworkMode,
    },
}

impl From<&approval::Request> for PluginApprovalView {
    fn from(request: &approval::Request) -> Self {
        let subject = if let Some(file) = request.filesystem() {
            ApprovalSubjectView::Filesystem {
                path: file.path.to_owned(),
                folder: file.folder.to_owned(),
                is_dir: file.is_dir,
                access: file.access,
            }
        } else {
            let command = request
                .command()
                .expect("a non-filesystem approval has a command");
            ApprovalSubjectView::Command {
                argv: command.argv.to_vec(),
                cwd: command.cwd.to_owned(),
                root: command.root.to_owned(),
                execution_mode: command.policy.mode,
                network_mode: command.policy.effective_network_mode(),
            }
        };
        Self {
            id: request.id.clone(),
            prompt: request.prompt(),
            subject,
            answers: request.answers(),
            session_id: request.session_id.clone(),
            expires_at_ms: request.expires_at_ms,
        }
    }
}

pub(crate) fn answer(value: &str) -> Result<approval::Answer, BridgeError> {
    match value {
        "once" => Ok(approval::Answer::Once),
        "invocation" => Ok(approval::Answer::AlwaysInvocation),
        "file" => Ok(approval::Answer::AlwaysPath),
        "always" => Ok(approval::Answer::AlwaysFolder),
        "deny" => Ok(approval::Answer::Deny),
        other => Err(BridgeError::new(
            BridgeErrorCode::InvalidArgument,
            format!("{other:?} is not an answer; use once, invocation, file, always or deny"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use approval::workspace::{Binding, BindingAction, Scope, WorkspaceKey};
    use gents_loop::tool_policy::{CommandExecutionMode as Mode, CommandNetworkMode as Network};

    use super::*;

    #[test]
    fn command_question_reports_execution_network_without_changing_approval_policy() {
        let project = tempfile::tempdir().unwrap();
        let workspace =
            WorkspaceKey::canonical("node", "requester", "agent", project.path()).unwrap();
        for mode in [
            Mode::WorkspaceWrite,
            Mode::ArtifactWrite,
            Mode::ReadOnly,
            Mode::Unrestricted,
        ] {
            for network in [Network::Inherit, Network::Enabled, Network::Disabled] {
                let policy = gents_session::command_policy::CommandExecutionPolicy::write_capable()
                    .with_mode(mode)
                    .with_network_mode(network);
                let request = approval::Request::for_binding(
                    Binding {
                        scope: Scope {
                            workspace: workspace.clone(),
                            revision: 1,
                        },
                        action: BindingAction::Command {
                            argv: vec!["echo".to_owned(), "approved".to_owned()],
                            cwd: workspace.path.clone(),
                            root: workspace.path.clone(),
                            writable_root: None,
                            policy: policy.clone(),
                        },
                    },
                    None,
                );
                let ApprovalSubjectView::Command {
                    execution_mode,
                    network_mode,
                    ..
                } = PluginApprovalView::from(&request).subject
                else {
                    panic!("expected a command approval");
                };
                assert_eq!(execution_mode, mode);
                assert_eq!(network_mode, policy.effective_network_mode());
                assert_eq!(request.command().unwrap().policy.network_mode, network);
            }
        }
    }
}
