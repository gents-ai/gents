use std::fmt;
use std::path::Path;

use gents_documents::{EvalCapture, EvalCase, EvalDefinition, EvalFixtureDocument, EvalFixtures};
use gents_pack::pack::PackManifest;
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
}

impl EligibilityContext {
    /// Reads pack metadata and declared pack SDLs from a materialized subject pack directory.
    pub fn from_pack_dir(pack_dir: &Path, tools_unrestricted_bash: bool) -> Self {
        let mut ctx = Self {
            tools_unrestricted_bash,
            ..Self::default()
        };
        let Ok(bytes) = std::fs::read(pack_dir.join("manifest.json")) else {
            return ctx;
        };
        let Ok(manifest) = serde_json::from_slice::<PackManifest>(&bytes) else {
            return ctx;
        };
        ctx.subject_pack_has_plugins = !manifest.metadata.plugins.is_empty();
        for relative in &manifest.schemas {
            if let Ok(sdl) = std::fs::read_to_string(pack_dir.join(relative)) {
                ctx.pack_schemas.push(sdl);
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
    for coordinate in &definition.subject.core_packs {
        push_unique(
            &mut reasons,
            DedicatedReason::PackOrWasmInstallFixture {
                detail: format!("core pack {coordinate}"),
            },
        );
    }
    for coordinate in &definition.subject.enabled_core_packs {
        push_unique(
            &mut reasons,
            DedicatedReason::PackOrWasmInstallFixture {
                detail: format!("enabled core pack {coordinate}"),
            },
        );
    }

    let mut fixture_server_seen = false;
    for fixtures in [definition.fixtures.as_ref(), case.fixtures.as_ref()]
        .into_iter()
        .flatten()
    {
        inspect_fixtures(fixtures, &mut reasons, &mut fixture_server_seen);
    }

    for stage in &case.stages {
        if stage.prompt.contains(URL_TOKEN)
            || stage
                .continuation
                .as_ref()
                .is_some_and(|continuation| continuation.prompt.contains(URL_TOKEN))
        {
            fixture_server_seen = true;
        }
        if let Some(seed) = &stage.seed {
            inspect_stage_seed(seed, &mut reasons, &mut fixture_server_seen);
        }
        for capture in &stage.capture {
            inspect_capture(capture, &mut reasons, &mut fixture_server_seen);
        }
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

fn inspect_fixtures(
    fixtures: &EvalFixtures,
    reasons: &mut Vec<DedicatedReason>,
    fixture_server_seen: &mut bool,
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
        }
    }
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
            }
        }
        EvalCapture::Schema { collections, .. } => {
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
                "installed_core_pack",
                json!({ "core_packs": ["gents/script"] }),
                plain_case("core-pack-installed-case"),
                EligibilityContext::default(),
            ),
            (
                "enabled_core_pack",
                json!({ "core_packs": ["gents/script"], "enabled_core_packs": ["gents/script"] }),
                plain_case("core-pack-enabled-case"),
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
}
