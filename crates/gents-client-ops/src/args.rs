use std::path::PathBuf;

use anyhow::Result;
use clap::ValueEnum;
use gents_documents::inference_defaults::{ReasoningEffort, DEFAULT_MAX_QUEUE_DEPTH};
use gents_host::args::StoreKeyCustodyArg;
use gents_host::http_client::normalize_optional_string;
use gents_inference::backends::provider::BackendProviderKind;
use gents_inference::backends::setup::{InferenceAuthMethod, InferenceProviderId};
use gents_loop::openai_wire::OpenAiWireApi;
use gents_service::args::{ToolCeilingArg, ToolPackageArg};
use serde::Serialize;

use crate::{
    DEFAULT_CHATGPT_CODEX_MODEL_NAME, DEFAULT_INIT_ENDPOINT, DEFAULT_INIT_MODEL_NAME,
    DEFAULT_OLLAMA_ENDPOINT, DEFAULT_OLLAMA_MODEL_NAME, DEFAULT_XAI_GROK_OAUTH_MODEL_NAME,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    Text,
    Table,
    Json,
    Tree,
    Ndjson,
}

impl OutputFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Table => "table",
            Self::Json => "json",
            Self::Tree => "tree",
            Self::Ndjson => "ndjson",
        }
    }

    pub fn ensure_supported(self, command: &str, supported: &[Self]) -> Result<Self> {
        if supported.contains(&self) {
            return Ok(self);
        }
        let supported = supported
            .iter()
            .map(|format| format.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        anyhow::bail!(
            "unsupported --output {} for {command}; supported values: {supported}",
            self.as_str()
        );
    }
}

#[derive(clap::Args, Clone, Debug, Default)]
pub struct ScopeArgs {
    #[arg(long)]
    pub home: Option<PathBuf>,
    #[arg(long)]
    pub graphql: Option<String>,
    #[arg(long)]
    pub node_did: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ManifestNodeDidBindingArg {
    Home,
    Live,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum OpenAiWireApiArg {
    Responses,
    #[value(name = "chat-completions")]
    ChatCompletions,
}

impl OpenAiWireApiArg {
    pub fn to_config(self) -> OpenAiWireApi {
        match self {
            Self::Responses => OpenAiWireApi::Responses,
            Self::ChatCompletions => OpenAiWireApi::ChatCompletions,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum BackendPresetArg {
    #[value(name = "generic-openai-compatible")]
    GenericOpenAiCompatible,
    #[value(name = "openai")]
    OpenAi,
    #[value(name = "openrouter")]
    OpenRouter,
    #[value(name = "chatgpt-codex")]
    ChatGptCodex,
    #[value(name = "xai-oauth")]
    XaiGrokOAuth,
    #[value(name = "google-ai-ultra", alias = "google")]
    GoogleAiUltra,
    #[value(name = "xai")]
    XaiApiKey,
    #[value(
        name = "claude-cli-subscription",
        alias = "claude-subscription",
        alias = "claude-cli"
    )]
    ClaudeCliSubscription,
    #[value(name = "anthropic")]
    Anthropic,
    #[value(name = "ollama")]
    Ollama,
    #[value(name = "vllm")]
    Vllm,
    #[value(name = "llama-cpp")]
    LlamaCpp,
}

impl BackendPresetArg {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::GenericOpenAiCompatible => "generic-openai-compatible",
            Self::OpenAi => "openai",
            Self::OpenRouter => "openrouter",
            Self::ChatGptCodex => "chatgpt-codex",
            Self::XaiGrokOAuth => "xai-oauth",
            Self::GoogleAiUltra => "google-ai-ultra",
            Self::XaiApiKey => "xai",
            Self::ClaudeCliSubscription => "claude-cli-subscription",
            Self::Anthropic => "anthropic",
            Self::Ollama => "ollama",
            Self::Vllm => "vllm",
            Self::LlamaCpp => "llama-cpp",
        }
    }

    pub fn provider_kind(self) -> BackendProviderKind {
        match self {
            Self::OpenRouter => BackendProviderKind::OpenRouter,
            Self::ChatGptCodex => BackendProviderKind::ChatGptCodex,
            Self::XaiGrokOAuth => BackendProviderKind::XaiGrokOAuth,
            Self::GoogleAiUltra => BackendProviderKind::GoogleAiUltra,
            Self::ClaudeCliSubscription => BackendProviderKind::ClaudeCliSubscription,
            Self::Anthropic => BackendProviderKind::AnthropicApiKey,
            Self::Vllm => BackendProviderKind::Vllm,
            Self::GenericOpenAiCompatible
            | Self::OpenAi
            | Self::XaiApiKey
            | Self::Ollama
            | Self::LlamaCpp => BackendProviderKind::OpenAiCompatible,
        }
    }

    pub fn default_endpoint(self) -> Option<&'static str> {
        match self {
            Self::GenericOpenAiCompatible => None,
            Self::OpenAi => Some("https://api.openai.com/v1"),
            Self::OpenRouter => Some("https://openrouter.ai/api/v1"),
            Self::ChatGptCodex => {
                Some(gents_inference::clients::chatgpt_codex::default_backend_endpoint())
            }
            Self::XaiGrokOAuth => {
                Some(gents_inference::clients::xai_grok::default_backend_endpoint())
            }
            Self::GoogleAiUltra => {
                Some(gents_inference::clients::google_interactions::default_backend_endpoint())
            }
            Self::XaiApiKey => Some(gents_inference::backends::setup::XAI_API_ENDPOINT),
            Self::ClaudeCliSubscription => {
                Some(gents_inference::clients::claude_subscription::default_backend_endpoint())
            }
            Self::Anthropic => Some(gents_documents::inference_defaults::ANTHROPIC_API_ENDPOINT),
            Self::Ollama => Some(DEFAULT_OLLAMA_ENDPOINT),
            Self::Vllm => Some("http://127.0.0.1:8000/v1"),
            Self::LlamaCpp => Some("http://127.0.0.1:8080/v1"),
        }
    }

