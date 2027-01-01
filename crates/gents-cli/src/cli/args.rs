use gents_host::args::PrepareRuntimeArgs;
use gents_host::args::ServeArgs;
use gents_host::args::StoreKeyCustodyArg;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

use crate::{
    CONFIG_AFTER_HELP, DIAGNOSE_AFTER_HELP, INIT_AFTER_HELP, P2P_AFTER_HELP, PROVISION_AFTER_HELP,
    RECOVERY_AFTER_HELP, RESET_AFTER_HELP, ROOT_HELP_TEMPLATE, RUNTIME_MCP_AFTER_HELP,
    SERVER_AFTER_HELP, SESSION_AFTER_HELP, STATUS_AFTER_HELP, TASK_AFTER_HELP,
};

mod accounts;
mod backend;
#[cfg(feature = "vera")]
mod bulletin;
mod config;
mod config_documents;
mod docs;
mod eval;
mod export;
mod groups;
mod import;
mod optimization;
mod p2p;
mod pack;
mod pack_registry;
mod plugin;
mod recovery;
mod request;
mod runtime;
mod serve;
mod service;
mod setup;
mod trace;
mod work;

pub(crate) use accounts::*;
pub(crate) use backend::*;
#[cfg(feature = "vera")]
pub(crate) use bulletin::*;
pub(crate) use config::*;
pub(crate) use config_documents::*;
pub(crate) use docs::*;
pub(crate) use eval::*;
pub(crate) use export::*;
pub(crate) use groups::*;
pub(crate) use import::*;
pub(crate) use optimization::*;
pub(crate) use p2p::*;
pub(crate) use pack::*;
pub(crate) use pack_registry::*;
pub(crate) use plugin::*;
pub(crate) use recovery::*;
pub(crate) use request::*;
pub(crate) use runtime::*;
pub(crate) use serve::*;
pub(crate) use service::*;
pub(crate) use setup::*;
pub(crate) use trace::*;
pub(crate) use work::*;

fn parse_message(value: &str) -> Result<String, String> {
    crate::require_non_empty("message", value)
        .map(str::to_string)
        .map_err(|error| error.to_string())
}

/// Root commands from before the regrouping, and where each went. A bare `gents PROMPT`
/// sends the prompt to an agent that may run commands as the user, so one that is only a
/// former command's name, typed from habit, is refused instead of sent: `gents reset` must
/// not become a message saying "reset".
const FORMER_COMMANDS: &[(&str, &str)] = &[
    ("auth", "accounts"),
    ("cloud", "accounts login cloud"),
    ("codex", "shell"),
    ("codex-login", "accounts login codex"),
    ("grok-login", "accounts login grok"),
    ("claude-login", "accounts login claude"),
    ("claude-gateway-login", "accounts login claude-gateway"),
    ("codex-auth-probe", "accounts probe codex"),
    ("grok-auth-probe", "accounts probe grok"),
    ("session", "sessions"),
    ("goal", "automation goal"),
    ("task", "automation task"),
    ("job", "automation job"),
    ("tools", "config tools"),
    ("mcp", "config mcp"),
    ("pack", "config pack"),
    ("plugin", "config pack plugin"),
    ("ux", "config pack ux"),
    ("provision", "runtime provision"),
    ("reset", "runtime reset"),
    ("diagnose", "runtime diagnose"),
    ("p2p", "runtime p2p"),
    ("desktop", "runtime desktop"),
    ("version", "runtime version"),
    ("data", "utils data"),
    ("query", "utils data query"),
    ("write", "utils data write"),
    ("document", "utils data document"),
    ("schema", "utils data schema"),
    ("debug", "utils debug"),
    ("request", "utils debug request"),
    ("response", "utils debug response"),
    ("trace", "utils debug trace"),
    ("background", "utils debug background"),
    ("fleet", "utils debug fleet"),
    ("eval", "utils eval"),
    ("optimization", "utils optimization"),
    ("chat", "-p MESSAGE"),
];

/// A command name reaches the prompt only when a root option comes before it, as in
/// `gents --home H status`, which meant `gents status --home H`.
fn parse_prompt(value: &str) -> Result<String, String> {
    use clap::CommandFactory as _;
    let prompt = parse_message(value)?;
    let word = prompt.trim();
    if Cli::command().find_subcommand(word).is_some() {
        return Err(format!(
            "`{word}` is a command; put options after it, as in `gents {word} --home HOME`"
        ));
    }
    match FORMER_COMMANDS.iter().find(|(former, _)| *former == word) {
        Some((former, now)) => Err(format!(
            "`gents {former}` is now `gents {now}`; a prompt that is only a former command's name is not sent"
        )),
        None => Ok(prompt),
    }
}

