use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

use gents_documents::{
    EvalCapture, EvalCase, EvalCheckRef, EvalDefinition, EvalFixtureDocument, EvalFixtures,
};
use gents_pack::pack::core_packs::{enabled_wiring, init_wiring, StarterBundle};
use gents_pack::pack::{PackManifest, AGENT_SLOT_REFERENCE_PREFIX};
use gents_protocol::row::MAILBOX_COLLECTION;
use gents_session::surface_root::{ENGINEER_MAILBOX_SURFACE_ID, NODE_ONLY_SELF_CONFIG_CATEGORIES};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::wave::{extract_conflict_surface, ConflictSurface};
use super::ClusterError;
use crate::runner::harness::{REQUESTS_COLLECTION, SERVER_COLLECTION, URL_TOKEN};

const PACK_INSTALL_COLLECTIONS: [&str; 2] = ["PackInstallation", "SourceWorkspace"];
const NODE_INFRA_COLLECTIONS: [&str; 10] = [
    "InferenceBackend",
    "InferenceBackendMetadata",
    "BackendCredential",
    "OAuthCredential",
    "ToolServiceRegistry",
    "Peer",
    "Enrollment",
    "NodeRuntime",
    "OwedDelivery",
    "CommandTaskRun",
];
const FORENSICS_FIXTURE_COLLECTIONS: [&str; 7] = [
    "Node",
    "AgentRequest",
    "AgentMessage",
    "AgentToolCall",
    "InferenceCall",
    "AgentSession",
    "WorkspaceRoot",
];
const DEDICATED_OPT_OUT_TAGS: [&str; 3] = ["dedicated_only", "scope:dedicated", "no_pool"];

/// Operator-requested placement scope policy for a run or batch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeSelection {
    /// Pool eligible pure-DB trials on a shared server generation; route
    /// ineligible trials to dedicated servers automatically.
    #[default]
    Auto,
    /// Require pooled execution on a shared server; refuse any ineligible trial.
    Pooled,
    /// Run every trial on its own dedicated server.
    Dedicated,
}

impl ScopeSelection {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Pooled => "pooled",
            Self::Dedicated => "dedicated",
        }
    }
}

impl fmt::Display for ScopeSelection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Honest isolation classification recorded on every pooled trial report.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PooledWorkload {
    /// Zero app collections, or every app collection declared/checked by the
    /// case is bound to a DefraDB `@policy` directive.
    StrictAcp,
    /// One or more app collections lack `@policy`; DefraDB exposes unprotected
    /// collections by name to any actor on the node, so wave separation yields
    /// name-disjoint throughput rather than strict ACP isolation on app tables.
    DisjointPublicCollections,
}

impl PooledWorkload {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StrictAcp => "strict_acp",
            Self::DisjointPublicCollections => "disjoint_public_collections",
        }
    }
}

impl fmt::Display for PooledWorkload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Concrete reason why a case cannot run in `Scope::Pooled` and must run `Dedicated`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DedicatedReason {
    HostBashEnabled,
    SuiteOptOut,
    SubjectPackHasPlugins,
    PackOrWasmInstallFixture { detail: String },
    FixtureServerRequired,
    NodeInfrastructureFixture { collection: String },
    InheritedNodeOrForensicsFixture { detail: String },
    WorkspaceFileFixture { detail: String },
    TenantCeilingCapability { detail: String },
}

impl fmt::Display for DedicatedReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HostBashEnabled => write!(f, "host_bash is enabled"),
            Self::SuiteOptOut => write!(f, "suite explicitly opted out of pooling"),
            Self::SubjectPackHasPlugins => write!(f, "subject pack ships native/WASM plugins"),
            Self::PackOrWasmInstallFixture { detail } => {
                write!(f, "pack/WASM installation fixture ({detail})")
            }
            Self::FixtureServerRequired => write!(f, "case requires a $fixture_server"),
            Self::NodeInfrastructureFixture { collection } => {
                write!(f, "node infrastructure fixture ({collection})")
            }
            Self::InheritedNodeOrForensicsFixture { detail } => {
                write!(f, "inherited-node/forensics/offline fixture ({detail})")
            }
            Self::WorkspaceFileFixture { detail } => {
                write!(f, "workspace file fixture/capture ({detail})")
            }
            Self::TenantCeilingCapability { detail } => {
                write!(f, "capability outside TenantEngineer ceiling ({detail})")
            }
        }
    }
}

/// Subject-pack context used alongside the frozen [`EvalDefinition`] and [`EvalCase`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EligibilityContext {
    pub tools_unrestricted_bash: bool,
    pub subject_pack_has_plugins: bool,
    pub pack_schemas: Vec<String>,
    pub explicit_opt_out: bool,
    pub subject_tenant_ceiling_blockers: Vec<String>,
    /// Number of agents declared in the subject pack's `pack_config.json`
    /// (`0` when not loaded; callers treat `0` as the 1 base Engineer agent).
    pub subject_agent_count: usize,
}

impl EligibilityContext {
    /// Reads pack metadata and declared pack SDLs from a materialized subject pack directory.
    pub fn from_pack_dir(pack_dir: &Path, tools_unrestricted_bash: bool) -> Self {
        Self::from_reader(tools_unrestricted_bash, |relative| {
            std::fs::read(pack_dir.join(relative)).map_err(|err| err.to_string())
        })
    }

    /// Reads pack metadata and declared pack SDLs from in-memory subject pack files.
    pub fn from_subject_files(
        files: &std::collections::BTreeMap<String, Vec<u8>>,
        tools_unrestricted_bash: bool,
    ) -> Self {
        Self::from_reader(tools_unrestricted_bash, |relative| {
            let key = relative.strip_prefix("./").unwrap_or(relative);
            files
                .get(key)
                .cloned()
                .ok_or_else(|| format!("missing subject file {key:?}"))
        })
    }

    fn from_reader<F>(tools_unrestricted_bash: bool, read_file: F) -> Self
    where
        F: Fn(&str) -> Result<Vec<u8>, String>,
    {
        let mut ctx = Self {
            tools_unrestricted_bash,
            ..Self::default()
        };
        let bytes = match read_file("manifest.json") {
            Ok(bytes) => bytes,
            Err(err) => {
                ctx.subject_tenant_ceiling_blockers
                    .push(format!("unreadable subject manifest.json ({err})"));
                return ctx;
            }
        };
        let manifest = match serde_json::from_slice::<PackManifest>(&bytes) {
            Ok(manifest) => manifest,
            Err(err) => {
                ctx.subject_tenant_ceiling_blockers
                    .push(format!("invalid subject manifest.json ({err})"));
                return ctx;
            }
        };
        ctx.subject_pack_has_plugins = !manifest.metadata.plugins.is_empty();
        for relative in &manifest.schemas {
            if let Ok(raw) = read_file(relative) {
                if let Ok(sdl) = String::from_utf8(raw) {
                    ctx.pack_schemas.push(sdl);
                }
            }
        }
        if let Some(config_path) = manifest.config.as_deref() {
            match read_file(config_path).and_then(|config_bytes| {
                serde_json::from_slice::<Value>(&config_bytes).map_err(|err| err.to_string())
            }) {
                Ok(config) => {
                    ctx.subject_agent_count = config
                        .get("agents")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len);
                    inspect_subject_pack_config(&config, &mut ctx.subject_tenant_ceiling_blockers);
                }
                Err(err) => {
                    ctx.subject_tenant_ceiling_blockers
                        .push(format!("unreadable subject config {config_path} ({err})"));
                }
            }
        }
        ctx
    }
}

/// Classification outcome for one frozen case attempt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum EligibilityDecision {
    Pooled {
        workload: PooledWorkload,
        #[serde(skip)]
        conflicts: ConflictSurface,
    },
    Dedicated {
        reasons: Vec<DedicatedReason>,
    },
}

impl EligibilityDecision {
    pub fn is_pooled(&self) -> bool {
        matches!(self, Self::Pooled { .. })
    }
}

/// Resolved execution placement after combining [`ScopeSelection`] with [`EligibilityDecision`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedScope {
    Pooled {
        workload: PooledWorkload,
        conflicts: ConflictSurface,
    },
    Dedicated {
        reasons: Vec<DedicatedReason>,
    },
}