    pub fn default_model_name(self) -> Option<&'static str> {
        match self {
            Self::Ollama => Some(DEFAULT_OLLAMA_MODEL_NAME),
            Self::LlamaCpp => Some(DEFAULT_INIT_MODEL_NAME),
            Self::ChatGptCodex => Some(DEFAULT_CHATGPT_CODEX_MODEL_NAME),
            Self::XaiGrokOAuth => Some(DEFAULT_XAI_GROK_OAUTH_MODEL_NAME),
            Self::GoogleAiUltra => {
                Some(gents_inference::clients::google_interactions::default_model_name())
            }
            Self::ClaudeCliSubscription => {
                Some(gents_inference::clients::claude_subscription::default_model_name())
            }
            Self::GenericOpenAiCompatible
            | Self::OpenAi
            | Self::OpenRouter
            | Self::Anthropic
            | Self::XaiApiKey
            | Self::Vllm => None,
        }
    }

    pub fn default_api_key_env_var(self) -> Option<&'static str> {
        match self {
            Self::OpenAi => Some("OPENAI_API_KEY"),
            Self::OpenRouter => Some("OPENROUTER_API_KEY"),
            Self::Anthropic => Some("ANTHROPIC_API_KEY"),
            Self::XaiApiKey => Some("XAI_API_KEY"),
            Self::GenericOpenAiCompatible
            | Self::ChatGptCodex
            | Self::XaiGrokOAuth
            | Self::GoogleAiUltra
            | Self::ClaudeCliSubscription
            | Self::Ollama
            | Self::Vllm
            | Self::LlamaCpp => None,
        }
    }

    pub fn default_openai_wire_api(self) -> Option<OpenAiWireApi> {
        match self {
            Self::OpenAi | Self::XaiApiKey => Some(OpenAiWireApi::Responses),
            Self::GenericOpenAiCompatible
            | Self::OpenRouter
            | Self::ChatGptCodex
            | Self::XaiGrokOAuth
            | Self::GoogleAiUltra
            | Self::ClaudeCliSubscription
            | Self::Anthropic
            | Self::Ollama
            | Self::Vllm
            | Self::LlamaCpp => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackendResolutionMode {
    Init,
    ConfigWrite,
}

#[derive(Debug, Clone)]
pub struct ResolvedBackendConfig {
    pub provider_kind: BackendProviderKind,
    pub openai_wire_api: Option<OpenAiWireApi>,
    pub endpoint: String,
    pub api_key: Option<String>,
    pub api_key_env_var: Option<String>,
}

pub fn resolve_backend_config_with_preset(
    preset: Option<BackendPresetArg>,
    explicit_endpoint: Option<&str>,
    explicit_provider_kind: Option<&str>,
    explicit_openai_wire_api: Option<OpenAiWireApiArg>,
    explicit_api_key: Option<&str>,
    explicit_api_key_env_var: Option<&str>,
    mode: BackendResolutionMode,
) -> Result<ResolvedBackendConfig> {
    let api_key = normalize_optional_string(explicit_api_key);
    let explicit_api_key_env_var = normalize_optional_string(explicit_api_key_env_var);
    if api_key.is_some() && explicit_api_key_env_var.is_some() {
        anyhow::bail!("provide either --api-key or --api-key-env-var, not both");
    }

    let endpoint = resolve_backend_endpoint(explicit_endpoint, preset, mode)?;
    let provider_kind = resolve_backend_provider_kind(explicit_provider_kind, preset)?;
    let openai_wire_api = if provider_kind.uses_messages_wire() {
        // Claude is not an OpenAI-wire provider. Never persist a sticky wire
        // value when migrating an existing OpenAiCompatible backend.
        None
    } else {
        resolve_openai_wire_api(explicit_openai_wire_api, preset)
    };
    let api_key_env_var =
        resolve_backend_api_key_env_var(explicit_api_key_env_var, api_key.is_some(), preset);

    Ok(ResolvedBackendConfig {
        provider_kind,
        openai_wire_api,
        endpoint,
        api_key,
        api_key_env_var,
    })
}

fn resolve_openai_wire_api(
    explicit: Option<OpenAiWireApiArg>,
    preset: Option<BackendPresetArg>,
) -> Option<OpenAiWireApi> {
    explicit
        .map(OpenAiWireApiArg::to_config)
        .or_else(|| preset.and_then(BackendPresetArg::default_openai_wire_api))
}

fn resolve_backend_endpoint(
    explicit: Option<&str>,
    preset: Option<BackendPresetArg>,
    mode: BackendResolutionMode,
) -> Result<String> {
    normalize_optional_string(explicit)
        .or_else(|| preset.and_then(|candidate| candidate.default_endpoint().map(str::to_string)))
        .or_else(|| {
            (mode == BackendResolutionMode::Init).then(|| DEFAULT_INIT_ENDPOINT.to_string())
        })
        .ok_or_else(|| match mode {
            BackendResolutionMode::Init => anyhow::anyhow!(
                "an inference endpoint is required\nNext:\n  1. Pass it explicitly: `gents init --inference-url http://HOST:PORT/v1 --model-name MODEL`\n  2. Or choose a preset with a default endpoint: `gents init --backend-preset openrouter --model-name MODEL`"
            ),
            BackendResolutionMode::ConfigWrite => anyhow::anyhow!(
                "an inference endpoint is required\nNext:\n  1. Pass --inference-url explicitly\n  2. Or choose a preset with a default endpoint, such as --backend-preset openrouter"
            ),
        })
}

fn resolve_backend_provider_kind(
    explicit: Option<&str>,
    preset: Option<BackendPresetArg>,
) -> Result<BackendProviderKind> {
    match normalize_optional_string(explicit) {
        Some(value) => Ok(BackendProviderKind::parse_optional(Some(&value))?),
        None => Ok(
            preset.map_or_else(BackendProviderKind::default, |candidate| {
                candidate.provider_kind()
            }),
        ),
    }
}

fn resolve_backend_api_key_env_var(
    explicit: Option<String>,
    raw_api_key_present: bool,
    preset: Option<BackendPresetArg>,
) -> Option<String> {
    explicit.or_else(|| {
        (!raw_api_key_present)
            .then(|| preset.and_then(|candidate| candidate.default_api_key_env_var()))
            .flatten()
            .map(ToOwned::to_owned)
    })
}

pub fn format_tool_package(value: ToolPackageArg) -> &'static str {
    match value {
        ToolPackageArg::Minimal => "minimal",
        ToolPackageArg::Introspection => "introspection",
        ToolPackageArg::Readonly => "readonly",
        ToolPackageArg::Write => "write",
        ToolPackageArg::Yolo => "yolo",
    }
}

/// The menu's answer, kept so `init` can list the connection's models once it is signed in.
pub struct PickedConnection {
    pub provider: InferenceProviderId,
    pub method: InferenceAuthMethod,
    pub provider_name: String,
    pub endpoint: String,
    pub api_key: Option<String>,
    pub fallback_model: Option<String>,
    pub next_screen: fn(),
}

/// What the desktop's inference setup saves for a connection. Values no one is asked about keep
/// the recommendation, as there.
#[derive(Debug, Default, PartialEq)]
pub struct ModelChoice {
    pub model_name: String,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub context_window: Option<i64>,
    pub max_output_tokens: Option<i64>,
    pub max_concurrent: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InitSummary {
    pub backend_id: String,
    pub backend_name: String,
    pub provider_kind: BackendProviderKind,
    pub endpoint: String,
    pub api_key: Option<String>,
    pub api_key_env_var: Option<String>,
    pub model_name: String,
    pub max_concurrent: i64,
    pub max_queue_depth: i64,
    pub default_agent_did: String,
    pub tools_id: String,
    pub wide_open_preset_id: String,
    pub inference_profile_id: String,
    pub tool_package: ToolPackageArg,
    pub tool_ceiling: ToolCeilingArg,
    pub tool_root: Option<String>,
    pub enable_defra_query: bool,
    pub defra_query_collections: Vec<String>,
    pub created_node: bool,
    pub created_default_agent: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum DocumentAcpArg {
    Local,
    Vera,
}

impl From<DocumentAcpArg> for gents_store::local::document_acp::DocumentAcp {
    fn from(arg: DocumentAcpArg) -> Self {
        match arg {
            DocumentAcpArg::Local => Self::Local,
            DocumentAcpArg::Vera => Self::Vera,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum IdentityBackendArg {
    File,
    MacosKeychain,
    MacosSystemKeychain,
    MacosSecureEnclave,
}

#[derive(clap::Args)]
pub struct InitArgs {
    /// Set by the interactive menu, never by a flag.
    #[arg(skip)]
    pub picked_connection: Option<PickedConnection>,
    #[arg(long, help = "Node home directory. Defaults to ~/.gents")]
    pub home: Option<PathBuf>,
    #[arg(long, hide = true)]
    pub data_dir: Option<PathBuf>,
    #[arg(
        long,
        default_value_t = false,
        help = "Delete the existing home directory before re-initializing it"
    )]
    pub dangerously_overwrite: bool,
    #[arg(
        long,
        default_value_t = false,
        help = "Clear persisted local runtime state after initialization"
    )]
    pub reset: bool,
    #[arg(
        long,
        default_value_t = false,
        help = "Create/load identity and write init.json without seeding runtime config documents"
    )]
    pub identity_only: bool,
    #[arg(long, default_value = gents_host::defaults::DEFAULT_NODE_NAME, help = "Local display name and default key filename. The node DID is derived from the identity key.")]
    pub node_name: String,
    #[arg(long)]
    pub key_path: Option<PathBuf>,
    #[arg(
        long,
        value_enum,
        default_value_t = IdentityBackendArg::File,
        help = "Local identity backend for init metadata."
    )]
    pub identity_backend: IdentityBackendArg,
    #[arg(
        long,
        value_name = "LABEL",
        help = "Keychain label for --identity-backend macos-keychain or macos-system-keychain (macos-system-keychain is for single-user or dedicated daemon hosts only)."
    )]
    pub keychain_label: Option<String>,
    #[arg(
        long,
        value_name = "LABEL",
        help = "Keychain label for --identity-backend macos-secure-enclave."
    )]
    pub secure_enclave_label: Option<String>,
    /// Keychain on macOS and a file elsewhere when omitted. Tests pass
    /// `file` so they never write login-keychain items.
    #[arg(long, value_enum, hide = true)]
    pub store_key_custody: Option<StoreKeyCustodyArg>,
    #[arg(long, value_enum, hide = true, conflicts_with = "identity_only")]
    pub document_acp: Option<DocumentAcpArg>,
    /// Enable the sealed bulletin when creating an embedded Vera home.
    #[arg(long, conflicts_with_all = ["identity_only", "vera_anchor", "vera_rpc_urls"])]
    pub vera_sealed_bulletin: bool,
    /// Share this home with the account's other devices; this device starts
    /// as the active one.
    #[arg(long, hide = true, conflicts_with_all = ["identity_only", "vera_rpc_urls", "vera_anchor"])]
    pub shared: bool,
    /// Connect to one or more external standalone Vera JSON-RPC endpoints (repeatable or comma-delimited).
    #[arg(
        long = "vera-rpc-url",
        value_delimiter = ',',
        value_parser = parse_vera_rpc_url_arg,
        conflicts_with = "identity_only",
        value_name = "URL"
    )]
    pub vera_rpc_urls: Vec<String>,
    /// JSON trust root (`{"chain_id", "consensus_key"}`) for bootstrapping the single fleet host onto an external Vera cluster (join additional hosts as followers with --vera-anchor).
    #[arg(
        long,
        requires = "vera_rpc_urls",
        conflicts_with_all = ["vera_anchor", "create_transport_group", "identity_only"],
        value_name = "FILE"
    )]
    pub vera_cluster_trust: Option<PathBuf>,
    /// JSON deployment anchor copied from the trusted host. Only used for a fresh follower home.
    #[arg(
        long,
        conflicts_with_all = ["create_transport_group", "identity_only"],
        value_name = "FILE"
    )]
    pub vera_anchor: Option<PathBuf>,
    /// JSON output from the host's admit-device command for this device.
    #[arg(long, requires = "vera_anchor")]
    pub vera_device_admission: Option<PathBuf>,
    /// Create a device group owned by the signing client and admit this new Vera runtime.
    #[arg(long, conflicts_with = "identity_only")]
    pub create_transport_group: bool,
    #[arg(
        long = "inference-url",
        value_name = "INFERENCE_URL",
        help = "Inference backend base URL, usually including /v1. Defaults to the local llama-server endpoint."
    )]
    pub inference_endpoint: Option<String>,
    #[arg(
        long,
        help = "Optional backend document id. Defaults to <node-name>-backend"
    )]
    pub backend_id: Option<String>,
    #[arg(
        long,
        help = "Optional backend display name. Defaults to the backend id"
    )]
    pub backend_name: Option<String>,
    #[arg(
        long,
        value_enum,
        help = "Backend preset with provider/auth defaults for common local and hosted backends"
    )]
    pub backend_preset: Option<BackendPresetArg>,
    #[arg(
        long,
        help = "Backend provider kind. OpenAiCompatible covers OpenAI-style local and hosted endpoints; Vllm is a vLLM server"
    )]
    pub provider_kind: Option<String>,
    #[arg(
        long,
        value_enum,
        help = "OpenAI-style wire API for OpenAiCompatible backends: responses or chat-completions"
    )]
    pub openai_wire_api: Option<OpenAiWireApiArg>,
    #[arg(long, help = "Raw API key stored directly in the backend document")]
    pub api_key: Option<String>,
    #[arg(long, help = "Environment variable name holding the backend API key")]
    pub api_key_env_var: Option<String>,
    #[arg(
        long,
        help = "Model id to bind to the default agent. Required for presets without a local default model"
    )]
    pub model_name: Option<String>,
    #[arg(long, help = "Override the backend's default concurrent request limit")]
    pub max_concurrent: Option<i64>,
    #[arg(long, default_value_t = DEFAULT_MAX_QUEUE_DEPTH)]
    pub max_queue_depth: i64,
    #[arg(
        long = "write",
        default_value_t = false,
        help = "Bootstrap write-capable tools, sandboxed and scoped to the tool root, instead of the safe read-only default"
    )]
    pub write_tools: bool,
    #[arg(
        long,
        default_value_t = false,
        conflicts_with = "write_tools",
        help = "Bootstrap write-capable tools with UNRESTRICTED bash: no sandbox, full host access as your user"
    )]
    pub yolo: bool,
    #[arg(
        long,
        value_enum,
        help = "Bootstrap a named tool package. Defaults to readonly; --write and --yolo are shorthands for the write and yolo packages"
    )]
    pub tool_package: Option<ToolPackageArg>,
    #[arg(
        long,
        default_value_t = false,
        help = "Seed the default agent as The Engineer: its prompt and tag, the write package unless one is chosen, and inference off until a model is selected. Every init enables the self-config tools"
    )]
    pub engineer: bool,
    #[arg(
        long,
        help = "Root directory for local file/bash tools. Defaults to the current working directory"
    )]
    pub tool_root: Option<PathBuf>,
    #[arg(
        long,
        default_value_t = false,
        help = "Disable the read-only defra_query tool even when the tool package enables it (only the introspection package does; defra_query is otherwise opt-in)"
    )]
    pub disable_defra_query: bool,
    #[arg(
        long,
        default_value_t = false,
        conflicts_with = "disable_defra_query",
        help = "Enable the read-only defra_query tool regardless of the tool package (pair with --defra-query-collection to scope it, e.g. the \"agent-config\" preset)"
    )]
    pub enable_defra_query: bool,
    #[arg(
        long = "defra-query-collection",
        help = "Restrict the defra_query tool to these collections when a package enables it (repeatable); omit for all collections"
    )]
    pub defra_query_collections: Vec<String>,
    #[arg(
        long,
        default_value_t = false,
        help = "With --engineer: do not install the Engineer's core packs (install them later with `gents config pack starter --enable <pack>`)"
    )]
    pub no_default_packs: bool,
    #[arg(
        long,
        help = "Pack registry base URL, used by the Engineer's core pack installs. Defaults to the public registry"
    )]
    pub registry: Option<String>,
    #[arg(
        long,
        help = "Desktop client state whose cli folder holds the client identity that administers this home; recorded in the home. Defaults to the platform's app data folder"
    )]
    pub desktop_home: Option<PathBuf>,
}