fn parse_session_id(value: &str) -> Result<String, String> {
    crate::require_non_empty("session", value)
        .map(str::to_string)
        .map_err(|error| error.to_string())
}

/// Zero turns admits no dispatch, so the owner refuses it; the flag refuses it
/// at the parser instead of sending a request that cannot run.
fn parse_max_turns(value: &str) -> Result<u32, String> {
    match value.parse::<u32>() {
        Ok(0) => Err("turns must be a positive number".to_string()),
        Ok(turns) => Ok(turns),
        Err(_) => Err(format!("`{value}` is not a number of turns")),
    }
}

fn parse_run_folder(value: &str) -> Result<String, String> {
    let folder = std::fs::canonicalize(value).map_err(|error| error.to_string())?;
    if !folder.is_dir() {
        return Err("not a folder".to_owned());
    }
    folder
        .into_os_string()
        .into_string()
        .map_err(|_| "the folder's path is not valid UTF-8".to_owned())
}

fn parse_write_within(value: &str) -> Result<u32, String> {
    match value.parse::<u32>() {
        Ok(0) => Err("calls must be a positive number".to_string()),
        Ok(calls) => Ok(calls),
        Err(_) => Err(format!("`{value}` is not a number of calls")),
    }
}

fn parse_agent_handle(value: &str) -> Result<String, String> {
    crate::require_non_empty("agent", value)
        .map(str::to_string)
        .map_err(|error| error.to_string())
}

#[derive(Parser)]
#[command(
    name = "gents",
    version,
    about = "Local-first CLI for bootstrapping, running, and inspecting a gents runtime",
    help_template = ROOT_HELP_TEMPLATE,
    args_conflicts_with_subcommands = true
)]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub(crate) command: Option<Command>,
    /// Node home to set up or open. Defaults to the folder chosen at setup, then ~/.gents.
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    /// Agent to open or message instead of the node's default, by name or DID. See `gents config agent list`.
    #[arg(long, value_name = "AGENT", value_parser = parse_agent_handle)]
    pub(crate) agent: Option<String>,
    /// Send MESSAGE and print the reply. SIGINT or SIGTERM interrupts the request and waits for acknowledgement unless `--detach` is set. Exit 4 means the message was sent but the wait stopped. Follow the printed request ID to avoid sending it twice.
    #[arg(short = 'p', long = "print", value_name = "MESSAGE", value_parser = parse_message)]
    pub(crate) print: Option<String>,
    /// Turns this run may take. Lower than the agent's ceiling; a higher value is clamped to it.
    #[arg(long = "max-turns", value_name = "TURNS", value_parser = parse_max_turns, requires = "print")]
    pub(crate) max_turns: Option<u32>,
    /// Tool calls this run may make without a file write: it is reminded at this many and ended at twice as many. Writes made through bash do not count
    #[arg(long = "write-within", value_name = "CALLS", value_parser = parse_write_within, requires = "print")]
    pub(crate) write_within: Option<u32>,
    /// Folder this run's commands start in. It must lie inside the node's tool root, and does not limit where they may write
    #[arg(long, value_name = "DIR", value_parser = parse_run_folder, requires = "print")]
    pub(crate) cwd: Option<String>,
    /// Steer the running turn instead of queueing after it
    #[arg(long, requires = "print")]
    pub(crate) steer: bool,
    /// On SIGINT or SIGTERM, detach from the running request instead of interrupting it
    #[arg(long, requires = "print")]
    pub(crate) detach: bool,
    /// Run The Engineer without approvals or command sandboxing for this run.
    #[arg(long, conflicts_with = "agent")]
    pub(crate) yolo: bool,
    /// Pick SESSION_ID, or else the session with the latest activity, back up with the agent it had. See `gents sessions list`.
    #[arg(
        long = "continue",
        value_name = "SESSION_ID",
        value_parser = parse_session_id,
        num_args = 0..=1,
        conflicts_with_all = ["agent", "yolo"]
    )]
    pub(crate) continue_session: Option<Option<String>>,
    /// Open the interface with PROMPT as its first message. A PROMPT that names a command runs it.
    #[arg(value_name = "PROMPT", value_parser = parse_prompt, conflicts_with = "print")]
    pub(crate) prompt: Option<String>,
    /// As on `init`: tests pass `file` so they never write login-keychain items.
    #[arg(long, value_enum, hide = true)]
    pub(crate) store_key_custody: Option<StoreKeyCustodyArg>,
    /// As on `init`: the pack registry setup's core pack installs use.
    #[arg(long, hide = true)]
    pub(crate) registry: Option<String>,
}