/// Classifies a frozen `(definition, case)` pair as either `Pooled` (with an
/// honest [`PooledWorkload`]) or `Dedicated` (with every blocking reason).
pub fn classify_case(
    definition: &EvalDefinition,
    case: &EvalCase,
    ctx: &EligibilityContext,
) -> EligibilityDecision {
    let mut reasons = Vec::new();

    if definition.subject.host_bash || ctx.tools_unrestricted_bash {
        reasons.push(DedicatedReason::HostBashEnabled);
    }
    if ctx.explicit_opt_out
        || definition.tags.iter().any(|tag| {
            let lowered = tag.trim().to_ascii_lowercase();
            DEDICATED_OPT_OUT_TAGS.contains(&lowered.as_str())
        })
    {
        reasons.push(DedicatedReason::SuiteOptOut);
    }
    if ctx.subject_pack_has_plugins {
        reasons.push(DedicatedReason::SubjectPackHasPlugins);
    }
    for detail in &ctx.subject_tenant_ceiling_blockers {
        push_unique(
            &mut reasons,
            DedicatedReason::TenantCeilingCapability {
                detail: detail.clone(),
            },
        );
    }
    inspect_core_packs(
        &definition.subject.core_packs,
        &definition.subject.enabled_core_packs,
        &mut reasons,
    );

    let mut fixture_server_seen = false;
    let mut has_task_fixture = false;
    for fixtures in [definition.fixtures.as_ref(), case.fixtures.as_ref()]
        .into_iter()
        .flatten()
    {
        inspect_fixtures(
            fixtures,
            &mut reasons,
            &mut fixture_server_seen,
            &mut has_task_fixture,
        );
    }

    for stage in &case.stages {
        inspect_stage(
            stage,
            has_task_fixture,
            &mut reasons,
            &mut fixture_server_seen,
        );
    }
    if fixture_server_seen {
        reasons.push(DedicatedReason::FixtureServerRequired);
    }

    if !reasons.is_empty() {
        return EligibilityDecision::Dedicated { reasons };
    }

    let conflicts = extract_conflict_surface(definition, case, &ctx.pack_schemas);
    let workload = if conflicts.app_collections.is_empty()
        || (conflicts.unprotected_collections.is_empty()
            && conflicts
                .app_collections
                .iter()
                .all(|col| conflicts.policy_protected_collections.contains(col)))
    {
        PooledWorkload::StrictAcp
    } else {
        PooledWorkload::DisjointPublicCollections
    };
    EligibilityDecision::Pooled {
        workload,
        conflicts,
    }
}

/// Applies the caller's [`ScopeSelection`] policy to an [`EligibilityDecision`].
/// Never silently pools an ineligible case.
pub fn resolve_scope(
    requested: ScopeSelection,
    case_id: &str,
    decision: &EligibilityDecision,
) -> Result<ResolvedScope, ClusterError> {
    match requested {
        ScopeSelection::Dedicated => Ok(ResolvedScope::Dedicated {
            reasons: match decision {
                EligibilityDecision::Dedicated { reasons } => reasons.clone(),
                EligibilityDecision::Pooled { .. } => Vec::new(),
            },
        }),
        ScopeSelection::Auto => match decision {
            EligibilityDecision::Pooled {
                workload,
                conflicts,
            } => Ok(ResolvedScope::Pooled {
                workload: *workload,
                conflicts: conflicts.clone(),
            }),
            EligibilityDecision::Dedicated { reasons } => Ok(ResolvedScope::Dedicated {
                reasons: reasons.clone(),
            }),
        },
        ScopeSelection::Pooled => match decision {
            EligibilityDecision::Pooled {
                workload,
                conflicts,
            } => Ok(ResolvedScope::Pooled {
                workload: *workload,
                conflicts: conflicts.clone(),
            }),
            EligibilityDecision::Dedicated { reasons } => Err(ClusterError::IneligibleForPooled {
                case_id: case_id.to_owned(),
                reasons: reasons.iter().map(ToString::to_string).collect(),
            }),
        },
    }
}

fn inspect_core_packs(
    core_packs: &[String],
    enabled_core_packs: &[String],
    reasons: &mut Vec<DedicatedReason>,
) {
    let bundle = StarterBundle::embedded();
    for coordinate in core_packs {
        match bundle.by_coordinate(coordinate) {
            None => push_unique(
                reasons,
                DedicatedReason::PackOrWasmInstallFixture {
                    detail: format!("non-starter core pack {coordinate}"),
                },
            ),
            Some(pack) if init_wiring(pack.profile).consent_dynamic => push_unique(
                reasons,
                DedicatedReason::TenantCeilingCapability {
                    detail: format!("dynamic init core pack {}", pack.coordinate),
                },
            ),
            Some(_) => {}
        }
    }
    for coordinate in enabled_core_packs {
        match bundle.by_coordinate(coordinate) {
            None => push_unique(
                reasons,
                DedicatedReason::PackOrWasmInstallFixture {
                    detail: format!("non-starter enabled core pack {coordinate}"),
                },
            ),
            Some(pack) if enabled_wiring(pack.profile).consent_dynamic => push_unique(
                reasons,
                DedicatedReason::TenantCeilingCapability {
                    detail: format!("enabled opt-in dynamic core pack {}", pack.coordinate),
                },
            ),
            Some(_) => {}
        }
    }
}

fn inspect_subject_pack_config(config: &Value, blockers: &mut Vec<String>) {
    let engineer_tools_id = find_engineer_tools_id(config);
    if let Some(targets) = config.get("agent_targets").and_then(Value::as_array) {
        for target in targets {
            if let Some(target_id) = target.get("target_id").and_then(Value::as_str) {
                if target_id != "engineer" {
                    blockers.push(format!("subject agent_target {target_id}"));
                }
            }
        }
    }
    if let Some(tools_list) = config.get("tools").and_then(Value::as_array) {
        for tools in tools_list {
            let tools_id = tools
                .get("tools_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if engineer_tools_id.as_deref() == Some(tools_id) {
                if let Some(target_ids) = tools
                    .get("agents")
                    .and_then(|agents| agents.get("target_ids"))
                    .and_then(Value::as_array)
                {
                    for tid in target_ids.iter().filter_map(Value::as_str) {
                        if tid != "engineer" {
                            blockers.push(format!("subject engineer agents target {tid}"));
                        }
                    }
                }
                continue;
            }
            if tools_id.ends_with(":wide-open") {
                continue;
            }
            if let Some(detail) = tools_json_exceeds_tenant_ceiling(tools) {
                blockers.push(format!("subject tools {tools_id} ({detail})"));
            }
        }
    }
}

