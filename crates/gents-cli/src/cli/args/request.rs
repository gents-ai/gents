use std::path::PathBuf;

use clap::Subcommand;

use super::ConfigShowArgs;
use crate::cli::output_format::{
    TableJsonNdjsonOutputFormat, TableJsonOutputFormat, TextJsonOutputFormat,
};

#[derive(Subcommand)]
pub(crate) enum RequestCommand {
    #[command(
        about = "Send a message at the next safe step and optionally wait for its canonical terminal output"
    )]
    Submit(RequestSubmitArgs),
    #[command(about = "Show a stored AgentRequest document")]
    Show(RequestShowArgs),
    #[command(about = "Signal interrupt on an in-flight request (idempotent latch)")]
    Interrupt(RequestInterruptArgs),
    #[command(
        about = "Stop pending requests that an event or schedule trigger caused",
        long_about = "Stop pending requests that an event or schedule trigger caused, oldest first. Each request is interrupted before its claim, in its own transaction, and opens no session. Requests already running, manual runs and messages are left. Disable the trigger first so that it fires no more; when the output says more are pending, run the same command again."
    )]
    StopBacklog(RequestStopBacklogArgs),
    #[command(about = "Inspect pending user messages and their physical queue identities")]
    Pending(RequestPendingArgs),
    #[command(about = "Replace a pending message with newly signed text")]
    EditPending(RequestEditPendingArgs),
    #[command(about = "Remove adjacent pending messages")]
    RemovePending(RequestRemovePendingArgs),
    #[command(about = "Reorder adjacent pending messages through signed replacements")]
    ReorderPending(RequestReorderPendingArgs),
    #[command(about = "Resend a failed or stale-dead request in a fresh session")]
    Resend(RequestResendArgs),
}

#[derive(clap::Args)]
pub(crate) struct RequestPendingArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long)]
    pub(crate) node_did: Option<String>,
    #[arg(long)]
    pub(crate) session_id: String,
    #[arg(long, value_enum, default_value_t = TextJsonOutputFormat::Text)]
    pub(crate) output: TextJsonOutputFormat,
}

#[derive(clap::Args)]
pub(crate) struct RequestPendingMutationArgs {
    #[command(flatten)]
    pub(crate) scope: RequestPendingArgs,
    #[arg(long = "expected-request-doc-id", required = true, action = clap::ArgAction::Append,
        help = "Every physical ID from `utils debug request pending`, in its observed order; repeat for each entry")]
    pub(crate) expected_request_doc_ids: Vec<String>,
}

#[derive(clap::Args)]
pub(crate) struct RequestEditPendingArgs {
    #[command(flatten)]
    pub(crate) queue: RequestPendingMutationArgs,
    #[arg(long)]
    pub(crate) request_doc_id: String,
    #[arg(
        long,
        required_unless_present = "content_file",
        conflicts_with = "content_file"
    )]
    pub(crate) content: Option<String>,
    #[arg(long, required_unless_present = "content", conflicts_with = "content")]
    pub(crate) content_file: Option<PathBuf>,
}

#[derive(clap::Args)]
pub(crate) struct RequestRemovePendingArgs {
    #[command(flatten)]
    pub(crate) queue: RequestPendingMutationArgs,
    #[arg(long = "request-doc-id", required = true, action = clap::ArgAction::Append)]
    pub(crate) request_doc_ids: Vec<String>,
}

#[derive(clap::Args)]
pub(crate) struct RequestReorderPendingArgs {
    #[command(flatten)]
    pub(crate) queue: RequestPendingMutationArgs,
    #[arg(long = "request-doc-id", required = true, action = clap::ArgAction::Append,
        help = "Selected adjacent physical IDs in the desired order; repeat for each entry")]
    pub(crate) request_doc_ids: Vec<String>,
}

