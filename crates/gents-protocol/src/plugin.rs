use serde::{Deserialize, Serialize};

/// Bounds guest memory even when a pack requests a larger resource budget.
pub const MAX_DECLARED_MEMORY_MIB: u32 = 4096;
/// Bounds the time a guest may hold runtime resources for one invocation.
pub const MAX_DECLARED_WALL_CLOCK_SECS: u32 = 900;
/// The compiled WASI runner's stdout capture holds at most 4 MiB.
pub const MAX_DECLARED_OUTPUT_MIB: u32 = 4;
/// Bounds the host-serviced request rounds one guest invocation may take, at
/// four times the unset default of 64.
pub const MAX_DECLARED_ROUNDS: u32 = 256;
/// Maximum byte length of a single plugin namespace or name component.
pub const MAX_PLUGIN_COMPONENT_LEN: usize = 128;

pub fn is_valid_plugin_component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_PLUGIN_COMPONENT_LEN
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

pub fn parse_plugin_coordinate(coordinate: &str) -> Option<(&str, &str)> {
    let (namespace, name) = coordinate.split_once('/')?;
    if is_valid_plugin_component(namespace) && is_valid_plugin_component(name) {
        Some((namespace, name))
    } else {
        None
    }
}

/// Host-authored evidence for an installed plugin attempt. The enclosing tool
/// record supplies request identity and generation; guests cannot supply it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginExecutionReceipt {
    pub coordinate: String,
    pub artifact_digest: String,
    pub input_digest: String,
    pub output_digest: Option<String>,
    pub authority: Option<PluginExecutionAuthority>,
    pub limits: Option<PluginExecutionLimits>,
    pub verdict: PluginExecutionVerdict,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginExecutionLimits {
    pub fuel: Option<u64>,
    pub memory_bytes: u64,
    pub wall_ms: u64,
    pub max_output_bytes: u64,
}

/// The bounded WASI guest receives filesystem/environment grants. Network is
/// served separately by the host; the guest receives no socket or listen grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginExecutionAuthority {
    pub filesystem: PluginFilesystemGrant,
    pub environment: PluginEnvironmentGrant,
    pub host_http: Option<PluginHttpGrant>,
    pub host_model: bool,
    pub host_tools: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "access", content = "scope", rename_all = "snake_case")]
pub enum PluginFilesystemGrant {
    None,
    ReadOnly(PluginFilesystemScope),
    ReadWrite(PluginFilesystemScope),
}

/// Receipts sync between nodes, so they name where filesystem authority came
/// from, never a host path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum PluginFilesystemScope {
    Installed { roots: u64 },
    BoundInput { field: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "access", content = "keys", rename_all = "snake_case")]
pub enum PluginEnvironmentGrant {
    None,
    AllowList(Vec<String>),
    Full,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginHttpGrant {
    pub hosts: Option<Vec<String>>,
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginExecutionVerdict {
    AdmissionRefused,
    ExecutionError,
    Success,
    Refused,
    OutOfFuel,
    OutOfMemory,
    Timeout,
    BadOutput,
    Failed,
}