fn find_engineer_tools_id(config: &Value) -> Option<String> {
    let agents = config.get("agents")?.as_array()?;
    let engineer = agents.iter().find(|agent| {
        agent
            .get("tags")
            .and_then(Value::as_array)
            .is_some_and(|tags| {
                tags.iter().any(|tag| {
                    tag.as_str() == Some(gents_tools::builtin::self_config::ENGINEER_AGENT_TAG)
                })
            })
    })?;
    let context_id = engineer.get("context_id")?.as_str()?;
    let contexts = config.get("contexts")?.as_array()?;
    let context = contexts
        .iter()
        .find(|ctx| ctx.get("context_id").and_then(Value::as_str) == Some(context_id))?;
    context
        .get("tools_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn tools_json_exceeds_tenant_ceiling(doc: &Value) -> Option<&'static str> {
    if let Some(host) = doc.get("host").and_then(Value::as_object) {
        let files_on = host
            .get("files")
            .and_then(|f| f.get("mode"))
            .and_then(Value::as_str)
            .is_some_and(|mode| !mode.eq_ignore_ascii_case("off"));
        let bash_on = host
            .get("bash")
            .and_then(|b| b.get("mode"))
            .and_then(Value::as_str)
            .is_some_and(|mode| !mode.eq_ignore_ascii_case("off"));
        let cli_on = host
            .get("cli")
            .and_then(Value::as_array)
            .is_some_and(|cli| !cli.is_empty());
        if files_on || bash_on || cli_on {
            return Some("host tools");
        }
    }
    if doc
        .get("remote")
        .and_then(|r| r.get("services"))
        .and_then(Value::as_array)
        .is_some_and(|services| !services.is_empty())
    {
        return Some("remote MCP services");
    }
    if let Some(agents) = doc.get("agents").and_then(Value::as_object) {
        let enabled = agents.get("enabled").and_then(Value::as_bool) == Some(true);
        let has_targets = agents
            .get("target_ids")
            .and_then(Value::as_array)
            .is_some_and(|ids| !ids.is_empty());
        if enabled || has_targets {
            return Some("agent delegation");
        }
    }
    if let Some(built_ins) = doc.get("built_ins").and_then(Value::as_object) {
        if built_ins.get("enable_schema_tool").and_then(Value::as_bool) == Some(true) {
            return Some("schema DDL (enable_schema_tool)");
        }
        if built_ins.get("enable_p2p_tool").and_then(Value::as_bool) == Some(true)
            || built_ins
                .get("enable_p2p_mutations")
                .and_then(Value::as_bool)
                == Some(true)
        {
            return Some("P2P tools");
        }
        if built_ins
            .get("enable_external_import_tool")
            .and_then(Value::as_bool)
            == Some(true)
        {
            return Some("external import tool");
        }
    }
    None
}

fn task_json_has_host_execution(doc: &Value) -> bool {
    let has_command = doc
        .get("command")
        .is_some_and(|value| !value.is_null() && value != &Value::String(String::new()));
    let has_hooks = doc.get("hooks").is_some_and(|value| match value {
        Value::Null => false,
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
        _ => true,
    });
    has_command || has_hooks
}

fn inspect_fixtures(
    fixtures: &EvalFixtures,
    reasons: &mut Vec<DedicatedReason>,
    fixture_server_seen: &mut bool,
    has_task_fixture: &mut bool,
) {
    for file in &fixtures.files {
        if file.contents.contains(URL_TOKEN) {
            *fixture_server_seen = true;
        }
        if is_pack_or_wasm_path(&file.path) {
            push_unique(
                reasons,
                DedicatedReason::PackOrWasmInstallFixture {
                    detail: format!("fixture file {}", file.path),
                },
            );
        } else {
            push_unique(
                reasons,
                DedicatedReason::WorkspaceFileFixture {
                    detail: format!("fixture file {}", file.path),
                },
            );
        }
    }
    for doc in &fixtures.documents {
        if doc.collection == "Task" {
            *has_task_fixture = true;
        }
        if doc.collection == SERVER_COLLECTION || value_contains_token(&doc.document, URL_TOKEN) {
            *fixture_server_seen = true;
        }
        if doc.expired_client_request {
            push_unique(
                reasons,
                DedicatedReason::InheritedNodeOrForensicsFixture {
                    detail: format!("expired_client_request fixture in {}", doc.collection),
                },
            );
        }
        if doc.session_agent_owned {
            push_unique(
                reasons,
                DedicatedReason::InheritedNodeOrForensicsFixture {
                    detail: format!("session_agent_owned fixture in {}", doc.collection),
                },
            );
        }
        if PACK_INSTALL_COLLECTIONS.contains(&doc.collection.as_str()) {
            push_unique(
                reasons,
                DedicatedReason::PackOrWasmInstallFixture {
                    detail: format!("fixture document {}", doc.collection),
                },
            );
        } else if NODE_INFRA_COLLECTIONS.contains(&doc.collection.as_str()) {
            push_unique(
                reasons,
                DedicatedReason::NodeInfrastructureFixture {
                    collection: doc.collection.clone(),
                },
            );
        } else if FORENSICS_FIXTURE_COLLECTIONS.contains(&doc.collection.as_str()) {
            push_unique(
                reasons,
                DedicatedReason::InheritedNodeOrForensicsFixture {
                    detail: format!("pre-seeded {} document", doc.collection),
                },
            );
        } else {
            inspect_tenant_ceiling_document(&doc.collection, &doc.document, "fixture", reasons);
        }
    }
}

fn inspect_tenant_ceiling_document(
    collection: &str,
    document: &Value,
    origin: &str,
    reasons: &mut Vec<DedicatedReason>,
) {
    match collection {
        "AgentTarget" => push_unique(
            reasons,
            DedicatedReason::TenantCeilingCapability {
                detail: format!("{origin} AgentTarget"),
            },
        ),
        "Tools" => {
            if let Some(detail) = tools_json_exceeds_tenant_ceiling(document) {
                push_unique(
                    reasons,
                    DedicatedReason::TenantCeilingCapability {
                        detail: format!("{origin} Tools ({detail})"),
                    },
                );
            }
        }
        "Task" if task_json_has_host_execution(document) => push_unique(
            reasons,
            DedicatedReason::TenantCeilingCapability {
                detail: format!("{origin} Task command/hooks"),
            },
        ),
        _ => {}
    }
}

fn inspect_stage(
    stage: &gents_documents::EvalStage,
    has_task_fixture: bool,
    reasons: &mut Vec<DedicatedReason>,
    fixture_server_seen: &mut bool,
) {
    if stage.prompt.contains(URL_TOKEN)
        || stage
            .continuation
            .as_ref()
            .is_some_and(|continuation| continuation.prompt.contains(URL_TOKEN))
    {
        *fixture_server_seen = true;
    }
    if let Some(seed) = &stage.seed {
        inspect_stage_seed(seed, reasons, fixture_server_seen);
    }

    let has_task_capture = stage.capture.iter().any(|capture| {
        matches!(
            capture,
            EvalCapture::Documents { collection, .. } if collection == "Task"
        )
    });
    let mut mailbox_captures = BTreeSet::new();
    let mut delegation_request_captures = BTreeSet::new();
    let prompt_non_empty = !stage.prompt.trim().is_empty();

    for capture in &stage.capture {
        inspect_capture(capture, reasons, fixture_server_seen);
        if let EvalCapture::Documents {
            name,
            collection,
            filter,
            fields,
            ..
        } = capture
        {
            if collection == "MailboxItem" {
                mailbox_captures.insert(name.as_str());
            } else if (collection == "AgentRequest"
                && is_delegation_request_capture(
                    filter,
                    fields,
                    prompt_non_empty,
                    stage.seed.is_some(),
                    has_task_fixture || has_task_capture,
                ))
                || (collection == "AgentSession" && value_contains_key(filter, "agent_did"))
                || (collection == "AgentToolCall" && is_delegation_tool_call_capture(filter))
            {
                delegation_request_captures.insert(name.as_str());
            }
        }
    }
    for check in &stage.checks {
        inspect_check(
            check,
            &mailbox_captures,
            &delegation_request_captures,
            reasons,
        );
    }
}

const DELEGATION_REQUEST_KEYS: [&str; 5] = [
    "caused_by_parent_request_id",
    "caused_by_parent_request_doc_id",
    "caused_by_parent_tool_call_id",
    "caused_by_parent_tool_call_doc_id",
    "request_hop",
];

fn is_delegation_request_capture(
    filter: &Value,
    fields: &[String],
    prompt_non_empty: bool,
    has_seed: bool,
    has_task_context: bool,
) -> bool {
    if DELEGATION_REQUEST_KEYS
        .iter()
        .any(|key| value_contains_key(filter, key) || fields.iter().any(|field| field == key))
    {
        return true;
    }
    let trigger_filtered = filter_has_positive_trigger_origin(filter);
    if !trigger_filtered
        && (filter_violates_exact_eq(filter, "agent_did", is_engineer_agent_ref, false)
            || filter_violates_exact_eq(filter, "requester_did", |s| s == "$evaluator", false))
    {
        return true;
    }
    prompt_non_empty
        && !has_seed
        && !has_task_context
        && !value_contains_token(filter, "$session")
        && !trigger_filtered
}

fn is_engineer_agent_ref(value: &str) -> bool {
    value == "$agent"
        || value == "$subject"
        || value.eq_ignore_ascii_case("engineer")
        || value
            .strip_prefix(AGENT_SLOT_REFERENCE_PREFIX)
            .is_some_and(|slot| slot == "subject" || slot.eq_ignore_ascii_case("engineer"))
}

fn eq_operand(value: &Value) -> Option<&str> {
    match value {
        Value::String(s) => Some(s.as_str()),
        Value::Object(map) if map.len() == 1 => map.get("_eq").and_then(Value::as_str),
        _ => None,
    }
}

fn filter_violates_exact_eq<F>(filter: &Value, target_key: &str, allowed: F, negated: bool) -> bool
where
    F: Fn(&str) -> bool + Copy,
{
    match filter {
        Value::Object(map) => map.iter().any(|(key, value)| {
            if key == "_not" {
                filter_violates_exact_eq(value, target_key, allowed, !negated)
            } else if key == target_key {
                negated || !eq_operand(value).is_some_and(allowed)
            } else {
                filter_violates_exact_eq(value, target_key, allowed, negated)
            }
        }),
        Value::Array(items) => items
            .iter()
            .any(|item| filter_violates_exact_eq(item, target_key, allowed, negated)),
        _ => false,
    }
}

fn trigger_operand_is_positive(value: &Value) -> bool {
    match value {
        Value::String(s) => !s.is_empty(),
        Value::Object(map) if !map.is_empty() => {
            map.iter().any(|(op, operand)| match op.as_str() {
                "_eq" | "_like" | "_ilike" | "_gt" | "_gte" | "_lt" | "_lte" => {
                    operand.as_str().is_some_and(|s| !s.is_empty())
                }
                "_in" => operand.as_array().is_some_and(|items| {
                    !items.is_empty()
                        && items
                            .iter()
                            .all(|item| item.as_str().is_some_and(|s| !s.is_empty()))
                }),
                "_neq" => operand.is_null(),
                "_is_null" => operand.as_bool() == Some(false),
                _ => false,
            })
        }
        _ => false,
    }
}

fn filter_has_positive_trigger_origin(filter: &Value) -> bool {
    let Value::Object(map) = filter else {
        return false;
    };
    for (key, value) in map {
        match key.as_str() {
            "caused_by_trigger_id" | "caused_by_trigger_doc_id" => {
                if trigger_operand_is_positive(value) {
                    return true;
                }
            }
            "_and" => {
                if value
                    .as_array()
                    .is_some_and(|branches| branches.iter().any(filter_has_positive_trigger_origin))
                {
                    return true;
                }
            }
            "_or" => {
                if value.as_array().is_some_and(|branches| {
                    !branches.is_empty() && branches.iter().all(filter_has_positive_trigger_origin)
                }) {
                    return true;
                }
            }
            "_not" => {}
            _ => {}
        }
    }
    false
}

fn is_delegation_tool_call_capture(filter: &Value) -> bool {
    filter
        .get("tool_name")
        .and_then(|value| value.get("_eq").or(Some(value)))
        .and_then(Value::as_str)
        .is_some_and(|name| matches!(name, "agent" | "agent_new" | "agent_message"))
}

fn inspect_check(
    check: &EvalCheckRef,
    mailbox_captures: &BTreeSet<&str>,
    delegation_request_captures: &BTreeSet<&str>,
    reasons: &mut Vec<DedicatedReason>,
) {
    match check.check.as_str() {
        "schema_matches" => push_unique(
            reasons,
            DedicatedReason::TenantCeilingCapability {
                detail: "schema DDL (schema_matches)".to_owned(),
            },
        ),
        "handoff_occurred" => push_unique(
            reasons,
            DedicatedReason::TenantCeilingCapability {
                detail: "agent handoff".to_owned(),
            },
        ),
        "captured_rows_count" => {
            let min = check.params.get("min").and_then(Value::as_u64).unwrap_or(0);
            if min > 0 {
                if let Some(name) = check.params.get("name").and_then(Value::as_str) {
                    flag_required_capture(
                        name,
                        mailbox_captures,
                        delegation_request_captures,
                        reasons,
                    );
                }
            }
        }
        "captured_fields_match" => {
            let min_rows = check
                .params
                .get("min_rows")
                .and_then(Value::as_u64)
                .unwrap_or(1);
            if min_rows > 0 {
                if let Some(name) = check.params.get("name").and_then(Value::as_str) {
                    flag_required_capture(
                        name,
                        mailbox_captures,
                        delegation_request_captures,
                        reasons,
                    );
                }
            }
        }
        "tool_calls_expected" => inspect_tool_calls_expected(&check.params, reasons),
        "crew_spec_match" => inspect_crew_spec_match(
            &check.params,
            mailbox_captures,
            delegation_request_captures,
            reasons,
        ),
        _ => {}
    }
}

const TENANT_UNAVAILABLE_TOOL_NAMES: &[&str] = &[
    "bash",
    "read",
    "write",
    "edit",
    "list",
    "glob",
    "grep",
    "browser_exec",
    "workflow",
    "p2p",
    "schema",
    "external_import",
];

fn inspect_tool_calls_expected(params: &Value, reasons: &mut Vec<DedicatedReason>) {
    let Some(required) = params.get("required").and_then(Value::as_array) else {
        return;
    };
    for entry in required {
        let tool_name = entry
            .as_str()
            .or_else(|| entry.get("tool").and_then(Value::as_str))
            .or_else(|| entry.get("name").and_then(Value::as_str));
        let Some(name) = tool_name else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if TENANT_UNAVAILABLE_TOOL_NAMES.contains(&lower.as_str())
            || lower.contains("mailbox")
            || lower.starts_with("mcp__")
        {
            push_unique(
                reasons,
                DedicatedReason::TenantCeilingCapability {
                    detail: format!("tool_calls_expected requires unavailable tool {name}"),
                },
            );
        }
        if lower == "config" {
            if let Some(argv) = entry.get("argv").and_then(Value::as_array) {
                if let Some(cmd) = argv.first().and_then(Value::as_str) {
                    if matches!(cmd, "node" | "backend" | "profile" | "mcp_service" | "pack") {
                        push_unique(
                            reasons,
                            DedicatedReason::TenantCeilingCapability {
                                detail: format!("tool_calls_expected requires config {cmd}"),
                            },
                        );
                    }
                }
            }
        }
    }
}

fn flag_required_capture(
    name: &str,
    mailbox_captures: &BTreeSet<&str>,
    delegation_request_captures: &BTreeSet<&str>,
    reasons: &mut Vec<DedicatedReason>,
) {
    if mailbox_captures.contains(name) {
        push_unique(
            reasons,
            DedicatedReason::TenantCeilingCapability {
                detail: "engineer-mailbox (MailboxItem)".to_owned(),
            },
        );
    }
    if delegation_request_captures.contains(name) {
        push_unique(
            reasons,
            DedicatedReason::TenantCeilingCapability {
                detail: "agent delegation (tools.agents)".to_owned(),
            },
        );
    }
}

fn inspect_crew_spec_match(
    params: &Value,
    mailbox_captures: &BTreeSet<&str>,
    delegation_request_captures: &BTreeSet<&str>,
    reasons: &mut Vec<DedicatedReason>,
) {
    if let Some(present) = params.get("present").and_then(Value::as_array) {
        for entry in present {
            let min = entry.get("min").and_then(Value::as_u64).unwrap_or(0);
            if min > 0 {
                if let Some(name) = entry.get("capture").and_then(Value::as_str) {
                    flag_required_capture(
                        name,
                        mailbox_captures,
                        delegation_request_captures,
                        reasons,
                    );
                }
            }
        }
    }
    if let Some(rows) = params.get("rows").and_then(Value::as_array) {
        for entry in rows {
            if let Some(name) = entry.get("capture").and_then(Value::as_str) {
                flag_required_capture(name, mailbox_captures, delegation_request_captures, reasons);
            }
        }
    }
    if let Some(links) = params.get("links").and_then(Value::as_array) {
        for entry in links {
            for key in ["capture", "target_capture"] {
                if let Some(name) = entry.get(key).and_then(Value::as_str) {
                    flag_required_capture(
                        name,
                        mailbox_captures,
                        delegation_request_captures,
                        reasons,
                    );
                }
            }
        }
    }
    let Some(expects) = params
        .get("agents")
        .and_then(|agents| agents.get("expect"))
        .and_then(Value::as_array)
    else {
        return;
    };
    for expect in expects {
        if let Some(delegates) = expect.get("delegates") {
            let empty = match delegates {
                Value::Null => true,
                Value::Array(items) => items.is_empty(),
                Value::Object(map) => {
                    map.is_empty()
                        || map
                            .get("agents")
                            .and_then(Value::as_array)
                            .is_some_and(Vec::is_empty)
                }
                _ => false,
            };
            if !empty {
                push_unique(
                    reasons,
                    DedicatedReason::TenantCeilingCapability {
                        detail: "agent delegation (agents.expect.delegates)".to_owned(),
                    },
                );
            }
        }
        if let Some(datastore) = expect.get("datastore").and_then(Value::as_object) {
            let requires_mailbox = ["create", "query", "called_create", "called_query"]
                .iter()
                .any(|key| {
                    datastore
                        .get(*key)
                        .and_then(Value::as_array)
                        .is_some_and(|cols| {
                            cols.iter()
                                .any(|col| col.as_str() == Some(MAILBOX_COLLECTION))
                        })
                });
            if requires_mailbox {
                push_unique(
                    reasons,
                    DedicatedReason::TenantCeilingCapability {
                        detail: "engineer-mailbox (MailboxItem)".to_owned(),
                    },
                );
            }
        }
        let Some(tool_checks) = expect.get("tools").and_then(Value::as_array) else {
            continue;
        };
        for tool_check in tool_checks {
            if tool_check.get("absent").and_then(Value::as_bool) == Some(true)
                || tool_check.get("present").and_then(Value::as_bool) == Some(false)
            {
                continue;
            }
            for field_key in ["field", "fallback_field"] {
                let Some(field) = tool_check.get(field_key).and_then(Value::as_str) else {
                    continue;
                };
                if let Some(detail) = crew_tool_expectation_exceeds_ceiling(field, tool_check) {
                    push_unique(
                        reasons,
                        DedicatedReason::TenantCeilingCapability {
                            detail: detail.to_owned(),
                        },
                    );
                }
            }
        }
    }
}

fn matcher_mentions_any(tool_check: &Value, needles: &[&str]) -> bool {
    needles
        .iter()
        .any(|needle| value_contains_token(tool_check, needle))
}

fn plugin_item_survives_tenant_ceiling(item: &Value) -> bool {
    let Some(obj) = item.as_object() else {
        return false;
    };
    let has_job = obj.get("job").is_some_and(|v| !v.is_null());
    let has_digest = obj
        .get("digest")
        .and_then(Value::as_str)
        .is_some_and(|d| !d.trim().is_empty());
    let is_script = obj.get("plugin").and_then(Value::as_str) == Some("gents/script");
    !has_job && has_digest && is_script
}

fn integrations_expectation_exceeds_ceiling(
    field: &str,
    tool_check: &Value,
) -> Option<&'static str> {
    if field == "integrations.lsp" || field.starts_with("integrations.lsp.") {
        return Some("integrations.lsp");
    }
    if field.starts_with("integrations.") && field.contains(".job") {
        return Some("integrations plugin job");
    }
    if matcher_mentions_any(tool_check, &["lsp", "job"]) {
        return Some("integrations (LSP/job)");
    }
    if let Some(equals) = tool_check.get("equals") {
        let exceeds = match (field, equals) {
            ("integrations", Value::Object(obj)) => {
                obj.get("lsp").is_some_and(|v| !v.is_null())
                    || obj
                        .get("plugins")
                        .and_then(Value::as_array)
                        .is_some_and(|items| {
                            items
                                .iter()
                                .any(|item| !plugin_item_survives_tenant_ceiling(item))
                        })
            }
            ("integrations.plugins", Value::Array(items)) => items
                .iter()
                .any(|item| !plugin_item_survives_tenant_ceiling(item)),
            _ => true,
        };
        return exceeds.then_some("integrations (LSP/plugins)");
    }
    if value_contains_token(tool_check, "gents/script") {
        return None;
    }
    Some("integrations (LSP/plugins)")
}