impl InitArgs {
    pub fn resolved_inference_endpoint(&self) -> Option<&str> {
        self.inference_endpoint.as_deref()
    }

    pub fn preset_default_model_name(&self) -> Option<&'static str> {
        self.backend_preset
            .and_then(BackendPresetArg::default_model_name)
    }
}

fn parse_vera_rpc_url_arg(raw: &str) -> Result<String, String> {
    gents_store::local::document_acp::parse_rpc_url(raw).map_err(|error| error.to_string())
}

#[derive(clap::Args)]
pub struct StatusArgs {
    #[arg(long)]
    pub home: Option<PathBuf>,
    #[arg(long)]
    pub graphql: Option<String>,
    #[arg(long)]
    pub node_did: Option<String>,
    // Scripts and tests read the JSON from a pipe without passing this flag,
    // so the default follows whether stdout is a terminal.
    #[arg(
        long,
        value_enum,
        help = "text (a short summary) or json (every field); defaults to text on a terminal and json otherwise"
    )]
    pub output: Option<OutputFormat>,
}

#[derive(clap::Args)]
pub struct PackFetchArgs {
    #[arg(
        help = "Pack to download, as `name` or `namespace/name`; with --store, also a directory or .pack file"
    )]
    pub package: String,
    #[arg(long, help = "Version to download; defaults to the latest published")]
    pub version: Option<String>,
    #[arg(
        long,
        conflicts_with = "out",
        help = "Admit the pack into the home's pack store and name index, instead of writing a file"
    )]
    pub store: bool,
    #[arg(long, help = "Home whose pack store --store fills")]
    pub home: Option<PathBuf>,
    #[arg(
        long,
        conflicts_with = "store",
        help = "Where to write the .pack; defaults to <namespace>.<name>-<version>.pack here"
    )]
    pub out: Option<PathBuf>,
    #[arg(long, help = "Pack registry base URL. Defaults to the public registry")]
    pub registry: Option<String>,
}