#[derive(clap::Args)]
pub(crate) struct RequestSubmitArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long)]
    pub(crate) node_did: Option<String>,
    #[arg(long)]
    pub(crate) content: Option<String>,
    #[arg(long = "content-file")]
    pub(crate) content_file: Option<PathBuf>,
    #[arg(long)]
    pub(crate) session_id: Option<String>,
    #[arg(
        long = "request-id",
        value_name = "ID",
        requires = "session_id",
        help = "An ID you choose for this request. Sending again with the same ID and --session-id returns the first request instead of sending twice, whatever became of it"
    )]
    pub(crate) request_id: Option<String>,
    #[arg(long)]
    pub(crate) agent_did: Option<String>,
    /// Canonical request input JSON (skills, cwd, title, and queue settings).
    #[arg(long)]
    pub(crate) input: Option<String>,
    /// Turns this request may take. Absence inherits the agent's ceiling, and a
    /// higher value is clamped to it.
    #[arg(long = "max-turns", value_name = "TURNS")]
    pub(crate) max_turns: Option<u32>,
    /// Tool calls this run may make without a file write: it is reminded at this many and ended at twice as many. Writes made through bash do not count
    #[arg(long = "write-within", value_name = "CALLS")]
    pub(crate) write_within: Option<u32>,
    #[arg(
        long = "valid-until",
        help = "TTL for this request (e.g. 30s, 5m, 2h, 1d). Default: 5m, or none with --steer. Use \"none\" or 0 to disable."
    )]
    pub(crate) valid_until: Option<String>,
    #[arg(
        long,
        help = "Steer the running turn instead of queueing after it. It waits until that turn reads it between tool calls; if the turn ends first, it runs as its own turn"
    )]
    pub(crate) steer: bool,
    #[arg(long = "output-file")]
    pub(crate) output_file: Option<PathBuf>,
    #[arg(long, default_value_t = false)]
    pub(crate) no_wait: bool,
    #[arg(long, default_value_t = crate::DEFAULT_INTERACTIVE_WAIT_TIMEOUT_SECS)]
    pub(crate) timeout_secs: u64,
    #[arg(long, default_value_t = 1)]
    pub(crate) poll_secs: u64,
}

#[derive(clap::Args)]
pub(crate) struct RequestStopBacklogArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long)]
    pub(crate) node_did: Option<String>,
    #[arg(long, help = "Stop the requests this trigger caused")]
    pub(crate) trigger_id: Option<String>,
    #[arg(long, help = "Stop the requests of this agent")]
    pub(crate) agent_did: Option<String>,
    #[arg(
        long,
        default_value_t = gents_protocol::operations::request::BacklogStopInput::DEFAULT_LIMIT,
        help = "Most requests to attempt in this run"
    )]
    pub(crate) limit: u64,
    #[arg(
        long,
        value_enum,
        default_value_t = TextJsonOutputFormat::Text,
        help = "Output format; use json for scripts"
    )]
    pub(crate) output: TextJsonOutputFormat,
}

#[derive(clap::Args)]
pub(crate) struct RequestInterruptArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long)]
    pub(crate) node_did: Option<String>,
    #[arg(long, default_value_t = false)]
    pub(crate) wait: bool,
    #[arg(
        long,
        value_name = "DURATION",
        default_value = "30s",
        help = "Maximum time to wait for a terminal request state when --wait is set"
    )]
    pub(crate) timeout: String,
    #[arg(
        long,
        value_enum,
        default_value_t = TextJsonOutputFormat::Text,
        help = "Output format; use json for scripts"
    )]
    pub(crate) output: TextJsonOutputFormat,
    #[arg(long = "request-id")]
    pub(crate) request_id_flag: Option<String>,
    #[arg(value_name = "REQUEST_ID")]
    pub(crate) request_id: Option<String>,
}

#[derive(clap::Args)]
pub(crate) struct RequestResendArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long)]
    pub(crate) node_did: Option<String>,
    #[arg(long = "request-id")]
    pub(crate) request_id_flag: Option<String>,
    #[arg(value_name = "REQUEST_ID")]
    pub(crate) request_id: Option<String>,
    #[arg(long = "output-file")]
    pub(crate) output_file: Option<PathBuf>,
    #[arg(long, default_value_t = false)]
    pub(crate) no_wait: bool,
    #[arg(long, default_value_t = crate::DEFAULT_INTERACTIVE_WAIT_TIMEOUT_SECS)]
    pub(crate) timeout_secs: u64,
    #[arg(long, default_value_t = 1)]
    pub(crate) poll_secs: u64,
}

