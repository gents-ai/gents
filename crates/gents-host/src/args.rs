use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

use clap::ValueEnum;
use gents_service::args::{P2pTransportArg, ToolCeilingArg};

pub fn parse_network_id(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err("network id cannot be blank".to_string());
    }
    Ok(value.to_string())
}

pub fn parse_env_var_name(value: &str) -> Result<String, String> {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return Err("environment variable name cannot be empty".to_string());
    };
    if !(first == '_' || first.is_ascii_alphabetic())
        || !chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
    {
        return Err(format!("invalid environment variable name {value:?}"));
    }
    Ok(value.to_string())
}

/// An always-on device's relay address. Its port is fixed: the account's
/// other devices keep dialing the address the home lists.
pub fn parse_always_on(value: &str) -> Result<SocketAddr, String> {
    let address: SocketAddr = value
        .parse()
        .map_err(|_| format!("{value:?} is not an IP:PORT address"))?;
    if address.port() == 0 {
        return Err(
            "needs a fixed port, as the account's other devices keep reaching this device there; \
             port 0 would change at every start"
                .to_owned(),
        );
    }
    Ok(address)
}

/// The address the account's other devices dial this device's home at.
pub fn parse_reach_me_at(value: &str) -> Result<SocketAddr, String> {
    let address: SocketAddr = value
        .parse()
        .map_err(|_| format!("{value:?} is not an IP:PORT address"))?;
    gents_service::network_settings::validate_reach_me_at(address)
        .map_err(|error| error.to_string())?;
    Ok(address)
}

/// Custody of a new home's store encryption key (`gents::store::local::store_key`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum StoreKeyCustodyArg {
    File,
    Keychain,
}

/// Optional bash ceiling clamp for `gents runtime server`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum BashModeArg {
    Off,
    WorkspaceWrite,
    Unrestricted,
}

/// The store memory preset a host opens its store with
/// (`gents_store::local::storage_backend::StoreMemory`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum StoreMemoryArg {
    #[default]
    Server,
    Desktop,
    Eval,
}

pub fn store_key_custody(
    arg: Option<StoreKeyCustodyArg>,
) -> gents_store::local::store_key::StoreKeyCustodyChoice {
    match arg {
        Some(StoreKeyCustodyArg::File) => {
            gents_store::local::store_key::StoreKeyCustodyChoice::File
        }
        Some(StoreKeyCustodyArg::Keychain) => {
            gents_store::local::store_key::StoreKeyCustodyChoice::Keychain
        }
        None => gents_store::local::store_key::StoreKeyCustodyChoice::default(),
    }
}

#[derive(clap::Args)]
pub struct PrepareRuntimeArgs {
    #[command(flatten)]
    pub serve: ServeArgs,
    #[arg(
        long,
        value_name = "DIRECTORY",
        conflicts_with_all = ["tool_root", "tool_ceiling"],
        help = "Explicitly change the managed runtime's tool root after safely retiring idle work"
    )]
    pub change_tool_root: Option<PathBuf>,
}

