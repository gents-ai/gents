use super::*;
use gents_protocol::tool_names::CONFIG_TOOL_NAME;
use gents_session::session::output_render::{ordered, Ordered};

#[cfg(any(test, feature = "test-fixtures"))]
pub mod agents;
#[cfg(not(any(test, feature = "test-fixtures")))]
pub(super) mod agents;
mod args;
mod authoring;
mod automation;
mod automation_inventory;
mod cleanup;
pub(super) use gents_session::agent_operations::contracts;
mod crud;
mod datastore;
mod discovery;
mod grants;
pub(super) mod guidance;
#[cfg(any(test, feature = "test-fixtures"))]
pub mod help;
#[cfg(not(any(test, feature = "test-fixtures")))]
pub(super) mod help;
mod inference;
mod inference_inventory;
pub(super) mod inventory;
mod mcp_views;
mod observe;
mod pack;
mod patch;
mod policy;
mod policy_names;
mod reads;
mod skill;
mod source;
mod trigger_destination;
mod trigger_explain;
mod ux;
mod ux_preview;
mod validate;

use args::{
    extract_agent_target, extract_allow_drop, extract_current_session, extract_shared, parse_limit,
    parse_patch, parse_patch_args, parse_patch_entries, ParsedArgs,
};
use cleanup::cleanup_target;
use contracts::help_patch_contracts;
pub(crate) use grants::observe_tenant_catalog_acp;
use observe::{append_receipt, log_config_call, observed_call};

pub fn help_resources() -> impl Iterator<Item = &'static str> {
    HELP_INDEX.iter().map(|(resource, _)| *resource)
}

const HELP_INDEX: &[(&str, &str)] = &[
    (
        "agent",
        "inspect yourself, create a role, or select its configuration",
    ),
    ("context", "prompt, skills, Tools and compaction"),
    ("tools", "host, delegation and other tool grants"),
    ("datastore", "collection tool definitions"),
    ("agent-target", "connect a helper, then grant it in Tools"),
    ("skill", "reusable instructions"),
    (
        "profile",
        "separate inference settings; select them on an agent",
    ),
    ("sampling", "temperature and sampling"),
    ("execution", "run limits"),
    ("retry-policy", "retry settings"),
    ("compaction", "context compaction"),
    ("backend", "inference endpoint"),
    ("mcp-service", "MCP registration"),
    ("task", "work performed by an agent"),
    ("trigger", "route an event to a task"),
    ("schedule", "timer"),
    ("event-source", "collection change source"),
    (
        "automation",
        "connect sources, tasks and triggers; wiring recipes",
    ),
    ("pack", "pack installation and authoring"),
    (
        "page",
        "a desktop page held on this node as a document, or shipped in a pack",
    ),
    ("source", "workspaces to build and install"),
    (
        "policy",
        "node permissions, document policies and relationships, as this agent",
    ),
    ("plugin", "inspect, run and select installed plugins"),
    (
        "ux",
        "render a pack's UI page in the real sandbox: ux preview",
    ),
    ("discovery", "external configuration scan"),
    ("cleanup", "atomic multi-document deletion"),
    ("validate", "check saved configuration and references"),
    ("batch", "ordered config calls"),
];

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub(super) struct CommandGuidance {
    pub(super) message: String,
    pub(super) next_call: Value,
}

