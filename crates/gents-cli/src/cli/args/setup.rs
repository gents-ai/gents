use gents_host::args::StoreKeyCustodyArg;
use std::net::SocketAddr;
use std::path::PathBuf;

use clap::Subcommand;

pub(crate) use gents_client_ops::args::{IdentityBackendArg, InitArgs};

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
        default_value_t = false,
        help = "Create/load a macOS System-keychain software identity when the home is uninitialized (single-user or dedicated daemon hosts only; System keychain access is scoped by executable, not per-user)."
    )]
    pub(crate) bootstrap_macos_system_keychain: bool,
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

#[derive(clap::Args)]
pub(crate) struct ResetArgs {
    #[arg(long, help = "Node home directory. Defaults to ~/.gents")]
    pub(crate) home: Option<PathBuf>,
}

#[derive(Subcommand)]
pub(crate) enum RuntimeMcpCommand {
    #[command(
        about = "Enroll and approve the adapter's own client and print a new bearer token, replacing any earlier one"
    )]
    Connect(RuntimeMcpArgs),
    #[command(about = "Serve MCP until stopped")]
    Serve(RuntimeMcpServeArgs),
    #[command(about = "Withdraw the adapter's access and forget its token")]
    Revoke(RuntimeMcpArgs),
}

#[derive(clap::Args)]
pub(crate) struct RuntimeMcpArgs {
    #[arg(long, help = "Node home directory. Defaults to ~/.gents")]
    pub(crate) home: Option<PathBuf>,
}

#[derive(clap::Args)]
pub(crate) struct RuntimeMcpServeArgs {
    #[command(flatten)]
    pub(crate) runtime: RuntimeMcpArgs,
    #[arg(
        long,
        default_value = "127.0.0.1:9393",
        help = "Loopback address to listen on; MCP is served at /mcp"
    )]
    pub(crate) listen: SocketAddr,
}

#[derive(clap::Args)]
pub(crate) struct AcpArgs {
    #[arg(long, help = "Node home directory. Defaults to ~/.gents")]
    pub(crate) home: Option<PathBuf>,
    #[arg(
        long,
        help = "Explicit GraphQL endpoint of a running Gents runtime (overrides local discovery)"
    )]
    pub(crate) graphql: Option<String>,
    #[arg(
        long,
        value_name = "AGENT",
        help = "Default agent DID or display name for new ACP sessions"
    )]
    pub(crate) agent: Option<String>,
}
