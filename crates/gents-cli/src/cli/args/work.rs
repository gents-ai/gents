use std::path::PathBuf;

use clap::{Subcommand, ValueEnum};

use super::{ScopeArgs, ACCOUNT_PROVIDERS};
use crate::cli::output_format::OutputFormat;

#[derive(Subcommand)]
pub(crate) enum JobCommand {
    #[command(about = "List plugin jobs, newest first")]
    List(JobListArgs),
    #[command(about = "Show one plugin job: its state, outcome, phases, children and next calls")]
    Show(JobShowArgs),
    #[command(
        about = "Follow one plugin job until it ends, is paused or awaits an answer; needs a running server"
    )]
    Watch(JobWatchArgs),
    #[command(about = "Stop one plugin job and interrupt its children; needs a running server")]
    Stop(JobControlArgs),
    #[command(about = "Pause one plugin job and interrupt its children; needs a running server")]
    Pause(JobControlArgs),
    #[command(
        about = "Turn a finished dynamic workflow run into an installed tool, wired into an agent"
    )]
    Promote(JobPromoteArgs),
}

#[derive(Clone, Copy, clap::ValueEnum)]
#[value(rename_all = "snake_case")]
pub(crate) enum JobStateArg {
    Running,
    Paused,
    AwaitingUser,
    Completed,
    Failed,
    Cancelled,
    TimedOut,
    All,
}

#[derive(clap::Args)]
pub(crate) struct JobListArgs {
    #[command(flatten)]
    pub(crate) scope: ScopeArgs,
    #[arg(long, value_name = "SESSION_ID", help = "Only jobs of this session")]
    pub(crate) session: Option<String>,
    #[arg(
        long,
        value_enum,
        value_name = "STATE",
        help = "Only jobs in this state; repeatable, or `all`. Defaults to running, paused and awaiting_user"
    )]
    pub(crate) state: Vec<JobStateArg>,
    #[arg(long, value_name = "NS/NAME", help = "Only jobs of this plugin")]
    pub(crate) plugin: Option<String>,
    #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
    pub(crate) output: OutputFormat,
}

#[derive(clap::Args)]
pub(crate) struct JobShowArgs {
    #[command(flatten)]
    pub(crate) scope: ScopeArgs,
    #[arg(help = "A job address (SESSION_ID:TOOL_CALL_ID), a tool call id or a handle")]
    pub(crate) selector: String,
    #[arg(
        long,
        value_name = "SESSION_ID",
        help = "Resolve a handle within this session"
    )]
    pub(crate) session: Option<String>,
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    pub(crate) output: OutputFormat,
}

#[derive(clap::Args)]
pub(crate) struct JobControlArgs {
    #[command(flatten)]
    pub(crate) scope: ScopeArgs,
    #[arg(help = "A job address (SESSION_ID:TOOL_CALL_ID), a tool call id or a handle")]
    pub(crate) selector: String,
    #[arg(
        long,
        value_name = "SESSION_ID",
        help = "Resolve a handle within this session"
    )]
    pub(crate) session: Option<String>,
}

pub(crate) use gents_client_ops::args::JobPromoteArgs;

#[derive(clap::Args)]
pub(crate) struct JobWatchArgs {
    #[command(flatten)]
    pub(crate) scope: ScopeArgs,
    #[arg(help = "A job address (SESSION_ID:TOOL_CALL_ID), a tool call id or a handle")]
    pub(crate) selector: String,
    #[arg(
        long,
        value_name = "SESSION_ID",
        help = "Resolve a handle within this session"
    )]
    pub(crate) session: Option<String>,
    #[arg(
        long,
        help = "Print nothing until the job ends, then one JSON line; exit 0 completed, 3 paused or awaiting_user, 1 failed, cancelled or timed_out, 4 not observable"
    )]
    pub(crate) until_terminal: bool,
    #[arg(long, default_value_t = 1_000)]
    pub(crate) interval_ms: u64,
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    pub(crate) output: OutputFormat,
}

#[derive(Subcommand)]
pub(crate) enum GoalCommand {
    #[command(about = "Show the durable goal for a session")]
    Show(GoalShowArgs),
    #[command(about = "Start a session's goal with its first request")]
    Start(GoalStartArgs),
    #[command(about = "Update the durable goal for a session")]
    Set(GoalSetArgs),
    #[command(
        about = "Set what a blocked report does and the goal's ceilings; the goal's Agent cannot change these"
    )]
    Policy(GoalPolicyArgs),
    #[command(about = "Resume a goal and atomically enqueue its continuation")]
    ResumeRequest(GoalResumeArgs),
    #[command(
        about = "Move the profile a usage limit stopped to another account, then resume the goal"
    )]
    ResumeOn(GoalResumeOnArgs),
    #[command(about = "Delete the durable goal for a session")]
    Clear(GoalShowArgs),
}

