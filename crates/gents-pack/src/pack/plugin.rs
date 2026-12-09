use anyhow::{Context, Result};
use gents_protocol::job::{PluginDataDeclaration, PluginJobDeclaration};
use serde::{Deserialize, Serialize};

fn undeclared_job() -> PluginJobDeclaration {
    PluginJobDeclaration(false)
}

fn job_undeclared(job: &PluginJobDeclaration) -> bool {
    !job.0
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct PackPlugin {
    pub name: String,
    pub description: String,
    pub artifact: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub language: String,
    pub input_schema: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifold: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind_dir: Option<PluginDirBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<PluginLimits>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_slot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<PluginService>,
    /// Whether the plugin runs job steps; absent means it serves non-job
    /// verbs only.
    #[serde(default = "undeclared_job", skip_serializing_if = "job_undeclared")]
    pub job: PluginJobDeclaration,
    /// The collections, operations and host-stamped fields the plugin's data
    /// calls and writes may use; absent means it has no data access.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<PluginDataDeclaration>,
    /// The host functions the artifact imports under the `gents` module;
    /// absent means it imports none and runs on WASI alone. `run_script` is
    /// restricted to job plugins; `host_call` delegates to the caller's tools.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub host_imports: Vec<HostImport>,
    /// Optional background WASM actor declaration. When present, the node
    /// supervises a persistent WASM instance over `gents::host_call` with
    /// optional pack-scoped local KV, multiplexed P2P streams, watched
    /// collections, sibling RPC calls, and timer ticks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<PluginActorDeclaration>,
    /// Names of sibling background actor plugins in the same pack that this
    /// plugin may call via `actor_calls` rounds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actor_calls: Vec<String>,
}

/// A host function a plugin artifact may import (wasm module `gents`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HostImport {
    /// `run_script(ptr, len) -> i32` and `read_result(ptr, cap) -> i32`: the
    /// host evaluates the call's own `script` on the JSON the guest hands it.
    RunScript,
    /// `host_call(ptr, len) -> i32` and `read_result(ptr, cap) -> i32`:
    /// suspend the guest for one caller-authorized tool call or bounded sleep.
    HostCall,
}

impl PackPlugin {
    pub fn imports_run_script(&self) -> bool {
        self.host_imports.contains(&HostImport::RunScript)
    }

    pub fn imports_host_call(&self) -> bool {
        self.host_imports.contains(&HostImport::HostCall)
    }

    pub fn is_actor(&self) -> bool {
        self.actor.is_some()
    }
}

/// Minimum allowed timer tick period for a background WASM pack actor.
pub const MIN_ACTOR_TICK_MS: u64 = 10;

/// Background WASM actor capabilities declared by a pack plugin.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PluginActorDeclaration {
    /// Grants atomic durable local KV under `x/pack/<namespace>/<pack>/`.
    #[serde(default)]
    pub local_kv: bool,
    /// Multiplexed P2P protocol names this actor may receive and send on
    /// `/gents/pack-stream/1` (and bulk).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub p2p_protocols: Vec<String>,
    /// Pack-owned DefraDB collections whose mutations wake this actor.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub watch_collections: Vec<String>,
    /// Allows sibling foreground plugins in the same pack to send in-process
    /// request/response calls delivered as `ActorEvent::Call`.
    #[serde(default)]
    pub accept_calls: bool,
    /// Optional default wake interval in milliseconds (`>= 10` when set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tick_ms: Option<u64>,
}

/// Validates one actor protocol identifier (1..=64 ASCII `[a-z0-9_/-]`).
pub fn is_valid_actor_protocol(protocol: &str) -> bool {
    (1..=64).contains(&protocol.len())
        && protocol.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'/')
        })
}

/// Inputs to `Pack.PluginActor.admitDeclaration`.
#[derive(Clone, Copy, Debug)]
pub struct ActorAdmissionInput {
    pub imports_host_call: bool,
    pub other_host_imports: bool,
    pub is_job: bool,
    pub has_service: bool,
    pub has_model_slot: bool,
    pub protocols_valid: bool,
    pub tick_interval_valid: bool,
    pub has_any_capability: bool,
}

