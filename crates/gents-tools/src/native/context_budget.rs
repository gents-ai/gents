use gents_protocol::tool_names::CONTEXT_BUDGET_TOOL_NAME;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use defra_node::Node as EmbeddedNode;
use gents_loop::tool::ToolDefinition;
use gents_loop::tool::{Tool, ToolDyn};
use gents_protocol::row::AgentRequestRow;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use gents_store::graphql::escape_graphql_string;

const RECENT_REQUEST_SCAN: usize = 200;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ContextBudgetParams {}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ContextBudgetSnapshot {
    pub scope: ContextBudgetScope,
    pub max_tokens: Option<i64>,
    pub current_estimate: Option<i64>,
    pub utilization_percent: Option<f64>,
    pub compaction_count: i64,
    pub last_compacted_at: Option<String>,
    pub session_compaction_count: i64,
    pub request_reduction_count: i64,
    pub recent_session_compactions: Vec<ContextReductionEvidence>,
    pub recent_request_reductions: Vec<ContextReductionEvidence>,
    pub last_request: Option<LastRequestContextSnapshot>,
    /// The latest dispatch's history tool outputs replaced by stubs; none
    /// when no dispatch is recorded.
    pub history_tool_outputs_stubbed_this_dispatch: Option<HistoryStubbingSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HistoryStubbingSnapshot {
    pub count: usize,
    pub bytes_removed: usize,
}

const RECENT_REDUCTION_LIMIT: usize = 5;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContextReductionEvidence {
    pub key: String,
    pub created_at: Option<String>,
    pub request_id: Option<String>,
    pub turn_index: Option<i64>,
    pub messages_compacted: Option<i64>,
    pub original_tokens: Option<i64>,
    pub compacted_tokens: Option<i64>,
    pub compacted_through_sequence: Option<i64>,
}

pub(crate) use gents_session::usage::LastRequestContextSnapshot;

/// Identity the snapshot is scoped to. Every persisted row the tool reads must
/// belong to this node, this agent and this session; a node-wide scan would
/// attribute other agents' (and other sessions') provider dispatches to the
/// caller.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContextBudgetScope {
    pub node_did: String,
    pub agent_did: String,
    pub session_id: String,
}

impl ContextBudgetScope {
    /// Resolve the scope from the in-flight tool call. Fails closed when the
    /// runtime did not install an agent or session identity.
    fn from_tool_runtime(
        call: &gents_loop::tool::ToolCallEnvelope,
        node_did: &str,
    ) -> Result<Self> {
        let runtime = crate::runtime_context::tool_runtime_context(call);
        let agent_did = runtime
            .as_ref()
            .and_then(|runtime| runtime.agent_did.clone())
            .filter(|value| !value.trim().is_empty())
            .context("context_budget tool requires the calling agent identity")?;
        let session_id = runtime
            .as_ref()
            .and_then(|runtime| runtime.session_id.clone())
            .filter(|value| !value.trim().is_empty())
            .context("context_budget tool requires the calling session identity")?;
        let node_did = runtime
            .as_ref()
            .and_then(|runtime| runtime.node_did.clone())
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| node_did.to_string());
        Ok(Self {
            node_did,
            agent_did,
            session_id,
        })
    }
}

#[derive(Debug, Deserialize)]
struct ContextEnvelope {
    #[serde(rename = "Agent", default)]
    agents: Vec<AgentRow>,
    #[serde(rename = "InferenceProfile", default)]
    profiles: Vec<ProfileRow>,
    #[serde(rename = "AgentRequest", default)]
    requests: Vec<AgentRequestRow>,
}

#[derive(Debug, Deserialize)]
struct InferenceCallEnvelope {
    #[serde(rename = "InferenceCall", default)]
    inference_calls: Vec<InferenceCallRow>,
}

#[derive(Debug, Deserialize)]
struct CompactionEnvelope {
    #[serde(rename = "CompactionEntry")]
    compactions: Vec<CompactionRow>,
    #[serde(rename = "ProviderContextReduction")]
    provider_context_reductions: Vec<ProviderReductionRow>,
}