impl CommandGuidance {
    /// The declared next call an erased error carries as its root or as a context value.
    pub(super) fn in_error(error: &anyhow::Error) -> Option<&Self> {
        error.downcast_ref::<Self>()
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigCommandParams {
    pub argv: Vec<String>,
    #[serde(default)]
    pub target_id: Option<String>,
    #[serde(default)]
    pub set: BTreeMap<String, Value>,
    #[serde(default)]
    pub clear: Vec<String>,
    #[serde(default)]
    pub options: BTreeMap<String, Value>,
    /// A committed write records this attempt in the same transaction.
    #[serde(default)]
    pub experience: Option<crate::memory::ExperienceArgs>,
}

impl ConfigCommandParams {
    fn into_argv(self) -> Result<Vec<String>> {
        anyhow::ensure!(!self.argv.is_empty(), "argv requires a config command");
        if config_help_resource(&self.argv).is_some() {
            let has_extras = self.target_id.is_some()
                || !self.set.is_empty()
                || !self.clear.is_empty()
                || !self.options.is_empty()
                || self.experience.is_some();
            if has_extras {
                if self.argv == ["help"]
                    && self.set.is_empty()
                    && self.clear.is_empty()
                    && self.experience.is_none()
                    && self.target_id.is_none()
                {
                    if let Some(topic) = self
                        .options
                        .get("topic")
                        .or_else(|| self.options.get("resource"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        let resource = help::help_resource(topic);
                        return Err(CommandGuidance {
                            message: format!(
                                "help accepts a command path only; remove target_id, set, clear, options and experience (use {{\"argv\":[\"help\",{resource:?}]}})"
                            ),
                            next_call: json!({"argv": ["help", resource]}),
                        }
                        .into());
                    }
                }
                bail!("help accepts a command path only; remove target_id, set, clear, options and experience");
            }
        }
        if let Some(next_call) = self.options_moved_out_of_argv() {
            return Err(CommandGuidance {
                message: "options go in the options object beside argv, not in argv as options.NAME tokens".into(),
                next_call,
            }
            .into());
        }
        let mut argv = self.argv;
        normalize_verbs(&mut argv);
        if let Some(id) = self.target_id {
            required_resource_id(Some(&id), "target_id")?;
            let words = argv.iter().map(String::as_str).collect::<Vec<_>>();
            let position = match words.as_slice() {
                [resource, "preview", "create" | "update" | "delete", ..]
                    if crud::resource_target(resource).is_some() && !(*resource == "agent" && words[2] == "create") => 3,
                [resource, "get" | "create" | "update" | "delete", ..]
                    if crud::resource_target(resource).is_some() && !(*resource == "agent" && words[1] == "create") => 2,
                ["datastore" | "agent-target" | "execution", "preview", "create" | "edit", ..]
                | ["agent", "preview", "edit" | "default", ..]
                | ["backend" | "profile", "preview", "create", ..]
                | ["pack", "preview", "install" | "update" | "remove", ..]
                | ["source", "preview", "install" | "delete", ..]
                | ["source", "file", _, ..] => 3,
                ["trigger", "explain", ..] => 2,
                ["datastore" | "agent-target" | "execution", "get" | "create" | "edit", ..]
                | ["mcp-service", "get" | "preview" | "edit", ..]
                | ["agent", "get" | "edit" | "default", ..]
                | ["backend", "get" | "create" | "discover", ..]
                | ["profile", "create", ..]
                | ["skill", "get", ..]
                | ["pack", "get" | "install" | "update" | "remove", ..]
                | ["plugin", "get" | "run", ..]
                | ["page", "lint", ..]
                | ["source", "get" | "create" | "update" | "delete" | "tag" | "untag" | "grant" | "revoke" | "build" | "run" | "install" | "receipts", ..] => 2,
                ["task", "run", ..] => 2,
                ["automation", "get" | "preview" | "edit", _, ..] => 3,
                ["get", ..] => 1,
                ["agent", "create" | "clone", ..] | ["agent", "preview", "create" | "clone", ..] => bail!(
                    "agent create/clone allocates the ID from options.display-name; omit target_id. The receipt returns the new agent, Context and Tools IDs; use resource update for later changes"
                ),
                ["tools", ..] => bail!(
                    "target_id is not accepted by tools; omit it and select the owning agent with options.agent, e.g. {{\"argv\":[\"tools\",\"get\"],\"options\":{{\"agent\":\"AGENT_DID\"}}}}"
                ),
                ["pack", "export", ..] => return Err(CommandGuidance {
                    message: "target_id is not accepted by \"pack export\"; pass the snake_case pack NAME in argv as [\"pack\",\"export\",\"NAME\"] with options.dir (default NAME), optional options.version (semver), and document selectors in options. See [\"pack\",\"export\",\"--help\"].".into(),
                    next_call: json!({"argv":["pack","export","--help"]}),
                }.into()),
                _ => bail!(
                    "target_id is not accepted by {:?}; see the command's --help for its parameters",
                    words.join(" ")
                ),
            };
            match argv.get(position).filter(|arg| !arg.starts_with('-')) {
                None => argv.insert(position, id),
                Some(given) if *given == id => {}
                Some(given) => bail!(
                    "target ID {given:?} in argv conflicts with target_id {id:?}; send one of them"
                ),
            }
        }
        let verb = argv.iter().skip(1).find(|word| word.as_str() != "preview");
        let composition = argv.first().is_some_and(|r| r == "agent")
            && verb.is_some_and(|v| matches!(v.as_str(), "create" | "clone"));
        if !composition && matches!(verb.map(String::as_str), Some("create" | "update" | "edit")) {
            if let Some(target) = argv.first().and_then(|r| crud::resource_target(r)) {
                let misplaced: Vec<_> = self
                    .options
                    .keys()
                    .filter(|name| {
                        let backend_option = target == SelfConfigTarget::InferenceBackend
                            && verb.is_some_and(|v| v == "create")
                            && matches!(name.as_str(), "endpoint" | "name");
                        !backend_option && target.is_writable(name)
                    })
                    .collect();
                anyhow::ensure!(misplaced.is_empty(),
                    "{} fields belong in set, not options: {}. Move all listed fields together; preserve values and keep command selectors such as agent in options",
                    target.collection_name(), misplaced.iter().map(|name| format!("set.{name}")).collect::<Vec<_>>().join(", "));
            }
        }
        let argv_len_before_options = argv.len();
        let mut seen_options = BTreeSet::new();
        for (name, value) in self.options {
            let normalized = normalize_option_key(&name).with_context(|| {
                format!(
                    "invalid options key {name:?}; argv, target_id, set, clear and experience belong at the top level beside options. Option names use lowercase letters, digits, hyphens or underscores, without --"
                )
            })?;
            let flag = format!("--{normalized}");
            let is_switch = is_boolean_switch(&argv[..argv_len_before_options], &normalized);
            anyhow::ensure!(
                seen_options.insert(normalized),
                "duplicate option {flag} in options; supply either snake_case or kebab-case, not both"
            );
            anyhow::ensure!(
                !argv_has_flag(&argv[..argv_len_before_options], &flag),
                "option {flag} supplied in both argv and options"
            );
            if is_switch {
                match value {
                    Value::Bool(true) => argv.push(flag),
                    Value::Bool(false) => {}
                    other => bail!(
                        "option {name:?} is a boolean switch; pass true or false (got {other})"
                    ),
                }
                continue;
            }
            let values = if argv.first().map(String::as_str) == Some("pack") && flag == "--var" {
                match value {
                    Value::String(value) => vec![value],
                    Value::Array(items) if items.iter().all(Value::is_string) => items
                        .into_iter()
                        .filter_map(|item| item.as_str().map(ToOwned::to_owned))
                        .collect(),
                    Value::Object(entries) => {
                        let mut pairs = Vec::with_capacity(entries.len());
                        for (key, val) in entries {
                            anyhow::ensure!(
                                !key.trim().is_empty() && !key.contains('='),
                                "invalid options.var key {key:?}; variable names must be non-empty and must not contain '='"
                            );
                            let rendered = match val {
                                Value::String(s) => s,
                                Value::Number(n) => n.to_string(),
                                Value::Bool(b) => b.to_string(),
                                other => bail!(
                                    "options.var.{key} must be a string/scalar value (got {other}); pass options.var as [\"NAME=VALUE\", ...] or {{\"NAME\": \"VALUE\"}}"
                                ),
                            };
                            pairs.push(format!("{key}={rendered}"));
                        }
                        pairs
                    }
                    other => bail!(
                        "options.var must be [\"NAME=VALUE\", ...] or {{\"NAME\": \"VALUE\"}} (got {other})"
                    ),
                }
            } else {
                match value {
                    Value::String(value) => vec![value],
                    Value::Array(items)
                        if !items.is_empty() && items.iter().all(Value::is_string) =>
                    {
                        items
                            .into_iter()
                            .filter_map(|item| item.as_str().map(ToOwned::to_owned))
                            .collect()
                    }
                    value => vec![serde_json::to_string(&value)?],
                }
            };
            for value in values {
                argv.extend([flag.clone(), value]);
            }
        }
        for (field, value) in self.set {
            anyhow::ensure!(
                !field.is_empty()
                    && field
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'_'),
                "invalid patch field {field:?}; set/clear field names use underscores, not hyphens (e.g. system_prompt). Read resource update --help for writable fields"
            );
            argv.extend([
                "--set".into(),
                format!("{field}={}", serde_json::to_string(&value)?),
            ]);
        }
        for field in self.clear {
            argv.extend(["--clear".into(), field]);
        }
        Ok(argv)
    }
}

impl ConfigCommandParams {
    /// The same call with every `options.NAME VALUE` (or `options.NAME=VALUE`)
    /// argv token moved into `options`; `None` when argv holds none.
    fn options_moved_out_of_argv(&self) -> Option<Value> {
        let mut argv = Vec::with_capacity(self.argv.len());
        let mut options = self.options.clone();
        let mut words = self.argv.iter().peekable();
        while let Some(word) = words.next() {
            let Some(option) = word.strip_prefix("options.") else {
                argv.push(word.clone());
                continue;
            };
            let (name, value) = match option.split_once('=') {
                Some((name, value)) => (name, value.to_owned()),
                None => (
                    option,
                    words
                        .next_if(|next| !next.starts_with("options."))
                        .cloned()
                        .unwrap_or_else(|| "<VALUE>".to_owned()),
                ),
            };
            options.insert(name.to_owned(), Value::String(value));
        }
        (argv.len() != self.argv.len()).then(|| {
            let mut call = serde_json::Map::new();
            call.insert("argv".into(), json!(argv));
            if let Some(id) = &self.target_id {
                call.insert("target_id".into(), json!(id));
            }
            if !self.set.is_empty() {
                call.insert("set".into(), json!(self.set));
            }
            if !self.clear.is_empty() {
                call.insert("clear".into(), json!(self.clear));
            }
            call.insert("options".into(), json!(options));
            Value::Object(call)
        })
    }
}

fn normalize_option_key(name: &str) -> Option<String> {
    let bytes = name.as_bytes();
    let first = *bytes.first()?;
    let last = *bytes.last()?;
    if !first.is_ascii_lowercase() || !(last.is_ascii_lowercase() || last.is_ascii_digit()) {
        return None;
    }
    let mut prev_sep = false;
    for &byte in bytes {
        match byte {
            b'a'..=b'z' | b'0'..=b'9' => prev_sep = false,
            b'-' | b'_' if !prev_sep => prev_sep = true,
            _ => return None,
        }
    }
    let normalized = name.replace('_', "-");
    if matches!(
        normalized.as_str(),
        "argv" | "target-id" | "set" | "clear" | "experience"
    ) {
        return None;
    }
    Some(normalized)
}

fn command_switches(argv: &[String]) -> &'static [&'static str] {
    let words: Vec<&str> = argv.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["agent", "create", ..] | ["agent", "preview", "create", ..] => {
            gents_protocol::operations::agent::AGENT_CREATE.switches
        }
        ["agent", "clone", ..] | ["agent", "preview", "clone", ..] => {
            gents_protocol::operations::agent::AGENT_CLONE.switches
        }
        ["pack", "remove", ..] | ["pack", "preview", "remove", ..] => pack::PACK_REMOVE_SWITCHES,
        ["pack", "wire", ..] | ["pack", "preview", "wire", ..] => pack::PACK_WIRE_SWITCHES,
        ["source", "build", ..] => &["install"],
        ["source", "run", ..] => &["inverse"],
        ["source", "file", "edit", ..] => &["replace-all"],
        _ => &[],
    }
}