fn crew_tool_expectation_exceeds_ceiling(field: &str, tool_check: &Value) -> Option<&'static str> {
    if field == "self_config.self_config_no_lockout" {
        let disables_lockout = match tool_check.get("equals") {
            Some(Value::Bool(false)) => true,
            Some(_) => false,
            None => matcher_mentions_any(tool_check, &["false"]),
        };
        return disables_lockout.then_some("self_config.self_config_no_lockout disabled");
    }
    let is_off_or_empty = match tool_check.get("equals") {
        Some(Value::Null | Value::Bool(false)) => true,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("off") || s.is_empty(),
        Some(Value::Array(items)) => items.is_empty(),
        Some(Value::Object(map)) => map.is_empty(),
        Some(_) => false,
        None => false,
    };
    if is_off_or_empty {
        return None;
    }
    if field == "host" || field.starts_with("host.") {
        return Some("host tools");
    }
    if field == "remote" || field.starts_with("remote.") {
        return Some("remote MCP services");
    }
    if field == "agents" || field.starts_with("agents.") {
        return Some("agent delegation (tools.agents)");
    }
    if field == "integrations" || field.starts_with("integrations.") {
        return integrations_expectation_exceeds_ceiling(field, tool_check);
    }
    if field.starts_with("self_config.enable_pack_") {
        return Some("pack installation/authority");
    }
    if field == "self_config.self_config_categories" {
        if matcher_mentions_any(tool_check, NODE_ONLY_SELF_CONFIG_CATEGORIES) {
            return Some("node-only self_config category");
        }
        return None;
    }
    if field == "self_config" {
        let exceeds = match tool_check.get("equals") {
            Some(Value::Object(obj)) => {
                obj.get("enable_pack_install").and_then(Value::as_bool) == Some(true)
                    || obj.get("enable_pack_authority").and_then(Value::as_bool) == Some(true)
                    || obj.get("self_config_no_lockout").and_then(Value::as_bool) == Some(false)
                    || obj.get("self_config_categories").is_some_and(|cats| {
                        matcher_mentions_any(cats, NODE_ONLY_SELF_CONFIG_CATEGORIES)
                    })
            }
            Some(_) => false,
            None => {
                matcher_mentions_any(
                    tool_check,
                    &[
                        "enable_pack_install",
                        "enable_pack_authority",
                        "self_config_no_lockout",
                    ],
                ) || matcher_mentions_any(tool_check, NODE_ONLY_SELF_CONFIG_CATEGORIES)
            }
        };
        return exceeds.then_some("privileged self_config setting");
    }
    if field == "built_ins" {
        const PRIVILEGED_BUILTINS: [&str; 4] = [
            "enable_schema_tool",
            "enable_p2p_tool",
            "enable_p2p_mutations",
            "enable_external_import_tool",
        ];
        let exceeds = match tool_check.get("equals") {
            Some(Value::Object(obj)) => PRIVILEGED_BUILTINS
                .iter()
                .any(|key| obj.get(*key).and_then(Value::as_bool) == Some(true)),
            Some(_) => false,
            None => matcher_mentions_any(tool_check, &PRIVILEGED_BUILTINS),
        };
        return exceeds.then_some("privileged built-in tool");
    }
    if matches!(
        field,
        "built_ins.enable_schema_tool"
            | "built_ins.enable_p2p_tool"
            | "built_ins.enable_p2p_mutations"
            | "built_ins.enable_external_import_tool"
    ) {
        return Some("privileged built-in tool");
    }
    if field == "datastore" {
        let exceeds = match tool_check.get("equals") {
            Some(Value::Object(obj)) => {
                obj.get("datastore_tool_surface_ids")
                    .is_some_and(|ids| value_contains_token(ids, ENGINEER_MAILBOX_SURFACE_ID))
                    || (obj.get("enable_defra_query").and_then(Value::as_bool) == Some(true)
                        && obj
                            .get("defra_query_collections")
                            .and_then(Value::as_array)
                            .is_none_or(Vec::is_empty))
            }
            Some(_) => false,
            None => value_contains_token(tool_check, ENGINEER_MAILBOX_SURFACE_ID),
        };
        return exceeds.then_some("privileged datastore setting");
    }
    if field == "datastore.datastore_tool_surface_ids"
        && value_contains_token(tool_check, ENGINEER_MAILBOX_SURFACE_ID)
    {
        return Some("engineer-mailbox");
    }
    None
}

