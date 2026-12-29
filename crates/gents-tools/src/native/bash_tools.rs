use std::time::Duration;

use anyhow::Result;
use gents_loop::tool::Tool;
use gents_loop::tool::ToolDefinition;

use super::args::{BashArgs, ReadOnlyBashArgs};
use super::shared::{
    resolve_command_timeout_in_scope, run_command, validate_command_policy, CommandExecutionMode,
    CommandExecutionPolicy, CommandRequest, ToolContext, ToolError,
};
use super::BACKGROUND_COMMAND_TIMEOUT_SECS;

fn validate_read_only_bash_input(
    command: &str,
    args: &[String],
    policy: &CommandExecutionPolicy,
) -> Result<(), ToolError> {
    validate_command_policy(command, args, policy).map_err(|error| {
        if command.chars().any(char::is_whitespace)
            && matches!(
                &error,
                ToolError::PolicyDenial(denial)
                    if matches!(&denial.reason, super::denial::DenialReason::ReadOnlyCommandNotAllowlisted { .. })
            )
        {
            ToolError::reported_failure(
                gents_loop::tool_call_lifecycle::FailureClass::ArgumentInvalid,
                r#"Invalid bash command argument: this tool accepts one allowed executable name or path in `command`, with separate arguments in `args`; it does not interpret shell command strings. For example, use {"command":"ls","args":["."]}. The supplied literal executable was rejected; do not repeat the same unchanged call."#.to_owned(),
            )
        } else {
            error
        }
    })
}

pub(crate) fn resolve_default_unrestricted_shell() -> &'static str {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::metadata("/bin/bash")
            .is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0))
        {
            return "/bin/bash";
        }
    }
    "/bin/sh"
}

fn shell_flags_for(shell: &str) -> &'static [&'static str] {
    if std::path::Path::new(shell)
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        == Some("bash")
    {
        &["--noprofile", "--norc", "-c"]
    } else {
        &["-c"]
    }
}

fn unrestricted_argv<'a>(
    default_shell: &'static str,
    args: &'a BashArgs,
) -> (&'a str, Vec<String>) {
    if args.args.is_empty() {
        let mut shell_args: Vec<String> = shell_flags_for(default_shell)
            .iter()
            .map(|flag| (*flag).to_owned())
            .collect();
        shell_args.push(args.command.clone());
        (default_shell, shell_args)
    } else {
        (args.command.as_str(), args.args.clone())
    }
}

fn timeout_secs_schema(
    default_timeout: Duration,
    max_timeout: Duration,
    background_lifetime: Duration,
) -> serde_json::Value {
    let max_secs = max_timeout.as_secs().max(default_timeout.as_secs());
    serde_json::json!({
        "type": "integer",
        "default": default_timeout.as_secs(),
        "minimum": 1,
        "maximum": max_secs,
        "description": format!(
            "Timeout secs (default {}s, max {}s; background: configured {}s lifetime).",
            default_timeout.as_secs(),
            max_secs,
            background_lifetime.as_secs(),
        )
    })
}

#[derive(Clone)]
pub(super) struct ReadOnlyBashTool {
    context: ToolContext,
    default_timeout: Duration,
    max_timeout: Duration,
    max_output_chars: usize,
    background_lifetime: Duration,
    policy: CommandExecutionPolicy,
}

impl ReadOnlyBashTool {
    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn new(context: ToolContext, default_timeout: Duration, allowlist: Vec<String>) -> Self {
        Self {
            context,
            default_timeout,
            max_timeout: default_timeout,
            max_output_chars: crate::native::DEFAULT_MAX_COMMAND_CHARS,
            background_lifetime: Duration::from_secs(BACKGROUND_COMMAND_TIMEOUT_SECS),
            policy: CommandExecutionPolicy::read_only(allowlist),
        }
    }

    pub(super) fn with_policy(
        context: ToolContext,
        default_timeout: Duration,
        max_timeout: Duration,
        max_output_chars: usize,
        policy: CommandExecutionPolicy,
    ) -> Self {
        Self {
            context,
            default_timeout,
            max_timeout: max_timeout.max(default_timeout),
            max_output_chars,
            background_lifetime: Duration::from_secs(BACKGROUND_COMMAND_TIMEOUT_SECS),
            policy,
        }
    }

