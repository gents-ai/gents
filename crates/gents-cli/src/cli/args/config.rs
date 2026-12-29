use std::path::PathBuf;

use clap::Subcommand;

use super::{
    BackendDiscoverModelsArgs, BackendPoolArgs, BackendSetArgs, ConfigApplyArgs, ConfigDiffArgs,
    ConfigExportArgs, ConfigMcpCommand, ConfigScheduleCommand, ConfigTriggerCommand,
    ConfigValidateArgs, InferenceProfileCommand, PackCommand,
};
use crate::cli::output_format::{JsonOutputFormat, TableJsonOutputFormat};
use crate::{CONFIG_EXPORT_AFTER_HELP, TOOLS_AFTER_HELP};

#[derive(Subcommand)]
pub(crate) enum ConfigCommand {
    #[command(about = "Validate desired-state manifests under a repository root")]
    Validate(ConfigValidateArgs),
    #[command(about = "Diff desired-state manifests against live configuration")]
    Diff(ConfigDiffArgs),
    #[command(about = "Apply desired-state manifests to live configuration")]
    Apply(ConfigApplyArgs),
    #[command(about = "Write an InferenceBackend document")]
    Backend {
        #[command(subcommand)]
        command: BackendCommand,
    },
    #[command(about = "Write an Agent document")]
    Agent {
        #[command(subcommand)]
        command: AgentCommand,
    },
    #[command(about = "Write a Tools document")]
    Tools {
        #[command(subcommand)]
        command: ToolsConfigCommand,
    },
    #[command(about = "Write an InferenceProfile document")]
    Profile {
        #[command(subcommand)]
        command: InferenceProfileCommand,
    },
    #[command(about = "Inspect Trigger documents")]
    Trigger {
        #[command(subcommand)]
        command: ConfigTriggerCommand,
    },
    #[command(about = "Inspect Schedule documents")]
    Schedule {
        #[command(subcommand)]
        command: ConfigScheduleCommand,
    },
    #[command(about = "Inspect MCP service registry documents")]
    Mcp {
        #[command(subcommand)]
        command: ConfigMcpCommand,
    },
    #[command(about = "Create, list, show, delete, enable, or disable Skill documents")]
    Skill {
        #[command(subcommand)]
        command: SkillCommand,
    },
    #[command(about = "Write a WorkspaceRoot document")]
    WorkspaceRoot {
        #[command(subcommand)]
        command: WorkspaceRootCommand,
    },
    #[command(about = "Export desired configuration documents", after_help = CONFIG_EXPORT_AFTER_HELP)]
    Export(ConfigExportArgs),
    #[command(about = "List, inspect, build, publish, install and exercise packs")]
    Pack {
        #[command(subcommand)]
        command: PackCommand,
    },
}

#[derive(Subcommand)]
pub(crate) enum BackendCommand {
    #[command(name = "set")]
    Set(BackendSetArgs),
    #[command(name = "discover-models")]
    DiscoverModels(BackendDiscoverModelsArgs),
    #[command(
        name = "pool",
        about = "Rotate a Claude subscription backend over the node's enabled accounts"
    )]
    Pool(BackendPoolArgs),
    #[command(name = "list", about = "List InferenceBackend documents")]
    List(ConfigListArgs),
    #[command(name = "show", about = "Show an InferenceBackend document")]
    Show(ConfigShowArgs),
    #[command(name = "rm", about = "Delete an InferenceBackend document")]
    Rm(ConfigShowArgs),
}