#[derive(Subcommand)]
pub(crate) enum Command {
    #[command(about = "Run the Agent Client Protocol (ACP) adapter over stdio for IDEs")]
    Acp(AcpArgs),
    #[command(about = "Show the current local runtime status", after_help = STATUS_AFTER_HELP)]
    Status(StatusArgs),
    #[command(about = "List, show and fork sessions", after_help = SESSION_AFTER_HELP)]
    Sessions {
        #[command(subcommand)]
        command: SessionCommand,
    },
    #[command(about = "Export scrubbed session datasets for SFT and LoRA training")]
    Export {
        #[command(subcommand)]
        command: ExportCommand,
    },
    #[command(about = "Import local agent history and configuration")]
    Import {
        #[command(subcommand)]
        command: ImportCommand,
    },
    #[command(about = "Inspect or run a staged store migration for an offline home")]
    Migrate(MigrateArgs),
    #[command(about = "Goals, tasks and plugin jobs")]
    Automation {
        #[command(subcommand)]
        command: AutomationCommand,
    },
    #[command(about = "Sign in to providers and gents cloud, and manage accounts")]
    Accounts {
        #[command(subcommand)]
        command: AuthCommand,
    },
    #[command(
        about = "Agents, backends, tools, MCP services and packs",
        after_help = CONFIG_AFTER_HELP
    )]
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    #[command(about = "Run, install, diagnose and reset the local runtime")]
    Runtime {
        #[command(subcommand)]
        command: RuntimeCommand,
    },
    #[command(about = "Data, debugging, evals and optimization")]
    Utils {
        #[command(subcommand)]
        command: UtilsCommand,
    },
    #[command(
        about = "Initialize a local node home directory",
        after_help = INIT_AFTER_HELP,
        hide = true
    )]
    Init(InitArgs),
    #[command(
        about = "Prepare an initialized local runtime and serve until shutdown",
        hide = true
    )]
    PrepareRuntime(PrepareRuntimeArgs),
    #[command(
        about = "Open the built-in shell against this home's runtime",
        hide = true
    )]
    Shell(ShellArgs),
    /// Installed service definitions run `gents server --home <HOME>
    /// --system-log`, so this name outlives the binary that wrote them.
    #[command(name = "server", hide = true)]
    Server(ServeArgs),
    /// A running updater of another version runs the candidate's
    /// `gents service update-check`, so this name must keep parsing.
    #[command(hide = true)]
    Service {
        #[command(subcommand)]
        command: ServiceCommand,
    },
    #[command(name = "__native-fs-runner", hide = true)]
    NativeFsRunner(NativeFsRunnerArgs),
    #[command(name = "__plugin-build", hide = true)]
    PluginBuild(SandboxedPluginBuildArgs),
    /// Write the CLI and configuration reference bundle for this build.
    #[command(name = "__docs-bundle", hide = true)]
    DocsBundle(DocsBundleArgs),
    #[cfg(feature = "vera")]
    #[command(name = "__vera-cluster-trust", hide = true)]
    VeraClusterTrust { genesis: PathBuf },
    /// Execute one typed JSON desktop sidecar operation over stdin/stdout.
    #[command(name = "__desktop-op", hide = true)]
    DesktopOp,
}