    pub(super) fn with_background_lifetime(mut self, lifetime: Duration) -> Self {
        self.background_lifetime = lifetime;
        self
    }
}

#[derive(Clone)]
pub(super) struct UnrestrictedBashTool {
    context: ToolContext,
    default_timeout: Duration,
    max_timeout: Duration,
    max_output_chars: usize,
    background_lifetime: Duration,
    policy: CommandExecutionPolicy,
    default_shell: &'static str,
}

impl UnrestrictedBashTool {
    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn new(context: ToolContext, default_timeout: Duration) -> Self {
        Self {
            context,
            default_timeout,
            max_timeout: default_timeout,
            max_output_chars: crate::native::DEFAULT_MAX_COMMAND_CHARS,
            background_lifetime: Duration::from_secs(BACKGROUND_COMMAND_TIMEOUT_SECS),
            policy: CommandExecutionPolicy::write_capable(),
            default_shell: resolve_default_unrestricted_shell(),
        }
    }

    pub(super) fn with_policy(
        context: ToolContext,
        default_timeout: Duration,
        max_timeout: Duration,
        max_output_chars: usize,
        policy: CommandExecutionPolicy,
    ) -> Self {
        Self {
            context,
            default_timeout,
            max_timeout: max_timeout.max(default_timeout),
            max_output_chars,
            background_lifetime: Duration::from_secs(BACKGROUND_COMMAND_TIMEOUT_SECS),
            policy,
            default_shell: resolve_default_unrestricted_shell(),
        }
    }

    pub(super) fn with_background_lifetime(mut self, lifetime: Duration) -> Self {
        self.background_lifetime = lifetime;
        self
    }
}

impl Tool for ReadOnlyBashTool {
    const NAME: &'static str = gents_protocol::tool_names::BASH_TOOL_NAME;
    const EMITS_COMMAND_ENVELOPE: bool = true;

    type Error = ToolError;
    type Args = ReadOnlyBashArgs;
    type Output = String;

    async fn definition(&self, _prompt: String) -> ToolDefinition {
        let description = match gents_session::workspace::sandbox::host_sandbox_backend() {
            gents_session::workspace::sandbox::SandboxBackend::MacosSeatbelt
            | gents_session::workspace::sandbox::SandboxBackend::LinuxLandlock => {
                "Run one read-only command under workspace/root (sandbox blocks writes, saved credentials, and network except curl/tailscale)."
            }
            gents_session::workspace::sandbox::SandboxBackend::None => {
                "Run one read-only command under workspace/root (command allowlist only; no kernel sandbox on this host)."
            }
        };
        ToolDefinition {
            name: Self::NAME.to_string(),
            description: description.to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": format!("One executable (not shell string), e.g. {{\"command\":\"ls\",\"args\":[\".\"]}}. Allowed: {}.", self.policy.read_only_allowlist().join(", "))
                    },
                    "args": {
                        "type": "array",
                        "items": { "type": "string" },
                        "default": [],
                        "description": "Exec args (exclude executable)."
                    },
                    "cwd": {
                        "type": "string",
                        "default": "."
                    },
                    "timeout_secs": timeout_secs_schema(
                        self.default_timeout,
                        self.max_timeout,
                        self.background_lifetime,
                    ),
                    "raw_json": {
                        "type": "boolean",
                        "default": false,
                        "description": "JSON."
                    }
                },
                "required": ["command"]
            }),
        }
    }

    fn admit(
        &self,
        args: &Self::Args,
        call: &gents_loop::tool::ToolCallEnvelope,
    ) -> Result<(), Self::Error> {
        let policy = crate::native::effective_command_policy(call, &self.policy);
        validate_read_only_bash_input(&args.command, &args.args, &policy)
    }

    async fn call(
        &self,
        args: Self::Args,
        call: &gents_loop::tool::ToolCallEnvelope,
    ) -> Result<Self::Output, Self::Error> {
        let context = self.context.for_call(call);
        Tool::admit(self, &args, call)?;
        let policy = crate::native::effective_command_policy(call, &self.policy);
        run_command(
            call,
            &context,
            Self::NAME,
            CommandRequest {
                command_name: &args.command,
                args: &args.args,
                cwd: args.cwd.as_deref(),
                timeout: resolve_command_timeout_in_scope(
                    call,
                    args.timeout_secs,
                    self.default_timeout,
                    self.max_timeout,
                ),
                raw_json: args.raw_json,
                max_output_chars: self.max_output_chars,
            },
            &policy,
        )
        .await
    }

    fn into_dyn_error(error: Self::Error) -> gents_loop::tool::ToolError {
        error.into_dispatch_error()
    }
}