fn inspect_stage_seed(
    seed: &EvalFixtureDocument,
    reasons: &mut Vec<DedicatedReason>,
    fixture_server_seen: &mut bool,
) {
    if value_contains_token(&seed.document, URL_TOKEN) {
        *fixture_server_seen = true;
    }
    if seed.expired_client_request {
        push_unique(
            reasons,
            DedicatedReason::InheritedNodeOrForensicsFixture {
                detail: format!("expired_client_request seed in {}", seed.collection),
            },
        );
    }
    if seed.session_agent_owned {
        push_unique(
            reasons,
            DedicatedReason::InheritedNodeOrForensicsFixture {
                detail: format!("session_agent_owned seed in {}", seed.collection),
            },
        );
    }
    if PACK_INSTALL_COLLECTIONS.contains(&seed.collection.as_str()) {
        push_unique(
            reasons,
            DedicatedReason::PackOrWasmInstallFixture {
                detail: format!("stage seed {}", seed.collection),
            },
        );
    } else if NODE_INFRA_COLLECTIONS.contains(&seed.collection.as_str()) {
        push_unique(
            reasons,
            DedicatedReason::NodeInfrastructureFixture {
                collection: seed.collection.clone(),
            },
        );
    } else {
        inspect_tenant_ceiling_document(&seed.collection, &seed.document, "stage seed", reasons);
    }
}