#[derive(clap::Args)]
pub struct PackBuildArgs {
    #[arg(help = "Pack directory to compile and pack; defaults to the current directory")]
    pub dir: Option<PathBuf>,
    #[arg(
        long,
        conflicts_with_all = ["dir", "out"],
        help = "Build every pack under packs/ into a .pack beside it, instead of one directory"
    )]
    pub all: bool,
    #[arg(
        long,
        help = "Where to write the .pack; defaults to <dir>/../<namespace>.<name>-<version>.pack"
    )]
    pub out: Option<PathBuf>,
}

#[derive(clap::Args)]
pub struct PackSearchArgs {
    #[arg(help = "Search terms; omit to list every published pack")]
    pub query: Option<String>,
    #[arg(long, default_value_t = 1, help = "Result page, 50 packs each")]
    pub page: u32,
    #[arg(
        long,
        help = "Pack registry base URL. Defaults to the home's registry or the public registry"
    )]
    pub registry: Option<String>,
    #[arg(long, help = "Home whose configured registry to query")]
    pub home: Option<PathBuf>,
}

#[derive(clap::Args)]
pub struct PackPublishArgs {
    #[arg(help = "Path to the .pack file to publish")]
    pub file: PathBuf,
    #[arg(long, help = "Pack registry base URL. Defaults to the public registry")]
    pub registry: Option<String>,
    #[arg(
        long,
        help = "Registry token. Defaults to GENTS_REGISTRY_TOKEN, then your gents config pack login"
    )]
    pub token: Option<String>,
    #[arg(
        long = "token-stdin",
        conflicts_with = "token",
        help = "Read the registry token from standard input, instead of --token"
    )]
    pub token_stdin: bool,
    #[arg(long, help = "Home holding your saved registry login")]
    pub home: Option<PathBuf>,
}