impl Tool for UnrestrictedBashTool {
    const NAME: &'static str = gents_protocol::tool_names::BASH_TOOL_NAME;
    const EMITS_COMMAND_ENVELOPE: bool = true;

    type Error = ToolError;
    type Args = BashArgs;
    type Output = String;

    async fn definition(&self, prompt: String) -> ToolDefinition {
        self.definition_for(prompt, &gents_loop::tool::ToolCallEnvelope::default())
            .await
    }

    async fn definition_for(
        &self,
        _prompt: String,
        call: &gents_loop::tool::ToolCallEnvelope,
    ) -> ToolDefinition {
        let policy = crate::native::effective_command_policy(call, &self.policy);
        let backend = gents_session::workspace::sandbox::host_sandbox_backend();
        let policy_description = match (policy.mode, backend) {
            (
                CommandExecutionMode::ReadOnly,
                gents_session::workspace::sandbox::SandboxBackend::MacosSeatbelt
                | gents_session::workspace::sandbox::SandboxBackend::LinuxLandlock,
            ) => "read-only policy (sandbox blocks writes/credentials)",
            (
                CommandExecutionMode::ReadOnly,
                gents_session::workspace::sandbox::SandboxBackend::None,
            ) => "read-only policy (command allowlist only; no kernel sandbox on this host)",
            (CommandExecutionMode::ArtifactWrite, _) => {
                "artifact_write policy (source read-only; CARGO_TARGET_DIR/TMPDIR in private artifact dir)"
            }
            (
                CommandExecutionMode::WorkspaceWrite,
                gents_session::workspace::sandbox::SandboxBackend::MacosSeatbelt,
            ) => {
                "workspace_write policy (sandbox confines writes to root; ps and kill cannot see or signal processes this command did not start)"
            }
            (
                CommandExecutionMode::WorkspaceWrite,
                gents_session::workspace::sandbox::SandboxBackend::LinuxLandlock,
            ) => "workspace_write policy (sandbox confines writes to root)",
            (
                CommandExecutionMode::WorkspaceWrite,
                gents_session::workspace::sandbox::SandboxBackend::None,
            ) => "workspace_write policy (requires a host kernel sandbox; commands are denied on this host)",
            (CommandExecutionMode::Unrestricted, _) => "unrestricted policy (no sandbox)",
        };
        let network_description = match policy.effective_network_mode() {
            super::shared::CommandNetworkMode::Disabled => "network access is disabled",
            super::shared::CommandNetworkMode::Loopback => match (policy.mode, backend) {
                (CommandExecutionMode::WorkspaceWrite | CommandExecutionMode::ArtifactWrite, gents_session::workspace::sandbox::SandboxBackend::LinuxLandlock) => "localhost connections only within this command's private network. A separate bash call cannot reach its servers",
                (CommandExecutionMode::WorkspaceWrite | CommandExecutionMode::ArtifactWrite, gents_session::workspace::sandbox::SandboxBackend::MacosSeatbelt) => "localhost connections only, including host services",
                _ => "commands denied. Loopback needs workspace_write or artifact_write and a supported sandbox",
            },
            super::shared::CommandNetworkMode::Enabled => "network enabled",
            super::shared::CommandNetworkMode::Inherit => "network follows host",
        };
        let credential_description = if matches!(
            policy.mode,
            CommandExecutionMode::WorkspaceWrite | CommandExecutionMode::ArtifactWrite
        ) {
            "; saved credentials are protected"
        } else {
            ""
        };
        ToolDefinition {
            name: Self::NAME.to_string(),
            description: format!(
                "Run a command under workspace/root. Policy: {policy_description}; {network_description}{credential_description}."
            ),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "Executable, or shell string if args is empty."
                    },
                    "args": {
                        "type": "array",
                        "items": { "type": "string" },
                        "default": [],
                        "description": "Exec args; empty runs /bin/bash --noprofile --norc -c (or /bin/sh -c)."
                    },
                    "cwd": {
                        "type": "string",
                        "default": "."
                    },
                    "timeout_secs": timeout_secs_schema(
                        self.default_timeout,
                        self.max_timeout,
                        self.background_lifetime,
                    ),
                    "raw_json": {
                        "type": "boolean",
                        "default": false,
                        "description": "JSON."
                    }
                },
                "required": ["command"]
            }),
        }
    }

    fn admit(
        &self,
        args: &Self::Args,
        call: &gents_loop::tool::ToolCallEnvelope,
    ) -> Result<(), Self::Error> {
        let (command, command_args) = unrestricted_argv(self.default_shell, args);
        let policy = crate::native::effective_command_policy(call, &self.policy);
        validate_command_policy(command, &command_args, &policy)
    }

    async fn call(
        &self,
        args: Self::Args,
        call: &gents_loop::tool::ToolCallEnvelope,
    ) -> Result<Self::Output, Self::Error> {
        let context = self.context.for_call(call);
        Tool::admit(self, &args, call)?;
        let (command, command_args) = unrestricted_argv(self.default_shell, &args);
        let policy = crate::native::effective_command_policy(call, &self.policy);
        run_command(
            call,
            &context,
            Self::NAME,
            CommandRequest {
                command_name: command,
                args: &command_args,
                cwd: args.cwd.as_deref(),
                timeout: resolve_command_timeout_in_scope(
                    call,
                    args.timeout_secs,
                    self.default_timeout,
                    self.max_timeout,
                ),
                raw_json: args.raw_json,
                max_output_chars: self.max_output_chars,
            },
            &policy,
        )
        .await
    }

    fn into_dyn_error(error: Self::Error) -> gents_loop::tool::ToolError {
        error.into_dispatch_error()
    }
}