#[derive(Debug, Clone, Deserialize)]
struct AgentRow {
    #[serde(default)]
    inference_profile_id: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
struct ProfileRow {
    #[serde(default)]
    profile_id: String,
    #[serde(default)]
    context_window: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
struct CompactionRow {
    #[serde(default)]
    compaction_key: String,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    original_tokens: Option<i64>,
    #[serde(default)]
    compacted_tokens: Option<i64>,
    #[serde(default)]
    request_id: Option<String>,
    #[serde(default)]
    messages_compacted: Option<i64>,
    #[serde(default)]
    compacted_through_sequence: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
struct ProviderReductionRow {
    #[serde(default)]
    reduction_key: String,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    request_id: Option<String>,
    #[serde(default)]
    turn_index: Option<i64>,
    #[serde(default)]
    messages_compacted: Option<i64>,
    #[serde(default)]
    original_tokens: Option<i64>,
    #[serde(default)]
    compacted_tokens: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
struct InferenceCallRow {
    #[serde(default)]
    request_id: String,
    #[serde(default)]
    call_id: String,
    #[serde(default)]
    call_seq: i64,
    #[serde(default)]
    queued_at: Option<String>,
    #[serde(default)]
    context_accounting_json: Option<String>,
}

#[derive(Debug)]
pub struct ContextBudgetToolError(anyhow::Error);

impl std::fmt::Display for ContextBudgetToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

impl std::error::Error for ContextBudgetToolError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.root_cause())
    }
}

impl From<anyhow::Error> for ContextBudgetToolError {
    fn from(error: anyhow::Error) -> Self {
        Self(error)
    }
}

#[derive(Clone)]
pub struct ContextBudgetTool {
    node: Arc<EmbeddedNode>,
    node_did: String,
}

impl ContextBudgetTool {
    pub fn new(node: Arc<EmbeddedNode>, node_did: impl Into<String>) -> Self {
        Self {
            node,
            node_did: node_did.into(),
        }
    }
}

impl Tool for ContextBudgetTool {
    const NAME: &'static str = CONTEXT_BUDGET_TOOL_NAME;

    type Error = ContextBudgetToolError;
    type Args = ContextBudgetParams;
    type Output = String;

    async fn definition(&self, _prompt: String) -> ToolDefinition {
        ToolDefinition {
            name: Self::NAME.to_string(),
            description: "Report this agent's exact latest persisted provider-dispatch context \
                accounting: component token estimates, context window, compaction threshold, \
                decision/reason, utilization, and this node/agent/session scope. Session-prefix \
                compactions and request-local provider reductions are reported separately, with \
                exact counts and up to five recent evidence records of each kind. History tool \
                outputs the latest dispatch carried as stubs are reported as a count and the \
                bytes removed; stubbing is neither a compaction nor a reduction."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {}
            }),
        }
    }

    async fn call(
        &self,
        _args: Self::Args,
        context: &gents_loop::tool::ToolCallEnvelope,
    ) -> Result<Self::Output, Self::Error> {
        let scope = ContextBudgetScope::from_tool_runtime(context, &self.node_did)?;
        let snapshot = load_context_budget_snapshot(&self.node, &scope).await?;
        gents_session::session::output_render::render(
            &snapshot,
            &[
                "current_estimate",
                "max_tokens",
                "utilization_percent",
                "last_request",
                "history_tool_outputs_stubbed_this_dispatch",
                "compaction_count",
                "last_compacted_at",
                "scope",
                "session_compaction_count",
                "request_reduction_count",
                "recent_session_compactions",
                "recent_request_reductions",
            ],
        )
        .map_err(|error| {
            ContextBudgetToolError(anyhow!(
                "failed to serialize context budget output: {error}"
            ))
        })
    }
}

pub fn build_context_budget_tool(
    node: Arc<EmbeddedNode>,
    node_did: impl Into<String>,
) -> Box<dyn ToolDyn> {
    Box::new(ContextBudgetTool::new(node, node_did))
}

pub async fn load_context_budget_snapshot(
    node: &Arc<EmbeddedNode>,
    scope: &ContextBudgetScope,
) -> Result<ContextBudgetSnapshot> {
    let node_did = scope.node_did.trim();
    if node_did.is_empty() {
        bail!("context_budget tool requires a running node DID");
    }
    let agent_did = scope.agent_did.trim();
    let session_id = scope.session_id.trim();
    if agent_did.is_empty() || session_id.is_empty() {
        bail!("context_budget tool requires the calling agent and session identity");
    }

    let access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(scope.agent_did.clone())?,
    );
    let resp = access
        .execute(&context_query(node_did, agent_did, session_id))
        .await?;
    let envelope: ContextEnvelope = decode(resp.get("data"), "context budget")?;
    let request_ids = distinct_request_ids(&envelope.requests);
    let last_request = if request_ids.is_empty() {
        None
    } else {
        let resp = access
            .execute(&inference_call_query(
                node_did,
                agent_did,
                session_id,
                &request_ids,
            ))
            .await?;
        let calls: InferenceCallEnvelope =
            decode(resp.get("data"), "context budget inference calls")?;
        latest_request_context(&calls.inference_calls)?
    };
    let max_tokens = last_request
        .as_ref()
        .map(|request| request.accounting.context_window as i64)
        .or_else(|| max_context_window(&envelope.agents, &envelope.profiles));
    let resp = access
        .execute(&compaction_query(node_did, session_id))
        .await?;
    let envelope: CompactionEnvelope = decode(resp.get("data"), "context compactions")?;

    Ok(build_snapshot(
        scope.clone(),
        max_tokens,
        envelope.compactions,
        envelope.provider_context_reductions,
        last_request,
    ))
}