#[derive(clap::Args)]
pub struct PackLoginArgs {
    #[arg(long, help = "Account name; the password is read from standard input")]
    pub username: Option<String>,
    #[arg(
        long,
        requires = "username",
        help = "Read the password from standard input"
    )]
    pub password_stdin: bool,
    #[arg(
        long,
        conflicts_with = "username",
        help = "A token from your registry dashboard"
    )]
    pub token: Option<String>,
    #[arg(
        long = "token-stdin",
        conflicts_with_all = ["token", "username"],
        help = "Read the registry token from standard input, instead of --token"
    )]
    pub token_stdin: bool,
    #[arg(long, help = "Pack registry base URL. Defaults to the public registry")]
    pub registry: Option<String>,
    #[arg(long, help = "Home to save the login in")]
    pub home: Option<PathBuf>,
}

#[derive(clap::Args)]
pub struct PackAccountArgs {
    #[arg(long, help = "Pack registry base URL. Defaults to the public registry")]
    pub registry: Option<String>,
    #[arg(long, help = "Home holding your saved registry login")]
    pub home: Option<PathBuf>,
}

#[derive(clap::Args)]
pub struct PackInfoArgs {
    #[arg(help = "The package, as name or namespace/name")]
    pub package: String,
    #[arg(
        long,
        help = "Pack registry base URL. Defaults to the home's registry or the public registry"
    )]
    pub registry: Option<String>,
    #[arg(long, help = "Home whose configured registry to query")]
    pub home: Option<PathBuf>,
}

