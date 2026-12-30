use serde_json::Value;

pub const DB_TOOL_NAME: &str = "db";
pub const CONFIG_TOOL_NAME: &str = "config";

pub const SELF_CONFIG_TOOL_NAMES: [&str; 1] = [CONFIG_TOOL_NAME];

pub const META_TOOL_NAMES: [&str; 3] = ["discover_tools", "describe_tool", "call_tool"];

pub const CONTEXT_BUDGET_TOOL_NAME: &str = "context_budget";
pub const SESSION_HISTORY_TOOL_NAME: &str = "sessions";
pub const MEMORY_TOOL_NAME: &str = "memory";
pub const ASK_TOOL_NAME: &str = "ask";
pub const EXTERNAL_IMPORT_TOOL_NAME: &str = "external_import";
pub const LSP_TOOL_NAME: &str = "lsp";

pub const AGENT_TOOL_NAME: &str = "agent";
pub const AGENT_TOOL_NAMES: [&str; 1] = [AGENT_TOOL_NAME];

pub const PROCESS_TOOL_NAME: &str = "process";
pub const PROCESS_TOOL_NAMES: [&str; 1] = [PROCESS_TOOL_NAME];

pub const LIST_FILES_TOOL_NAME: &str = "list_files";
pub const READ_FILE_TOOL_NAME: &str = "read";
pub const GLOB_TOOL_NAME: &str = "glob";
pub const GREP_TOOL_NAME: &str = "grep";
pub const WRITE_FILE_TOOL_NAME: &str = "write";
pub const EDIT_FILE_TOOL_NAME: &str = "edit";
pub const BASH_TOOL_NAME: &str = "bash";
pub const NATIVE_TOOL_NAMES: [&str; 7] = [
    LIST_FILES_TOOL_NAME,
    READ_FILE_TOOL_NAME,
    GLOB_TOOL_NAME,
    GREP_TOOL_NAME,
    WRITE_FILE_TOOL_NAME,
    EDIT_FILE_TOOL_NAME,
    BASH_TOOL_NAME,
];

/// Lean `ToolPolicy.CommandVerbs.isHelpArgv`.
pub fn is_help_argv(argv: &[String]) -> bool {
    match argv {
        [] => false,
        [first, ..] if first == "help" => true,
        [_, second, ..] if second == "help" => true,
        words => words.iter().any(|word| word == "--help" || word == "-h"),
    }
}

/// Lean `ToolPolicy.CommandVerbs.AgentVerb`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentVerb {
    Help,
    List,
    New,
    Message,
    Sessions,
    Read,
    Interrupt,
    Stop,
    Resume,
    Unknown,
}

impl AgentVerb {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Help => "help",
            Self::List => "list",
            Self::New => "new",
            Self::Message => "message",
            Self::Sessions => "sessions",
            Self::Read => "read",
            Self::Interrupt => "interrupt",
            Self::Stop => "stop",
            Self::Resume => "resume",
            Self::Unknown => "unknown",
        }
    }

    /// Lean `ToolPolicy.CommandVerbs.classifyAgentArgv`.
    pub fn classify_argv(argv: &[String]) -> Self {
        if is_help_argv(argv) {
            return Self::Help;
        }
        match argv.first().map(String::as_str) {
            Some("list") => Self::List,
            Some("new") => Self::New,
            Some("message") => Self::Message,
            Some("sessions") => Self::Sessions,
            Some("read") => Self::Read,
            Some("interrupt") => Self::Interrupt,
            Some("stop") => Self::Stop,
            Some("resume") => Self::Resume,
            _ => Self::Unknown,
        }
    }

    /// Lean `ToolPolicy.CommandVerbs.agentIsSessionMessage`.
    pub fn is_session_message(self) -> bool {
        matches!(self, Self::New | Self::Message)
    }

    /// Lean `ToolPolicy.CommandVerbs.agentIsNew`.
    pub fn is_agent_new(self) -> bool {
        self == Self::New
    }

    /// Lean `ToolPolicy.CommandVerbs.agentIsReadFootprint`.
    pub fn is_read_footprint(self) -> bool {
        matches!(self, Self::Help | Self::List | Self::Sessions | Self::Read)
    }
}

