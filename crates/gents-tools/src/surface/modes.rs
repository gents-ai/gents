use std::path::{Path, PathBuf};

use crate::native::CliToolConfig;
use gents_documents::{BashMode, FileToolMode};

use super::policy::{EndpointScope, ToolPolicySurface};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCeiling {
    file_tools: FileToolMode,
    bash: BashMode,
    cli_tools: Vec<CliToolConfig>,
    command_timeout: std::time::Duration,
    command_timeout_max: Option<std::time::Duration>,
    root: Option<PathBuf>,
    policy: ToolPolicySurface,
    denied_read_paths: Vec<PathBuf>,
}

impl ToolCeiling {
    pub fn meta_only() -> Self {
        Self {
            file_tools: FileToolMode::Off,
            bash: BashMode::Off,
            cli_tools: Vec::new(),
            command_timeout: std::time::Duration::from_secs(
                gents_documents::tool_limits::DEFAULT_COMMAND_TIMEOUT_SECS,
            ),
            command_timeout_max: None,
            root: None,
            policy: ToolPolicySurface::ceiling_with_host_modes(FileToolMode::Off, BashMode::Off),
            denied_read_paths: Vec::new(),
        }
    }

    pub fn readonly() -> Self {
        Self {
            file_tools: FileToolMode::ReadOnly,
            bash: BashMode::ReadOnly,
            cli_tools: Vec::new(),
            command_timeout: std::time::Duration::from_secs(
                gents_documents::tool_limits::DEFAULT_COMMAND_TIMEOUT_SECS,
            ),
            command_timeout_max: None,
            root: None,
            policy: ToolPolicySurface::ceiling_with_host_modes(
                FileToolMode::ReadOnly,
                BashMode::ReadOnly,
            ),
            denied_read_paths: Vec::new(),
        }
    }

    pub fn readonly_at(root: impl Into<PathBuf>) -> Self {
        Self {
            file_tools: FileToolMode::ReadOnly,
            bash: BashMode::ReadOnly,
            cli_tools: Vec::new(),
            command_timeout: std::time::Duration::from_secs(
                gents_documents::tool_limits::DEFAULT_COMMAND_TIMEOUT_SECS,
            ),
            command_timeout_max: None,
            root: Some(root.into()),
            policy: ToolPolicySurface::ceiling_with_host_modes(
                FileToolMode::ReadOnly,
                BashMode::ReadOnly,
            ),
            denied_read_paths: Vec::new(),
        }
    }

    pub fn readwrite(root: impl Into<PathBuf>) -> Self {
        Self {
            file_tools: FileToolMode::ReadWrite,
            bash: BashMode::Unrestricted,
            cli_tools: Vec::new(),
            command_timeout: std::time::Duration::from_secs(
                gents_documents::tool_limits::DEFAULT_COMMAND_TIMEOUT_SECS,
            ),
            command_timeout_max: None,
            root: Some(root.into()),
            policy: ToolPolicySurface::ceiling_with_host_modes(
                FileToolMode::ReadWrite,
                BashMode::Unrestricted,
            ),
            denied_read_paths: Vec::new(),
        }
    }

    pub fn with_cli_tool(mut self, tool: CliToolConfig) -> Self {
        self.cli_tools.push(tool);
        self.refresh_cli_policy();
        self
    }

    pub fn with_cli_tools<I>(mut self, tools: I) -> Self
    where
        I: IntoIterator<Item = CliToolConfig>,
    {
        self.cli_tools.extend(tools);
        self.refresh_cli_policy();
        self
    }

    pub fn with_command_timeout_secs(mut self, timeout_secs: u64) -> Self {
        self.command_timeout = std::time::Duration::from_secs(timeout_secs.max(1));
        self
    }

    pub fn with_command_timeout_max_secs(mut self, timeout_secs: u64) -> Self {
        self.command_timeout_max = Some(std::time::Duration::from_secs(timeout_secs.max(1)));
        self
    }

    pub fn with_lsp(mut self, enabled: bool) -> Self {
        self.policy.lsp = enabled;
        self
    }

    pub fn with_policy(mut self, policy: ToolPolicySurface) -> Self {
        self.file_tools = policy.file;
        self.bash = policy.bash.tool;
        self.policy = policy;
        self.refresh_cli_policy();
        self
    }

    pub fn with_denied_read_paths<I>(mut self, paths: I) -> Self
    where
        I: IntoIterator<Item = PathBuf>,
    {
        self.denied_read_paths.extend(paths);
        self
    }

    pub fn denied_read_paths(&self) -> &[PathBuf] {
        &self.denied_read_paths
    }

    pub fn file_tools(&self) -> FileToolMode {
        self.file_tools
    }

    pub fn bash(&self) -> BashMode {
        self.bash
    }

    pub fn lsp(&self) -> bool {
        self.policy.lsp
    }

    pub fn permits_bash_write(&self) -> bool {
        self.policy.bash.permits_write()
    }

    pub fn cli_tools(&self) -> &[CliToolConfig] {
        &self.cli_tools
    }

    pub(crate) fn command_timeout(&self) -> std::time::Duration {
        self.command_timeout
    }

    pub(crate) fn command_timeout_max(&self) -> std::time::Duration {
        self.command_timeout_max
            .unwrap_or(self.command_timeout)
            .max(self.command_timeout)
    }

    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    pub(crate) fn policy(&self) -> &ToolPolicySurface {
        &self.policy
    }

    fn refresh_cli_policy(&mut self) {
        self.policy.cli_tools =
            EndpointScope::<String, std::collections::BTreeSet<String>>::only_map(
                self.cli_tools
                    .iter()
                    .map(|tool| {
                        (
                            tool.name.trim().to_string(),
                            std::collections::BTreeSet::new(),
                        )
                    })
                    .collect(),
            );
    }
}

impl Default for ToolCeiling {
    fn default() -> Self {
        Self::meta_only()
    }
}