#[derive(clap::Args)]
pub struct PackOwnerArgs {
    #[arg(help = "The package, as name or namespace/name")]
    pub package: String,
    #[arg(
        long,
        value_name = "USERNAME",
        help = "Give the package to this account"
    )]
    pub transfer: Option<String>,
    #[arg(
        long,
        requires = "transfer",
        help = "Confirm the transfer; it cannot be undone"
    )]
    pub yes: bool,
    #[arg(long, help = "Pack registry base URL. Defaults to the public registry")]
    pub registry: Option<String>,
    #[arg(
        long,
        help = "Registry token. Defaults to GENTS_REGISTRY_TOKEN, then your gents config pack login"
    )]
    pub token: Option<String>,
    #[arg(
        long = "token-stdin",
        conflicts_with = "token",
        help = "Read the registry token from standard input, instead of --token"
    )]
    pub token_stdin: bool,
    #[arg(long, help = "Home holding your saved registry login")]
    pub home: Option<PathBuf>,
}

#[derive(clap::Args)]
pub struct PackYankArgs {
    #[arg(help = "The version, as namespace/name@version")]
    pub package: String,
    #[arg(long, help = "Restore a yanked version")]
    pub undo: bool,
    #[arg(long, help = "Pack registry base URL. Defaults to the public registry")]
    pub registry: Option<String>,
    #[arg(
        long,
        help = "Registry token. Defaults to GENTS_REGISTRY_TOKEN, then your gents config pack login"
    )]
    pub token: Option<String>,
    #[arg(
        long = "token-stdin",
        conflicts_with = "token",
        help = "Read the registry token from standard input, instead of --token"
    )]
    pub token_stdin: bool,
    #[arg(long, help = "Home holding your saved registry login")]
    pub home: Option<PathBuf>,
}

#[derive(clap::Args)]
pub struct PackOutdatedArgs {
    #[command(flatten)]
    pub scope: ScopeArgs,
    #[arg(long, help = "Pack registry base URL. Defaults to the public registry")]
    pub registry: Option<String>,
}