fn is_boolean_switch(argv: &[String], normalized_option: &str) -> bool {
    command_switches(argv).contains(&normalized_option)
}

fn argv_has_flag(argv: &[String], flag: &str) -> bool {
    argv.iter().any(|arg| {
        arg == flag
            || arg
                .strip_prefix(flag)
                .is_some_and(|rest| rest.starts_with('='))
    })
}

fn config_help_resource(argv: &[String]) -> Option<Option<&str>> {
    let first = argv.first()?.as_str();
    if matches!(first, "help" | "--help" | "-h") {
        return Some(argv.get(1).map(String::as_str));
    }
    let switches = command_switches(argv);
    let mut index = 1;
    while let Some(arg) = argv.get(index) {
        if matches!(arg.as_str(), "--help" | "-h") || (index == 1 && arg == "help") {
            return Some(Some(first));
        }
        index += if arg
            .strip_prefix("--")
            .is_some_and(|flag| !switches.contains(&flag))
        {
            2
        } else {
            1
        };
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CommandRoute<'a> {
    Help(Option<&'a str>),
    Batch,
    PluginRun,
    Command(&'a str),
}

pub(super) fn classify_command(argv: &[String]) -> Option<CommandRoute<'_>> {
    if let Some(resource) = config_help_resource(argv) {
        return Some(CommandRoute::Help(resource));
    }
    let command = argv.first().map(String::as_str)?;
    match command {
        "batch" => Some(CommandRoute::Batch),
        "plugin" if argv.get(1).is_some_and(|verb| verb == "run") => Some(CommandRoute::PluginRun),
        other => Some(CommandRoute::Command(other)),
    }
}

pub fn is_help_call(args: &Value) -> bool {
    serde_json::from_value::<ConfigCommandParams>(args.clone())
        .ok()
        .and_then(|params| params.into_argv().ok())
        .is_some_and(|argv| config_help_resource(&argv).is_some())
}

/// A help call's words after the resource: the verb, then what narrows it (a
/// Tools group, SDK export names), wherever `--help` sits among them.
const HELP_WORDS: usize = 12;

fn help_verb(argv: &[String]) -> Vec<&str> {
    let Some(first) = argv.first() else {
        return Vec::new();
    };
    let start = if matches!(first.as_str(), "help" | "--help" | "-h") {
        2
    } else {
        1
    };
    let mut words = argv
        .get(start..)
        .unwrap_or_default()
        .iter()
        .map(String::as_str)
        .filter(|word| !word.starts_with('-') && *word != "help")
        .take(HELP_WORDS)
        .collect::<Vec<_>>();
    if words.len() > 1 && words[0] == "preview" {
        words.remove(0);
    }
    words
}

fn required_resource_id<'a>(value: Option<&'a String>, label: &str) -> Result<&'a String> {
    value
        .filter(|id| !id.trim().is_empty() && !id.starts_with('-'))
        .with_context(|| format!("missing {label}: supply target_id, or a non-empty resource ID in argv before options or patch fields; see [\"help\"]"))
}