#[derive(Subcommand)]
pub(crate) enum AgentCommand {
    #[command(name = "set")]
    Set(AgentUpsertArgs),
    #[command(
        name = "create",
        about = "Create an Agent through the shared agent materializer"
    )]
    Create(AgentCreateArgs),
    #[command(
        name = "clone",
        about = "Clone an existing agent's context and tools into a new Agent"
    )]
    Clone(AgentCloneArgs),
    #[command(
        name = "disable",
        about = "Disable an Agent through the shared agent materializer"
    )]
    Disable(AgentDisableArgs),
    #[command(
        name = "default",
        about = "Choose the Agent that serves requests that name none",
        long_about = "Choose the Node's default Agent through the shared agent materializer. The acting actor needs the agent catalog (manage_agents on the Node). The default must stay enabled; pass --enable to enable a disabled Agent in the same edit."
    )]
    Default(AgentDefaultArgs),
    #[command(
        name = "tools",
        about = "Select the Tools an Agent uses through the shared desired-state path"
    )]
    Tools(AgentToolsArgs),
    #[command(
        name = "grant-self-config",
        about = "Grant an agent permission to update its own Agent document"
    )]
    GrantSelfConfig(AgentSelfConfigPermissionArgs),
    #[command(
        name = "revoke-self-config",
        about = "Revoke an agent's permission to update its own Agent document"
    )]
    RevokeSelfConfig(AgentSelfConfigPermissionArgs),
    #[command(
        name = "grant-node-admin",
        about = "Make an agent an administrator of the Node, which lets it create and clone agents and choose the default agent",
        long_about = "Make an agent an administrator of the Node (the administrator relation). This is the one way to let an agent create and clone agents and choose the node's default agent, and it gives more than that: the agent can also update and delete the Node, administer every Agent, configuration document and session of the Node, and grant or revoke Node relations. The Engineer holds it from init."
    )]
    GrantNodeAdmin(AgentNodeAdministrationArgs),
    #[command(
        name = "revoke-node-admin",
        about = "Withdraw an agent's administration of the Node",
        long_about = "Withdraw the administrator relation on the Node from an agent: it can no longer create or clone agents, choose the node's default agent, or administer the Node's Agents, configuration and sessions. Grants made on single documents are unchanged."
    )]
    RevokeNodeAdmin(AgentNodeAdministrationArgs),
    #[command(name = "list", about = "List Agent documents")]
    List(ConfigListArgs),
    #[command(name = "show", about = "Show an Agent document")]
    Show(AgentShowArgs),
    #[command(name = "rm", about = "Delete an Agent document")]
    Rm(ConfigShowArgs),
}

#[derive(Subcommand)]
pub(crate) enum WorkspaceRootCommand {
    #[command(name = "set")]
    Set(WorkspaceRootUpsertArgs),
    #[command(
        name = "grant-reader",
        about = "Grant a selected Agent access to a workspace root"
    )]
    GrantReader(WorkspaceRootReaderArgs),
    #[command(
        name = "revoke-reader",
        about = "Revoke a selected Agent's access to a workspace root"
    )]
    RevokeReader(WorkspaceRootReaderArgs),
    #[command(name = "list", about = "List WorkspaceRoot documents")]
    List(ConfigListArgs),
    #[command(name = "show", about = "Show a WorkspaceRoot document")]
    Show(ConfigShowArgs),
    #[command(name = "rm", about = "Delete a WorkspaceRoot document")]
    Rm(WorkspaceRootRmArgs),
}

#[derive(Subcommand)]
pub(crate) enum ToolsConfigCommand {
    #[command(name = "set")]
    Set(ToolsSetArgs),
    #[command(name = "list", about = "List Tools documents")]
    List(ConfigListArgs),
    #[command(name = "show", about = "Show a Tools document")]
    Show(ConfigShowArgs),
    #[command(name = "rm", about = "Delete a Tools document")]
    Rm(ConfigShowArgs),
    #[command(
        name = "agent-target-entry",
        about = "Emit a canonical AgentTarget document"
    )]
    AgentTargetEntry(AgentTargetEntryArgs),
    #[command(flatten)]
    Explain(ToolsCommand),
}

#[derive(Debug, clap::Args)]
pub(crate) struct AgentTargetEntryArgs {
    #[arg(long, help = "Logical ID referenced by Tools.agents.target_ids")]
    pub(crate) target_id: String,
    #[arg(long, help = "Principal that owns this target configuration")]
    pub(crate) node_did: String,
    #[arg(long, help = "Principal that owns the destination agent")]
    pub(crate) target_node_did: String,
    #[arg(long, help = "Model-facing target name")]
    pub(crate) name: String,
    #[arg(long)]
    pub(crate) agent_did: String,
    #[arg(long)]
    pub(crate) description: Option<String>,
}

