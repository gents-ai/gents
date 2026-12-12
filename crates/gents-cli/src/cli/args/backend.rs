use std::path::PathBuf;

use clap::Subcommand;
pub(crate) use gents_client_ops::args::{BackendPresetArg, OpenAiWireApiArg};

use super::{ConfigListArgs, ConfigShowArgs, ACCOUNT_HELP, ACCOUNT_PROVIDERS};

#[derive(Subcommand)]
pub(crate) enum InferenceProfileCommand {
    #[command(name = "set")]
    Set(InferenceProfileSetArgs),
    #[command(
        name = "set-account",
        about = "Move a profile to another account of its provider, or list where it can move"
    )]
    SetAccount(InferenceProfileSetAccountArgs),
    #[command(name = "list", about = "List InferenceProfile documents")]
    List(ConfigListArgs),
    #[command(name = "show", about = "Show an InferenceProfile document")]
    Show(ConfigShowArgs),
    #[command(name = "rm", about = "Delete an InferenceProfile document")]
    Rm(ConfigShowArgs),
}

#[derive(clap::Args)]
pub(crate) struct InferenceProfileSetArgs {
    /// Canonical InferenceProfile JSON document, including its owning node DID.
    #[arg(long)]
    pub(crate) file: PathBuf,
    /// Create or move the profile on this account; fills the document's backend_id.
    #[arg(long, help = ACCOUNT_HELP)]
    pub(crate) account: Option<String>,
    /// Narrows --account; alone, picks the provider's earliest-connected enabled account.
    #[arg(long, value_parser = ACCOUNT_PROVIDERS)]
    pub(crate) provider: Option<String>,
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
}

#[derive(clap::Args)]
pub(crate) struct InferenceProfileSetAccountArgs {
    /// The profile_id to move.
    pub(crate) profile: String,
    #[arg(
        help = "The account: its label, credential_id or account_ref, or an API-key backend's \
                id or name; without it, list the accounts the profile can move to"
    )]
    pub(crate) account: Option<String>,
    #[arg(long, value_parser = ACCOUNT_PROVIDERS, help = "Narrows the account to this sign-in provider")]
    pub(crate) provider: Option<String>,
    /// Also move the other profiles of the profile's agents on the same account.
    #[arg(long, requires = "account")]
    pub(crate) with_compaction: bool,
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
}

#[derive(clap::Args)]
pub(crate) struct BackendSetArgs {
    /// Canonical InferenceBackend JSON document, including its owning node DID.
    #[arg(long)]
    pub(crate) file: PathBuf,
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
}

#[derive(clap::Args)]
pub(crate) struct BackendPoolArgs {
    /// The Claude subscription backend to switch.
    pub(crate) backend_id: String,
    /// Let a call draw paid extra usage once every account is past its limit.
    #[arg(long, conflicts_with_all = ["no_overage", "single"])]
    pub(crate) allow_overage: bool,
    /// Never draw paid extra usage (the default for a new pool).
    #[arg(long, conflicts_with = "single")]
    pub(crate) no_overage: bool,
    /// Go back to the provider's default account instead of a pool.
    #[arg(long)]
    pub(crate) single: bool,
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
}

#[derive(clap::Args)]
pub(crate) struct BackendDiscoverModelsArgs {
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(
        long,
        help = "Discover this stored backend and publish its credential-free model catalog observation"
    )]
    pub(crate) backend_id: Option<String>,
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
        help = "Inference backend base URL, usually including /v1. Falls back to the preset default when available"
    )]
    pub(crate) endpoint: Option<String>,
    #[arg(long, help = "Raw API key to use for this probe only")]
    pub(crate) api_key: Option<String>,
    #[arg(long, help = "Environment variable name holding the probe API key")]
    pub(crate) api_key_env_var: Option<String>,
    #[arg(
        long,
        help = "Node DID owning the OAuth credential (defaults to the local node). Only used for OAuth-credential backends (ChatGptCodex, XaiGrokOAuth, ClaudeCliSubscription), whose bearer is a DefraDB document rather than an api_key"
    )]
    pub(crate) node_did: Option<String>,
    #[arg(
        long,
        help = "Node home directory used to resolve the local node DID for OAuth-credential backend discovery (defaults to ~/.gents). Pass --node-did instead to target a specific node"
    )]
    pub(crate) home: Option<PathBuf>,
}
