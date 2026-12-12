use rapidhash::RapidHashMap;
use std::path::{Path, PathBuf};

use super::context::ToolError;

pub use gents_loop::tool_policy::{CommandExecutionMode, CommandNetworkMode, WorkspaceAuthority};

#[path = "command_args.rs"]
mod command_args;
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[path = "command_credentials.rs"]
mod command_credentials;
#[path = "command_env.rs"]
pub(super) mod command_env;
#[path = "command_host_executable.rs"]
pub(super) mod command_host_executable;
#[path = "command_launch.rs"]
pub(super) mod command_launch;
#[path = "command_options.rs"]
mod command_options;
#[path = "command_output.rs"]
pub(super) mod command_output;
#[path = "command_run.rs"]
pub(super) mod command_run;
#[path = "command_temp.rs"]
mod command_temp;
#[path = "command_validation.rs"]
pub(super) mod command_validation;

use command_host_executable::admit_host_executable;
use command_launch::{artifact_policy_denial, command_guard_error, prepare_command_launch};
use command_validation::{policy_denial, validate_command_policy_with_resolved_executable};

#[cfg(all(test, target_os = "macos"))]
#[path = "command_protection_tests.rs"]
mod command_protection_tests;
use gents_session::workspace::sandbox::workspace_write_sandbox_enforced;

pub(crate) fn apply_workspace_authority(
    policy: &CommandExecutionPolicy,
    authority: WorkspaceAuthority,
) -> CommandExecutionPolicy {
    let mut met = policy.clone();
    met.mode = policy.mode.meet(authority.command_mode());
    if authority.denies_git_metadata_writes() {
        met = met.with_git_worktree_diff();
    }
    if matches!(met.mode, CommandExecutionMode::ReadOnly) && met.read_only_allowlist().is_empty() {
        met = met.with_read_only_allowlist(
            crate::native::default_read_only_command_policy()
                .read_only_allowlist()
                .to_vec(),
        );
    }
    met
}