#[derive(Subcommand)]
pub(crate) enum SkillCommand {
    #[command(name = "add", about = "Create or update a Skill document")]
    Add(SkillAddArgs),
    #[command(
        name = "import",
        about = "Import a directory tree of Codex-format SKILL.md files as Skill documents"
    )]
    Import(SkillImportArgs),
    #[command(
        name = "export",
        about = "Export an agent's Skill documents as a SKILL.md directory tree"
    )]
    Export(SkillExportArgs),
    #[command(name = "list", about = "List Skill documents for an agent")]
    List(SkillListArgs),
    #[command(name = "show", about = "Show a single Skill document")]
    Show(SkillShowArgs),
    #[command(name = "rm", about = "Delete a Skill document")]
    Rm(SkillRefArgs),
    #[command(name = "enable", about = "Enable a Skill document")]
    Enable(SkillRefArgs),
    #[command(name = "disable", about = "Disable a Skill document")]
    Disable(SkillRefArgs),
}

#[derive(Subcommand)]
pub(crate) enum ToolsCommand {
    #[command(
        name = "explain",
        about = "Explain final model-callable tools per agent",
        after_help = TOOLS_AFTER_HELP
    )]
    Explain(ToolExplainArgs),
}

#[derive(clap::Args)]
pub(crate) struct ToolExplainArgs {
    #[arg(long, help = "Node home directory. Defaults to ~/.gents")]
    pub(crate) home: Option<PathBuf>,
    #[arg(long, help = "GraphQL endpoint to read instead of local home state")]
    pub(crate) graphql: Option<String>,
    #[arg(long)]
    pub(crate) node_did: Option<String>,
    #[arg(long, help = "Only explain one agent_did")]
    pub(crate) agent_did: Option<String>,
}

#[derive(clap::Args)]
pub(crate) struct SkillAddArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long, help = "Owning node DID; defaults to the selected home's node")]
    pub(crate) node_did: Option<String>,
    #[arg(long)]
    pub(crate) skill_id: String,
    #[arg(long)]
    pub(crate) name: Option<String>,
    #[arg(long)]
    pub(crate) description: Option<String>,
    /// Inline skill instructions (the body composed into the prompt).
    #[arg(long)]
    pub(crate) instructions: Option<String>,
    /// Read instructions from a file (takes precedence over --instructions).
    #[arg(long)]
    pub(crate) instructions_file: Option<PathBuf>,
    /// Declared tool dependency (repeatable). Intersected with the agent
    /// tool ceiling at activation; never grants a tool.
    #[arg(long = "tool-ref")]
    pub(crate) tool_refs: Vec<String>,
    #[arg(long)]
    pub(crate) display_name: Option<String>,
    /// Enable the skill, or disable it with `--enabled=false`. Omitted, a
    /// new skill starts enabled and a stored one keeps its state.
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub(crate) enabled: Option<bool>,
    /// Clear a stored field (repeatable): name, description, instructions,
    /// display_name or tool_refs. A field no flag names keeps its value.
    #[arg(long = "clear", value_name = "FIELD")]
    pub(crate) clear: Vec<String>,
}

#[derive(clap::Args)]
pub(crate) struct SkillImportArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long, help = "Owning node DID; defaults to the selected home's node")]
    pub(crate) node_did: Option<String>,
    /// A SKILL.md file, skill directory, or directory tree to scan. Each
    /// skill may include optional agents/openai.yaml metadata.
    #[arg(value_name = "PATH")]
    pub(crate) dir: PathBuf,
    /// Import skills as disabled.
    #[arg(long)]
    pub(crate) disabled: bool,
    /// Parse and report what would be imported without writing.
    #[arg(long)]
    pub(crate) dry_run: bool,
    /// Replace a skill that is already stored under the same ID.
    #[arg(long)]
    pub(crate) overwrite: bool,
}

#[derive(clap::Args)]
pub(crate) struct SkillExportArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long, help = "Owning node DID; defaults to the selected home's node")]
    pub(crate) node_did: Option<String>,
    /// Output directory. Each skill is written to `<dir>/<skill_id>/SKILL.md`
    /// (plus `agents/openai.yaml` when it has tool_refs or a display name).
    #[arg(value_name = "DIR")]
    pub(crate) dir: PathBuf,
}

#[derive(clap::Args)]
pub(crate) struct SkillListArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long, help = "Owning node DID; defaults to the selected home's node")]
    pub(crate) node_did: Option<String>,
}

#[derive(clap::Args)]
pub(crate) struct SkillShowArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long)]
    pub(crate) skill_id: String,
    /// The owning Node. Needed only when more than one owner holds this ID.
    #[arg(long)]
    pub(crate) node_did: Option<String>,
}

