use gents_host::args::StoreKeyCustodyArg;
use std::path::PathBuf;

use clap::ValueEnum;
use gents_documents::inference_defaults::DEFAULT_MAX_QUEUE_DEPTH;

use gents_service::args::ToolPackageArg;

use super::{BackendPresetArg, OpenAiWireApiArg};

#[derive(clap::Args)]
pub(crate) struct ProvisionArgs {
    #[arg(long, help = "Node home directory. Defaults to ~/.gents")]
    pub(crate) home: Option<PathBuf>,
    #[arg(
        long,
        value_name = "ROOT",
        help = "Portable manifest root to bind to this home and apply"
    )]
    pub(crate) root: PathBuf,
    #[arg(
        long,
        help = "Local display name and default key filename when the home has not been initialized. Defaults to the manifest root directory name."
    )]
    pub(crate) node_name: Option<String>,
    #[arg(
        long,
        default_value_t = false,
        help = "Create a local file-key identity when the home is uninitialized. Production hosts should bootstrap identity first."
    )]
    pub(crate) bootstrap_file_identity: bool,
    #[arg(
        long,
        default_value_t = false,
        help = "Create/load a macOS Secure Enclave identity when the home is uninitialized."
    )]
    pub(crate) bootstrap_macos_secure_enclave: bool,
    #[arg(
        long,
        default_value_t = false,
        help = "Create/load a macOS login-keychain software identity when the home is uninitialized."
    )]
    pub(crate) bootstrap_macos_keychain: bool,
    #[arg(
        long,
        value_name = "LABEL",
        help = "Keychain label for the macOS keychain identity."
    )]
    pub(crate) keychain_label: Option<String>,
    #[arg(
        long,
        value_name = "LABEL",
        help = "Keychain label for the macOS Secure Enclave identity."
    )]
    pub(crate) secure_enclave_label: Option<String>,
    /// Keychain on macOS and a file elsewhere when omitted. Tests pass
    /// `file` so they never write login-keychain items.

    #[arg(long, value_enum, hide = true)]
    pub(crate) store_key_custody: Option<StoreKeyCustodyArg>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum DocumentAcpArg {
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
pub(crate) enum IdentityBackendArg {
    File,
    MacosKeychain,
    MacosSecureEnclave,
}

#[derive(clap::Args)]
pub(crate) struct InitArgs {
    /// Set by the interactive menu, never by a flag.
    #[arg(skip)]
    pub(crate) picked_connection: Option<crate::interactive_backend::PickedConnection>,
    #[arg(long, help = "Node home directory. Defaults to ~/.gents")]
    pub(crate) home: Option<PathBuf>,
    #[arg(long, hide = true)]
    pub(crate) data_dir: Option<PathBuf>,
    #[arg(
        long,
        default_value_t = false,
        help = "Delete the existing home directory before re-initializing it"
    )]
    pub(crate) dangerously_overwrite: bool,
    #[arg(
        long,
        default_value_t = false,
        help = "Clear persisted local runtime state after initialization"
    )]
    pub(crate) reset: bool,
    #[arg(
        long,
        default_value_t = false,
        help = "Create/load identity and write init.json without seeding runtime config documents"
    )]
    pub(crate) identity_only: bool,
    #[arg(long, default_value = gents_host::defaults::DEFAULT_NODE_NAME, help = "Local display name and default key filename. The node DID is derived from the identity key.")]
    pub(crate) node_name: String,
    #[arg(long)]
    pub(crate) key_path: Option<PathBuf>,
    #[arg(
        long,
        value_enum,
        default_value_t = IdentityBackendArg::File,
        help = "Local identity backend for init metadata."
    )]
    pub(crate) identity_backend: IdentityBackendArg,
    #[arg(
        long,
        value_name = "LABEL",
        help = "Keychain label for --identity-backend macos-keychain."
    )]
    pub(crate) keychain_label: Option<String>,
    #[arg(
        long,
        value_name = "LABEL",
        help = "Keychain label for --identity-backend macos-secure-enclave."
    )]
    pub(crate) secure_enclave_label: Option<String>,
    /// Keychain on macOS and a file elsewhere when omitted. Tests pass
    /// `file` so they never write login-keychain items.

    #[arg(long, value_enum, hide = true)]
    pub(crate) store_key_custody: Option<StoreKeyCustodyArg>,
    #[arg(long, value_enum, hide = true, conflicts_with = "identity_only")]
    pub(crate) document_acp: Option<DocumentAcpArg>,
    /// Enable the sealed bulletin when creating an embedded Vera home.
    #[arg(long, conflicts_with_all = ["identity_only", "vera_anchor", "vera_rpc_urls"])]
    pub(crate) vera_sealed_bulletin: bool,
    /// Use hybrid peer transport when creating an embedded Vera home.
    #[arg(long, conflicts_with_all = ["identity_only", "vera_anchor", "vera_rpc_urls"])]
    pub(crate) vera_hybrid_transport: bool,
    /// Host Vera on this loopback port, or connect through it when --vera-anchor is given.
    #[arg(long, conflicts_with_all = ["identity_only", "vera_rpc_urls"])]
    pub(crate) vera_rpc_port: Option<std::num::NonZeroU16>,
    /// Stable loopback peer port for a shared Vera host with hybrid transport.
    #[arg(long, requires_all = ["vera_hybrid_transport", "vera_rpc_port"])]
    pub(crate) vera_peer_port: Option<std::num::NonZeroU16>,
    /// Connect to one or more external standalone Vera JSON-RPC endpoints (repeatable or comma-delimited).
    #[arg(
        long = "vera-rpc-url",
        value_delimiter = ',',
        value_parser = parse_vera_rpc_url_arg,
        conflicts_with_all = ["identity_only", "vera_rpc_port"],
        value_name = "URL"
    )]
    pub(crate) vera_rpc_urls: Vec<String>,
    /// JSON trust root (`{"chain_id", "consensus_key"}`) for bootstrapping the single fleet host onto an external Vera cluster (join additional hosts as followers with --vera-anchor).
    #[arg(
        long,
        requires = "vera_rpc_urls",
        conflicts_with_all = ["vera_anchor", "create_transport_group", "vera_rpc_port", "identity_only"],
        value_name = "FILE"
    )]
    pub(crate) vera_cluster_trust: Option<std::path::PathBuf>,
    /// JSON deployment anchor copied from the trusted host. Only used for a fresh follower home.
    #[arg(
        long,
        conflicts_with_all = ["create_transport_group", "identity_only"],
        value_name = "FILE"
    )]
    pub(crate) vera_anchor: Option<std::path::PathBuf>,
    /// JSON output from the host's admit-device command for this device.
    #[arg(long, requires = "vera_anchor")]
    pub(crate) vera_device_admission: Option<std::path::PathBuf>,
    /// Local Vera RPC listener for a paired backup that may take over.
    #[arg(long, requires = "vera_device_admission", value_name = "IP:PORT")]
    pub(crate) vera_takeover_rpc_listen: Option<std::net::SocketAddr>,
    /// Create a device group owned by the signing client and admit this new Vera runtime.
    #[arg(long, conflicts_with = "identity_only")]
    pub(crate) create_transport_group: bool,
    #[arg(
        long = "inference-url",
        value_name = "INFERENCE_URL",
        help = "Inference backend base URL, usually including /v1. Defaults to the local llama-server endpoint."
    )]
    pub(crate) inference_endpoint: Option<String>,
    #[arg(
        long,
        help = "Optional backend document id. Defaults to <node-name>-backend"
    )]
    pub(crate) backend_id: Option<String>,
    #[arg(
        long,
        help = "Optional backend display name. Defaults to the backend id"
    )]
    pub(crate) backend_name: Option<String>,
    #[arg(
        long,
        value_enum,
        help = "Backend preset with provider/auth defaults for common local and hosted backends"
    )]
    pub(crate) backend_preset: Option<BackendPresetArg>,
    #[arg(
        long,
        help = "Backend provider kind. OpenAiCompatible covers OpenAI-style local and hosted endpoints; Vllm is a vLLM server"
    )]
    pub(crate) provider_kind: Option<String>,
    #[arg(
        long,
        value_enum,
        help = "OpenAI-style wire API for OpenAiCompatible backends: responses or chat-completions"
    )]
    pub(crate) openai_wire_api: Option<OpenAiWireApiArg>,
    #[arg(long, help = "Raw API key stored directly in the backend document")]
    pub(crate) api_key: Option<String>,
    #[arg(long, help = "Environment variable name holding the backend API key")]
    pub(crate) api_key_env_var: Option<String>,
    #[arg(
        long,
        help = "Model id to bind to the default agent. Required for presets without a local default model"
    )]
    pub(crate) model_name: Option<String>,
    #[arg(long, help = "Override the backend's default concurrent request limit")]
    pub(crate) max_concurrent: Option<i64>,
    #[arg(long, default_value_t = DEFAULT_MAX_QUEUE_DEPTH)]
    pub(crate) max_queue_depth: i64,
    #[arg(
        long = "write",
        default_value_t = false,
        help = "Bootstrap write-capable tools, sandboxed and scoped to the tool root, instead of the safe read-only default"
    )]
    pub(crate) write_tools: bool,
    #[arg(
        long,
        default_value_t = false,
        conflicts_with = "write_tools",
        help = "Bootstrap write-capable tools with UNRESTRICTED bash: no sandbox, full host access as your user"
    )]
    pub(crate) yolo: bool,
    #[arg(
        long,
        value_enum,
        help = "Bootstrap a named tool package. Defaults to readonly; --write and --yolo are shorthands for the write and yolo packages"
    )]
    pub(crate) tool_package: Option<ToolPackageArg>,
    #[arg(
        long,
        default_value_t = false,
        help = "Seed the default agent as The Engineer: its prompt and tag, the write package unless one is chosen, and inference off until a model is selected. Every init enables the self-config tools"
    )]
    pub(crate) engineer: bool,
    #[arg(
        long,
        help = "Root directory for local file/bash tools. Defaults to the current working directory"
    )]
    pub(crate) tool_root: Option<PathBuf>,
    #[arg(
        long,
        default_value_t = false,
        help = "Disable the read-only defra_query tool even when the tool package enables it (only the introspection package does; defra_query is otherwise opt-in)"
    )]
    pub(crate) disable_defra_query: bool,
    #[arg(
        long,
        default_value_t = false,
        conflicts_with = "disable_defra_query",
        help = "Enable the read-only defra_query tool regardless of the tool package (pair with --defra-query-collection to scope it, e.g. the \"agent-config\" preset)"
    )]
    pub(crate) enable_defra_query: bool,
    #[arg(
        long = "defra-query-collection",
        help = "Restrict the defra_query tool to these collections when a package enables it (repeatable); omit for all collections"
    )]
    pub(crate) defra_query_collections: Vec<String>,
    #[arg(
        long,
        default_value_t = false,
        help = "With --engineer: do not install the Engineer's core packs (install them later with `gents config pack starter --enable <pack>`)"
    )]
    pub(crate) no_default_packs: bool,
    #[arg(
        long,
        help = "Pack registry base URL, used by the Engineer's core pack installs. Defaults to the public registry"
    )]
    pub(crate) registry: Option<String>,
    #[arg(
        long,
        help = "Desktop client state whose cli folder holds the client identity that administers this home; recorded in the home. Defaults to the platform's app data folder"
    )]
    pub(crate) desktop_home: Option<PathBuf>,
}

impl InitArgs {
    pub(crate) fn resolved_inference_endpoint(&self) -> Option<&str> {
        self.inference_endpoint.as_deref()
    }

    pub(crate) fn preset_default_model_name(&self) -> Option<&'static str> {
        self.backend_preset
            .and_then(BackendPresetArg::default_model_name)
    }
}

fn parse_vera_rpc_url_arg(raw: &str) -> Result<String, String> {
    gents_store::local::document_acp::parse_rpc_url(raw).map_err(|error| error.to_string())
}

#[derive(clap::Args)]
pub(crate) struct ResetArgs {
    #[arg(long, help = "Node home directory. Defaults to ~/.gents")]
    pub(crate) home: Option<PathBuf>,
}