#[cfg(test)]
mod input_tests {
    use super::*;

    #[nuclei::test]
    async fn read_only_bash_malformed_command_reports_corrective_invalid_argument() {
        let root = tempfile::tempdir().unwrap();
        let tool = ReadOnlyBashTool::new(
            ToolContext::new(root.path().to_path_buf(), false).unwrap(),
            Duration::from_secs(10),
            vec!["ls".into()],
        );
        let error = Tool::call(
            &tool,
            ReadOnlyBashArgs {
                command: "ls crates".into(),
                args: Vec::new(),
                cwd: None,
                timeout_secs: None,
                raw_json: false,
            },
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap_err()
        .into_dispatch_error();
        match error {
            gents_loop::tool::ToolError::ReportedFailure { class, text } => {
                assert_eq!(
                    class,
                    gents_loop::tool_call_lifecycle::FailureClass::ArgumentInvalid
                );
                assert!(text.contains(r#"{"command":"ls","args":["."]}"#));
                assert!(text.contains("does not interpret shell command strings"));
            }
            other => panic!("expected typed invalid input, got {other:?}"),
        }
        let definition = Tool::definition(&tool, String::new()).await;
        assert!(
            definition.parameters["properties"]["command"]["description"]
                .as_str()
                .unwrap()
                .contains(r#"{"command":"ls","args":["."]}"#)
        );
    }

    #[test]
    fn read_only_bash_guidance_preserves_literal_and_denied_authority() {
        let mut policy = CommandExecutionPolicy::read_only(vec!["ls".into()]);
        assert!(validate_read_only_bash_input("ls", &["crates".into()], &policy).is_ok());
        assert!(matches!(
            validate_read_only_bash_input("rm", &[], &policy),
            Err(ToolError::PolicyDenial(_))
        ));
        policy.allowed_argv_prefixes = vec![vec!["literal executable".into()]];
        assert!(validate_command_policy("literal executable", &[], &policy).is_ok());
        assert!(validate_read_only_bash_input("literal executable", &[], &policy).is_ok());
        policy.forbidden_argv_prefixes = vec![vec!["literal executable".into()]];
        assert!(matches!(
            validate_read_only_bash_input("literal executable", &[], &policy),
            Err(ToolError::PolicyDenial(_))
        ));
    }

    #[nuclei::test]
    async fn unrestricted_bash_accepts_string_args_when_command_omitted_or_empty() {
        let root = tempfile::tempdir().unwrap();
        let tool = UnrestrictedBashTool::new(
            ToolContext::new(root.path().to_path_buf(), false).unwrap(),
            Duration::from_secs(10),
        );
        let envelope = gents_loop::tool::ToolCallEnvelope::default();

        let omitted_cmd: BashArgs =
            serde_json::from_value(serde_json::json!({"args": "echo hi"})).unwrap();
        let output = Tool::call(&tool, omitted_cmd, &envelope).await.unwrap();
        assert!(output.contains("hi"), "{output}");

        let empty_cmd: BashArgs =
            serde_json::from_value(serde_json::json!({"command": "", "args": "echo hi"})).unwrap();
        let output = Tool::call(&tool, empty_cmd, &envelope).await.unwrap();
        assert!(output.contains("hi"), "{output}");

        let empty_list_err =
            serde_json::from_value::<BashArgs>(serde_json::json!({"args": []})).unwrap_err();
        assert!(
            empty_list_err
                .to_string()
                .contains("`command` must be non-empty"),
            "{empty_list_err}"
        );

        let standard: BashArgs =
            serde_json::from_value(serde_json::json!({"command": "echo", "args": ["hello"]}))
                .unwrap();
        let output = Tool::call(&tool, standard, &envelope).await.unwrap();
        assert!(output.contains("hello"), "{output}");

        assert!(
            serde_json::from_value::<ReadOnlyBashArgs>(serde_json::json!({"args": "echo hi"}))
                .is_err()
        );
    }

    #[test]
    fn unrestricted_argv_uses_clean_non_login_flags() {
        let args = BashArgs {
            command: "echo ok".into(),
            args: Vec::new(),
            cwd: None,
            timeout_secs: None,
            raw_json: false,
        };
        assert_eq!(
            unrestricted_argv("/bin/bash", &args),
            (
                "/bin/bash",
                vec![
                    "--noprofile".to_string(),
                    "--norc".to_string(),
                    "-c".to_string(),
                    "echo ok".to_string(),
                ]
            )
        );
        assert_eq!(
            unrestricted_argv("/bin/sh", &args),
            ("/bin/sh", vec!["-c".to_string(), "echo ok".to_string()])
        );
    }

    #[nuclei::test]
    async fn bash_truncates_with_head_and_tail_and_spawn_failed_names_program_and_cwd() {
        let root = tempfile::tempdir().unwrap();
        let tool = UnrestrictedBashTool::with_policy(
            ToolContext::new(root.path().to_path_buf(), false).unwrap(),
            gents_store::test_support::UNREACHED_DEADLINE,
            gents_store::test_support::UNREACHED_DEADLINE,
            160,
            CommandExecutionPolicy::write_capable().with_mode(CommandExecutionMode::Unrestricted),
        );
        let envelope = gents_loop::tool::ToolCallEnvelope::default();
        let output = Tool::call(
            &tool,
            BashArgs {
                command: "printf 'HEAD-START\\n'; for i in $(seq 1 40); do printf 'middle-line-%02d\\n' \"$i\"; done; printf 'TAIL-ERROR-SUMMARY\\n'".into(),
                args: Vec::new(),
                cwd: None,
                timeout_secs: None,
                raw_json: false,
            },
            &envelope,
        )
        .await
        .unwrap();
        assert!(output.contains("HEAD-START"), "{output}");
        assert!(output.contains("TAIL-ERROR-SUMMARY"), "{output}");
        assert!(output.contains("[Output omitted: "), "{output}");

        let missing_err = Tool::call(
            &tool,
            BashArgs {
                command: "definitely-missing-gents-binary-xyz".into(),
                args: vec!["--version".into()],
                cwd: None,
                timeout_secs: None,
                raw_json: false,
            },
            &envelope,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            missing_err.contains("definitely-missing-gents-binary-xyz")
                && missing_err.contains("in cwd "),
            "{missing_err}"
        );
    }
}