#[derive(Clone)]
pub struct ConfigCommandTool {
    pub(super) usage_cache: Arc<gents_inference::usage_observation::UsageCache>,
    pub(super) node: Arc<EmbeddedNode>,
    pub(super) node_did: String,
    pub(super) identity: Option<Arc<dyn NodeIdentity>>,
    pub(super) core: SelfConfigCore,
    pub(super) categories: BTreeSet<String>,
    pub(super) no_lockout: bool,
    pub(super) preview: bool,
    pub(super) process_ceiling: crate::surface::SelfConfigProcessCeiling,
    pub(super) execution: Arc<super::execution::ExecutionObservation>,
    pub(super) plugins: Arc<dyn crate::plugin_host::PluginHost>,
    pub(super) tasks: Arc<dyn gents_session::task_run::TaskRunService>,
    /// The plugins the calling agent's Tools select for this request.
    pub(super) selected_plugins: Vec<gents_documents::PluginToolRef>,
    /// The plugin tool names the process ceiling admits; `None` is all.
    pub(super) ceiling_plugins: Option<BTreeSet<String>>,
    pub(super) plugin_builder: Option<std::path::PathBuf>,
    pub(super) ux_preview_assets: Option<std::path::PathBuf>,
    pub(super) skill_pointers: Arc<crate::skill_pointer::SkillPointers>,
    /// Whether this Agent's Tools enable the memory tool; an experience
    /// argument is refused when they do not.
    pub(super) memory_enabled: bool,
    /// Whether this Agent's Tools enable the schema tool; installing a lens
    /// or a view source needs it.
    pub(super) schema_tool: bool,
    /// True when the agent is bounded by `TenantToolsCeiling` (non-Node-admin).
    pub(super) tenant_bounded: bool,
    /// Whether native DefraDB ACP confirmed `tenants#manage_agents` for this
    /// call (`SelfConfig.TenantToolsCeiling.effectiveAgentCatalogExposure`).
    pub(super) tenant_catalog_acp: bool,
    /// The attempt this call carries, when it carries one.
    pub(super) experience: Option<crate::memory::ExperienceArgs>,
    /// This call's position in a `batch`, so each item records its own
    /// attempt instead of colliding with the first.
    pub(super) batch_item: Option<usize>,
    /// The call this copy serves; [`Tool::call`] sets it on its own copy.
    pub(super) envelope: gents_loop::tool::ToolCallEnvelope,
}

impl Tool for ConfigCommandTool {
    const NAME: &'static str = CONFIG_TOOL_NAME;
    type Error = SelfConfigError;
    type Args = ConfigCommandParams;
    type Output = String;