#[derive(clap::Args)]
pub(crate) struct GoalScopeArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long, help = "GraphQL endpoint for a running runtime")]
    pub(crate) graphql: Option<String>,
    #[arg(
        long,
        help = "Override the goal owner DID (defaults to local identity)"
    )]
    pub(crate) node_did: Option<String>,
    #[arg(long, value_name = "SESSION_ID")]
    pub(crate) session: String,
}

#[derive(clap::Args)]
pub(crate) struct GoalShowArgs {
    #[command(flatten)]
    pub(crate) scope: GoalScopeArgs,
    #[arg(long, value_enum, default_value_t = OutputFormat::Json)]
    pub(crate) output: OutputFormat,
}

#[derive(clap::Args)]
pub(crate) struct GoalResumeArgs {
    #[command(flatten)]
    pub(crate) scope: GoalScopeArgs,
    #[arg(
        long,
        value_name = "REQUEST_ID",
        help = "Terminal predecessor; reuse this ID when retrying the same resume"
    )]
    pub(crate) from: String,
    #[arg(long, value_enum, default_value_t = OutputFormat::Json)]
    pub(crate) output: OutputFormat,
}

#[derive(clap::Args)]
pub(crate) struct GoalResumeOnArgs {
    #[arg(
        help = "The account to move to: its label, credential_id or account_ref, or an API-key \
                backend's id or name"
    )]
    pub(crate) account: String,
    #[command(flatten)]
    pub(crate) scope: GoalScopeArgs,
    #[arg(
        long,
        value_name = "REQUEST_ID",
        help = "The request the usage limit stopped; reuse this ID when retrying"
    )]
    pub(crate) from: String,
    #[arg(long, value_parser = ACCOUNT_PROVIDERS, help = "Narrows the account to this sign-in provider")]
    pub(crate) provider: Option<String>,
    /// Also move the other profiles of the profile's agents on the same account.
    #[arg(long)]
    pub(crate) with_compaction: bool,
    #[arg(long, value_enum, default_value_t = OutputFormat::Json)]
    pub(crate) output: OutputFormat,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum GoalStatusArg {
    Active,
    Paused,
    Blocked,
    Complete,
}

#[derive(clap::Args)]
pub(crate) struct GoalStartArgs {
    #[command(flatten)]
    pub(crate) scope: GoalScopeArgs,
    #[arg(long, help = "Goal objective; also the first request's message")]
    pub(crate) objective: String,
    #[arg(long, value_name = "TOKENS", help = "Positive charged-token budget")]
    pub(crate) token_budget: Option<i64>,
    #[arg(long, value_enum, default_value_t = OutputFormat::Json)]
    pub(crate) output: OutputFormat,
}

#[derive(clap::Args)]
pub(crate) struct GoalSetArgs {
    #[command(flatten)]
    pub(crate) scope: GoalScopeArgs,
    #[arg(long, help = "Goal objective")]
    pub(crate) objective: Option<String>,
    #[arg(long, value_enum)]
    pub(crate) status: Option<GoalStatusArg>,
    #[arg(long, value_name = "TOKENS", help = "Positive charged-token budget")]
    pub(crate) token_budget: Option<i64>,
    #[arg(
        long,
        conflicts_with = "token_budget",
        help = "Remove the charged-token budget"
    )]
    pub(crate) clear_token_budget: bool,
    #[arg(
        long,
        value_name = "on|off",
        value_parser = clap::builder::BoolishValueParser::new(),
        help = "Resume a usage-limited goal by itself at the reset the provider reported"
    )]
    pub(crate) auto_resume: Option<bool>,
    #[arg(long, value_enum, default_value_t = OutputFormat::Json)]
    pub(crate) output: OutputFormat,
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub(crate) enum OnBlockedArg {
    /// One blocked report pauses the goal (the default).
    StopFirst,
    /// The first report gets one confirmation turn; a second pauses the goal.
    ConfirmOnce,
    /// Reports are kept for you and the goal continues; it still pauses when
    /// turns stop making progress or a limit is reached.
    KeepTrying,
}

impl From<OnBlockedArg> for gents_protocol::goal::OnBlocked {
    fn from(value: OnBlockedArg) -> Self {
        match value {
            OnBlockedArg::StopFirst => Self::StopFirst,
            OnBlockedArg::ConfirmOnce => Self::ConfirmOnce,
            OnBlockedArg::KeepTrying => Self::KeepTrying,
        }
    }
}

