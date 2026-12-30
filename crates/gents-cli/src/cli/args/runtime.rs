use std::path::PathBuf;

use clap::{ArgAction, Subcommand};

use crate::cli::output_format::{TableJsonOutputFormat, TextJsonOutputFormat};
use crate::{BACKGROUND_AFTER_HELP, FLEET_AFTER_HELP, MCP_AFTER_HELP};

#[derive(Subcommand)]
pub(crate) enum BackgroundCommand {
    #[command(
        name = "list",
        about = "List backgrounded AgentToolCall rows",
        after_help = BACKGROUND_AFTER_HELP
    )]
    List(BackgroundListArgs),
}

#[derive(Subcommand)]
pub(crate) enum McpCommand {
    #[command(
        name = "register",
        about = "Create or update an MCP service registry entry",
        after_help = MCP_AFTER_HELP
    )]
    Register(McpRegisterArgs),
    #[command(
        name = "probe",
        about = "Run a one-shot health probe for registered MCP services",
        after_help = MCP_AFTER_HELP
    )]
    Probe(McpProbeArgs),
}

#[derive(clap::Args)]
pub(crate) struct McpRegisterArgs {
    #[arg(long, help = "Node home directory. Defaults to ~/.gents")]
    pub(crate) home: Option<PathBuf>,
    #[arg(long, help = "GraphQL endpoint to update instead of local home state")]
    pub(crate) graphql: Option<String>,
    #[arg(
        long,
        help = "Target Node DID; defaults to the Node in the selected home"
    )]
    pub(crate) node_did: Option<String>,
    #[arg(value_name = "SERVICE")]
    pub(crate) service: String,
    #[arg(long, value_name = "URL", help = "Streamable HTTP MCP endpoint")]
    pub(crate) endpoint: String,
    #[arg(long, value_name = "NAME")]
    pub(crate) display_name: Option<String>,
    #[arg(long, value_name = "TEXT")]
    pub(crate) description: Option<String>,
    #[arg(long, value_name = "VERSION", default_value = "unversioned")]
    pub(crate) version: String,
    /// Send this Node's DID to the service (`--send-node-did=false` stops
    /// it). Omitted, a new service does not receive it and a registered one
    /// keeps its setting.
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub(crate) send_node_did: Option<bool>,
    /// Enable the service, or disable it with `--enabled=false`. Omitted, a
    /// new service starts enabled and a registered one keeps its state.
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub(crate) enabled: Option<bool>,
}

#[derive(clap::Args)]
pub(crate) struct McpProbeArgs {
    #[arg(long, help = "Node home directory. Defaults to ~/.gents")]
    pub(crate) home: Option<PathBuf>,
    #[arg(
        long,
        help = "GraphQL endpoint to read registry rows instead of local home state"
    )]
    pub(crate) graphql: Option<String>,
    #[arg(
        long,
        help = "Target Node DID; defaults to the Node in the selected home"
    )]
    pub(crate) node_did: Option<String>,
    #[arg(long, action = ArgAction::SetTrue, help = "Probe every enabled MCP service")]
    pub(crate) all: bool,
    #[arg(long, default_value = "5s", value_name = "DURATION")]
    pub(crate) timeout: String,
    #[arg(long, value_enum, default_value_t = TextJsonOutputFormat::Text)]
    pub(crate) output: TextJsonOutputFormat,
    #[arg(value_name = "SERVICE")]
    pub(crate) service: Option<String>,
}

#[derive(Subcommand)]
pub(crate) enum FleetCommand {
    #[command(
        name = "slots",
        about = "Show derived fleet slot usage from the live runtime HTTP API",
        after_help = FLEET_AFTER_HELP
    )]
    Slots(FleetSlotsArgs),
}

#[derive(clap::Args)]
pub(crate) struct BackgroundListArgs {
    #[arg(long, help = "Node home directory. Defaults to ~/.gents")]
    pub(crate) home: Option<PathBuf>,
    #[arg(long, help = "GraphQL endpoint to read instead of local home state")]
    pub(crate) graphql: Option<String>,
    #[arg(
        long = "request",
        value_name = "ID",
        help = "Only show backgrounded tools for this parent request"
    )]
    pub(crate) request_id: Option<String>,
    #[arg(
        long,
        value_name = "STATE",
        help = "Only show tool calls whose displayed state matches this value"
    )]
    pub(crate) state: Option<String>,
    #[arg(
        long,
        value_name = "DURATION",
        help = "Only show calls older than this duration, e.g. 30s, 5m, 2h"
    )]
    pub(crate) age_gt: Option<String>,
    #[arg(long, value_enum, default_value_t = TableJsonOutputFormat::Table)]
    pub(crate) output: TableJsonOutputFormat,
}

#[derive(clap::Args)]
pub(crate) struct FleetSlotsArgs {
    #[arg(long, help = "Node home directory. Defaults to ~/.gents")]
    pub(crate) home: Option<PathBuf>,
    #[arg(long, help = "GraphQL endpoint for the live runtime")]
    pub(crate) graphql: Option<String>,
}

pub(crate) use gents_client_ops::args::StatusArgs;