#[derive(clap::Args)]
pub struct ServeArgs {
    #[arg(long, help = "Node home directory. Defaults to ~/.gents")]
    pub home: Option<PathBuf>,
    #[arg(
        long,
        help = "Never display macOS Keychain access dialogs. A server the service manager starts waits for the Keychain instead; a server run by hand fails"
    )]
    pub no_keychain_prompts: bool,
    #[arg(
        long,
        help = "Send diagnostics to the system log (os_log or journald) instead of stderr, which then carries only the exit error. The native service definition sets it"
    )]
    pub system_log: bool,
    #[arg(long, hide = true)]
    pub report_database_time: bool,
    #[arg(
        long,
        help = "Pack registry base URL Agents' pack commands resolve and search from. Defaults to the public registry"
    )]
    pub registry: Option<String>,
    #[arg(skip)]
    pub keychain_startup_approval: bool,
    /// Startup waits after client access opens until this path opens for
    /// reading, so a test can observe a runtime serving clients before it is
    /// ready; a FIFO holds it until the test opens the writing end.
    #[cfg(feature = "test-fixtures")]
    #[arg(long, hide = true, value_name = "PATH")]
    pub stall_after_client_access: Option<PathBuf>,
    #[arg(long, hide = true)]
    pub data_dir: Option<PathBuf>,
    #[arg(long, hide = true, value_name = "PATH")]
    pub oauth_broker_file: Option<PathBuf>,
    #[arg(
        long,
        help = "HTTP listen address. Defaults to the home's network.json (`gents runtime service install --http-addr`), else 127.0.0.1"
    )]
    pub http_addr: Option<IpAddr>,
    #[arg(
        long,
        help = "HTTP port. Defaults to the home's network.json, else 9191, where the desktop and CLI expect the default home's runtime"
    )]
    pub http_port: Option<u16>,
    #[arg(
        long,
        value_name = "URL",
        help = "Explicit routable GraphQL URL to publish in the signed peer endpoint"
    )]
    pub advertise_graphql_url: Option<String>,
    #[arg(long)]
    pub node_name: Option<String>,
    /// Account DID whose certified device group manages Vera transport readers on this home.
    #[arg(long, value_name = "DID")]
    pub transport_account: Option<identity::Did>,
    #[arg(long)]
    pub key_path: Option<PathBuf>,
    #[arg(
        long,
        value_enum,
        help = "Operator safety cap that clamps the selected Tools document at runtime"
    )]
    pub tool_ceiling: Option<ToolCeilingArg>,
    #[arg(
        long,
        value_enum,
        help = "Clamp host bash execution below the selected --tool-ceiling (cannot enable bash when --tool-ceiling disables it)"
    )]
    pub bash_mode: Option<BashModeArg>,
    #[arg(
        long,
        default_value_t = false,
        help = "Opt into the LSP tool under the runtime tool ceiling (off by default)"
    )]
    pub enable_lsp: bool,
    #[arg(
        long = "deny-read-path",
        value_name = "PATH",
        help = "Path the runtime's sandboxed child processes must never read (repeatable)"
    )]
    pub deny_read_paths: Vec<PathBuf>,
    #[arg(
        long,
        default_value_t = 120,
        help = "Foreground Bash command timeout in seconds: applied when a call omits timeout_secs, and the foreground cap unless --command-timeout-max-secs raises it (backgrounded runs use the built-in background lifetime budget)"
    )]
    pub command_timeout_secs: u64,
    #[arg(
        long,
        help = "Foreground cap in seconds for explicit Bash timeout_secs requests. Defaults to --command-timeout-secs; values below it are raised to it"
    )]
    pub command_timeout_max_secs: Option<u64>,
    #[arg(long = "cli-tool")]
    pub cli_tools: Vec<String>,
    #[arg(
        long,
        default_value_t = false,
        help = "Expose the read-only defra_query MCP tool at /mcp. Off by default: this is an unauthenticated read surface (same listener exposure as the GraphQL endpoint)"
    )]
    pub enable_mcp: bool,
    #[arg(
        long = "mcp-query-collection",
        help = "When --enable-mcp is set, restrict the /mcp defra_query tool to these collections (repeatable); omit for all"
    )]
    pub mcp_query_collections: Vec<String>,
    #[arg(
        long = "mcp-write-collection",
        requires = "enable_mcp",
        help = "Expose write for exactly these application collections; each call must forward a caller-signed DefraDB bearer (repeatable)"
    )]
    pub mcp_write_collections: Vec<String>,
    #[arg(
        long,
        default_value_t = 16,
        value_parser = clap::value_parser!(u32).range(1..),
        help = "Pack UX observation streams (/packs/ux/watch) served at once; a further stream is refused until one ends"
    )]
    pub pack_watch_limit: u32,
    #[arg(
        long,
        value_name = "ADDR:PORT",
        env = "GENTS_METRICS_ADDR",
        help = "Also serve Prometheus /metrics on this dedicated listener, without runtime operator authorization. Off by default. Loopback addresses serve unauthenticated; a specific non-loopback interface requires --metrics-auth-token-env; wildcard (unspecified) addresses are refused. The runtime API's /metrics still requires the operator"
    )]
    pub metrics_addr: Option<SocketAddr>,
    #[arg(
        long,
        value_name = "ENV_VAR",
        value_parser = parse_env_var_name,
        requires = "metrics_addr",
        help = "Environment variable containing the bearer token scrapers must send to the --metrics-addr listener"
    )]
    pub metrics_auth_token_env: Option<String>,
    #[arg(
        long,
        help = "Root directory for readonly/readwrite tool ceilings. Readonly defaults to the current working directory when unset"
    )]
    pub tool_root: Option<PathBuf>,
    #[arg(
        long,
        value_name = "PATH",
        help = "Standalone gents-fs-runner executable for the native filesystem tools. Defaults to this executable's built-in runner"
    )]
    pub fs_runner: Option<PathBuf>,
    #[arg(
        long,
        value_name = "PATH",
        help = "Built UX preview page directory for `ux preview`, for a build that carries none beside it"
    )]
    pub ux_preview_assets: Option<PathBuf>,
    #[arg(
        long,
        value_enum,
        env = "GENTS_P2P_TRANSPORT",
        help = "P2P transport for this server. Defaults to the home's network.json (`gents runtime service install --p2p-transport`), else `pinc`. Use `none` for local-only demos that only need GraphQL. Also read from GENTS_P2P_TRANSPORT"
    )]
    pub p2p_transport: Option<P2pTransportArg>,
    #[arg(
        long,
        help = "P2P listen address. Defaults to the home's network.json, else 127.0.0.1"
    )]
    pub p2p_bind_addr: Option<IpAddr>,
    #[arg(
        long,
        help = "P2P listen port. Defaults to the home's network.json, else a random port"
    )]
    pub p2p_port: Option<u16>,
    #[arg(long)]
    pub p2p_secret_key_path: Option<PathBuf>,
    #[arg(
        long,
        value_enum,
        value_name = "PRESET",
        env = gents_service::native_service::STORE_MEMORY_ENV,
        help = "Store memory preset: `server` sizes the block cache and memtables for a busy node, `desktop` for a runtime beside a person's other applications, `eval` for lightweight eval child servers (smaller cache/memtables plus trimmed DefraDB and Edge worker pools). Defaults to server; the runtime service the desktop app installs selects desktop"
    )]
    pub store_memory: Option<StoreMemoryArg>,
    #[arg(
        long,
        value_name = "MIB",
        env = "GENTS_BLOCK_CACHE_MB",
        value_parser = clap::value_parser!(u64).range(1..),
        help = "Store block cache size in MiB (must be > 0). Defaults to the --store-memory preset"
    )]
    pub block_cache_mb: Option<u64>,
    #[arg(
        long,
        value_name = "MIB",
        env = "GENTS_WRITE_BUFFER_MB",
        value_parser = clap::value_parser!(u64).range(1..),
        help = "Store memtable size in MiB (must be > 0). Defaults to the --store-memory preset"
    )]
    pub write_buffer_mb: Option<u64>,
    #[arg(
        long,
        value_name = "COUNT",
        env = "GENTS_WRITE_BUFFERS",
        value_parser = clap::value_parser!(u16).range(1..),
        help = "Number of store memtables (must be > 0). Defaults to the --store-memory preset"
    )]
    pub write_buffers: Option<u16>,
    #[arg(
        long = "p2p-public-addr",
        help = "Advertised public UDP address (IP:PORT) peers reach this node at, e.g. in front of NAT (repeatable). Defaults to the home's network.json"
    )]
    pub p2p_public_addrs: Vec<SocketAddr>,
    #[arg(
        long = "p2p-hub",
        help = "PINC hub address (<peer_id>@<ip:port>, at most 4, repeatable). Defaults to the home's network.json"
    )]
    pub p2p_hubs: Vec<String>,
    #[arg(
        long = "always-on",
        hide = true,
        value_name = "IP:PORT",
        value_parser = parse_always_on,
        help = "This device stays on: carry the messages of the account's other devices at this UDP address, and list it in a shared home so they use it. --p2p-hub still names the hubs this node uses"
    )]
    pub always_on: Option<SocketAddr>,
    #[arg(
        long = "reach-me-at",
        hide = true,
        value_name = "IP:PORT",
        value_parser = parse_reach_me_at,
        help = "Your other devices reach this device's shared home at this address instead of the one it listens on, as when a router forwards a port to this device. Defaults to the home's network.json, else the address the home listens on"
    )]
    pub reach_me_at: Option<SocketAddr>,
    #[arg(
        long,
        env = "DEFRA_P2P_MAX_PENDING_DAGS",
        help = "Maximum pending DAG registrations retained while block sync resolves missing links (must be > 0)"
    )]
    pub p2p_max_pending_dags: Option<usize>,
    #[arg(
        long,
        env = "DEFRA_P2P_MAX_CONCURRENT_PUSH_TASKS",
        help = "Maximum concurrent outbound PushLog worker slots (must be > 0). This is the hub fan-out semaphore that must free on timeout"
    )]
    pub p2p_max_concurrent_push_tasks: Option<usize>,
    #[arg(
        long,
        env = "DEFRA_P2P_MAX_CONCURRENT_DAG_FETCHES",
        help = "Maximum concurrent DAG fetches while resolving missing links (must be > 0)"
    )]
    pub p2p_max_concurrent_dag_fetches: Option<usize>,
    #[arg(
        long,
        env = "DEFRA_P2P_RATE_LIMIT_BURST",
        help = "Per-peer P2P rate-limit burst capacity (must be > 0)"
    )]
    pub p2p_rate_limit_burst: Option<u32>,
    #[arg(
        long,
        env = "DEFRA_P2P_RATE_LIMIT_RATE",
        help = "Per-peer P2P rate-limit refill rate in tokens per second (must be finite and > 0)"
    )]
    pub p2p_rate_limit_rate: Option<f64>,
    #[arg(
        long,
        value_name = "MS",
        value_parser = clap::value_parser!(u64).range(1..),
        help = "P2P registry heartbeat interval in milliseconds (must be > 0). Defaults to 30000"
    )]
    pub p2p_registry_heartbeat_ms: Option<u64>,
    #[arg(
        long,
        value_name = "MS",
        value_parser = clap::value_parser!(u64).range(1..),
        help = "P2P pairing, enrollment, directory and session-command sweep interval in milliseconds (must be > 0). Defaults to 30000"
    )]
    pub p2p_pairing_sweep_ms: Option<u64>,
    #[arg(
        long,
        value_name = "MS",
        value_parser = clap::value_parser!(u64).range(1..),
        help = "P2P endpoint heartbeat interval in milliseconds (must be > 0). Defaults to the registry heartbeat"
    )]
    pub p2p_endpoint_heartbeat_ms: Option<u64>,
    #[arg(
        long,
        value_name = "MS",
        value_parser = clap::value_parser!(u64).range(1..),
        help = "P2P registry staleness threshold in milliseconds (must be > 0). Defaults to three registry heartbeats"
    )]
    pub p2p_registry_stale_ms: Option<u64>,
    #[arg(
        long,
        value_name = "ID",
        value_parser = parse_network_id,
        help = "P2P registry network this node publishes into. Defaults to `default`"
    )]
    pub p2p_network_id: Option<String>,
    #[arg(
        long = "apply-root",
        value_name = "ROOT",
        help = "After the server is ready, run config apply on this pack root (schemas/ then desired-state) against the in-process node. Rebinds pack placeholder DIDs to the home node (same as config apply --bind-node-did home --force-rebind-concrete-did)"
    )]
    pub apply_root: Option<PathBuf>,
    #[arg(
        long = "apply-inference-slot",
        value_name = "SLOT=PROFILE",
        requires = "apply_root"
    )]
    pub apply_inference_slots: Vec<String>,
    #[arg(
        long = "apply-prune",
        default_value_t = false,
        requires = "apply_root",
        help = "With --apply-root, prune live-only config docs absent from the pack (same as config apply --prune)"
    )]
    pub apply_prune: bool,
    #[arg(
        long,
        env = "GENTS_RECOVERY_MODE",
        default_value_t = false,
        help = "Start in fenced Recovery Mode: run startup recovery sweeps and serve operator status/GraphQL without spawning agents, triggers, cron, MCP, or P2P"
    )]
    pub recovery: bool,
    #[arg(
        long,
        default_value_t = false,
        help = "When starting in Recovery Mode, keep P2P sync enabled instead of fencing it off"
    )]
    pub recovery_allow_p2p: bool,
}