/// Lean owner: `Pack.PluginActor.admitDeclaration`.
pub fn admit_actor_declaration(input: ActorAdmissionInput) -> bool {
    input.imports_host_call
        && !input.other_host_imports
        && !input.is_job
        && !input.has_service
        && !input.has_model_slot
        && input.protocols_valid
        && input.tick_interval_valid
        && input.has_any_capability
}

/// For literals that set only the fields they need.
impl Default for PackPlugin {
    fn default() -> Self {
        Self {
            name: String::new(),
            description: String::new(),
            artifact: String::new(),
            source: None,
            language: String::new(),
            input_schema: serde_json::Value::Null,
            manifold: None,
            instructions: None,
            bind_dir: None,
            limits: None,
            model_slot: None,
            service: None,
            job: undeclared_job(),
            data: None,
            host_imports: Vec::new(),
            actor: None,
            actor_calls: Vec::new(),
        }
    }
}

/// A pack-owned native process. Its first stdout line is a JSON object injected
/// as `service`; subsequent output is drained. `{pack}` and `{state}` are host
/// paths, never shell substitutions. Requires the existing child-process grant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PluginService {
    pub argv: Vec<String>,
    pub startup_timeout_secs: u32,
    /// Let the WASM plugin handle unavailable native execution through its injected service input.
    #[serde(default)]
    pub optional: bool,
    #[serde(default)]
    pub skip_when: std::collections::BTreeMap<String, serde_json::Value>,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum BindAccess {
    #[default]
    Read,
    ReadWrite,
}

impl BindAccess {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::ReadWrite => "read_write",
        }
    }

    fn is_read(&self) -> bool {
        *self == Self::Read
    }
}

impl std::str::FromStr for BindAccess {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> anyhow::Result<Self> {
        match text {
            "read" => Ok(Self::Read),
            "read_write" => Ok(Self::ReadWrite),
            other => anyhow::bail!("{other:?} is not an access; use read or read_write"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PluginDirBinding {
    pub input_field: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_field: Option<String>,
    pub description: String,
    #[serde(default, skip_serializing_if = "BindAccess::is_read")]
    pub access: BindAccess,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub write_fields: Vec<String>,
}

impl PluginDirBinding {
    pub fn call_access(&self, arguments: &serde_json::Value) -> BindAccess {
        match self.access {
            BindAccess::Read => BindAccess::Read,
            BindAccess::ReadWrite if self.write_fields.is_empty() => BindAccess::ReadWrite,
            BindAccess::ReadWrite if self.write_fields_set(arguments).is_empty() => {
                BindAccess::Read
            }
            BindAccess::ReadWrite => BindAccess::ReadWrite,
        }
    }

    pub fn write_fields_set(&self, arguments: &serde_json::Value) -> Vec<&str> {
        self.write_fields
            .iter()
            .filter(|field| {
                arguments
                    .get(field.as_str())
                    .is_some_and(|value| !value.is_null())
            })
            .map(String::as_str)
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PluginLimits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mib: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wall_clock_secs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_mib: Option<u32>,
    /// Host-serviced request rounds (model, HTTP, tool, data and job calls)
    /// one invocation may take. Raises the default of 64, up to 256.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rounds: Option<u32>,
}

/// Bounds model-facing instructions loaded from a pack so one document cannot
/// add unbounded prompt text or allocation to each provider turn.
pub const MAX_TOOL_INSTRUCTIONS_BYTES: usize = 64 * 1024;

pub fn tool_instructions(plugin: &str, bytes: &[u8]) -> Result<String> {
    anyhow::ensure!(
        bytes.len() <= MAX_TOOL_INSTRUCTIONS_BYTES,
        "plugin {plugin:?}'s TOOL.md is {} bytes; the limit is {} KiB",
        bytes.len(),
        MAX_TOOL_INSTRUCTIONS_BYTES / 1024
    );
    String::from_utf8(bytes.to_vec())
        .with_context(|| format!("plugin {plugin:?}'s TOOL.md is not UTF-8 text"))
}

pub const PLUGIN_ARTIFACT_PREFIX: &str = "plugins/";

pub const SUPPORTED_PLUGIN_LANGUAGES: &[&str] = &[
    "js",
    "javascript",
    "ts",
    "typescript",
    "rust",
    "go",
    "golang",
    "c",
    "cpp",
    "c++",
    "cxx",
    "cc",
    "python",
    "py",
    "ruby",
    "rb",
];