#[derive(clap::Args)]
pub(crate) struct SkillRefArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long)]
    pub(crate) skill_id: String,
    /// The owning Node. Needed only when more than one owner holds this ID.
    #[arg(long)]
    pub(crate) node_did: Option<String>,
}

#[derive(clap::Args)]
pub(crate) struct ConfigListArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long, value_enum, default_value_t = TableJsonOutputFormat::Table)]
    pub(crate) output: TableJsonOutputFormat,
}

#[derive(clap::Args)]
pub(crate) struct ConfigShowArgs {
    #[arg(long = "id", value_name = "ID")]
    pub(crate) id_flag: Option<String>,
    #[arg(value_name = "ID")]
    pub(crate) id: Option<String>,
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long, value_enum, default_value_t = JsonOutputFormat::Json)]
    pub(crate) output: JsonOutputFormat,
}

#[derive(clap::Args)]
pub(crate) struct AgentShowArgs {
    #[command(flatten)]
    pub(crate) show: ConfigShowArgs,
    #[arg(
        long,
        value_name = "NODE_DID",
        help = "The node that owns the Agent; required when several nodes hold the ID"
    )]
    pub(crate) node_did: Option<String>,
}

#[derive(clap::Args)]
pub(crate) struct WorkspaceRootUpsertArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long)]
    pub(crate) node_did: String,
    #[arg(
        long = "reader-agent",
        help = "Grant read access to this explicitly selected Agent DID"
    )]
    pub(crate) reader_agents: Vec<String>,
    #[arg(long, help = "Absolute path to register as a workspace root")]
    pub(crate) path: PathBuf,
    #[arg(long)]
    pub(crate) display_name: Option<String>,
    #[arg(
        long,
        help = "Disable the root; excluded from allowed_roots until re-enabled. An existing root keeps its state when neither --disabled nor --enabled is given"
    )]
    pub(crate) disabled: bool,
    #[arg(long, conflicts_with = "disabled", help = "Re-enable a disabled root")]
    pub(crate) enabled: bool,
}

#[derive(clap::Args)]
pub(crate) struct WorkspaceRootReaderArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long)]
    pub(crate) path: PathBuf,
    #[arg(long)]
    pub(crate) agent_did: String,
}

#[derive(clap::Args)]
pub(crate) struct WorkspaceRootRmArgs {
    #[arg(
        long = "path",
        value_name = "PATH",
        conflicts_with_all = ["id_flag", "id"],
        help = "Registered workspace root path to remove"
    )]
    pub(crate) path: Option<PathBuf>,
    #[command(flatten)]
    pub(crate) show: ConfigShowArgs,
}

#[derive(clap::Args)]
pub(crate) struct AgentUpsertArgs {
    #[arg(long)]
    pub(crate) graphql: String,
    #[arg(long)]
    pub(crate) node_did: String,
    #[arg(long)]
    pub(crate) agent_did: Option<String>,
    #[arg(long)]
    pub(crate) display_name: Option<String>,
    #[arg(long)]
    pub(crate) description: Option<String>,
    #[arg(
        long,
        help = "Optional AgentContext reference owned by this agent (literal prompt, skills, tools, compaction)"
    )]
    pub(crate) context_id: Option<String>,
    #[arg(
        long,
        help = "Required InferenceProfile reference; Task -> Agent -> Profile is the only model-selection path"
    )]
    pub(crate) inference_profile_id: String,
    #[arg(long = "tag", help = "Optional UI/discovery label (repeatable)")]
    pub(crate) tags: Vec<String>,
    #[arg(
        long,
        value_parser = clap::value_parser!(i64).range(1..=gents_documents::MAX_LEVEL_WORKERS),
        help = "Requests this agent works on at once per level, 1 to 256 (default 16)"
    )]
    pub(crate) request_workers: Option<i64>,
    #[arg(
        long,
        value_parser = clap::value_parser!(i64).range(0..=gents_documents::MAX_LEVEL_WORKERS),
        help = "Requests of one level that may wait with their worker given back, 0 to 256 (default: the level's workers)"
    )]
    pub(crate) wait_cap: Option<i64>,
    #[arg(
        long,
        conflicts_with = "wait_cap",
        help = "Clear the stored wait cap, so the level's workers are what one request may wait with again"
    )]
    pub(crate) clear_wait_cap: bool,
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    pub(crate) enabled: bool,
}