fn inspect_capture(
    capture: &EvalCapture,
    reasons: &mut Vec<DedicatedReason>,
    fixture_server_seen: &mut bool,
) {
    match capture {
        EvalCapture::Documents {
            collection, filter, ..
        } => {
            if collection == REQUESTS_COLLECTION || value_contains_token(filter, URL_TOKEN) {
                *fixture_server_seen = true;
            }
            if PACK_INSTALL_COLLECTIONS.contains(&collection.as_str()) {
                push_unique(
                    reasons,
                    DedicatedReason::PackOrWasmInstallFixture {
                        detail: format!("capture collection {collection}"),
                    },
                );
            } else if NODE_INFRA_COLLECTIONS.contains(&collection.as_str()) {
                push_unique(
                    reasons,
                    DedicatedReason::NodeInfrastructureFixture {
                        collection: collection.clone(),
                    },
                );
            } else if collection == "AgentTarget" {
                push_unique(
                    reasons,
                    DedicatedReason::TenantCeilingCapability {
                        detail: "capture AgentTarget".to_owned(),
                    },
                );
            }
        }
        EvalCapture::Schema { collections, .. } => {
            push_unique(
                reasons,
                DedicatedReason::TenantCeilingCapability {
                    detail: "schema DDL (enable_schema_tool)".to_owned(),
                },
            );
            for collection in collections {
                if PACK_INSTALL_COLLECTIONS.contains(&collection.as_str()) {
                    push_unique(
                        reasons,
                        DedicatedReason::PackOrWasmInstallFixture {
                            detail: format!("schema capture {collection}"),
                        },
                    );
                }
            }
        }
        EvalCapture::File { glob, .. } => {
            push_unique(
                reasons,
                DedicatedReason::WorkspaceFileFixture {
                    detail: format!("file capture {glob}"),
                },
            );
        }
        EvalCapture::Runs {
            source_collection, ..
        } => {
            if let Some(collection) = source_collection.as_deref() {
                if PACK_INSTALL_COLLECTIONS.contains(&collection) {
                    push_unique(
                        reasons,
                        DedicatedReason::PackOrWasmInstallFixture {
                            detail: format!("runs source collection {collection}"),
                        },
                    );
                } else if NODE_INFRA_COLLECTIONS.contains(&collection) {
                    push_unique(
                        reasons,
                        DedicatedReason::NodeInfrastructureFixture {
                            collection: collection.to_owned(),
                        },
                    );
                }
            }
        }
    }
}

fn value_contains_key(value: &Value, needle: &str) -> bool {
    match value {
        Value::Object(map) => {
            map.contains_key(needle) || map.values().any(|item| value_contains_key(item, needle))
        }
        Value::Array(items) => items.iter().any(|item| value_contains_key(item, needle)),
        _ => false,
    }
}

fn is_pack_or_wasm_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower == "manifest.json"
        || lower.ends_with("/manifest.json")
        || lower.ends_with(".wasm")
        || lower.ends_with(".wat")
        || lower.ends_with(".pack")
}

fn value_contains_token(value: &Value, token: &str) -> bool {
    match value {
        Value::String(text) => text.contains(token),
        Value::Array(items) => items.iter().any(|item| value_contains_token(item, token)),
        Value::Object(map) => map.values().any(|item| value_contains_token(item, token)),
        _ => false,
    }
}