/// Lean `ToolPolicy.CommandVerbs.ProcessVerb`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessVerb {
    Help,
    Spawn,
    Wait,
    Read,
    List,
    Cancel,
    Unknown,
}

impl ProcessVerb {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Help => "help",
            Self::Spawn => "spawn",
            Self::Wait => "wait",
            Self::Read => "read",
            Self::List => "list",
            Self::Cancel => "cancel",
            Self::Unknown => "unknown",
        }
    }

    /// Lean `ToolPolicy.CommandVerbs.classifyProcessArgv`.
    pub fn classify_argv(argv: &[String]) -> Self {
        if is_help_argv(argv) {
            return Self::Help;
        }
        match argv.first().map(String::as_str) {
            Some("spawn") => Self::Spawn,
            Some("wait") => Self::Wait,
            Some("read") => Self::Read,
            Some("list") => Self::List,
            Some("cancel") => Self::Cancel,
            _ => Self::Unknown,
        }
    }

    /// Lean `ToolPolicy.CommandVerbs.processMaySpawnBackground`.
    pub fn may_spawn_background(self) -> bool {
        self == Self::Spawn
    }

    /// Lean `ToolPolicy.CommandVerbs.processIsWaitControl`.
    pub fn is_wait_control(self) -> bool {
        self == Self::Wait
    }

    /// Lean `ToolPolicy.CommandVerbs.processIsReadFootprint`.
    pub fn is_read_footprint(self) -> bool {
        matches!(self, Self::Help | Self::List | Self::Read)
    }
}

/// Lean `ToolPolicy.CommandVerbs.DbVerb`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DbVerb {
    Help,
    Schema,
    Query,
    Mutate,
    P2p,
    Unknown,
}

impl DbVerb {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Help => "help",
            Self::Schema => "schema",
            Self::Query => "query",
            Self::Mutate => "mutate",
            Self::P2p => "p2p",
            Self::Unknown => "unknown",
        }
    }

    /// Lean `ToolPolicy.CommandVerbs.classifyDbArgv`.
    pub fn classify_argv(argv: &[String]) -> Self {
        if is_help_argv(argv) {
            return Self::Help;
        }
        match argv.first().map(String::as_str) {
            Some("schema") => Self::Schema,
            Some("query") => Self::Query,
            Some("mutate") => Self::Mutate,
            Some("p2p") => Self::P2p,
            _ => Self::Unknown,
        }
    }
}

/// Lean `ToolPolicy.CommandVerbs.normalizeSchemaReadAlias`.
pub fn normalize_schema_read_alias(rest: &[String]) -> Vec<String> {
    let words: Vec<&str> = rest.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["collections"] | ["collections", "list"] => vec!["collection".into(), "list".into()],
        ["collections", "get" | "describe" | "show"] | ["collection", "describe" | "show"] => {
            vec!["collection".into(), "get".into()]
        }
        ["collections", "get" | "describe" | "show", name]
        | ["collection", "describe" | "show", name] => {
            vec!["collection".into(), "get".into(), (*name).to_owned()]
        }
        ["versions", "list"] => vec!["version".into(), "list".into()],
        ["versions", "list", name] => {
            vec!["version".into(), "list".into(), (*name).to_owned()]
        }
        _ => rest.to_vec(),
    }
}

/// Lean `ToolPolicy.CommandVerbs.schemaSubcommandIsRead`.
fn schema_subcommand_is_read(rest: &[String]) -> bool {
    let normalized = normalize_schema_read_alias(rest);
    let words: Vec<&str> = normalized.iter().map(String::as_str).collect();
    matches!(
        words.as_slice(),
        ["collection", "list" | "get" | "preview", ..]
            | ["version", "list" | "get" | "preview", ..]
            | ["view", "list" | "preview", ..]
            | ["migration", "preview", ..]
    )
}

/// Lean `ToolPolicy.CommandVerbs.p2pSubcommandIsRead`.
fn p2p_subcommand_is_read(rest: &[String]) -> bool {
    let words: Vec<&str> = rest.iter().map(String::as_str).collect();
    matches!(
        words.as_slice(),
        ["status"]
            | ["network", "list"]
            | ["network", "get", ..]
            | ["pairings", "list"]
            | ["pairings", "get" | "preview", ..]
            | ["enrollment", "pending" | "history"]
    )
}

