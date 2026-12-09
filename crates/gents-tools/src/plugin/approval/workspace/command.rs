use std::path::{Path, PathBuf};

use anyhow::Result;

use super::{context, BindingAction};
use crate::native::{CommandExecutionMode, CommandExecutionPolicy};

/// `context` is the approval context of the request the command serves.
pub(crate) fn guard_home(context: Option<&super::Context>) -> Result<Option<PathBuf>> {
    let Some(home) = context::current_home(context) else {
        return Ok(None);
    };
    Ok(context::settings(context, &home)?.map(|_| home))
}

pub fn writable_root(
    context: Option<&super::Context>,
    root: &Path,
    policy: &CommandExecutionPolicy,
) -> Result<PathBuf> {
    if policy.mode != CommandExecutionMode::WorkspaceWrite {
        return Ok(root.to_owned());
    }
    let Some(home) = context::current_home(context) else {
        return Ok(root.to_owned());
    };
    let Some(settings) = context::settings(context, &home)? else {
        return Ok(root.to_owned());
    };
    if settings.selection.mode != super::Mode::FullAccess
        && settings.workspace.path.starts_with(root)
    {
        Ok(settings.workspace.path)
    } else {
        Ok(root.to_owned())
    }
}

/// Command admission must enforce the configured ceiling before consent is
/// requested. A working directory alone does not constrain command effects;
/// admitted read-only commands are routine, while broader effects need consent.
/// Workspace consent is an optional restriction on native tool authority, not
/// its source. Headless/configured invocations without a selected workspace keep
/// their configured ceiling; bounded command isolation is enforced independently
/// by the shared launch owner. A supplied but unavailable approval home is an
/// error at request setup, never evidence of an unconfigured workspace.
pub async fn authorize_command(
    call: &gents_loop::tool::ToolCallEnvelope,
    argv: &[String],
    cwd: &Path,
    root: &Path,
    writable_root: Option<&Path>,
    policy: &CommandExecutionPolicy,
) -> Result<()> {
    let approval = crate::runtime_context::host(call).approval;
    let Some(home) = context::current_home(approval.as_ref()) else {
        return Ok(());
    };
    let Some(decision) = super::binding_route(
        approval.as_ref(),
        &home,
        || {
            Ok(BindingAction::Command {
                argv: argv.to_vec(),
                cwd: cwd.to_owned(),
                root: root.to_owned(),
                writable_root: writable_root.map(Path::to_owned),
                policy: policy.clone(),
            })
        },
        policy.mode == CommandExecutionMode::ReadOnly,
        || Ok(serde_json::Value::Null),
    )?
    else {
        return Ok(());
    };
    super::authorize_binding(
        call,
        &home,
        decision,
        "The command was not approved for this workspace.",
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::approval::workspace::{self, Mode, WorkspaceKey};

    #[nuclei::test]
    async fn a_configured_default_still_gates_a_chat_that_never_chose() {
        let folder = tempfile::tempdir().unwrap();
        let home = folder.path().join("runtime");
        std::fs::create_dir(&home).unwrap();
        let project = folder.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let project = project.canonicalize().unwrap();
        let key = WorkspaceKey::canonical("node", "requester", "agent", &project).unwrap();
        workspace::save_mode(&home, &key, 0, Mode::Ask, None).unwrap();
        let attempt = |session: Option<&'static str>| {
            let home = home.clone();
            let project = project.clone();
            async move {
                let context = workspace::for_request(
                    Some(&home),
                    "node",
                    Some("requester"),
                    "agent",
                    Some(&project),
                    session,
                )
                .unwrap();
                let call = crate::runtime_context::ToolHostContext {
                    approval: context.clone(),
                    ..Default::default()
                }
                .call();
                async move {
                    let policy = CommandExecutionPolicy::write_capable();
                    let argv = vec!["printf".to_owned(), "gated".to_owned()];
                    authorize_command(&call, &argv, &project, &project, None, &policy).await
                }
                .await
            }
        };
        let refused = |error: anyhow::Error| {
            assert!(
                error
                    .to_string()
                    .contains("not approved for this workspace"),
                "{error}"
            );
        };
        refused(attempt(Some("a-new-chat")).await.unwrap_err());
        refused(attempt(None).await.unwrap_err());
        workspace::save_mode(
            &home,
            &key.with_session(Some("other-chat")).unwrap(),
            0,
            Mode::FullAccess,
            None,
        )
        .unwrap();
        refused(attempt(Some("a-new-chat")).await.unwrap_err());
        attempt(Some("other-chat")).await.unwrap();
    }

    #[nuclei::test]
    async fn generated_workspace_command_roots_preserve_the_tool_ceiling() {
        for case in gents_lean_vocab::families::workspace_command_root_selection::cases::<
            CommandExecutionMode,
        >() {
            let folder = tempfile::tempdir().unwrap();
            let home = folder.path().join("runtime");
            std::fs::create_dir(&home).unwrap();
            let root = folder.path().join("tool-root");
            std::fs::create_dir(&root).unwrap();
            let root = root.canonicalize().unwrap();
            let project = if case.input.within {
                root.join("project")
            } else {
                folder.path().join("project")
            };
            std::fs::create_dir(&project).unwrap();
            let project = project.canonicalize().unwrap();
            let key = WorkspaceKey::canonical("node", "requester", "agent", &project).unwrap();
            if case.input.configured {
                let mode = if case.input.full_access {
                    Mode::FullAccess
                } else {
                    Mode::Ask
                };
                workspace::save_mode(&home, &key, 0, mode, None).unwrap();
            }
            let scope = workspace::for_request(
                Some(&home),
                "node",
                Some("requester"),
                "agent",
                Some(&project),
                None,
            )
            .unwrap();
            let policy = CommandExecutionPolicy::write_capable().with_mode(case.input.mode);
            let selected = writable_root(scope.as_ref(), &root, &policy).unwrap();
            assert!(
                selected.starts_with(&root),
                "selected workspace {} escapes the tool root {}",
                selected.display(),
                root.display()
            );
            case.check(selected == project);
        }
    }
}