#[derive(Subcommand)]
pub(crate) enum RuntimeCommand {
    #[command(
        name = "server",
        about = "Run the local gents runtime from an initialized home",
        after_help = SERVER_AFTER_HELP
    )]
    Server(Box<ServeArgs>),
    #[command(about = "Install and control the per-user native Gents runtime service")]
    Service {
        #[command(subcommand)]
        command: ServiceCommand,
    },
    #[command(
        about = "Provision a local node home from a portable manifest root",
        after_help = PROVISION_AFTER_HELP
    )]
    Provision(ProvisionArgs),
    #[command(about = "Clear persisted local runtime state", after_help = RESET_AFTER_HELP)]
    Reset(ResetArgs),
    #[command(about = "Run local configuration and runtime diagnostics", after_help = DIAGNOSE_AFTER_HELP)]
    Diagnose(DiagnoseArgs),
    #[command(
        about = "Inspect crash recovery posture, quarantine entries, and evidence bundles",
        after_help = RECOVERY_AFTER_HELP
    )]
    Recovery {
        #[command(subcommand)]
        command: RecoveryCommand,
    },
    #[command(about = "Inspect and control live P2P runtime connectivity", after_help = P2P_AFTER_HELP)]
    P2p {
        #[command(subcommand)]
        command: P2pCommand,
    },
    #[command(about = "List, approve, deny and revoke client runtime access requests")]
    ClientAccess {
        #[command(subcommand)]
        command: ClientAccessCommand,
    },
    #[command(
        about = "Let a remote assistant such as Claude work with this runtime's sessions over MCP",
        after_help = RUNTIME_MCP_AFTER_HELP
    )]
    Mcp {
        #[command(subcommand)]
        command: RuntimeMcpCommand,
    },
    #[command(about = "Manage local desktop state")]
    Desktop {
        #[command(subcommand)]
        command: DesktopCommand,
    },
    #[command(about = "Print build and release metadata")]
    Version,
}

#[derive(Subcommand)]
pub(crate) enum AutomationCommand {
    #[command(about = "Inspect and control durable session goals")]
    Goal {
        #[command(subcommand)]
        command: GoalCommand,
    },
    #[command(
        about = "Trigger configured Task documents on demand",
        after_help = TASK_AFTER_HELP
    )]
    Task {
        #[command(subcommand)]
        command: TaskCommand,
    },
    #[command(about = "Inspect and control plugin jobs")]
    Job {
        #[command(subcommand)]
        command: JobCommand,
    },
    #[command(about = "List and answer the questions Agents ask you")]
    Question {
        #[command(subcommand)]
        command: QuestionCommand,
    },
}

#[derive(Subcommand)]
pub(crate) enum UtilsCommand {
    #[cfg(feature = "vera")]
    #[command(about = "Manage encrypted Vera bulletins while the local home is stopped")]
    Bulletin(BulletinArgs),
    #[command(about = "Query, write and export application documents and schemas")]
    Data {
        #[command(subcommand)]
        command: DataCommand,
    },
    #[command(about = "Inspect requests, responses, traces, background calls and slots")]
    Debug {
        #[command(subcommand)]
        command: DebugCommand,
    },
    #[command(about = "Run, inspect, compare and clean up evals")]
    Eval {
        #[command(subcommand)]
        command: EvalCommand,
    },
    #[command(about = "Run, inspect, promote and revert configuration optimization jobs")]
    Optimization {
        #[command(subcommand)]
        command: OptimizationCommand,
    },
}

pub(crate) use gents_client_ops::args::ScopeArgs;

#[derive(Args)]
pub(crate) struct MigrateArgs {
    /// Node home whose store to inspect or migrate. Defaults to the configured home, then ~/.gents.
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    /// Inspect the home and print the migration plan without acquiring the store lock or changing files.
    #[arg(long)]
    pub(crate) dry_run: bool,
}

#[derive(Subcommand)]
pub(crate) enum DesktopCommand {
    #[command(
        about = "Preview or reset the managed home, desktop state, service and browser caches on this Mac; quit Gents first"
    )]
    Reset(DesktopReset),
}

#[derive(Args)]
pub(crate) struct DesktopReset {
    /// Managed home; defaults to the desktop's reviewed home, then ~/.gents.
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    /// Desktop client state; defaults to the platform's app data folder.
    #[arg(long)]
    pub(crate) desktop_home: Option<PathBuf>,
    /// Delete node/client/service data instead of backing it up; browser data is always cleared.
    #[arg(long)]
    pub(crate) delete: bool,
    /// Exact confirmation returned by the preview for the chosen action.
    #[arg(long)]
    pub(crate) confirm: Option<String>,
    #[arg(long, hide = true, requires = "confirm")]
    pub(crate) wait_for_desktop: bool,
    #[arg(long, hide = true, requires = "wait_for_desktop")]
    pub(crate) desktop_pid: Option<u32>,
    /// Desktop app executable that checks and clears browser data; defaults to the installed Gents app.
    #[arg(long, requires = "confirm")]
    pub(crate) desktop_executable: Option<PathBuf>,
}

#[cfg(test)]
mod service_network_tests;
#[cfg(test)]
mod tests;