#[derive(clap::Args)]
pub(crate) struct AgentCreateArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(
        long,
        help = "Runtime GraphQL endpoint; defaults to the home's running runtime"
    )]
    pub(crate) graphql: Option<String>,
    #[arg(long, help = "Owning node; defaults to the home's node")]
    pub(crate) node_did: Option<String>,
    #[arg(long, help = "Agent display name")]
    pub(crate) display_name: String,
    #[arg(long, help = "Concise purpose for the created agent")]
    pub(crate) description: Option<String>,
    #[arg(
        long,
        help = "Complete agent instructions; required with --preset and optional as a clone override"
    )]
    pub(crate) system_prompt: Option<String>,
    #[arg(
        long,
        help = "Built-in permission preset (readonly|write); mutually exclusive with --clone-from"
    )]
    pub(crate) preset: Option<String>,
    #[arg(long, help = "Optional host cwd from the node's published choices")]
    pub(crate) root: Option<String>,
    #[arg(
        long,
        help = "agent_did of an existing enabled agent to clone the context/tools from; mutually exclusive with --preset and --context-id"
    )]
    pub(crate) clone_from: Option<String>,
    #[arg(
        long,
        help = "Existing AgentContext id on the same node to bind unchanged; mutually exclusive with --clone-from, --system-prompt, --preset, and --root"
    )]
    pub(crate) context_id: Option<String>,
    #[arg(
        long,
        help = "Required published InferenceProfile id under the target agent's scope"
    )]
    pub(crate) profile_id: String,
}

#[derive(clap::Args)]
pub(crate) struct AgentCloneArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(
        long,
        help = "Runtime GraphQL endpoint; defaults to the home's running runtime"
    )]
    pub(crate) graphql: Option<String>,
    #[arg(value_name = "SOURCE_AGENT_DID")]
    pub(crate) source_agent_did: String,
    #[arg(long, help = "Display name for the cloned agent")]
    pub(crate) display_name: String,
    #[arg(long, help = "Override the source agent/context description")]
    pub(crate) description: Option<String>,
    #[arg(long, help = "Override the source context system prompt")]
    pub(crate) system_prompt: Option<String>,
    #[arg(long, help = "Override the source's workspace root scope")]
    pub(crate) root: Option<String>,
    #[arg(
        long,
        help = "Required published InferenceProfile id for the clone; no implicit source fallback"
    )]
    pub(crate) profile_id: String,
}

#[derive(clap::Args)]
pub(crate) struct AgentDisableArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: String,
    #[arg(value_name = "AGENT_DID")]
    pub(crate) agent_did: String,
}

#[derive(clap::Args)]
pub(crate) struct AgentDefaultArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: String,
    #[arg(
        long,
        help = "Enable the Agent in the same edit, so a disabled Agent can become the default"
    )]
    pub(crate) enable: bool,
    #[arg(value_name = "AGENT_DID")]
    pub(crate) agent_did: String,
}

#[derive(clap::Args)]
pub(crate) struct AgentToolsArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long)]
    pub(crate) node_did: Option<String>,
    #[arg(value_name = "AGENT_DID")]
    pub(crate) agent_did: String,
    #[arg(value_name = "TOOLS_ID")]
    pub(crate) tools_id: String,
}

#[derive(clap::Args)]
pub(crate) struct AgentSelfConfigPermissionArgs {
    #[arg(long)]
    pub(crate) graphql: String,
    #[arg(long)]
    pub(crate) node_did: String,
    #[arg(value_name = "AGENT_DID")]
    pub(crate) agent_did: String,
}

#[derive(clap::Args)]
pub(crate) struct AgentNodeAdministrationArgs {
    #[arg(long)]
    pub(crate) graphql: String,
    #[arg(long)]
    pub(crate) node_did: String,
    #[arg(value_name = "AGENT_DID")]
    pub(crate) agent_did: String,
}

#[derive(Debug, clap::Args)]
pub(crate) struct ToolsSetArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(
        long,
        help = "Tools JSON naming tools_id and node_did. Each group in the file is set, a null group is cleared, and a group the file omits is kept"
    )]
    pub(crate) file: PathBuf,
    /// Groups whose stored settings this save may drop (repeatable or
    /// comma-separated).
    #[arg(long = "allow-drop", value_name = "GROUP")]
    pub(crate) allow_drop: Vec<String>,
    /// Accept that the save changes every agent that selects these Tools.
    #[arg(long)]
    pub(crate) shared_acknowledge: bool,
}