impl ServeArgs {
    /// Resolve P2P transport across explicit CLI/env, `network.json`, and an optional
    /// recorded `runtime.json` transport (`Proofs/Clients/P2pTransportConfig.lean`).
    pub fn resolve_p2p_transport(
        &self,
        settings: &gents_service::network_settings::NetworkSettings,
        recorded: Option<P2pTransportArg>,
    ) -> P2pTransportArg {
        gents_service::network_settings::resolve_p2p_transport(
            self.p2p_transport,
            None,
            settings.p2p_transport,
            recorded,
        )
    }

    /// Explicit `gents runtime server` flags win over persisted settings.
    pub fn fill_unset_network(
        &mut self,
        settings: &gents_service::network_settings::NetworkSettings,
    ) {
        self.http_addr = self.http_addr.or(settings.http_addr);
        self.http_port = self.http_port.or(settings.http_port);
        self.p2p_bind_addr = self.p2p_bind_addr.or(settings.p2p_bind_addr);
        self.p2p_port = self.p2p_port.or(settings.p2p_port);
        self.reach_me_at = self.reach_me_at.or(settings.reach_me_at);
        if self.p2p_public_addrs.is_empty() {
            self.p2p_public_addrs = settings.p2p_public_addrs.clone();
        }
        if self.p2p_hubs.is_empty() {
            self.p2p_hubs = settings.p2p_hubs.clone();
        }
    }
}