    async fn definition(&self, _prompt: String) -> ToolDefinition {
        let has_node = self.categories.contains("node");
        let has_agent = self.categories.contains("agent");
        let has_catalog = self.holds_catalog_grant();
        let preview_sentence = if self.preview {
            " Preview writes nothing."
        } else {
            ""
        };
        let validate_sentence = if has_node {
            " [\"validate\"] audits saved configuration."
        } else {
            ""
        };
        let agent_sentence = if has_catalog {
            "\nAgent IDs are DIDs: copy the exact agent_did from create or [\"agent\",\"list\"]."
        } else if has_agent {
            "\nAgent IDs are DIDs: inspect yours with [\"agent\",\"get\"]."
        } else {
            ""
        };
        let options_desc = if has_catalog {
            "Named options (no --). agent create/clone take options (incl. options.profile), not set."
        } else {
            "Named options (no --)."
        };
        let mut properties = serde_json::Map::from_iter([
            (
                "argv".to_owned(),
                json!({
                    "type": "array",
                    "items": {"type": "string"},
                    "minItems": 1,
                    "description": "Command words."
                }),
            ),
            (
                "target_id".to_owned(),
                json!({"type":"string", "description":"Document ID (or pass after verb in argv)."}),
            ),
            (
                "set".to_owned(),
                json!({"type":"object", "additionalProperties":true, "description":"Fields to set (replaces whole field; group fields like set.datastore replace the entire group)."}),
            ),
            (
                "clear".to_owned(),
                json!({"type":"array", "items":{"type":"string"}, "description":"Fields to clear."}),
            ),
            (
                "options".to_owned(),
                json!({"type":"object", "additionalProperties":true, "description": options_desc}),
            ),
        ]);
        if self.memory_enabled {
            properties.insert(
                "experience".to_owned(),
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "description": "Record an experience attempt in the same transaction on an edit, create, clone, disable, default or update write; preview and every other verb record nothing.",
                    "properties": {
                        "problem_key": {"type":"string", "minLength":1, "description":"A problem_key from memory problems."},
                        "new_problem": {"type":"string", "minLength":1, "description":"The root cause when no existing problem explains the failure."},
                        "what": {"type":"string", "minLength":1, "description":"The change; defaults to the collection, target and changed fields."},
                        "rationale": {"type":"string", "description":"Why this change should work."},
                        "predicted": {"type":"array", "items":{"type":"string"}, "description":"Fixes predicted before testing."}
                    },
                    "required": ["rationale"],
                    "oneOf": [{"required":["problem_key"]}, {"required":["new_problem"]}]
                }),
            );
        }
        ToolDefinition {
            name: Self::NAME.to_owned(),
            description: format!(
                "Read/change Gents config via native API (not a shell; schemas and data use db).\nargv:[RESOURCE,VERB] with list/get/create/update/delete. Writes commit immediately.{preview_sentence}{validate_sentence}{agent_sentence} [\"help\"] lists granted resources; [\"help\",RESOURCE] shows fields."
            ),
            parameters: json!({
                "type": "object",
                "properties": properties,
                "required": ["argv"],
                "additionalProperties": false
            }),
        }
    }

    async fn call(
        &self,
        args: Self::Args,
        context: &gents_loop::tool::ToolCallEnvelope,
    ) -> Result<Self::Output, Self::Error> {
        let mut call = Self {
            execution: Arc::new(super::execution::ExecutionObservation::default()),
            envelope: context.clone(),
            tenant_catalog_acp: self.observe_tenant_catalog_acp().await?,
            ..self.clone()
        };
        let experience = args.experience.clone();
        call.experience = experience.clone();
        let mut previewing = false;
        let mut deleting = false;
        let mut help = false;
        let observed = observed_call(&args);
        let words = args.argv.clone();
        let result = async {
            if let Some(experience) = &experience {
                experience.validate()?;
                anyhow::ensure!(
                    call.memory_enabled,
                    "memory is disabled for this agent; enable memory in Tools before recording experience"
                );
            }
            if args.argv.first().map(String::as_str) == Some("pack")
                && args.argv.get(1).map(String::as_str) == Some("export")
                && args.target_id.is_some()
                && call.process_ceiling.file_mode != gents_documents::FileToolMode::ReadWrite
                && call.core.held_grants().pack_install
            {
                return Err(CommandGuidance {
                    message: "pack export requires readwrite files; see [\"help\",\"pack\"]".into(),
                    next_call: json!({"argv": ["help", "pack"]}),
                }
                .into());
            }
            let argv = args.into_argv()?;
            if experience.is_some() && !accepts_experience(&argv) && argv.first().map(String::as_str) != Some("batch") {
                anyhow::bail!(
                    "experience is recorded only by configuration document writes (edit, create, clone, disable, default, update; not source, pack or policy calls); remove it from this call, or record the attempt with memory attempt"
                );
            }
            previewing = argv.iter().any(|word| word == "preview");
            deleting = argv.first().is_some_and(|word| word == "cleanup")
                || argv.iter().take(3).any(|word| word == "delete")
                || argv.first().is_some_and(|word| word == "pack")
                    && argv.iter().take(3).any(|word| word == "remove");
            help = config_help_resource(&argv).is_some() || ux_preview::is_ux_preview(&argv);
            call.dispatch(&argv).await
        }
        .await;
        let receipt = call.execution.receipt();
        log_config_call(&words, &observed, help, previewing, &result);
        match result {
            Ok(text) if help => Ok(text),
            Ok(text) => append_receipt(&text, &receipt).map_err(Into::into),
            Err(error) => {
                let (message, recovery) = call.failure_guidance(&error, &words, deleting);
                let skill = (!help)
                    .then(|| call.failure_skill(context, &words))
                    .flatten();
                let failure = ordered! {
                    "error": message,
                    "skill": skill,
                    "batch": crud::BatchFailure::in_error(&error).map(|failure| json!({"atomic":false,"results":failure.results,"failed_index":failure.failed_index,"unattempted":failure.unattempted})),
                    "recovery": recovery,
                    "config_execution": receipt,
                };
                Err(
                    anyhow::anyhow!(serde_json::to_string(&failure).map_err(anyhow::Error::from)?)
                        .into(),
                )
            }
        }
    }
}

