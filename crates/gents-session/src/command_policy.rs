pub use gents_loop::tool_policy::{CommandExecutionMode, CommandNetworkMode, WorkspaceAuthority};

use crate::workspace::sandbox::workspace_write_sandbox_enforced;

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

pub fn shell_join(argv: &[String]) -> String {
    argv.iter()
        .map(|arg| shell_quote(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

fn shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '/' | '.' | '_' | '-' | ':' | '='))
    {
        return arg.to_string();
    }
    format!("'{}'", arg.replace('\'', "'\"'\"'"))
}

/// Unset default of `FileTools.max_read_chars`.
pub const DEFAULT_MAX_FILE_CHARS: usize = 32_000;
/// Unset default of `FileTools.max_list_entries`.
pub const DEFAULT_MAX_LIST_ENTRIES: usize = 200;
/// Unset default of `FileTools.max_matches`.
pub const DEFAULT_MAX_MATCHES: usize = 200;
/// Bound detached bash lifetime even if its caller no longer waits. A Tools
/// document may choose a shorter background timeout; foreground host timeout
/// flags do not raise this ceiling.
pub const BACKGROUND_COMMAND_TIMEOUT_SECS: u64 = 36_000;
pub const MIN_REQUESTED_ACTION_TIMEOUT_SECS: u64 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileToolLimits {
    pub max_read_chars: usize,
    pub max_list_entries: usize,
    pub max_matches: usize,
}

impl Default for FileToolLimits {
    fn default() -> Self {
        Self {
            max_read_chars: DEFAULT_MAX_FILE_CHARS,
            max_list_entries: DEFAULT_MAX_LIST_ENTRIES,
            max_matches: DEFAULT_MAX_MATCHES,
        }
    }
}

pub fn is_bash_tool_name(name: &str) -> bool {
    name == gents_protocol::tool_names::BASH_TOOL_NAME
}

pub fn default_read_only_commands() -> Vec<String> {
    [
        "pwd",
        "ls",
        "find",
        "cat",
        "head",
        "tail",
        "sed",
        "grep",
        "rg",
        "wc",
        "stat",
        "cmp",
        "sha256sum",
        "file",
        "git",
        "date",
        "hostname",
        "uptime",
        "df",
        "vm_stat",
        "lsof",
        "curl",
        "tailscale",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

pub fn default_read_only_command_policy() -> CommandExecutionPolicy {
    CommandExecutionPolicy::read_only(default_read_only_commands())
}