fn compaction_query(node_did: &str, session_id: &str) -> String {
    let filed_under = gents_protocol::session::filed_under_filter(node_did, session_id);
    let node_did = escape_graphql_string(node_did);
    let session_id = escape_graphql_string(session_id);
    format!(
        r#"{{
            CompactionEntry(filter: {{ {filed_under}, _and: [
                {{ node_did: {{ _eq: "{node_did}" }} }},
                {{ session_id: {{ _eq: "{session_id}" }} }}
            ] }}, order: [{{ created_at: DESC }}, {{ compaction_key: DESC }}]) {{
                compaction_key
                request_id
                messages_compacted
                compacted_through_sequence
                created_at
                original_tokens
                compacted_tokens
            }}
            ProviderContextReduction(filter: {{ {filed_under}, _and: [
                {{ node_did: {{ _eq: "{node_did}" }} }},
                {{ session_id: {{ _eq: "{session_id}" }} }}
            ] }}, order: [{{ created_at: DESC }}, {{ reduction_key: DESC }}]) {{
                reduction_key
                request_id
                turn_index
                messages_compacted
                created_at
                original_tokens
                compacted_tokens
            }}
        }}"#
    )
}

fn context_query(node_did: &str, agent_did: &str, session_id: &str) -> String {
    let filed_under = gents_protocol::session::filed_under_filter(node_did, session_id);
    let node_did = escape_graphql_string(node_did);
    let agent_did = escape_graphql_string(agent_did);
    let session_id = escape_graphql_string(session_id);
    format!(
        r#"{{
            Agent(filter: {{ _and: [
                {{ node_did: {{ _eq: "{node_did}" }} }},
                {{ agent_did: {{ _eq: "{agent_did}" }} }}
            ] }}, order: {{ agent_did: ASC }}) {{
                inference_profile_id
                enabled
            }}
            InferenceProfile(filter: {{ node_did: {{ _eq: "{node_did}" }} }}, order: {{ profile_id: ASC }}) {{
                profile_id
                context_window
            }}
            AgentRequest(filter: {{ {filed_under}, _and: [
                {{ node_did: {{ _eq: "{node_did}" }} }},
                {{ session_id: {{ _eq: "{session_id}" }} }}
            ] }}, order: {{ created_at: DESC }}, limit: {RECENT_REQUEST_SCAN}) {{
                request_id
                session_id
            }}
        }}"#
    )
}

fn inference_call_query(
    node_did: &str,
    agent_did: &str,
    session_id: &str,
    request_ids: &[String],
) -> String {
    let filed_under = gents_protocol::session::filed_under_filter(node_did, session_id);
    let node_did = escape_graphql_string(node_did);
    let agent_did = escape_graphql_string(agent_did);
    let list = request_ids
        .iter()
        .map(|id| format!(r#""{}""#, escape_graphql_string(id)))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        r#"{{
            InferenceCall(
                filter: {{ {filed_under}, _and: [
                    {{ node_did: {{ _eq: "{node_did}" }} }},
                    {{ agent_did: {{ _eq: "{agent_did}" }} }},
                    {{ call_kind: {{ _eq: "inference" }} }},
                    {{ request_id: {{ _in: [{list}] }} }}
                ] }},
                order: {{ queued_at: DESC }},
                limit: {RECENT_REQUEST_SCAN}
            ) {{
                request_id
                call_id
                call_seq
                queued_at
                context_accounting_json
            }}
        }}"#
    )
}

fn decode<T>(data: Option<&Value>, label: &str) -> Result<T>
where
    T: serde::de::DeserializeOwned,
{
    let data = data
        .filter(|data| data.is_object())
        .cloned()
        .with_context(|| format!("{label} query response missing object data"))?;
    serde_json::from_value(data).with_context(|| format!("decoding {label} query response"))
}