impl ConfigCommandTool {
    /// The line a failed non-help call names the caller's covering skill with,
    /// the first time that resource fails in this request.
    fn failure_skill(
        &self,
        context: &gents_loop::tool::ToolCallEnvelope,
        argv: &[String],
    ) -> Option<String> {
        let (resource, rest) = argv.split_first()?;
        let path = [CONFIG_TOOL_NAME, help::help_resource(resource)]
            .into_iter()
            .chain(
                rest.iter()
                    .map(String::as_str)
                    .filter(|word| !word.starts_with('-') && *word != "preview"),
            )
            .collect::<Vec<_>>();
        let request = context
            .runtime()
            .and_then(|runtime| runtime.request_id)
            .unwrap_or_default();
        self.skill_pointers.failure(&request, &path)
    }

    async fn observe_tenant_catalog_acp(&self) -> anyhow::Result<bool> {
        let actor_did = self.core.identity().ok().map(|did| did.to_string());
        grants::observe_tenant_catalog_acp(
            &self.node,
            &self.node_did,
            actor_did.as_deref(),
            &self.categories,
            self.tenant_bounded,
        )
        .await
    }

    pub(super) fn enabled_resources(&self) -> Vec<&'static str> {
        grants::model_resources_with_catalog(
            &self.categories,
            self.core.held_grants().pack_install,
            self.holds_catalog_grant(),
            self.tenant_bounded,
        )
    }

    /// Whether the caller holds effective agent-catalog exposure (category
    /// `node` for node-tier actors, or `agent` + native ACP
    /// `tenants#manage_agents` for tenant-bounded actors; Lean
    /// `SelfConfig.TenantToolsCeiling.effectiveAgentCatalogExposure`).
    ///
    /// A shared Context or Tools edit lands on every agent that selects it, so
    /// it needs catalog authority, not just the caller's own row.
    /// `options.shared = "acknowledge"` waives the sharing refusal only.
    pub(super) fn holds_catalog_grant(&self) -> bool {
        grants::effective_agent_catalog_exposure(
            self.categories.contains("node"),
            self.categories.contains("agent"),
            self.tenant_bounded,
            self.tenant_catalog_acp,
        )
    }

    pub(super) async fn caller_is_node_admin(&self) -> Result<bool> {
        if self.tenant_bounded {
            return Ok(false);
        }
        let Ok(access) = self.core.access() else {
            return Ok(false);
        };
        let Some(actor_did) = access.actor_did() else {
            return Ok(false);
        };
        if let Some(node) = access.local_node() {
            return Ok(gents_store::identity::actor_holds_node_update(
                node,
                &self.node_did,
                &actor_did,
            )
            .await
            .unwrap_or(false));
        }
        let owner = self.node_did.clone();
        Ok(access
            .transact_readonly("self_config.node_admin_check", |txn| {
                let owner = owner.clone();
                Box::pin(async move { txn.caller_holds_node_update(&owner).await })
            })
            .await
            .unwrap_or(false))
    }

    pub(super) async fn caller_is_node_tier(&self) -> Result<bool> {
        if self.tenant_bounded {
            return Ok(false);
        }
        let Ok(access) = self.core.access() else {
            return Ok(false);
        };
        let owner = self.node_did.clone();
        Ok(access
            .transact_readonly("self_config.node_tier_check", |txn| {
                let owner = owner.clone();
                Box::pin(async move { txn.caller_may_create_node_tier_config(&owner, true).await })
            })
            .await
            .unwrap_or(false))
    }

    /// Access for reading redacted account labels and usage summaries in
    /// `config ["backend", "accounts"]` and `config ["backend", "limits"]`.
    /// Because `secret_configuration` (`OAuthCredential`) grants `read` strictly
    /// to `runtime_writer` (never exposing raw OAuth tokens to any Agent), a
    /// caller that holds DefraDB ACP `nodes#read` (e.g. `AdminEngineer` or a
    /// single-user agent with `nodes#runtime_reader`) reads redacted summaries
    /// through the local runtime while unprivileged agents and all tenant actors
    /// remain strictly on their own caller access.
    pub(super) async fn account_summary_access(
        &self,
    ) -> Result<gents_store::config_client::ConfigAccess> {
        let access = self.core.access()?;
        let Some(actor_did) = access.actor_did() else {
            return Ok(access);
        };
        if access.local_node().is_none() {
            return Ok(access);
        }
        let owner = self.node_did.clone();
        let holds_node_read = access
            .transact_readonly("self_config.node_read_check", |txn| {
                let owner = owner.clone();
                let actor_did = actor_did.clone();
                Box::pin(async move {
                    let query = format!(
                        r#"{{ Node(filter: {{ node_did: {{ _eq: "{}" }} }}, limit: 1) {{ _docID }} }}"#,
                        gents_store::graphql::escape_graphql_string(&owner)
                    );
                    let resp = txn.execute(&query).await?;
                    let rows = gents_protocol::graphql::graphql_rows_from_response(&resp, "Node");
                    let Some(doc_id) = rows
                        .first()
                        .and_then(|row| row.get("_docID"))
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                    else {
                        return Ok::<bool, gents_store::config_client::ConfigClientError>(false);
                    };
                    let Ok(actor) = identity::Did::new(&actor_did) else {
                        return Ok(false);
                    };
                    txn.actor_holds_document_permission(
                        &actor,
                        "Node",
                        std::slice::from_ref(&doc_id),
                        defra_node::DocumentAccessMode::Named {
                            permission: "read".to_owned(),
                            node_permission: gents_store::config_client::NodePermission::DocumentRead,
                        },
                    )
                    .await
                })
            })
            .await
            .unwrap_or(false);
        if holds_node_read {
            return gents_inference::auth::credential::runtime_credential_access(
                &self.node,
                &self.node_did,
            );
        }
        Ok(access)
    }

    /// The attempt the committing write carries, with the embedder a new
    /// problem needs. A preview stages nothing.
    pub(super) async fn experience_attempt(
        &self,
        committing: bool,
    ) -> Result<Option<crate::memory::AttemptRequest>> {
        match &self.experience {
            Some(args) if committing => Ok(Some(crate::memory::AttemptRequest::from_envelope(
                args.clone(),
                crate::memory::embedder().await?,
                self.core.agent_did(),
                &self.envelope,
                self.batch_item.unwrap_or(0),
            ))),
            _ => Ok(None),
        }
    }

    async fn dispatch(&self, argv: &[String]) -> Result<String> {
        if ux_preview::is_ux_preview(argv) {
            return self.ux_preview(argv).await;
        }
        let route = classify_command(argv)
            .ok_or_else(|| anyhow::anyhow!("missing config command; see [\"help\"]"))?;
        let command = match route {
            CommandRoute::Help(resource) => return self.pointed_help(resource, help_verb(argv)),
            CommandRoute::Batch => "batch",
            CommandRoute::PluginRun => "plugin",
            CommandRoute::Command(command) => command,
        };
        if command == "schema" {
            if self.schema_tool {
                bail!("Schema management uses the db tool (argv:[\"schema\",...]). Call db with argv:[\"help\",\"schema\"].");
            }
            bail!("Schema management uses the db tool (not granted to this agent); configure via Tools.built_ins.enable_schema_tool");
        }
        if matches!(command, "documents" | "document" | "docs" | "doc") {
            bail!(
                "Application data documents use the db tool (query, mutate, and schema subcommands), not config (enable them in Tools.datastore / Tools.built_ins.enable_schema_tool). Granted config resources: {}. See [\"help\"]",
                self.enabled_resources().join(", ")
            );
        }
        if argv.get(1).is_some_and(|verb| verb == "apply") {
            if let Some(refusal) = apply_refusal(command) {
                bail!(refusal);
            }
        }
        if crud::resource_target(command).is_some() {
            let preview = argv.get(1).is_some_and(|v| v == "preview");
            let preview_operand = argv.get(2).map(String::as_str);
            let bound_preview = preview
                && (preview_operand.is_none_or(|v| v.starts_with('-'))
                    || command == "profile"
                        && matches!(
                            preview_operand,
                            Some(
                                "profile"
                                    | "sampling"
                                    | "execution"
                                    | "retry-policy"
                                    | "compaction"
                            )
                        )
                    || command == "mcp-service");
            if let Some(verb) = argv.get(if preview && !bound_preview { 2 } else { 1 }) {
                let common = [
                    "list", "get", "create", "update", "delete", "edit", "preview",
                ];
                let extra = match command {
                    "agent" => ["clone", "disable", "default", "context"].contains(&verb.as_str()),
                    "backend" => ["discover", "accounts", "limits"].contains(&verb.as_str()),
                    "skill" => verb == "import",
                    "task" => verb == "run",
                    "trigger" => verb == "explain",
                    "page" => verb == "lint",
                    _ => false,
                };
                if !common.contains(&verb.as_str()) && !extra {
                    if command == "datastore" && verb == "validate" {
                        return Err(CommandGuidance {
                            message: "validate audits saved configuration, including datastore selections; it is a top-level command.".into(),
                            next_call: json!({"argv":["validate"]}),
                        }.into());
                    }
                    return Err(CommandGuidance {
                        message: format!("unknown {command} verb {verb:?}; configuration documents use list, get, create, update and delete. Runtime history belongs to sessions."),
                        next_call: json!({"argv":[command,"--help"]}),
                    }.into());
                }
            }
        }
        if let Some(result) = self.crud(argv).await? {
            return Ok(result);
        }
        match route {
            CommandRoute::Help(_) => unreachable!("help returned above"),
            CommandRoute::Batch => self.batch(argv).await,
            CommandRoute::PluginRun => self.plugin_run(&argv[2..]).await,
            CommandRoute::Command(command) => match command {
                "get" => {
                    let (agent_did, rest) = extract_agent_target(&argv[1..])?;
                    if !rest.is_empty() {
                        return Err(self.verb_first_get_guidance(&rest[0]).into());
                    }
                    let core = self.target_core(agent_did.as_deref(), None).await?;
                    let value = core
                        .read_effective_config(&self.categories, self.no_lockout, self.preview)
                        .await?;
                    Ordered::reading_order(value, EFFECTIVE_ORDER).pretty()
                }
                "agent" => self.agent(&argv[1..]).await,
                "tools" => self.bound_document("tools", &argv[1..]).await,
                "datastore" => self.datastore(&argv[1..]).await,
                "agent-target" | "execution" => {
                    bail!("use {command} list|get|create|update|delete; see [\"help\",\"{command}\"]")
                }
                "profile" => self.profile(&argv[1..]).await,
                "backend" => self.backend(&argv[1..]).await,
                "mcp-service" => self.mcp_service(&argv[1..]).await,
                "automation" => self.automation(&argv[1..]).await,
                "trigger" => self.trigger_explain(&argv[1..]).await,
                "cleanup" => self.cleanup(&argv[1..]).await,
                "pack" => self.pack(&argv[1..]).await,
                "policy" => self.policy(&argv[1..]).await,
                "ux" => self.ux(&argv[1..]).await,
                "task" => self.task_run(&argv[1..]).await,
                "plugin" => self.plugin(&argv[1..]).await,
                "page" => self.page(&argv[1..]).await,
                "source" => self.source(&argv[1..]).await,
                "skill" => self.skill(&argv[1..]).await,
                "discovery" => self.discovery(&argv[1..]).await,
                "validate" => self.validate_saved(&argv[1..]).await,
                other => bail!(
                    "unknown config resource or command {other:?}; put the resource first, e.g. [\"profile\",\"list\"]. Accepted: help, get, {}. See [\"help\"]",
                    self.enabled_resources().join(", ")
                ),
            },
        }
    }
}