#[derive(clap::Args)]
pub struct PackUpdateArgs {
    #[arg(help = "The installed pack to update; every outdated pack when omitted")]
    pub package: Option<String>,
    #[arg(
        long = "move-pin-tools",
        value_name = "TOOLS_ID",
        requires = "package",
        help = "Move exact pins from the installed plugin version in this Tools document; repeat for each document"
    )]
    pub move_pin_tools: Vec<String>,
    #[arg(
        long = "inference-slot",
        value_name = "NAME=PROFILE_ID",
        action = clap::ArgAction::Append,
        requires = "package",
        help = "Bind a declared inference slot to an existing node-owned profile, as for install"
    )]
    pub inference_slots: Vec<String>,
    #[command(flatten)]
    pub scope: ScopeArgs,
    #[arg(long, help = "Pack registry base URL. Defaults to the public registry")]
    pub registry: Option<String>,
    #[command(flatten)]
    pub drift: PackDriftArgs,
    #[arg(
        long,
        help = "Authorize any capability or privileged Tools grant the updated pack requests"
    )]
    pub grant_authority: bool,
}

#[derive(clap::Args)]
pub struct PackPruneArgs {
    pub package: String,
    #[arg(long, help = "Home containing the local pack asset cache")]
    pub home: Option<PathBuf>,
    #[arg(long, help = "Pack registry base URL. Defaults to the public registry")]
    pub registry: Option<String>,
}

#[derive(clap::Args)]
pub struct PackWireArgs {
    #[arg(help = "An installed plugin, as <namespace>/<name>")]
    pub plugin: String,
    #[arg(long, help = "Agent whose Tools and Context to change")]
    pub agent: String,
    #[arg(
        long = "targets-from",
        value_name = "PACK",
        action = clap::ArgAction::Append,
        help = "Wire an installed pack's AgentTargets into the job block and trust the pack; repeat for each pack"
    )]
    pub targets_from: Vec<String>,
    #[arg(
        long,
        help = "Take the wiring back out, leaving what other plugins still use"
    )]
    pub remove: bool,
    #[arg(long, help = "Report what wiring would write, writing nothing")]
    pub preview: bool,
    #[command(flatten)]
    pub scope: ScopeArgs,
}

#[derive(clap::Args)]
pub struct PackApproveArgs {
    #[arg(help = "A local path/sha256:<hex>, an installed coordinate, or a registry name")]
    pub package: String,
    #[arg(long = "dependency-variable", value_name = "NAMESPACE/PACK:NAME=VALUE", action = clap::ArgAction::Append,
        help = "An install variable the pack was installed with, from which the documents a wire reads are derived; repeat for each variable")]
    pub dependency_variables: Vec<String>,
    #[arg(long = "bind-agent", value_name = "SLOT=AGENT_DID", action = clap::ArgAction::Append,
        help = "An agent the pack's slot was bound to when it was installed, from which the documents named after that agent are derived; repeat for each slot")]
    pub bind_agents: Vec<String>,
    #[arg(long, help = "Pack registry base URL. Defaults to the public registry")]
    pub registry: Option<String>,
    #[command(flatten)]
    pub scope: ScopeArgs,
}

#[derive(clap::Args)]
pub struct PackStarterArgs {
    #[arg(
        long,
        value_name = "PACK",
        action = clap::ArgAction::Append,
        help = "Turn on this core pack for the Engineer, installing it from this release when the home lacks it; repeat for each pack. The runtime must be stopped"
    )]
    pub enable: Vec<String>,
    #[arg(long)]
    pub home: Option<PathBuf>,
    #[arg(
        long,
        help = "Pack registry base URL, used by the Engineer's core pack installs. Defaults to the public registry"
    )]
    pub registry: Option<String>,
}