#[derive(clap::Args)]
pub(crate) struct RequestShowArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long)]
    pub(crate) node_did: Option<String>,
    #[arg(long = "output", value_enum, default_value_t = TextJsonOutputFormat::Text)]
    pub(crate) output: TextJsonOutputFormat,
    #[arg(long = "request-id")]
    pub(crate) request_id_flag: Option<String>,
    #[arg(value_name = "REQUEST_ID")]
    pub(crate) request_id: Option<String>,
}

#[derive(Subcommand)]
pub(crate) enum SessionCommand {
    #[command(about = "List AgentSession documents")]
    List(SessionListArgs),
    #[command(about = "Show an AgentSession document")]
    Show(ConfigShowArgs),
    #[command(about = "Read a session's messages, native or imported")]
    Transcript(SessionTranscriptArgs),
    #[command(about = "Fork an existing session at a user-turn boundary")]
    Fork(SessionForkArgs),
    #[command(about = "Build or backfill hybrid BM25 + vector search chunks for native sessions")]
    Reindex(SessionReindexArgs),
    #[command(about = "List finished sessions that could be deleted; deletes nothing")]
    Prune(SessionPruneArgs),
    #[command(about = "Grant, revoke, or list access to one session")]
    Access {
        #[command(subcommand)]
        command: SessionAccessCommand,
    },
}

#[derive(Subcommand)]
pub(crate) enum SessionAccessCommand {
    #[command(about = "Grant a DID reader or replier access to one session")]
    Grant(SessionAccessArgs),
    #[command(about = "Revoke a DID's reader or replier access to one session")]
    Revoke(SessionAccessArgs),
    #[command(about = "List session access grants")]
    List(SessionAccessListArgs),
}

#[derive(clap::Args)]
pub(crate) struct SessionAccessArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long)]
    pub(crate) node_did: Option<String>,
    #[arg(long)]
    pub(crate) session: String,
    #[arg(long)]
    pub(crate) requester_did: Option<String>,
    #[arg(long = "did", value_name = "DID")]
    pub(crate) subject_did: String,
    #[arg(long, value_parser = ["reader", "replier"])]
    pub(crate) role: String,
}

#[derive(clap::Args)]
pub(crate) struct SessionAccessListArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long, requires = "session")]
    pub(crate) node_did: Option<String>,
    #[arg(long)]
    pub(crate) session: Option<String>,
    #[arg(long, requires = "session")]
    pub(crate) requester_did: Option<String>,
    #[arg(long)]
    pub(crate) include_revoked: bool,
}

#[derive(clap::Args)]
pub(crate) struct SessionListArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long, value_enum, default_value_t = TableJsonNdjsonOutputFormat::Table)]
    pub(crate) output: TableJsonNdjsonOutputFormat,
    #[arg(long, help = "Include archived sessions")]
    pub(crate) include_archived: bool,
    #[arg(
        long,
        value_name = "rfc3339",
        help = "Only sessions created after this RFC 3339 timestamp"
    )]
    pub(crate) since: Option<String>,
    #[arg(
        long,
        value_name = "n",
        default_value_t = 50,
        help = "Maximum sessions to list; 0 for all"
    )]
    pub(crate) limit: u32,
}

#[derive(clap::Args)]
pub(crate) struct SessionPruneArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    /// Only sessions without activity for at least this long (`7d`, `36h`).
    #[arg(long, value_parser = super::eval::parse_age)]
    pub(crate) older_than: std::time::Duration,
    /// Show the list. Required, because deleting is not available yet.
    #[arg(long)]
    pub(crate) dry_run: bool,
    /// Also list the sessions that stay, each with its reason.
    #[arg(long)]
    pub(crate) all: bool,
}