impl ConfigCommandTool {
    fn verb_first_get_guidance(&self, target: &str) -> CommandGuidance {
        let enabled = self.enabled_resources();
        let resource = help::help_resource(target);
        if enabled.contains(&resource) {
            let next_call = match resource {
                "tools" | "validate" | "policy" => Some(json!({"argv": [resource, "get"]})),
                "agent" => Some(json!({
                    "argv": ["agent", if self.holds_catalog_grant() { "list" } else { "get" }]
                })),
                "discovery" => Some(json!({"argv": ["discovery", "scan"]})),
                _ if crud::resource_target(resource).is_some()
                    || matches!(resource, "pack" | "plugin" | "ux" | "source") =>
                {
                    Some(json!({"argv": [resource, "list"]}))
                }
                _ => None,
            };
            if let Some(next_call) = next_call {
                let accepted = match resource {
                    "tools" | "validate" | "policy" => format!("[\"{resource}\",\"get\"]"),
                    "discovery" => "[\"discovery\",\"scan\"]".to_owned(),
                    _ => format!("[\"{resource}\",\"get\"|\"list\"]"),
                };
                return CommandGuidance {
                    message: format!(
                        "Put the resource before the verb: use {accepted} instead of [\"get\",{target:?}]."
                    ),
                    next_call,
                };
            }
            return CommandGuidance {
                message: format!(
                    "Put the resource before the verb; see [\"help\",{resource:?}] for {resource} commands."
                ),
                next_call: json!({"argv": ["help", resource]}),
            };
        }
        if grants::agent_command_exposed(&self.categories)
            && help::page(resource).is_none()
            && !matches!(resource, "help" | "get" | "batch")
        {
            return CommandGuidance {
                message: "Put the resource before the verb: use agent get to inspect an agent."
                    .into(),
                next_call: json!({"argv": ["agent", "get"], "target_id": target}),
            };
        }
        CommandGuidance {
            message: format!(
                "Put the resource before the verb (cannot run [\"get\",{target:?}]); call [\"help\"] for granted resources: {}.",
                enabled.join(", ")
            ),
            next_call: json!({"argv": ["help"]}),
        }
    }
}