fn max_context_window(agents: &[AgentRow], profiles: &[ProfileRow]) -> Option<i64> {
    let profiles = profiles
        .iter()
        .filter_map(|profile| {
            let profile_id = profile.profile_id.trim();
            let context_window = profile.context_window.filter(|value| *value > 0)?;
            (!profile_id.is_empty()).then_some((profile_id, context_window))
        })
        .collect::<BTreeMap<_, _>>();

    agents
        .iter()
        .filter(|agent| agent.enabled.unwrap_or(true))
        .filter_map(|agent| agent.inference_profile_id.as_deref())
        .filter_map(|profile_id| profiles.get(profile_id.trim()).copied())
        .max()
}

fn distinct_request_ids(requests: &[AgentRequestRow]) -> Vec<String> {
    requests
        .iter()
        .filter_map(|request| {
            let request_id = request.request_id.trim();
            (!request_id.is_empty()).then(|| request_id.to_string())
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn build_snapshot(
    scope: ContextBudgetScope,
    max_tokens: Option<i64>,
    session_compactions: Vec<CompactionRow>,
    request_reductions: Vec<ProviderReductionRow>,
    last_request: Option<LastRequestContextSnapshot>,
) -> ContextBudgetSnapshot {
    let session_compaction_count = session_compactions.len() as i64;
    let request_reduction_count = request_reductions.len() as i64;
    let compaction_count = session_compaction_count.saturating_add(request_reduction_count);
    let latest_session = session_compactions.first();
    let latest = session_compactions
        .iter()
        .filter_map(|row| row.created_at.as_ref())
        .chain(
            request_reductions
                .iter()
                .filter_map(|row| row.created_at.as_ref()),
        )
        .max();
    let current_estimate = last_request
        .as_ref()
        .map(|request| request.accounting.estimated_input_tokens as i64)
        .or_else(|| latest_session.and_then(|entry| entry.compacted_tokens))
        .or_else(|| latest_session.and_then(|entry| entry.original_tokens));
    let utilization_percent = match (current_estimate, max_tokens) {
        (Some(current), Some(max)) if max > 0 => Some((current as f64 / max as f64) * 100.0),
        _ => None,
    };
    let history_tool_outputs_stubbed_this_dispatch = last_request.as_ref().map(|request| {
        let stubbing = &request.accounting.history_stubbing;
        HistoryStubbingSnapshot {
            count: stubbing.stubbed_results,
            bytes_removed: stubbing.bytes_removed(),
        }
    });

    ContextBudgetSnapshot {
        scope,
        max_tokens,
        current_estimate,
        utilization_percent,
        compaction_count,
        last_compacted_at: latest.cloned(),
        session_compaction_count,
        request_reduction_count,
        recent_session_compactions: session_compactions
            .iter()
            .take(RECENT_REDUCTION_LIMIT)
            .map(|entry| ContextReductionEvidence {
                key: entry.compaction_key.clone(),
                created_at: entry.created_at.clone(),
                request_id: entry.request_id.clone(),
                turn_index: None,
                messages_compacted: entry.messages_compacted,
                original_tokens: entry.original_tokens,
                compacted_tokens: entry.compacted_tokens,
                compacted_through_sequence: entry.compacted_through_sequence,
            })
            .collect(),
        recent_request_reductions: request_reductions
            .iter()
            .take(RECENT_REDUCTION_LIMIT)
            .map(|entry| ContextReductionEvidence {
                key: entry.reduction_key.clone(),
                created_at: entry.created_at.clone(),
                request_id: entry.request_id.clone(),
                turn_index: entry.turn_index,
                messages_compacted: entry.messages_compacted,
                original_tokens: entry.original_tokens,
                compacted_tokens: entry.compacted_tokens,
                compacted_through_sequence: None,
            })
            .collect(),
        last_request,
        history_tool_outputs_stubbed_this_dispatch,
    }
}

fn latest_request_context(rows: &[InferenceCallRow]) -> Result<Option<LastRequestContextSnapshot>> {
    let mut candidates = rows
        .iter()
        .filter_map(|row| {
            row.context_accounting_json
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .map(|encoded| (row, encoded))
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|(left, _), (right, _)| {
        left.queued_at
            .cmp(&right.queued_at)
            .then_with(|| left.call_seq.cmp(&right.call_seq))
            .then_with(|| left.call_id.cmp(&right.call_id))
    });
    let Some((row, encoded)) = candidates.pop() else {
        return Ok(None);
    };
    let Some(accounting) = gents_protocol::rendered_request::ContextAccounting::parse(encoded)
        .with_context(|| {
            format!(
                "decoding context accounting for InferenceCall {}",
                row.call_id
            )
        })?
        .current()
    else {
        return Ok(None);
    };
    Ok(Some(LastRequestContextSnapshot {
        request_id: row.request_id.clone(),
        call_id: row.call_id.clone(),
        call_sequence: row.call_seq,
        queued_at: row.queued_at.clone(),
        accounting,
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gents_loop::tool::Tool;
    use gents_store::test_support::{
        fixture_agent_access, fixture_agent_did, fixture_root, FIXTURE_AGENT_NONCE,
    };

    use super::*;

    fn agent_context_did() -> String {
        fixture_agent_did(FIXTURE_AGENT_NONCE)
    }

    fn agent_codex_nonce() -> String {
        "d".repeat(64)
    }

    fn agent_codex_did() -> String {
        fixture_agent_did(&agent_codex_nonce())
    }

    /// Each Agent signs the rows it owns; the tool reads as that Agent.
    fn agent_access(
        node: &Arc<EmbeddedNode>,
        agent_did: &str,
    ) -> gents_store::config_client::ConfigAccess {
        if agent_did == agent_context_did() {
            return fixture_agent_access(node, FIXTURE_AGENT_NONCE);
        }
        assert_eq!(agent_did, agent_codex_did());
        fixture_agent_access(node, &agent_codex_nonce())
    }

    async fn seed_as(node: &Arc<EmbeddedNode>, agent_did: &str, mutation: &str) {
        let access = agent_access(node, agent_did);
        access
            .write(
                "test.context_budget.seed",
                &gents_store::test_support::filed_rows_as(&access, mutation).await,
            )
            .await
            .unwrap_or_else(|error| panic!("seed failed: {error:#}"));
    }

    #[test]
    fn omitted_reduction_collections_are_not_reported_as_zero() {
        let result = decode::<CompactionEnvelope>(
            Some(&json!({ "CompactionEntry": [] })),
            "context compactions",
        );
        assert!(result.is_err());
    }

    async fn seeded_node() -> Arc<EmbeddedNode> {
        // The runtime holds the root its fixture Agents derive from.
        let root = fixture_root();
        let node = Arc::new(
            defra_node::Node::builder()
                .with_node_identity_did(gents_store::identity::NodeIdentity::did(&root))
                .build()
                .await
                .unwrap(),
        );
        gents_store::schema::ensure_runtime_schemas(node.as_ref())
            .await
            .unwrap();

        for mutation in [
            r#"mutation {
                create_InferenceProfile(input: {
                    profile_id: "profile-context",
                    node_did: "did:key:z-context",
                    context_window: 1000
                }) { _docID }
            }"#,
            r#"mutation {
                create_Agent(input: {
                    agent_did: "agent-context",
                    node_did: "did:key:z-context",
                    inference_profile_id: "profile-context",
                    enabled: true
                }) { _docID }
            }"#,
            r#"mutation {
                create_AgentRequest(input: {
                    request_id: "request-context",
                    purpose: "normal",
                    node_did: "did:key:z-context",
                    agent_did: "agent-context",
                    session_id: "session-context",
                    lifecycle_state: "completed",
                    created_at: "2026-06-03T10:00:00Z"
                }) { _docID }
            }"#,
            r#"mutation {
                create_CompactionEntry(input: {
                    compaction_key: "session-context:1",
                    session_id: "session-context",
                    node_did: "did:key:z-context",
                    sequence: 1,
                    original_tokens: 800,
                    compacted_tokens: 400,
                    created_at: "2026-06-03T10:30:00Z"
                }) { _docID }
            }"#,
            r#"mutation {
                create_ProviderContextReduction(input: {
                    reduction_key: "context-reduction:1",
                    node_did: "did:key:z-context",
                    requester_did: null,
                    session_id: "session-context",
                    request_id: "request-context",
                    request_doc_id: "request-doc-context",
                    request_commit_cid: "request-cid",
                    reduction_index: 1,
                    turn_index: 0,
                    parent_reduction_key: null,
                    producer_call_id: null,
                    producer_call_seq: null,
                    source_boundary_json: "null",
                    compacted_prefix_json: "null",
                    retained_suffix_json: "null",
                    pair_closed: true,
                    checkpoint_messages_json: "null",
                    replay_associations_json: "{\"required\":[],\"prefix_sources\":[],\"retained_sources\":[]}",
                    summary: "provider checkpoint",
                    messages_compacted: 1,
                    original_tokens: 700,
                    compacted_tokens: 300,
                    created_at: "2026-06-03T10:45:00Z"
                }) { _docID }
            }"#,
        ] {
            let mutation = mutation.replace("agent-context", &agent_context_did());
            seed_as(&node, &agent_context_did(), &mutation).await;
        }

        let accounting = gents_protocol::rendered_request::ContextAccounting {
            accounting_version: gents_protocol::rendered_request::CONTEXT_ACCOUNTING_VERSION,
            history_stubbing: Default::default(),
            turn_index: 2,
            attempt: 0,
            estimator: "serialized_json_bytes_div_4_v1".to_string(),
            components: gents_protocol::rendered_request::ContextInputComponents {
                messages: 500,
                documents: 25,
                tool_schemas: 100,
                additional_parameters: 20,
                output_schema: 5,
            },
            estimated_input_tokens: 650,
            raw_estimated_input_tokens: None,
            input_calibration_basis_points: None,
            anchored_input_tokens: None,
            context_window: 1_000,
            compaction_threshold_basis_points: 8_000,
            compaction_threshold_tokens: 800,
            configured_max_output_tokens: Some(100),
            effective_max_output_tokens: Some(100),
            compaction_reason:
                gents_protocol::rendered_request::ContextCompactionReason::BelowThreshold,
            pre_compaction_input_tokens: None,
        };
        let accounting = escape_graphql_string(&serde_json::to_string(&accounting).unwrap());
        let agent_context = escape_graphql_string(&agent_context_did());
        seed_as(
            &node,
            &agent_context_did(),
            &format!(
                r#"mutation {{
                    create_InferenceCall(input: {{
                        call_id: "context-call",
                        session_id: "session-context",
                        request_id: "request-context",
                        request_doc_id: "request-context-doc",
                        node_did: "did:key:z-context",
                        agent_did: "{agent_context}",
                        call_kind: "inference",
                        call_seq: 1,
                        queued_at: "2026-06-03T11:00:00Z",
                        context_accounting_json: "{accounting}"
                    }}) {{ _docID }}
                }}"#
            ),
        )
        .await;

        node
    }

    async fn call_as(tool: &ContextBudgetTool, agent_did: &str, session_id: &str) -> String {
        let scope_call = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry {
            identity: Some(crate::runtime_context::ToolRequestIdentity::new(
                None,
                Some("did:key:z-context".into()),
                Some(agent_did.into()),
                Some("caller-request".into()),
            )),
            session_id: Some(session_id.into()),
            ..gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
                None,
                nuclei::sync::CancellationToken::new(),
            )
        }
        .call();
        async {
            Tool::call(tool, ContextBudgetParams {}, &scope_call)
                .await
                .unwrap()
        }
        .await
    }

    /// Seed a newer, larger provider dispatch for a different agent on the
    /// same node (the reported Codex background-completion shape), plus a
    /// newer dispatch by the same agent in a different session.
    async fn seed_foreign_dispatches(node: &Arc<EmbeddedNode>) {
        for (agent_did, session_id, request_id, call_id, queued_at) in [
            (
                agent_codex_did(),
                "session-codex",
                "request-codex",
                "codex-call",
                "2026-06-03T12:00:00Z",
            ),
            (
                agent_context_did(),
                "session-other",
                "request-other",
                "other-call",
                "2026-06-03T12:30:00Z",
            ),
        ] {
            seed_as(
                node,
                &agent_did,
                &format!(
                    r#"mutation {{
                        create_AgentRequest(input: {{
                            request_id: "{request_id}",
                            purpose: "normal",
                            node_did: "did:key:z-context",
                            agent_did: "{agent_did}",
                            session_id: "{session_id}",
                            lifecycle_state: "completed",
                            created_at: "{queued_at}"
                        }}) {{ _docID }}
                    }}"#
                ),
            )
            .await;
            seed_as(
                node,
                &agent_did,
                &format!(
                    r#"mutation {{
                        create_CompactionEntry(input: {{
                            compaction_key: "{session_id}:1",
                            session_id: "{session_id}",
                            node_did: "did:key:z-context",
                            sequence: 1,
                            original_tokens: 9000,
                            compacted_tokens: 9000,
                            created_at: "{queued_at}"
                        }}) {{ _docID }}
                    }}"#
                ),
            )
            .await;
            let accounting = gents_protocol::rendered_request::ContextAccounting {
                accounting_version: gents_protocol::rendered_request::CONTEXT_ACCOUNTING_VERSION,
                history_stubbing: Default::default(),
                turn_index: 0,
                attempt: 0,
                estimator: "foreign".to_string(),
                components: gents_protocol::rendered_request::ContextInputComponents {
                    messages: 59_000,
                    documents: 0,
                    tool_schemas: 0,
                    additional_parameters: 0,
                    output_schema: 0,
                },
                estimated_input_tokens: 59_000,
                raw_estimated_input_tokens: None,
                input_calibration_basis_points: None,
                anchored_input_tokens: None,
                context_window: 272_000,
                compaction_threshold_basis_points: 7_500,
                compaction_threshold_tokens: 204_000,
                configured_max_output_tokens: None,
                effective_max_output_tokens: None,
                compaction_reason:
                    gents_protocol::rendered_request::ContextCompactionReason::BelowThreshold,
                pre_compaction_input_tokens: None,
            };
            let accounting = escape_graphql_string(&serde_json::to_string(&accounting).unwrap());
            seed_as(
                node,
                &agent_did,
                &format!(
                    r#"mutation {{
                        create_InferenceCall(input: {{
                            call_id: "{call_id}",
                            session_id: "{session_id}",
                            request_id: "{request_id}",
                            request_doc_id: "{request_id}-doc",
                            node_did: "did:key:z-context",
                            agent_did: "{agent_did}",
                            call_kind: "inference",
                            call_seq: 1,
                            queued_at: "{queued_at}",
                            context_accounting_json: "{accounting}"
                        }}) {{ _docID }}
                    }}"#
                ),
            )
            .await;
        }
    }

    #[nuclei::test]
    async fn context_budget_tool_ignores_other_agents_and_sessions_on_the_node() {
        let node = seeded_node().await;
        seed_foreign_dispatches(&node).await;
        let tool = ContextBudgetTool::new(node, "did:key:z-context");

        let output = call_as(&tool, &agent_context_did(), "session-context").await;
        let parsed: ContextBudgetSnapshot = serde_json::from_str(&output).unwrap();

        let last = parsed.last_request.expect("own request accounting");
        assert_eq!(last.call_id, "context-call");
        assert_eq!(last.request_id, "request-context");
        assert_eq!(parsed.max_tokens, Some(1000));
        assert_eq!(parsed.current_estimate, Some(650));
        assert_eq!(parsed.scope.node_did, "did:key:z-context");
        assert_eq!(parsed.scope.agent_did, agent_context_did());
        assert_eq!(parsed.scope.session_id, "session-context");
        assert_eq!(parsed.session_compaction_count, 1);
        assert_eq!(parsed.request_reduction_count, 1);
        assert_eq!(parsed.compaction_count, 2);
        assert_eq!(
            parsed.recent_session_compactions[0].key,
            "session-context:1"
        );
        assert_eq!(
            parsed.recent_request_reductions[0].key,
            "context-reduction:1"
        );

        // The other agent sees only its own dispatch, never the caller's.
        let output = call_as(&tool, &agent_codex_did(), "session-codex").await;
        let parsed: ContextBudgetSnapshot = serde_json::from_str(&output).unwrap();
        assert_eq!(
            parsed.last_request.expect("codex accounting").call_id,
            "codex-call"
        );
        assert_eq!(parsed.compaction_count, 1);

        // A different agent inside the caller's session gets no foreign accounting.
        let output = call_as(&tool, &agent_codex_did(), "session-context").await;
        let parsed: ContextBudgetSnapshot = serde_json::from_str(&output).unwrap();
        assert_eq!(parsed.last_request, None);
    }

    #[nuclei::test]
    async fn fallback_context_window_does_not_use_another_nodes_profile() {
        let node = seeded_node().await;
        let tool = ContextBudgetTool::new(Arc::clone(&node), "did:key:z-context");
        let output = call_as(&tool, &agent_context_did(), "session-without-accounting").await;
        let own: ContextBudgetSnapshot = serde_json::from_str(&output).unwrap();
        assert_eq!(own.max_tokens, Some(1000));

        for mutation in [
            r#"mutation {
                create_InferenceProfile(input: {
                    profile_id: "foreign-profile",
                    node_did: "did:key:z-foreign",
                    context_window: 9000
                }) { _docID }
            }"#,
            r#"mutation {
                update_Agent(filter: { agent_did: { _eq: "agent-context" } },
                    input: { inference_profile_id: "foreign-profile" }) { _docID }
            }"#,
        ] {
            let mutation = mutation.replace("agent-context", &agent_context_did());
            seed_as(&node, &agent_context_did(), &mutation).await;
        }
        let output = call_as(&tool, &agent_context_did(), "session-without-accounting").await;
        let scoped: ContextBudgetSnapshot = serde_json::from_str(&output).unwrap();
        assert_eq!(scoped.max_tokens, None);
    }

    #[nuclei::test]
    async fn context_budget_tool_fails_closed_without_caller_identity() {
        let node = seeded_node().await;
        let tool = ContextBudgetTool::new(node, "did:key:z-context");

        let error = Tool::call(
            &tool,
            ContextBudgetParams {},
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect_err("unscoped call must not fall back to a node-wide scan");
        assert!(
            error.to_string().contains("calling agent identity"),
            "{error}"
        );
    }

    /// The latest dispatch's stubbing is reported on its own, apart from the
    /// compaction and reduction counts; accounting of an older version reads
    /// as no dispatch rather than an error.
    #[test]
    fn the_latest_dispatch_reports_its_stubbing_and_older_accounting_reads_as_none() {
        use gents_protocol::rendered_request::{
            ContextAccounting, ContextCompactionReason, ContextInputComponents, HistoryStubbing,
            CONTEXT_ACCOUNTING_VERSION,
        };
        let current = serde_json::to_value(ContextAccounting {
            accounting_version: CONTEXT_ACCOUNTING_VERSION,
            history_stubbing: HistoryStubbing {
                stubbed_results: 2,
                original_bytes: 9_000,
                stub_bytes: 250,
            },
            turn_index: 1,
            attempt: 0,
            estimator: "serialized_json_bytes_div_4_v1".to_string(),
            components: ContextInputComponents {
                messages: 500,
                documents: 0,
                tool_schemas: 0,
                additional_parameters: 0,
                output_schema: 0,
            },
            estimated_input_tokens: 500,
            raw_estimated_input_tokens: None,
            input_calibration_basis_points: None,
            anchored_input_tokens: None,
            context_window: 1_000,
            compaction_threshold_basis_points: 8_000,
            compaction_threshold_tokens: 800,
            configured_max_output_tokens: None,
            effective_max_output_tokens: None,
            compaction_reason: ContextCompactionReason::BelowThreshold,
            pre_compaction_input_tokens: None,
        })
        .unwrap();
        let mut older = current.clone();
        older["accounting_version"] = (CONTEXT_ACCOUNTING_VERSION - 1).into();
        older.as_object_mut().unwrap().remove("history_stubbing");
        let row = |call_seq: i64, accounting: &Value| InferenceCallRow {
            request_id: "request-context".into(),
            call_id: format!("call-{call_seq}"),
            call_seq,
            queued_at: Some(format!("2026-06-03T11:00:0{call_seq}Z")),
            context_accounting_json: Some(accounting.to_string()),
        };
        let scope = ContextBudgetScope {
            node_did: "did:key:z-context".into(),
            agent_did: agent_context_did(),
            session_id: "session-context".into(),
        };

        let last = latest_request_context(&[row(1, &older), row(2, &current)]).unwrap();
        let snapshot = build_snapshot(scope, Some(1_000), Vec::new(), Vec::new(), last);
        assert_eq!(
            snapshot.history_tool_outputs_stubbed_this_dispatch,
            Some(HistoryStubbingSnapshot {
                count: 2,
                bytes_removed: 8_750,
            })
        );
        assert_eq!(
            (
                snapshot.compaction_count,
                snapshot.session_compaction_count,
                snapshot.request_reduction_count
            ),
            (0, 0, 0)
        );
        assert_eq!(latest_request_context(&[row(1, &older)]).unwrap(), None);
    }

    #[nuclei::test]
    async fn context_budget_tool_reports_persisted_context_signal() {
        let node = seeded_node().await;
        let tool = ContextBudgetTool::new(node, "did:key:z-context");

        let output = call_as(&tool, &agent_context_did(), "session-context").await;
        let parsed: ContextBudgetSnapshot = serde_json::from_str(&output).unwrap();

        assert_eq!(parsed.max_tokens, Some(1000));
        assert_eq!(parsed.current_estimate, Some(650));
        assert_eq!(parsed.utilization_percent, Some(65.0));
        assert_eq!(parsed.compaction_count, 2);
        assert_eq!(
            parsed.last_compacted_at.as_deref(),
            Some("2026-06-03T10:45:00Z")
        );
        assert_eq!(parsed.session_compaction_count, 1);
        assert_eq!(parsed.request_reduction_count, 1);
        let last = parsed.last_request.expect("exact request accounting");
        assert_eq!(last.request_id, "request-context");
        assert_eq!(last.accounting.components.tool_schemas, 100);
        assert_eq!(last.accounting.compaction_threshold_tokens, 800);
    }
}
