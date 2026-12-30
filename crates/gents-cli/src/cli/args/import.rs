use std::path::PathBuf;

use clap::{Args, Subcommand};
use gents_tools::external_import::registered_adapters;
use gents_tools::external_import::types::ExternalSource;

const OMP_SYNC: &str = "For Oh My Pi, schedule `gents import sync --source omp` to import new and updated conversations.";

fn preview_about() -> String {
    let sources = registered_adapters()
        .iter()
        .map(|adapter| format!("{} ({})", adapter.display_name(), adapter.source().as_str()))
        .collect::<Vec<_>>()
        .join(", ");
    format!("Preview local data from {sources} without writing")
}

fn source_help() -> String {
    let sources = ExternalSource::ALL.map(ExternalSource::as_str).join(", ");
    format!("Sources to scan (repeatable: {sources}). Defaults to all sources.")
}

#[derive(Subcommand)]
pub(crate) enum ImportCommand {
    #[command(alias = "scan", about = preview_about())]
    Preview(ImportRunArgs),
    /// Import discovered environment configuration and/or conversation history
    Apply(ImportApplyArgs),
    /// Incrementally sync new or updated external conversations past stored watermarks
    Sync(ImportApplyArgs),
    /// Show stored ExternalImportCursor counts by source and status
    Status(ImportStatusArgs),
    /// Manage session-end auto-sync hooks for Claude Code, Codex CLI, and Grok CLI
    #[command(after_help = OMP_SYNC)]
    Hook {
        #[command(subcommand)]
        command: ImportHookCommand,
    },
}

#[derive(Subcommand)]
pub(crate) enum ImportHookCommand {
    /// Install session-end auto-sync hooks for external agent CLIs
    #[command(after_help = OMP_SYNC)]
    Install(ImportHookArgs),
    /// Show whether session-end auto-sync hooks are installed
    Status(ImportHookArgs),
    /// Remove Gents session-end auto-sync hooks
    Remove(ImportHookArgs),
}

#[derive(Args, Clone)]
pub(crate) struct ImportHookArgs {
    /// Target sources (claude, codex, grok, or all). Defaults to claude, codex, grok.
    #[arg(value_name = "SOURCE")]
    pub(crate) targets: Vec<String>,
    /// Gents home directory passed to `--home` in the installed hook command
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    /// Path to the `gents` binary invoked by the hook (defaults to `gents` on PATH)
    #[arg(long, default_value = "gents")]
    pub(crate) gents_bin: String,
    /// Overwrite an existing non-Gents Codex `notify` command
    #[arg(long)]
    pub(crate) force: bool,
    /// Override ~/.claude path
    #[arg(long, hide = true)]
    pub(crate) claude_dir: Option<PathBuf>,
    /// Override ~/.codex path
    #[arg(long, hide = true)]
    pub(crate) codex_dir: Option<PathBuf>,
    /// Override ~/.grok path
    #[arg(long, hide = true)]
    pub(crate) grok_dir: Option<PathBuf>,
}

#[derive(Args, Clone)]
pub(crate) struct ImportCommonArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long)]
    pub(crate) node_did: Option<String>,
    #[arg(long = "source", value_name = "SOURCE", help = source_help())]
    pub(crate) sources: Vec<String>,
    /// Import environment config only (skills, workspace roots, HTTP MCPs, opt-in agents)
    #[arg(long, conflicts_with = "history_only")]
    pub(crate) env_only: bool,
    /// Import conversation history only
    #[arg(long, conflicts_with = "env_only")]
    pub(crate) history_only: bool,
    /// Include ephemeral /tmp, worktree, and scratchpad projects
    #[arg(long)]
    pub(crate) include_tmp: bool,
    /// Include nested subagent / sidechain transcripts
    #[arg(long)]
    pub(crate) include_sidechains: bool,
    /// Include 0-turn empty sessions
    #[arg(long)]
    pub(crate) include_empty: bool,
    /// Include custom agent markdown files and global instruction files as AgentContexts
    #[arg(long)]
    pub(crate) include_agents: bool,
    /// Include configured workspace roots whose directory no longer exists on disk
    #[arg(long)]
    pub(crate) include_missing_roots: bool,
    /// Include capped tool-result snippets inside imported turns
    #[arg(long)]
    pub(crate) include_tool_outputs: bool,
    /// Leave imported sessions unarchived so they appear in the active sidebar
    #[arg(long)]
    pub(crate) unarchived: bool,
    /// Share newly created archived sessions with current and future archive workers of this Agent. They can read and update the whole session, including later turns if reopened. Off by default.
    #[arg(long, conflicts_with = "unarchived")]
    pub(crate) share_with_archive_workers: bool,
    /// Force full re-import/reindex even when stored cursors match
    #[arg(long)]
    pub(crate) force: bool,
    /// Only include sessions whose project path or repo name contains this substring
    #[arg(long)]
    pub(crate) project: Option<String>,
    /// Only include sessions with ended_at >= this RFC3339 timestamp
    #[arg(long)]
    pub(crate) since: Option<String>,
    /// Cap the number of sessions planned/imported in one run
    #[arg(long)]
    pub(crate) max_sessions: Option<usize>,
    /// Override ~/.claude path
    #[arg(long, hide = true)]
    pub(crate) claude_dir: Option<PathBuf>,
    /// Override ~/.claude.json path
    #[arg(long, hide = true)]
    pub(crate) claude_json: Option<PathBuf>,
    /// Override ~/.codex path
    #[arg(long, hide = true)]
    pub(crate) codex_dir: Option<PathBuf>,
    /// Override ~/.gemini/antigravity-cli path
    #[arg(long, hide = true)]
    pub(crate) agy_dir: Option<PathBuf>,
    /// Override ~/.gemini/config path
    #[arg(long, hide = true)]
    pub(crate) gemini_config_dir: Option<PathBuf>,
    /// Override ~/.grok path
    #[arg(long, hide = true)]
    pub(crate) grok_dir: Option<PathBuf>,
    /// Override ~/.omp/agent path
    #[arg(long, hide = true)]
    pub(crate) omp_dir: Option<PathBuf>,
}

#[derive(Args)]
pub(crate) struct ImportRunArgs {
    #[command(flatten)]
    pub(crate) common: ImportCommonArgs,
    /// Target Agent DID whose stored cursors are compared (defaults to node's default agent)
    #[arg(long)]
    pub(crate) agent: Option<String>,
}

#[derive(Args)]
pub(crate) struct ImportApplyArgs {
    #[command(flatten)]
    pub(crate) common: ImportCommonArgs,
    /// Target Agent DID that owns imported sessions (defaults to node's default agent)
    #[arg(long)]
    pub(crate) agent: Option<String>,
    /// Optional preview digest to enforce an exact match with a prior preview
    #[arg(long)]
    pub(crate) digest: Option<String>,
}

#[derive(Args)]
pub(crate) struct ImportStatusArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long)]
    pub(crate) node_did: Option<String>,
}
