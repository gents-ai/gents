use std::path::PathBuf;

use clap::{Args, Subcommand};

#[derive(Subcommand)]
pub(crate) enum ExportCommand {
    #[command(about = "Export native and imported sessions as scrubbed TRL/LoRA messages JSONL")]
    Dataset(ExportDatasetArgs),
}

#[derive(Args)]
pub(crate) struct ExportDatasetArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long)]
    pub(crate) node_did: Option<String>,
    /// Output JSONL file path. When omitted (and not --dry-run), JSONL rows stream to stdout.
    #[arg(long, value_name = "PATH")]
    pub(crate) out: Option<PathBuf>,
    /// Write a Hugging Face dataset card README.md alongside the export.
    #[arg(long, value_name = "PATH")]
    pub(crate) dataset_card: Option<PathBuf>,
    /// Filter by session source (repeatable): native, claude, codex, agy, grok, omp. Defaults to all.
    #[arg(long = "source", value_name = "SOURCE")]
    pub(crate) sources: Vec<String>,
    /// Require sessions to have these tags (repeatable, case-insensitive).
    #[arg(long = "tag", value_name = "TAG")]
    pub(crate) tags: Vec<String>,
    /// Filter to sessions whose model name contains this substring.
    #[arg(long, value_name = "MODEL")]
    pub(crate) model: Option<String>,
    /// Filter to sessions whose repo, project path, title, or tag contains this substring.
    #[arg(long, value_name = "PROJECT")]
    pub(crate) project: Option<String>,
    /// Filter to sessions owned by this agent DID.
    #[arg(long, value_name = "AGENT_DID")]
    pub(crate) agent: Option<String>,
    /// Include sessions created on or after this ISO-8601 timestamp or date prefix.
    #[arg(long, value_name = "ISO8601")]
    pub(crate) since: Option<String>,
    /// Include sessions created on or before this ISO-8601 timestamp or date prefix.
    #[arg(long, value_name = "ISO8601")]
    pub(crate) until: Option<String>,
    /// Minimum completed user+assistant exchanges required per session.
    #[arg(long, default_value_t = 1)]
    pub(crate) min_turns: usize,
    /// Export only sessions verified by passing EvalVerdict or AgentMemoryOutcome rows.
    #[arg(long)]
    pub(crate) only_verified: bool,
    /// Exclude archived sessions (by default archived sessions are included so imported history exports seamlessly).
    #[arg(long)]
    pub(crate) exclude_archived: bool,
    /// Include assistant reasoning text blocks in exported messages.
    #[arg(long)]
    pub(crate) include_reasoning: bool,
    /// Omit tool calls and tool outputs from exported messages.
    #[arg(long)]
    pub(crate) no_tool_calls: bool,
    /// Maximum number of candidate sessions to process.
    #[arg(long)]
    pub(crate) limit: Option<usize>,
    /// Run filtering and secret/PII scrubbing without writing output files.
    #[arg(long)]
    pub(crate) dry_run: bool,
}