#[derive(clap::Args)]
pub(crate) struct SessionTranscriptArgs {
    #[arg(value_name = "SESSION_ID")]
    pub(crate) session_id: String,
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(
        long,
        value_name = "n",
        help = "Messages on this page, up to 50 [default: 10]"
    )]
    pub(crate) limit: Option<u32>,
    #[arg(long, help = "Read the newest messages instead of the first")]
    pub(crate) tail: bool,
    #[arg(long, value_name = "SEQUENCE", help = "First message to read")]
    pub(crate) from_sequence: Option<u32>,
    #[arg(long, value_name = "SEQUENCE", help = "Last message to read")]
    pub(crate) to_sequence: Option<u32>,
    #[arg(
        long,
        value_name = "rfc3339",
        help = "Only messages from this time on, to the second"
    )]
    pub(crate) since: Option<String>,
    #[arg(
        long,
        value_name = "rfc3339",
        help = "Only messages before this time, to the second"
    )]
    pub(crate) until: Option<String>,
    #[arg(long, help = "Continue after an earlier page, from its next cursor")]
    pub(crate) cursor: Option<String>,
    #[arg(long = "output", value_enum, default_value_t = TextJsonOutputFormat::Text)]
    pub(crate) output: TextJsonOutputFormat,
}

#[derive(clap::Args)]
pub(crate) struct SessionForkArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(
        long,
        help = "GraphQL endpoint for forking through a running runtime instead of opening local state"
    )]
    pub(crate) graphql: Option<String>,
    #[arg(
        long,
        help = "Override the caller node DID (defaults to local identity)"
    )]
    pub(crate) node_did: Option<String>,
    #[arg(
        long,
        help = "Exact source requester DID; omit for a session with no requester"
    )]
    pub(crate) requester_did: Option<String>,
    #[arg(long, value_name = "SOURCE_SESSION_ID")]
    pub(crate) from: String,
    #[arg(
        long,
        value_name = "N",
        help = "0-based user-turn index; fork cuts before this user message"
    )]
    pub(crate) at_user_turn: u32,
    #[arg(
        long,
        help = "Target agent_did for the child; omit to inherit the parent's agent"
    )]
    pub(crate) agent: Option<String>,
}

#[derive(clap::Args)]
pub(crate) struct SessionReindexArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(
        long,
        help = "GraphQL endpoint for reindexing through a running runtime instead of opening local state"
    )]
    pub(crate) graphql: Option<String>,
    #[arg(
        long,
        help = "Override the target node DID (defaults to local identity)"
    )]
    pub(crate) node_did: Option<String>,
    #[arg(
        long,
        value_name = "SESSION_ID",
        help = "Reindex a single session by logical session_id"
    )]
    pub(crate) session: Option<String>,
    #[arg(long, help = "Include archived sessions when scanning all sessions")]
    pub(crate) include_archived: bool,
    #[arg(
        long,
        help = "Include externally imported sessions when repairing missing search chunks"
    )]
    pub(crate) include_imported: bool,
    #[arg(long, value_enum, default_value_t = TableJsonOutputFormat::Json)]
    pub(crate) output: TableJsonOutputFormat,
}

#[derive(Subcommand)]
pub(crate) enum ResponseCommand {
    #[command(about = "Show the selected canonical terminal output for a request")]
    Show(ResponseShowArgs),
    #[command(
        about = "Wait until a request reaches terminal state with canonical terminal output"
    )]
    Wait(ResponseWaitArgs),
}

#[derive(clap::Args)]
pub(crate) struct ResponseShowArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long)]
    pub(crate) node_did: Option<String>,
    #[arg(long = "request-id")]
    pub(crate) request_id_flag: Option<String>,
    #[arg(value_name = "REQUEST_ID")]
    pub(crate) request_id: Option<String>,
}

#[derive(clap::Args)]
pub(crate) struct ResponseWaitArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long)]
    pub(crate) node_did: Option<String>,
    #[arg(long = "request-id")]
    pub(crate) request_id_flag: Option<String>,
    #[arg(value_name = "REQUEST_ID")]
    pub(crate) request_id: Option<String>,
    #[arg(long, default_value_t = crate::DEFAULT_INTERACTIVE_WAIT_TIMEOUT_SECS)]
    pub(crate) timeout_secs: u64,
    #[arg(long, default_value_t = 1)]
    pub(crate) poll_secs: u64,
}