#[derive(clap::Args)]
pub struct PackInstallArgs {
    #[arg(help = "A local path/sha256:<hex>, an installed coordinate, or a registry name")]
    pub package: String,
    #[arg(
        long = "inference-slot",
        value_name = "NAME=PROFILE_ID",
        action = clap::ArgAction::Append,
        help = "Bind a declared inference slot to an existing node-owned profile; repeat for every slot"
    )]
    pub inference_slots: Vec<String>,
    #[arg(long = "dependency-variable", value_name = "NAMESPACE/PACK:NAME=VALUE", action = clap::ArgAction::Append,
        help = "Explicitly set an install variable for a dependency; repeat for each variable")]
    pub dependency_variables: Vec<String>,
    #[arg(long = "bind-agent", value_name = "SLOT=AGENT_DID", action = clap::ArgAction::Append,
        help = "Bind one of the pack's agent slots to an existing agent of this node instead of making a new one; repeat for each slot")]
    pub bind_agents: Vec<String>,
    #[arg(
        long,
        default_value_t = false,
        help = "Inspect slots, usable profiles, and effective bindings without writing"
    )]
    pub preview: bool,
    #[command(flatten)]
    pub scope: ScopeArgs,
    #[arg(long, value_enum, default_value_t = OutputFormat::Json,
        help = "Report format; document/asset installs require json")]
    pub output: OutputFormat,
    #[arg(
        long,
        default_value_t = false,
        help = "Explicitly rebind concrete identities in document packs to the target node"
    )]
    pub force_rebind_concrete_did: bool,
    #[arg(
        long,
        help = "Pack registry base URL, used when the pack is not found locally or already installed. Defaults to the public registry"
    )]
    pub registry: Option<String>,
    #[command(flatten)]
    pub drift: PackDriftArgs,
    #[arg(
        long,
        help = "Allow the files, network or environment the pack's plugins ask for, and its agents reading your tool root"
    )]
    pub grant_authority: bool,
    #[arg(
        long,
        value_name = "AGENT",
        action = clap::ArgAction::Append,
        help = "After the install, wire the pack's plugins into this agent's Tools and Context; repeat for each agent"
    )]
    pub wire: Vec<String>,
    #[arg(
        long = "expect-digest",
        value_name = "sha256:HEX",
        help = "Refuse the install, writing nothing, unless the pack's content digest is this one (see gents config pack show)"
    )]
    pub expect_digest: Option<String>,
    #[arg(
        long = "root-agent",
        value_name = "NAMESPACE/PACK=AGENT",
        action = clap::ArgAction::Append,
        help = "With --grant-authority, grant the installer's tool root only to these agents: the rows a preview listed under host_tool_roots.rows. Without it, the agents this install itself lists are granted"
    )]
    pub root_agents: Option<Vec<String>>,
    #[arg(skip)]
    pub move_pin_tools: Vec<String>,
    /// Whether this install was requested for its own sake, rather than only
    /// as a documents pack's dependency; never a CLI flag.
    #[arg(skip = true)]
    pub explicit: bool,
}

#[derive(clap::Args, Clone, Copy, Debug, Default)]
pub struct PackDriftArgs {
    #[arg(long, conflicts_with = "keep", help = "Replace edited pack documents")]
    pub overwrite: bool,
    #[arg(long, help = "Leave edited pack documents as they are")]
    pub keep: bool,
}

impl PackDriftArgs {
    pub fn edited(self) -> gents_protocol::operations::pack::EditedDocuments {
        gents_protocol::operations::pack::EditedDocuments::of_switches(self.overwrite, self.keep)
    }

    pub fn policy(self) -> gents_pack::pack::DriftPolicy {
        gents_pack::operations::pack::drift_policy(self.edited())
    }
}

#[derive(clap::Args)]
pub struct PackRemoveArgs {
    #[arg(
        help = "The installed pack, as name or namespace/name; asset and plugins packs need only --home"
    )]
    pub package: String,
    #[command(flatten)]
    pub scope: ScopeArgs,
    #[command(flatten)]
    pub drift: PackDriftArgs,
}

#[derive(clap::Args)]
pub struct PluginBindArgs {
    #[arg(help = "Installed plugin, as `name` or `namespace/name`")]
    pub name: String,
    #[arg(
        help = "Existing inference profile (see `gents config profile list`) the plugin calls through"
    )]
    pub profile: String,
    #[command(flatten)]
    pub scope: ScopeArgs,
}

#[derive(clap::Args)]
pub struct PluginUnbindArgs {
    #[arg(help = "Installed plugin, as `name` or `namespace/name`")]
    pub name: String,
    #[arg(
        long,
        help = "Home the plugin is installed under; defaults to ~/.gents"
    )]
    pub home: Option<PathBuf>,
}

#[derive(clap::Args)]
pub struct JobPromoteArgs {
    #[command(flatten)]
    pub scope: ScopeArgs,
    #[arg(help = "A dynamic job address (SESSION_ID:TOOL_CALL_ID) or a tool call id")]
    pub selector: String,
    #[arg(
        long,
        help = "The tool's snake_case name, installed as gents/<name>; defaults to the run's handle when it is one"
    )]
    pub name: Option<String>,
    #[arg(
        long,
        help = "Agent to wire the tool into; defaults to the agent that ran the workflow"
    )]
    pub agent: Option<String>,
    #[arg(long, help = "Pack registry base URL. Defaults to the public registry")]
    pub registry: Option<String>,
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    pub output: OutputFormat,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_cli_subscription_drops_sticky_openai_wire_api() {
        let resolved = resolve_backend_config_with_preset(
            Some(BackendPresetArg::ClaudeCliSubscription),
            None,
            None,
            Some(OpenAiWireApiArg::ChatCompletions),
            None,
            None,
            BackendResolutionMode::ConfigWrite,
        )
        .expect("resolve claude preset");

        assert_eq!(
            resolved.provider_kind,
            BackendProviderKind::ClaudeCliSubscription
        );
        assert_eq!(
            resolved.openai_wire_api, None,
            "Claude migration must not persist sticky openai_wire_api"
        );
    }
}