#[derive(clap::Args)]
pub(crate) struct GoalPolicyArgs {
    #[command(flatten)]
    pub(crate) scope: GoalScopeArgs,
    #[arg(
        long,
        value_enum,
        help = "What one blocked report from the goal's Agent does"
    )]
    pub(crate) on_blocked: Option<OnBlockedArg>,
    #[arg(
        long,
        value_parser = clap::value_parser!(i64).range(1..),
        conflicts_with = "clear_token_ceiling",
        help = "Charged tokens the goal may spend, whatever budget its Agent sets"
    )]
    pub(crate) token_ceiling: Option<i64>,
    #[arg(long)]
    pub(crate) clear_token_ceiling: bool,
    #[arg(
        long,
        value_parser = clap::value_parser!(i64).range(1..),
        conflicts_with = "clear_turn_ceiling",
        help = "Goal turns the goal may take before its wrap-up turn"
    )]
    pub(crate) turn_ceiling: Option<i64>,
    #[arg(long)]
    pub(crate) clear_turn_ceiling: bool,
    #[arg(
        long,
        value_name = "on|off",
        value_parser = clap::builder::BoolishValueParser::new(),
        help = "Lift both ceilings without forgetting them"
    )]
    pub(crate) lifted: Option<bool>,
    #[arg(long, value_enum, default_value_t = OutputFormat::Json)]
    pub(crate) output: OutputFormat,
}

#[derive(Subcommand)]
pub(crate) enum MailboxCommand {
    #[command(about = "List open mailbox items for the local node")]
    List(MailboxListArgs),
    #[command(about = "Show one mailbox item")]
    Show(MailboxItemArgs),
    #[command(about = "Dismiss one open mailbox item as its owner")]
    Dismiss(MailboxItemArgs),
    #[command(about = "Submit a signed reply using a mailbox item's existing route")]
    Reply(MailboxReplyArgs),
}

#[derive(clap::Args)]
pub(crate) struct MailboxReplyArgs {
    #[command(flatten)]
    pub(crate) item: MailboxItemArgs,
    #[arg(value_name = "MESSAGE")]
    pub(crate) message: String,
}

#[derive(clap::Args)]
pub(crate) struct MailboxAccessArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long, help = "GraphQL endpoint for a running runtime")]
    pub(crate) graphql: Option<String>,
}

#[derive(clap::Args)]
pub(crate) struct MailboxListArgs {
    #[command(flatten)]
    pub(crate) access: MailboxAccessArgs,
    #[arg(long, help = "Include terminal mailbox history")]
    pub(crate) all: bool,
    #[arg(long, value_enum, default_value_t = OutputFormat::Json)]
    pub(crate) output: OutputFormat,
}

#[derive(clap::Args)]
pub(crate) struct MailboxItemArgs {
    #[command(flatten)]
    pub(crate) access: MailboxAccessArgs,
    #[arg(value_name = "DOC_ID")]
    pub(crate) doc_id: String,
    #[arg(long, value_enum, default_value_t = OutputFormat::Json)]
    pub(crate) output: OutputFormat,
}

#[derive(Subcommand)]
pub(crate) enum QuestionCommand {
    #[command(about = "List the open questions Agents asked you")]
    List(QuestionListArgs),
    #[command(about = "Show one question")]
    Show(QuestionItemArgs),
    #[command(about = "Answer a question in the session that asked it")]
    Answer(QuestionAnswerArgs),
}

#[derive(clap::Args)]
pub(crate) struct QuestionAccessArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long, help = "GraphQL endpoint for a running runtime")]
    pub(crate) graphql: Option<String>,
}

#[derive(clap::Args)]
pub(crate) struct QuestionListArgs {
    #[command(flatten)]
    pub(crate) access: QuestionAccessArgs,
    #[arg(long, help = "Include answered and withdrawn questions")]
    pub(crate) all: bool,
    #[arg(
        long,
        help = "Node whose questions to list (default: this home's node)"
    )]
    pub(crate) node_did: Option<String>,
    #[arg(
        long,
        default_value_t = 100,
        help = "Most questions to list, newest first"
    )]
    pub(crate) limit: u64,
    #[arg(long, value_enum, default_value_t = OutputFormat::Json)]
    pub(crate) output: OutputFormat,
}

#[derive(clap::Args)]
pub(crate) struct QuestionItemArgs {
    #[command(flatten)]
    pub(crate) access: QuestionAccessArgs,
    #[arg(value_name = "DOC_ID")]
    pub(crate) doc_id: String,
    #[arg(long, value_enum, default_value_t = OutputFormat::Json)]
    pub(crate) output: OutputFormat,
}

#[derive(clap::Args)]
pub(crate) struct QuestionAnswerArgs {
    #[command(flatten)]
    pub(crate) item: QuestionItemArgs,
    #[arg(
        long = "option",
        value_name = "ID",
        help = "An option to choose (repeat for a multi-select question)"
    )]
    pub(crate) options: Vec<String>,
    #[arg(
        long,
        value_name = "TEXT",
        help = "Free text, where the question allows it"
    )]
    pub(crate) text: Option<String>,
    #[arg(long, help = "Skip an optional question")]
    pub(crate) skip: bool,
    #[arg(long, help = "Print the sent reply without waiting for its outcome")]
    pub(crate) no_wait: bool,
    #[arg(
        long,
        default_value_t = 120,
        help = "Seconds without progress before giving up on the outcome"
    )]
    pub(crate) timeout_secs: u64,
    #[arg(long, default_value_t = 1)]
    pub(crate) poll_secs: u64,
}