/// Lean `ToolPolicy.CommandVerbs.dbIsReadFootprint`.
pub fn db_is_read_footprint(argv: &[String]) -> bool {
    if is_help_argv(argv) {
        return true;
    }
    match argv.first().map(String::as_str) {
        Some("query") => true,
        Some("schema") => schema_subcommand_is_read(&argv[1..]),
        Some("p2p") => p2p_subcommand_is_read(&argv[1..]),
        _ => false,
    }
}

pub fn db_verb_from_value(arguments: &Value) -> DbVerb {
    extract_argv(arguments)
        .as_deref()
        .map(DbVerb::classify_argv)
        .unwrap_or(DbVerb::Unknown)
}

pub fn db_verb_from_str(arguments: &str) -> DbVerb {
    serde_json::from_str::<Value>(arguments)
        .map(|value| db_verb_from_value(&value))
        .unwrap_or(DbVerb::Unknown)
}

fn extract_argv(arguments: &Value) -> Option<Vec<String>> {
    let array = arguments.get("argv")?.as_array()?;
    array
        .iter()
        .map(|item| item.as_str().map(str::to_owned))
        .collect()
}

pub fn agent_verb_from_value(arguments: &Value) -> AgentVerb {
    extract_argv(arguments)
        .as_deref()
        .map(AgentVerb::classify_argv)
        .unwrap_or(AgentVerb::Unknown)
}

pub fn agent_verb_from_str(arguments: &str) -> AgentVerb {
    serde_json::from_str::<Value>(arguments)
        .map(|value| agent_verb_from_value(&value))
        .unwrap_or(AgentVerb::Unknown)
}

pub fn process_verb_from_value(arguments: &Value) -> ProcessVerb {
    extract_argv(arguments)
        .as_deref()
        .map(ProcessVerb::classify_argv)
        .unwrap_or(ProcessVerb::Unknown)
}

pub fn process_verb_from_str(arguments: &str) -> ProcessVerb {
    serde_json::from_str::<Value>(arguments)
        .map(|value| process_verb_from_value(&value))
        .unwrap_or(ProcessVerb::Unknown)
}

/// Lean `ToolPolicy.CommandVerbs.classifyProcessArgv` reads the words a `process`
/// call carries; this is how the caller gets them.
pub fn process_argv_from_str(arguments: &str) -> Vec<String> {
    serde_json::from_str::<Value>(arguments)
        .ok()
        .and_then(|value| extract_argv(&value))
        .unwrap_or_default()
}

pub fn is_session_message_call(tool_name: &str, arguments: &Value) -> bool {
    tool_name == AGENT_TOOL_NAME && agent_verb_from_value(arguments).is_session_message()
}

pub fn is_session_message_call_str(tool_name: &str, arguments: &str) -> bool {
    tool_name == AGENT_TOOL_NAME && agent_verb_from_str(arguments).is_session_message()
}

pub fn is_session_message_row(tool_name: &str, await_mode: &str) -> bool {
    tool_name == AGENT_TOOL_NAME && await_mode == "background"
}

pub fn is_agent_new_call(tool_name: &str, arguments: &Value) -> bool {
    tool_name == AGENT_TOOL_NAME && agent_verb_from_value(arguments).is_agent_new()
}

pub fn is_agent_new_call_str(tool_name: &str, arguments: &str) -> bool {
    tool_name == AGENT_TOOL_NAME && agent_verb_from_str(arguments).is_agent_new()
}

pub fn is_process_spawn_call(tool_name: &str, arguments: &Value) -> bool {
    tool_name == PROCESS_TOOL_NAME && process_verb_from_value(arguments).may_spawn_background()
}

pub fn is_process_spawn_call_str(tool_name: &str, arguments: &str) -> bool {
    tool_name == PROCESS_TOOL_NAME && process_verb_from_str(arguments).may_spawn_background()
}

pub fn is_process_wait_call(tool_name: &str, arguments: &Value) -> bool {
    tool_name == PROCESS_TOOL_NAME && process_verb_from_value(arguments).is_wait_control()
}

pub fn is_process_wait_call_str(tool_name: &str, arguments: &str) -> bool {
    tool_name == PROCESS_TOOL_NAME && process_verb_from_str(arguments).is_wait_control()
}