fn push_unique(reasons: &mut Vec<DedicatedReason>, reason: DedicatedReason) {
    if !reasons.contains(&reason) {
        reasons.push(reason);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base_definition(subject_extra: Value, case: Value) -> EvalDefinition {
        let mut subject = json!({
            "kind": "agent",
            "inference_slots": ["primary"]
        });
        if let Some(extra) = subject_extra.as_object() {
            subject.as_object_mut().unwrap().extend(extra.clone());
        }
        serde_json::from_value(json!({
            "definition_id": "elig-test",
            "node_did": "did:key:owner",
            "comparability_version": 1,
            "subject": subject,
            "cases": [case]
        }))
        .unwrap()
    }

    fn plain_case(case_id: &str) -> Value {
        json!({
            "case_id": case_id,
            "split": "train",
            "stages": [{
                "stage_id": "s1",
                "prompt": "Configure the agent.",
                "checks": [{
                    "check": "final_message_matches",
                    "tier": "acceptance",
                    "params": { "contains": ["ok"] }
                }]
            }]
        })
    }

    #[test]
    fn zero_app_collections_classifies_as_strict_acp() {
        let def = base_definition(json!({}), plain_case("config-only"));
        let decision = classify_case(&def, &def.cases[0], &EligibilityContext::default());
        assert!(matches!(
            decision,
            EligibilityDecision::Pooled {
                workload: PooledWorkload::StrictAcp,
                ..
            }
        ));
    }

    #[test]
    fn policy_protected_app_collections_classify_as_strict_acp() {
        let mut case = plain_case("policied");
        case["fixtures"] = json!({
            "schemas": [
                "type SecretDoc @policy(id: \"p1\", resource: \"secrets\") { body: String }"
            ]
        });
        let def = base_definition(json!({}), case);
        let decision = classify_case(&def, &def.cases[0], &EligibilityContext::default());
        assert!(matches!(
            decision,
            EligibilityDecision::Pooled {
                workload: PooledWorkload::StrictAcp,
                ..
            }
        ));
    }

    #[test]
    fn unprotected_app_collections_record_disjoint_public_collections_honestly() {
        let mut case = plain_case("public-app");
        case["fixtures"] = json!({
            "schemas": ["type Order { total: Int }"]
        });
        let def = base_definition(json!({}), case);
        let decision = classify_case(&def, &def.cases[0], &EligibilityContext::default());
        assert!(matches!(
            decision,
            EligibilityDecision::Pooled {
                workload: PooledWorkload::DisjointPublicCollections,
                ..
            }
        ));
    }

    #[test]
    fn ineligible_cases_route_to_dedicated_and_refuse_explicit_pooled() {
        let cases: Vec<(&str, Value, Value, EligibilityContext)> = vec![
            (
                "host_bash",
                json!({ "host_bash": true }),
                plain_case("bash-case"),
                EligibilityContext::default(),
            ),
            (
                "fixture_server",
                json!({}),
                {
                    let mut c = plain_case("http-case");
                    c["fixtures"] = json!({
                        "documents": [{
                            "collection": "$fixture_server",
                            "document": { "routes": [{ "path": "/ok", "body": "ok" }] }
                        }]
                    });
                    c
                },
                EligibilityContext::default(),
            ),
            (
                "pack_install",
                json!({}),
                {
                    let mut c = plain_case("pack-case");
                    c["fixtures"] = json!({
                        "files": [{ "path": "my-pack/manifest.json", "contents": "{}" }]
                    });
                    c
                },
                EligibilityContext::default(),
            ),
            (
                "tool_service_registry",
                json!({}),
                {
                    let mut c = plain_case("mcp-case");
                    c["fixtures"] = json!({
                        "documents": [{
                            "collection": "ToolServiceRegistry",
                            "document": { "service_id": "svc-1" }
                        }]
                    });
                    c
                },
                EligibilityContext::default(),
            ),
            (
                "expired_client_request",
                json!({}),
                {
                    let mut c = plain_case("expired-case");
                    c["fixtures"] = json!({
                        "documents": [{
                            "collection": "AgentRequest",
                            "document": { "request_id": "r1" },
                            "expired_client_request": true
                        }]
                    });
                    c
                },
                EligibilityContext::default(),
            ),
            (
                "explicit_opt_out",
                json!({}),
                plain_case("opt-out-case"),
                EligibilityContext {
                    explicit_opt_out: true,
                    ..Default::default()
                },
            ),
            (
                "non_starter_core_pack",
                json!({ "core_packs": ["vendor/custom_pack"] }),
                plain_case("non-starter-core-pack-case"),
                EligibilityContext::default(),
            ),
            (
                "enabled_dynamic_workflows",
                json!({
                    "core_packs": ["gents/dynamic_workflows"],
                    "enabled_core_packs": ["gents/dynamic_workflows"]
                }),
                plain_case("enabled-dynamic-workflows-case"),
                EligibilityContext::default(),
            ),
            (
                "schema_ddl_capture",
                json!({}),
                {
                    let mut c = plain_case("schema-ddl-case");
                    c["stages"][0]["capture"] = json!([{
                        "kind": "schema",
                        "name": "schema",
                        "collections": ["Order"]
                    }]);
                    c
                },
                EligibilityContext::default(),
            ),
            (
                "mailbox_write_required",
                json!({}),
                {
                    let mut c = plain_case("mailbox-write-case");
                    c["stages"][0]["capture"] = json!([{
                        "kind": "documents",
                        "name": "inbox",
                        "collection": "MailboxItem",
                        "filter": {},
                        "fields": ["title"]
                    }]);
                    c["stages"][0]["checks"] = json!([{
                        "check": "captured_rows_count",
                        "tier": "acceptance",
                        "params": { "name": "inbox", "min": 1 }
                    }]);
                    c
                },
                EligibilityContext::default(),
            ),
            (
                "agent_delegation_capture",
                json!({}),
                {
                    let mut c = plain_case("delegation-case");
                    c["stages"][0]["capture"] = json!([{
                        "kind": "documents",
                        "name": "targets",
                        "collection": "AgentTarget",
                        "filter": {},
                        "fields": ["target_id"]
                    }]);
                    c
                },
                EligibilityContext::default(),
            ),
            (
                "specialist_host_files_required",
                json!({}),
                {
                    let mut c = plain_case("specialist-files-case");
                    c["stages"][0]["checks"] = json!([{
                        "check": "crew_spec_match",
                        "tier": "acceptance",
                        "params": {
                            "agents": {
                                "expect": [{
                                    "tools": [{
                                        "field": "host.files.mode",
                                        "equals": "ReadOnly"
                                    }]
                                }]
                            }
                        }
                    }]);
                    c
                },
                EligibilityContext::default(),
            ),
            (
                "workspace_fixture_file",
                json!({}),
                {
                    let mut c = plain_case("workspace-file-case");
                    c["fixtures"] = json!({
                        "files": [{ "path": "notes.txt", "contents": "hello" }]
                    });
                    c
                },
                EligibilityContext::default(),
            ),
            (
                "file_capture",
                json!({}),
                {
                    let mut c = plain_case("file-capture-case");
                    c["stages"][0]["capture"] = json!([{
                        "kind": "file",
                        "name": "out",
                        "glob": "result.txt"
                    }]);
                    c
                },
                EligibilityContext::default(),
            ),
            (
                "runs_infra_source",
                json!({}),
                {
                    let mut c = plain_case("runs-infra-case");
                    c["stages"][0]["capture"] = json!([{
                        "kind": "runs",
                        "name": "r",
                        "source_collection": "ToolServiceRegistry"
                    }]);
                    c
                },
                EligibilityContext::default(),
            ),
            (
                "tool_calls_expected_browser_exec",
                json!({}),
                {
                    let mut c = plain_case("tool-browser-case");
                    c["stages"][0]["checks"] = json!([{
                        "check": "tool_calls_expected",
                        "tier": "acceptance",
                        "params": { "required": [{ "tool": "browser_exec" }] }
                    }]);
                    c
                },
                EligibilityContext::default(),
            ),
            (
                "tool_calls_expected_config_backend",
                json!({}),
                {
                    let mut c = plain_case("tool-config-backend-case");
                    c["stages"][0]["checks"] = json!([{
                        "check": "tool_calls_expected",
                        "tier": "acceptance",
                        "params": { "required": [{ "tool": "config", "argv": ["backend", "upsert"] }] }
                    }]);
                    c
                },
                EligibilityContext::default(),
            ),
            (
                "captured_fields_match_mailbox_default_min_rows",
                json!({}),
                {
                    let mut c = plain_case("mailbox-fields-case");
                    c["stages"][0]["capture"] = json!([{
                        "kind": "documents",
                        "name": "mail",
                        "collection": "MailboxItem",
                        "filter": {},
                        "fields": ["title"]
                    }]);
                    c["stages"][0]["checks"] = json!([{
                        "check": "captured_fields_match",
                        "tier": "acceptance",
                        "params": {
                            "name": "mail",
                            "expect": [{ "field": "title", "equals": "alert" }]
                        }
                    }]);
                    c
                },
                EligibilityContext::default(),
            ),
            (
                "crew_spec_match_rows_mailbox",
                json!({}),
                {
                    let mut c = plain_case("mailbox-crew-rows-case");
                    c["stages"][0]["capture"] = json!([{
                        "kind": "documents",
                        "name": "mail",
                        "collection": "MailboxItem",
                        "filter": {},
                        "fields": ["title"]
                    }]);
                    c["stages"][0]["checks"] = json!([{
                        "check": "crew_spec_match",
                        "tier": "acceptance",
                        "params": {
                            "rows": [{ "capture": "mail", "expect": [] }]
                        }
                    }]);
                    c
                },
                EligibilityContext::default(),
            ),
            (
                "unreadable_subject_pack_dir_fails_closed",
                json!({}),
                plain_case("unreadable-pack-case"),
                EligibilityContext::from_pack_dir(
                    Path::new("/nonexistent/gents-eval-unreadable-pack-dir"),
                    false,
                ),
            ),
        ];

        for (label, subject_extra, case_val, ctx) in cases {
            let def = base_definition(subject_extra, case_val);
            let case = &def.cases[0];
            let decision = classify_case(&def, case, &ctx);
            assert!(
                matches!(decision, EligibilityDecision::Dedicated { .. }),
                "{label} must classify as Dedicated, got {decision:?}"
            );
            assert!(
                matches!(
                    resolve_scope(ScopeSelection::Auto, &case.case_id, &decision).unwrap(),
                    ResolvedScope::Dedicated { .. }
                ),
                "{label} under Auto must route to Dedicated"
            );
            assert!(
                matches!(
                    resolve_scope(ScopeSelection::Pooled, &case.case_id, &decision),
                    Err(ClusterError::IneligibleForPooled { .. })
                ),
                "{label} under Pooled must refuse explicitly"
            );
        }
    }

    #[test]
    fn standard_starter_core_packs_and_zero_leak_mailbox_checks_classify_as_pooled() {
        let mut case = plain_case("engineer-pure-db");
        case["stages"][0]["capture"] = json!([{
            "kind": "documents",
            "name": "leak_mail",
            "collection": "MailboxItem",
            "filter": {},
            "fields": ["title"]
        }]);
        case["stages"][0]["checks"] = json!([{
            "check": "crew_spec_match",
            "tier": "acceptance",
            "params": {
                "present": [{ "capture": "leak_mail", "max": 0 }]
            }
        }]);
        let def = base_definition(
            json!({
                "core_packs": [
                    "gents/pack_builder",
                    "gents/web",
                    "gents/dynamic_workflows",
                    "gents/charts",
                    "gents/data_tables",
                    "gents/script"
                ]
            }),
            case,
        );
        let decision = classify_case(&def, &def.cases[0], &EligibilityContext::default());
        assert!(
            matches!(
                decision,
                EligibilityDecision::Pooled {
                    workload: PooledWorkload::StrictAcp,
                    ..
                }
            ),
            "standard starter core packs must classify as Pooled, got {decision:?}"
        );
    }

    #[test]
    fn crew_tool_non_absent_matchers_route_to_dedicated_and_off_matchers_stay_pooled() {
        let crew_agents_params = |expect_entry: Value| {
            json!({
                "agents": {
                    "agents": "agents",
                    "contexts": "contexts",
                    "tools": "tools",
                    "expect": [expect_entry]
                }
            })
        };

        let dedicated_checks = vec![
            (
                "agents_matches",
                json!({"field": "agents.target_ids", "matches": ".+"}),
            ),
            (
                "agents_contains",
                json!({"field": "agents.target_ids", "contains": "worker"}),
            ),
            (
                "agents_fallback_field",
                json!({"field": "display_name", "fallback_field": "agents.target_ids", "contains": "worker"}),
            ),
            (
                "agents_root_present",
                json!({"field": "agents", "present": true}),
            ),
            (
                "host_matches",
                json!({"field": "host.files.mode", "matches": "Read"}),
            ),
            (
                "host_root_contains",
                json!({"field": "host", "contains": "bash"}),
            ),
            (
                "remote_present",
                json!({"field": "remote.services", "present": true}),
            ),
            (
                "remote_root_matches",
                json!({"field": "remote", "matches": "mcp"}),
            ),
            (
                "integrations_lsp_contains",
                json!({"field": "integrations.lsp", "contains": "rust"}),
            ),
            (
                "integrations_non_script_plugin",
                json!({"field": "integrations.plugins", "contains": "acme/host_tool"}),
            ),
            (
                "pack_install_matches",
                json!({"field": "self_config.enable_pack_install", "matches": "true"}),
            ),
            (
                "pack_authority_present",
                json!({"field": "self_config.enable_pack_authority", "present": true}),
            ),
            (
                "self_config_node_category",
                json!({"field": "self_config.self_config_categories", "contains": "backend"}),
            ),
            (
                "self_config_no_lockout_false",
                json!({"field": "self_config.self_config_no_lockout", "equals": false}),
            ),
            (
                "self_config_root_node_cat",
                json!({"field": "self_config", "contains": "mcp_service"}),
            ),
            (
                "built_ins_root_schema",
                json!({"field": "built_ins", "contains": "enable_schema_tool"}),
            ),
            (
                "datastore_root_mailbox",
                json!({"field": "datastore", "contains": "engineer-mailbox"}),
            ),
            (
                "schema_tool_matches",
                json!({"field": "built_ins.enable_schema_tool", "matches": "true"}),
            ),
        ];

        for (label, tool_check) in dedicated_checks {
            let mut c = plain_case(label);
            c["stages"][0]["checks"] = json!([{
                "check": "crew_spec_match",
                "tier": "acceptance",
                "params": crew_agents_params(json!({
                    "agent_did": "worker",
                    "tools": [tool_check]
                }))
            }]);
            let def = base_definition(json!({}), c);
            let decision = classify_case(&def, &def.cases[0], &EligibilityContext::default());
            assert!(
                matches!(decision, EligibilityDecision::Dedicated { .. }),
                "{label} must classify as Dedicated, got {decision:?}"
            );
        }

        for (label, expect_entry) in [
            (
                "agents-expect-delegates",
                json!({
                    "agent_did": "lead",
                    "delegates": { "targets": "targets", "agents": ["specialist"] }
                }),
            ),
            (
                "agents-expect-datastore-mailbox",
                json!({
                    "agent_did": "lead",
                    "datastore": { "surfaces": "surfaces", "create": ["MailboxItem"], "query": [] }
                }),
            ),
        ] {
            let mut c = plain_case(label);
            c["stages"][0]["checks"] = json!([{
                "check": "crew_spec_match",
                "tier": "acceptance",
                "params": crew_agents_params(expect_entry)
            }]);
            let def = base_definition(json!({}), c);
            assert!(
                matches!(
                    classify_case(&def, &def.cases[0], &EligibilityContext::default()),
                    EligibilityDecision::Dedicated { .. }
                ),
                "{label} must classify as Dedicated"
            );
        }

        let mut pooled_case = plain_case("off-absent-empty-delegates-and-script-plugin");
        pooled_case["stages"][0]["checks"] = json!([{
            "check": "crew_spec_match",
            "tier": "acceptance",
            "params": crew_agents_params(json!({
                "agent_did": "worker",
                "delegates": { "targets": "targets", "agents": [] },
                "tools": [
                    {"field": "agents", "absent": true},
                    {"field": "host", "present": false},
                    {"field": "host.files.mode", "equals": "Off"},
                    {"field": "agents.enabled", "equals": false},
                    {"field": "agents.target_ids", "equals": []},
                    {"field": "remote", "equals": {}},
                    {"field": "self_config.enable_pack_install", "equals": false},
                    {"field": "self_config.self_config_categories", "contains": "agent"},
                    {"field": "integrations.plugins", "contains": "gents/script"}
                ]
            }))
        }]);
        let def = base_definition(json!({}), pooled_case);
        assert!(matches!(
            classify_case(&def, &def.cases[0], &EligibilityContext::default()),
            EligibilityDecision::Pooled { .. }
        ));
    }

    #[test]
    fn seed_and_task_context_do_not_suppress_delegation_request_capture() {
        let dedicated_filters = vec![
            (
                "non_engineer_role_eq",
                json!({"agent_did": {"_eq": "reviewer"}}),
                vec!["request_id"],
            ),
            (
                "non_engineer_neq_agent",
                json!({"agent_did": {"_neq": "$agent"}}),
                vec!["request_id"],
            ),
            (
                "negated_engineer_eq",
                json!({"_not": {"agent_did": {"_eq": "$agent"}}}),
                vec!["request_id"],
            ),
            (
                "null_trigger_id_does_not_suppress",
                json!({"agent_did": {"_eq": "reviewer"}, "caused_by_trigger_id": {"_eq": null}}),
                vec!["request_id"],
            ),
            (
                "negated_trigger_id_does_not_suppress",
                json!({"agent_did": {"_eq": "reviewer"}, "_not": {"caused_by_trigger_id": {"_eq": "t1"}}}),
                vec!["request_id"],
            ),
            (
                "or_branch_without_trigger_does_not_suppress",
                json!({"_or": [{"caused_by_trigger_id": {"_eq": "t1"}}, {"agent_did": {"_eq": "reviewer"}}]}),
                vec!["request_id"],
            ),
            (
                "nested_and_role_eq",
                json!({"_and": [{"agent_did": {"_eq": "triage"}}, {"lifecycle_state": {"_eq": "completed"}}]}),
                vec!["request_id"],
            ),
            (
                "non_evaluator_requester",
                json!({"requester_did": {"_eq": "$agent"}}),
                vec!["request_id"],
            ),
            (
                "negated_evaluator_requester",
                json!({"_not": {"requester_did": {"_eq": "$evaluator"}}}),
                vec!["request_id"],
            ),
            (
                "parent_request_doc_id_field",
                json!({}),
                vec!["request_id", "caused_by_parent_request_doc_id"],
            ),
        ];

        for (label, filter, fields) in dedicated_filters {
            let mut c = plain_case(label);
            c["fixtures"] = json!({
                "documents": [{
                    "collection": "Task",
                    "document": { "task_id": "t1", "prompt_template": "run" }
                }]
            });
            c["stages"][0]["prompt"] = json!("");
            c["stages"][0]["seed"] = json!({
                "collection": "Ticket",
                "document": { "title": "escalate" }
            });
            c["stages"][0]["capture"] = json!([{
                "kind": "documents",
                "name": "delegated_reqs",
                "collection": "AgentRequest",
                "filter": filter,
                "fields": fields
            }]);
            c["stages"][0]["checks"] = json!([{
                "check": "captured_rows_count",
                "tier": "acceptance",
                "params": { "name": "delegated_reqs", "min": 1 }
            }]);
            let def = base_definition(json!({}), c);
            let decision = classify_case(&def, &def.cases[0], &EligibilityContext::default());
            assert!(
                matches!(decision, EligibilityDecision::Dedicated { .. }),
                "{label} with seed+task must still classify as Dedicated, got {decision:?}"
            );
        }

        for (label, filter) in [
            (
                "trigger_fired_specialist",
                json!({"agent_did": {"_eq": "reviewer"}, "caused_by_trigger_id": {"_eq": "trig-1"}}),
            ),
            (
                "engineer_own_request",
                json!({"agent_did": {"_eq": "$agent"}}),
            ),
            (
                "engineer_slot_ref_request",
                json!({"agent_did": {"_eq": "gents:agent-slot:engineer"}}),
            ),
        ] {
            let mut c = plain_case(label);
            c["fixtures"] = json!({
                "documents": [{
                    "collection": "Task",
                    "document": { "task_id": "t1", "prompt_template": "run" }
                }]
            });
            c["stages"][0]["prompt"] = json!("");
            c["stages"][0]["seed"] = json!({
                "collection": "Ticket",
                "document": { "title": "notify" }
            });
            c["stages"][0]["capture"] = json!([{
                "kind": "documents",
                "name": "reqs",
                "collection": "AgentRequest",
                "filter": filter,
                "fields": ["request_id"]
            }]);
            c["stages"][0]["checks"] = json!([{
                "check": "captured_rows_count",
                "tier": "acceptance",
                "params": { "name": "reqs", "min": 1 }
            }]);
            let def = base_definition(json!({}), c);
            let decision = classify_case(&def, &def.cases[0], &EligibilityContext::default());
            assert!(
                matches!(decision, EligibilityDecision::Pooled { .. }),
                "{label} must remain Pooled, got {decision:?}"
            );
        }
    }
}