#[derive(clap::Args)]
pub(crate) struct QueryArgs {
    #[arg(long, help = "BM25 keyword terms for search")]
    pub(crate) text: Option<String>,
    #[arg(long = "search-field", help = "String field to search (repeatable)")]
    pub(crate) search_fields: Vec<String>,
    #[arg(value_parser=["find","fields","count","search","explain","help"])]
    pub(crate) verb: Option<String>,
    #[arg(long, value_parser=["simple","execute"], help="Explain mode: simple inspects; execute measures the bounded read")]
    pub(crate) mode: Option<String>,
    #[arg(long, help = "Order as JSON, e.g. [{\"priority\":\"ASC\"}]")]
    pub(crate) order: Option<String>,
    #[arg(long, help = "Rows to skip, maximum 100000")]
    pub(crate) offset: Option<u32>,
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long, help = "Collection (GraphQL type) to read, e.g. AgentRequest")]
    pub(crate) collection: Option<String>,
    #[arg(
        long = "field",
        help = "Field to return (repeatable); at least one is required"
    )]
    pub(crate) fields: Vec<String>,
    #[arg(
        long,
        help = r#"DefraDB filter as JSON, e.g. '{"status":{"_eq":"completed"}}'"#
    )]
    pub(crate) filter: Option<String>,
    #[arg(
        long,
        help = "Recover a String field page as JSON (doc_id, field, offset_bytes, expected_hash)"
    )]
    pub(crate) field_page: Option<String>,
    #[arg(
        long,
        help = "find: add _signer {created, latest, writers, unsigned}, the DIDs whose verified signatures wrote each document's versions"
    )]
    pub(crate) signer: bool,
    #[arg(
        long,
        help = "Maximum rows (find defaults to 50; search to 10; maximum 1000); String fields are capped at 2000 bytes"
    )]
    pub(crate) limit: Option<u32>,
    #[arg(
        long = "allow-collection",
        help = "Restrict the query to these collections (repeatable); omit for all"
    )]
    pub(crate) allow_collections: Vec<String>,
}

#[derive(clap::Args)]
pub(crate) struct ExportArgs {
    #[arg(value_name = "COLLECTION", conflicts_with = "all_app_collections")]
    pub(crate) collections: Vec<String>,
    #[arg(long, conflicts_with = "collections")]
    pub(crate) all_app_collections: bool,
    #[arg(long, required = true, help = "Write full values as JSON Lines")]
    pub(crate) jsonl: bool,
    #[arg(long, default_value = "gents-export")]
    pub(crate) output_dir: PathBuf,
    #[arg(long, help = "Apply this JSON filter to each collection")]
    pub(crate) filter: Option<String>,
    #[arg(long, help = "Node home directory. Defaults to ~/.gents")]
    pub(crate) home: Option<PathBuf>,
}

#[derive(clap::Args)]
pub(crate) struct WriteArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(
        long,
        help = "Structured write tool call as JSON; argv:[help] lists syntax"
    )]
    pub(crate) call: String,
    #[arg(
        long = "allow-collection",
        required = true,
        help = "Exact application collection grant (repeatable)"
    )]
    pub(crate) collections: Vec<String>,
}

#[derive(Subcommand)]
pub(crate) enum DocumentCommand {
    #[command(
        about = "Create one document in a collection and print its document id",
        long_about = "Create one application document using the held User identity. Supply the locally authored schema for the collection; remote schema observations cannot authorize signing."
    )]
    Create(DocumentCreateArgs),
}

#[derive(clap::Args)]
pub(crate) struct DocumentCreateArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long, help = "GraphQL endpoint for the live runtime")]
    pub(crate) graphql: Option<String>,
    #[arg(long, help = "Locally authored SDL for the application collection")]
    pub(crate) schema: PathBuf,
    #[arg(
        long = "policy",
        value_name = "PATH",
        help = "Locally authored application policy JSON used to resolve @policy(id: \"$PolicyName\") placeholders in --schema (repeatable)"
    )]
    pub(crate) policies: Vec<PathBuf>,
    #[arg(
        value_name = "COLLECTION",
        help = "Collection (GraphQL type), e.g. Goal"
    )]
    pub(crate) collection: String,
    #[arg(
        long,
        help = r#"Document fields as a JSON object, e.g. '{"goal_id":"g1","status":"active"}'"#
    )]
    pub(crate) json: String,
}

#[derive(Subcommand)]
pub(crate) enum ClientAccessCommand {
    #[command(about = "List client runtime access requests for a node")]
    List(ClientAccessListArgs),
    #[command(about = "Approve a pending client runtime access request")]
    Approve(ClientAccessDecideArgs),
    #[command(about = "Deny (reject) a pending client runtime access request")]
    Deny(ClientAccessDecideArgs),
    #[command(about = "Revoke an approved client runtime access request")]
    Revoke(ClientAccessDecideArgs),
}

#[derive(clap::Args)]
pub(crate) struct ClientAccessListArgs {
    #[arg(long, help = "Node home directory. Defaults to ~/.gents")]
    pub(crate) home: Option<PathBuf>,
    #[arg(long, help = "GraphQL endpoint for the live runtime")]
    pub(crate) graphql: Option<String>,
    #[arg(
        long,
        help = "Target Node DID; defaults to the Node in the selected home"
    )]
    pub(crate) node_did: Option<String>,
    #[arg(long, value_enum, default_value_t = TableJsonOutputFormat::Table)]
    pub(crate) output: TableJsonOutputFormat,
}

#[derive(clap::Args)]
pub(crate) struct ClientAccessDecideArgs {
    #[arg(
        value_name = "REQUEST_ID_OR_CLIENT_DID",
        help = "Request ID or client DID shown by `gents runtime client-access list`"
    )]
    pub(crate) target: String,
    #[arg(long, help = "Node home directory. Defaults to ~/.gents")]
    pub(crate) home: Option<PathBuf>,
    #[arg(long, help = "GraphQL endpoint for the live runtime")]
    pub(crate) graphql: Option<String>,
    #[arg(
        long,
        help = "Target Node DID; defaults to the Node in the selected home"
    )]
    pub(crate) node_did: Option<String>,
    #[arg(long, value_enum, default_value_t = TextJsonOutputFormat::Json)]
    pub(crate) output: TextJsonOutputFormat,
}