/// Whether `argv` names a write that records an experience attempt: the edit,
/// create, clone, disable or default write of a resource, including its
/// `preview` form, which reports that nothing was recorded. A read, delete,
/// cleanup or policy call records nothing, so experience is refused before it
/// can run.
fn accepts_experience(argv: &[String]) -> bool {
    let Some((resource, rest)) = argv.split_first() else {
        return false;
    };
    if matches!(resource.as_str(), "source" | "pack" | "policy") {
        return false;
    }
    let rest = match rest.first().map(String::as_str) {
        Some("preview") => &rest[1..],
        _ => rest,
    };
    matches!(
        rest.first().map(String::as_str),
        Some("edit" | "create" | "clone" | "disable" | "default" | "update")
    )
}

fn normalize_verbs(argv: &mut Vec<String>) {
    let words = argv.iter().map(String::as_str).collect::<Vec<_>>();
    let drop = match words.as_slice() {
        ["automation", "preview", "edit" | "create", ..]
        | ["tools" | "backend" | "profile", "preview", "edit", ..] => Some(2),
        ["agent", "context", "preview", "edit", ..] => Some(3),
        _ => None,
    };
    if let Some(index) = drop {
        argv.remove(index);
    } else if words.starts_with(&["automation", "create"]) {
        argv[1] = "edit".to_owned();
    }
}

fn apply_refusal(resource: &str) -> Option<String> {
    let form = match resource {
        "pack" => "[\"pack\",\"install\",PACKAGE] with options.digest from [\"pack\",\"preview\",\"install\",PACKAGE]".to_owned(),
        "cleanup" => "[\"cleanup\",\"remove\"] with options.target and options.digest from [\"cleanup\",\"preview\"]".to_owned(),
        "skill" => "[\"skill\",\"import\",SKILL_ID,PATH]".to_owned(),
        _ => "the previewed call with its target_id, options and set, removing \"preview\" from argv and putting \"edit\" in its place when no create or edit follows it".to_owned(),
    };
    Some(format!("{resource} has no apply verb; use {form}"))
}