pub(crate) fn effective_command_policy(
    call: &gents_loop::tool::ToolCallEnvelope,
    policy: &CommandExecutionPolicy,
) -> CommandExecutionPolicy {
    if policy.mode == CommandExecutionMode::ArtifactWrite {
        return policy.clone();
    }
    let mut effective = policy.clone();
    effective.mode = effective
        .mode
        .effective_for_run(crate::runtime_context::host(call).unrestricted_run);
    match crate::runtime_context::tool_runtime_context(call)
        .and_then(|scope| scope.workspace_authority)
    {
        Some(authority) => apply_workspace_authority(&effective, authority),
        None => effective,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CommandExecutionPolicy {
    pub mode: CommandExecutionMode,
    pub allowed_argv_prefixes: Vec<Vec<String>>,
    pub forbidden_argv_prefixes: Vec<Vec<String>>,
    pub network_mode: CommandNetworkMode,
    read_only_allowlist: Vec<String>,
    deny_all_argv: bool,
    deny_git_metadata_writes: bool,
}

impl CommandExecutionPolicy {
    pub fn read_only(allowlist: Vec<String>) -> Self {
        Self {
            mode: CommandExecutionMode::ReadOnly,
            allowed_argv_prefixes: Vec::new(),
            forbidden_argv_prefixes: Vec::new(),
            network_mode: CommandNetworkMode::Inherit,
            read_only_allowlist: allowlist,
            deny_all_argv: false,
            deny_git_metadata_writes: false,
        }
    }

    pub fn write_capable() -> Self {
        Self {
            mode: if workspace_write_sandbox_enforced() {
                CommandExecutionMode::WorkspaceWrite
            } else {
                CommandExecutionMode::Unrestricted
            },
            allowed_argv_prefixes: Vec::new(),
            forbidden_argv_prefixes: Vec::new(),
            network_mode: CommandNetworkMode::Inherit,
            read_only_allowlist: Vec::new(),
            deny_all_argv: false,
            deny_git_metadata_writes: false,
        }
    }

    pub fn with_mode(mut self, mode: CommandExecutionMode) -> Self {
        self.mode = mode;
        self
    }

    pub fn with_allowed_argv_prefixes(mut self, prefixes: Vec<Vec<String>>) -> Self {
        self.allowed_argv_prefixes = prefixes;
        self
    }

    pub fn with_forbidden_argv_prefixes(mut self, prefixes: Vec<Vec<String>>) -> Self {
        self.forbidden_argv_prefixes = prefixes;
        self
    }

    pub fn read_only_allowlist(&self) -> &[String] {
        &self.read_only_allowlist
    }

    pub fn with_read_only_allowlist(mut self, allowlist: Vec<String>) -> Self {
        self.read_only_allowlist = allowlist;
        self
    }

    pub fn with_deny_all_argv(mut self, deny_all_argv: bool) -> Self {
        self.deny_all_argv = deny_all_argv;
        self
    }

    pub fn deny_all_argv(&self) -> bool {
        self.deny_all_argv
    }

    pub fn with_network_mode(mut self, network_mode: CommandNetworkMode) -> Self {
        self.network_mode = network_mode;
        self
    }

    pub fn with_deny_git_metadata_writes(mut self, deny: bool) -> Self {
        self.deny_git_metadata_writes = deny;
        self
    }

    pub fn with_git_worktree_diff(self) -> Self {
        self.with_deny_git_metadata_writes(true)
    }

    pub fn deny_git_metadata_writes(&self) -> bool {
        self.deny_git_metadata_writes
    }

    pub fn network_enforcement_disclosure(&self) -> &'static str {
        if self.effective_network_mode() == CommandNetworkMode::Loopback {
            return "loopback only: requires a workspace or artifact sandbox with localhost isolation";
        }
        if self.effective_network_mode() != CommandNetworkMode::Disabled {
            return "network is not disabled by this agent policy";
        }
        match self.mode {
            CommandExecutionMode::Unrestricted => {
                "fail_closed: unrestricted commands are denied because disabled network cannot be enforced"
            }
            CommandExecutionMode::WorkspaceWrite | CommandExecutionMode::ArtifactWrite => {
                "required_at_execution: command sandbox must enforce disabled network or the command is denied"
            }
            CommandExecutionMode::ReadOnly => {
                "validated_at_execution: known network commands are denied, and the read-only sandbox refuses every connection where the host provides one"
            }
        }
    }

    pub fn effective_network_mode(&self) -> CommandNetworkMode {
        self.network_mode.for_execution(self.mode)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandConstraints {
    pub allowed_argv_prefixes: Vec<Vec<String>>,
    pub forbidden_argv_prefixes: Vec<Vec<String>>,
    pub network_mode: CommandNetworkMode,
    pub execution_mode: CommandExecutionMode,
    pub sandbox: CommandExecutionMode,
    pub deny_all_argv: bool,
    pub deny_git_metadata_writes: bool,
}

impl CommandConstraints {
    pub fn to_spawn_policy(&self) -> CommandExecutionPolicy {
        CommandExecutionPolicy {
            mode: self.sandbox,
            allowed_argv_prefixes: self.allowed_argv_prefixes.clone(),
            forbidden_argv_prefixes: self.forbidden_argv_prefixes.clone(),
            network_mode: self.network_mode,
            read_only_allowlist: Vec::new(),
            deny_all_argv: self.deny_all_argv,
            deny_git_metadata_writes: self.deny_git_metadata_writes,
        }
    }
}

pub fn default_lsp_network_mode() -> CommandNetworkMode {
    if workspace_write_sandbox_enforced() {
        CommandNetworkMode::Disabled
    } else {
        CommandNetworkMode::Inherit
    }
}

pub fn lsp_server_sandbox(execution_mode: CommandExecutionMode) -> Option<CommandExecutionMode> {
    match execution_mode {
        CommandExecutionMode::ReadOnly => None,
        mode => Some(mode),
    }
}

pub(crate) struct PreparedManagedCommand {
    pub(crate) program: PathBuf,
    pub(crate) args: Vec<String>,
    pub(crate) environment: RapidHashMap<String, String>,
    pub(crate) sandbox: &'static str,
    pub(crate) linux_sandbox: Option<gents_session::workspace::sandbox::LinuxSandboxConfig>,
    pub(crate) operator_guard_home: Option<PathBuf>,
    pub(crate) credential_snapshot: Option<Vec<PathBuf>>,
}

impl std::fmt::Debug for PreparedManagedCommand {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PreparedManagedCommand")
            .field("program", &self.program)
            .field("sandbox", &self.sandbox)
            .field("operator_guard_home", &self.operator_guard_home)
            .finish_non_exhaustive()
    }
}

pub(crate) async fn prepare_managed_command(
    call: &gents_loop::tool::ToolCallEnvelope,
    root: &Path,
    command: &str,
    args: &[String],
    constraints: &CommandConstraints,
) -> std::result::Result<PreparedManagedCommand, ToolError> {
    let admitted = admit_host_executable(command, root)
        .map_err(|reason| policy_denial(&constraints.to_spawn_policy(), reason))?;
    let spawn_policy = constraints.to_spawn_policy();
    if spawn_policy.mode == CommandExecutionMode::ArtifactWrite
        && constraints.execution_mode != CommandExecutionMode::ArtifactWrite
    {
        return Err(artifact_policy_denial(
            "artifact sandbox cannot elevate the effective execution mode",
        ));
    }
    validate_command_policy_with_resolved_executable(
        command,
        args,
        &admitted.to_string_lossy(),
        &spawn_policy,
    )?;
    let launch =
        prepare_command_launch(call, root, &admitted.to_string_lossy(), args, &spawn_policy)
            .await?;
    launch.revalidate(call).await.map_err(command_guard_error)?;
    Ok(PreparedManagedCommand {
        program: PathBuf::from(launch.program),
        args: launch.args,
        environment: launch.environment,
        sandbox: launch.sandbox,
        linux_sandbox: launch.linux_sandbox,
        operator_guard_home: launch
            .protection
            .as_ref()
            .map(|guard| guard.home().to_owned()),
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        credential_snapshot: launch
            .credentials
            .as_ref()
            .map(command_credentials::CredentialProtection::snapshot),
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        credential_snapshot: None,
    })
}

pub(crate) async fn current_managed_command_credential_snapshot(
    call: &gents_loop::tool::ToolCallEnvelope,
    protects_credentials: bool,
) -> std::result::Result<Option<Vec<PathBuf>>, String> {
    if !protects_credentials {
        return Ok(None);
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        command_credentials::capture(call)
            .await
            .map(|protection| Some(protection.snapshot()))
            .map_err(|error| format!("{error:#}"))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = call;
        Ok(None)
    }
}

#[cfg(test)]
#[path = "command_read_only_tests.rs"]
mod command_read_only_tests;

#[cfg(test)]
#[path = "command_network_disclosure_tests.rs"]
mod network_enforcement_disclosure_tests;

#[cfg(test)]
mod unrestricted_run_conformance {
    use super::*;

    #[test]
    fn effective_mode_for_run_matches_lean() {
        gents_lean_vocab::families::command_policy_effective_mode_for_run::replay::<
            CommandExecutionMode,
        >(|case| {
            let call = crate::runtime_context::ToolHostContext {
                unrestricted_run: case.unrestricted_run,
                ..Default::default()
            }
            .call();
            let policy = CommandExecutionPolicy::write_capable().with_mode(case.mode);
            let effective = effective_command_policy(&call, &policy);
            assert_eq!(
                effective.mode,
                case.mode.effective_for_run(case.unrestricted_run)
            );
            effective.mode
        });
    }

    #[nuclei::test]
    async fn unrestricted_run_disables_workspace_write_sandbox_at_launch() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let policy =
            CommandExecutionPolicy::write_capable().with_mode(CommandExecutionMode::WorkspaceWrite);
        let yolo_call = crate::runtime_context::ToolHostContext {
            unrestricted_run: true,
            ..Default::default()
        }
        .call();
        let effective = effective_command_policy(&yolo_call, &policy);
        assert_eq!(effective.mode, CommandExecutionMode::Unrestricted);
        let launch = prepare_command_launch(&yolo_call, &root, "/bin/sh", &[], &effective)
            .await
            .expect("unsandboxed launch succeeds");
        assert_eq!(launch.sandbox, "unsandboxed_unrestricted");
        assert!(launch.linux_sandbox.is_none());

        let normal_call = crate::runtime_context::ToolHostContext::default().call();
        let normal_effective = effective_command_policy(&normal_call, &policy);
        assert_eq!(normal_effective.mode, CommandExecutionMode::WorkspaceWrite);
        if workspace_write_sandbox_enforced() {
            let launch =
                prepare_command_launch(&normal_call, &root, "/bin/sh", &[], &normal_effective)
                    .await
                    .expect("sandboxed launch succeeds");
            assert_ne!(launch.sandbox, "unsandboxed_unrestricted");
        }
    }

    #[test]
    fn unrestricted_run_respects_workspace_authority_sandbox() {
        let base = crate::runtime_context::ToolHostContext {
            unrestricted_run: true,
            ..Default::default()
        }
        .call();
        let entry = || gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry {
            identity: None,
            deadline_at: None,
            cancellation_token: nuclei::sync::CancellationToken::new(),
            workspace_cwd: None,
            live_output: None,
            session_id: None,
            correlation: None,
            source_fields: Default::default(),
            background: false,
        };
        let policy =
            CommandExecutionPolicy::write_capable().with_mode(CommandExecutionMode::WorkspaceWrite);
        for (authority, expected_mode) in [
            (
                WorkspaceAuthority::ReadWrite,
                CommandExecutionMode::WorkspaceWrite,
            ),
            (WorkspaceAuthority::ReadOnly, CommandExecutionMode::ReadOnly),
            (
                WorkspaceAuthority::Integrate,
                CommandExecutionMode::ReadOnly,
            ),
        ] {
            let call = crate::runtime_context::entered_with_workspace_overlay(
                &base,
                crate::runtime_context::ToolWorkspaceScope {
                    workspace_authority: Some(authority),
                    ..Default::default()
                },
                entry(),
            );
            let effective = effective_command_policy(&call, &policy);
            assert_eq!(
                effective.mode, expected_mode,
                "unrestricted_run must not lift {authority:?} past {expected_mode:?}"
            );
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[nuclei::test]
    async fn sandbox_denied_paths_block_reads_and_hard_links_in_workspace_write_and_unrestricted() {
        use crate::native::shared::run_command;
        use crate::native::CommandRequest;
        use std::time::Duration;

        if !gents_session::workspace::sandbox::workspace_write_sandbox_enforced() {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let workspace = root.join("workspace");
        let definitions = root.join("definitions");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&definitions).unwrap();
        let allowed = workspace.join("allowed.txt");
        let secret = definitions.join("case.json");
        std::fs::write(&allowed, "visible").unwrap();
        std::fs::write(&secret, "answer-key").unwrap();

        let call = crate::runtime_context::ToolHostContext {
            sandbox_denied_paths: vec![definitions.clone()],
            ..Default::default()
        }
        .call();
        let context = super::super::context::ToolContext::new(workspace.clone(), false).unwrap();

        for mode in [
            CommandExecutionMode::WorkspaceWrite,
            CommandExecutionMode::Unrestricted,
        ] {
            let policy = CommandExecutionPolicy::write_capable().with_mode(mode);
            let denied = run_command(
                &call,
                &context,
                "bash",
                CommandRequest {
                    command_name: "/bin/cat",
                    args: &[secret.to_str().unwrap().into()],
                    cwd: None,
                    timeout: Duration::from_secs(5),
                    raw_json: true,
                    max_output_chars: 4096,
                },
                &policy,
            )
            .await
            .unwrap_err();
            let denied: serde_json::Value = serde_json::from_str(&denied.to_string()).unwrap();
            assert_eq!(denied["ok"], false, "mode={mode:?} {denied}");
            assert_eq!(denied["stdout"], "", "mode={mode:?} {denied}");

            let hard_link_target = workspace.join(format!("leak-{mode:?}.json"));
            let link_attempt = run_command(
                &call,
                &context,
                "bash",
                CommandRequest {
                    command_name: "/bin/ln",
                    args: &[
                        secret.to_str().unwrap().into(),
                        hard_link_target.to_str().unwrap().into(),
                    ],
                    cwd: None,
                    timeout: Duration::from_secs(5),
                    raw_json: true,
                    max_output_chars: 4096,
                },
                &policy,
            )
            .await;
            assert!(
                link_attempt.is_err() && !hard_link_target.exists(),
                "mode={mode:?} hard link unexpectedly escaped denied path: {link_attempt:?}"
            );

            let ok = run_command(
                &call,
                &context,
                "bash",
                CommandRequest {
                    command_name: "/bin/cat",
                    args: &[allowed.to_str().unwrap().into()],
                    cwd: None,
                    timeout: Duration::from_secs(5),
                    raw_json: true,
                    max_output_chars: 4096,
                },
                &policy,
            )
            .await
            .unwrap();
            let ok: serde_json::Value = serde_json::from_str(&ok).unwrap();
            assert_eq!(ok["ok"], true, "mode={mode:?} {ok}");
            assert_eq!(ok["stdout"], "visible", "mode={mode:?} {ok}");
        }
    }
}
