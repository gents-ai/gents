#[cfg(test)]
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use gents_protocol::output::MessageRole;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::transcript::present_message;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg(test)]
use gents::defra_node::Node as EmbeddedNode;
use gents_observe::observe::run_timeline::rows::{RunTimelineRows, TimelineToolCallRow};
use gents_store::config_client::{ConfigAccess, GraphqlSubscription, SubscriptionEnd};
use gents_store::graphql::escape_graphql_string;
#[cfg(test)]
use gents_store::graphql::{first_row, graphql_with_transaction_retry};
use gents_store::subscription_source::ChangeSubscription;

#[async_trait::async_trait]
pub trait ObservationHook: Send + Sync {
    async fn on_state(&self, _state: &str, _session_id: Option<&str>) {}
    async fn on_interrupt_requested(&self) {}
    async fn on_tick(&self, _elapsed: Duration) {}
}

pub struct NoHook;

#[async_trait::async_trait]
impl ObservationHook for NoHook {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalObservation {
    pub terminal_state: Option<RequestLifecycleState>,
    pub session_id: Option<String>,
    pub interrupted_on_deadline: bool,
    /// Set when the runner interrupted the request on finding it parked in
    /// `waiting_for_backend`.
    pub parked_for_backend: bool,
    pub elapsed: Duration,
}

pub(crate) const SCRIPT_TOOL_NAME: &str = "script";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallEvidence {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_parent_tool_call_doc_id: Option<String>,
    pub tool_name: String,
    pub status: Option<String>,
    pub lifecycle_state: Option<String>,
    pub tool_failure_class: Option<String>,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub args: Value,
    pub result: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_unavailable: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InferenceCallEvidence {
    pub call_seq: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    pub call_state: Option<String>,
    pub failure_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_limit: Option<gents_protocol::provider_limit::ProviderLimitVerdict>,
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
    pub queued_at: Option<String>,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageEvidence {
    pub role: String,
    pub content: String,
    pub created_at: Option<String>,
}

/// The last assistant message with text: what a request answered.
pub(crate) fn final_assistant_message(messages: &[MessageEvidence]) -> Option<&MessageEvidence> {
    messages
        .iter()
        .rev()
        .find(|message| message.role == "assistant" && !message.content.trim().is_empty())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResponseEvidence {
    pub status: Option<String>,
    pub error_message: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestEvidence {
    pub messages: Vec<MessageEvidence>,
    pub tool_calls: Vec<ToolCallEvidence>,
    pub inference_calls: Vec<InferenceCallEvidence>,
    pub responses: Vec<ResponseEvidence>,
    pub failure_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
}

/// Collection change stream over either a local embedded node or an authenticated
/// remote GraphQL endpoint, renewing automatically on [`SubscriptionEnd::RenewalDue`].
pub(crate) enum CollectionChanges {
    Local(ChangeSubscription),
    Remote {
        access: Box<ConfigAccess>,
        query: String,
        changes: GraphqlSubscription,
    },
}

impl CollectionChanges {
    pub(crate) async fn subscribe(access: &ConfigAccess, collection: &str) -> Result<Self> {
        if let Some(node) = access.local_node() {
            Ok(Self::Local(
                gents_store::subscription_source::subscribe_collections(node, [collection])?,
            ))
        } else {
            let query = format!("subscription {{ {collection} {{ _docID }} }}");
            let changes = access
                .subscribe(&query)
                .await
                .with_context(|| format!("subscribing to {collection} over GraphQL"))?;
            Ok(Self::Remote {
                access: Box::new(access.clone()),
                query,
                changes,
            })
        }
    }

    pub(crate) async fn recv(&mut self) -> Option<()> {
        match self {
            Self::Local(changes) => changes.recv().await.map(|_| ()),
            Self::Remote {
                access,
                query,
                changes,
            } => match changes.recv().await {
                Ok(Some(_)) => Some(()),
                Ok(None) if changes.end() == Some(SubscriptionEnd::RenewalDue) => {
                    match access.subscribe(query).await {
                        Ok(renewed) => {
                            *changes = renewed;
                            // DefraDB sends no initial snapshot on reconnect, so wake
                            // the observer to re-read state that may have changed in the gap.
                            Some(())
                        }
                        Err(error) => {
                            tracing::warn!(%error, "GraphQL subscription renewal failed");
                            None
                        }
                    }
                }
                Ok(None) => None,
                Err(error) => {
                    tracing::warn!(%error, "GraphQL subscription stream interrupted; re-subscribing");
                    match access.subscribe(query).await {
                        Ok(renewed) => {
                            *changes = renewed;
                            Some(())
                        }
                        Err(_) => None,
                    }
                }
            },
        }
    }
}

/// Read `AgentRequest { lifecycle_state session_id }` on each request change
/// until the request is terminal or the deadline-and-grace window ends; an
/// absent deadline waits for the request's own terminal state.
/// Terminal evidence requires a durable terminal state; interrupt intent and
/// an expired grace leave `terminal_state` absent.
pub(crate) async fn await_terminal_with_access(
    access: &ConfigAccess,
    request_id: &str,
    deadline: Option<Duration>,
    grace: Duration,
    hook: &dyn ObservationHook,
) -> Result<TerminalObservation> {
    await_terminal_inner(access, request_id, deadline, grace, hook, false).await
}

/// DefraDB relationship revocations do not publish a request change. Lost access
/// is therefore observed on the next request update, deadline, or cancellation.
pub(crate) async fn await_submitted_terminal_with_access(
    access: &ConfigAccess,
    request_id: &str,
    deadline: Option<Duration>,
    grace: Duration,
    hook: &dyn ObservationHook,
) -> Result<TerminalObservation> {
    await_terminal_inner(access, request_id, deadline, grace, hook, true).await
}

async fn await_terminal_inner(
    access: &ConfigAccess,
    request_id: &str,
    deadline: Option<Duration>,
    grace: Duration,
    hook: &dyn ObservationHook,
    mut must_be_visible: bool,
) -> Result<TerminalObservation> {
    let mut changes = CollectionChanges::subscribe(access, "AgentRequest").await?;
    let started = std::time::Instant::now();
    let mut interrupted_on_deadline = false;
    let mut interrupted_for_backend = false;
    let mut interrupted_while_parked = false;
    let mut session_id = None;
    let mut last_progress: Option<(String, Option<String>)> = None;
    loop {
        let row = poll_request_with_access(access, request_id).await?;
        if row.is_none() && must_be_visible {
            anyhow::bail!("submitted request is unavailable to the evaluator");
        }
        must_be_visible |= row.is_some();
        let observed_state = row
            .as_ref()
            .and_then(|row| row.lifecycle_state.clone())
            .unwrap_or_else(|| "missing".to_string());
        let observed_session = row.as_ref().and_then(|row| row.session_id.clone());
        if let Some(row) = row.as_ref() {
            session_id.clone_from(&row.session_id);
        }
        let progress = (observed_state.clone(), observed_session.clone());
        if last_progress.as_ref() != Some(&progress) {
            hook.on_state(&observed_state, observed_session.as_deref())
                .await;
            last_progress = Some(progress);
        }
        let terminal_state =
            observed_terminal_state(row.as_ref().and_then(|row| row.lifecycle_state.as_deref()));
        if terminal_state.is_some() {
            return Ok(TerminalObservation {
                terminal_state,
                session_id,
                interrupted_on_deadline,
                parked_for_backend: interrupted_while_parked,
                elapsed: started.elapsed(),
            });
        }
        let elapsed = started.elapsed();
        hook.on_tick(elapsed).await;
        let at_deadline =
            !interrupted_on_deadline && deadline.is_some_and(|deadline| elapsed >= deadline);
        // A trial does not wait out a provider outage. A request parked for
        // its backend would otherwise spend the stage deadline and grade as
        // the subject's; interrupted here, it ends on the provider failures
        // already recorded.
        let parked_for_backend = !interrupted_on_deadline
            && !interrupted_for_backend
            && observed_state == RequestLifecycleState::WaitingForBackend.as_str();
        if at_deadline || parked_for_backend {
            hook.on_interrupt_requested().await;
            let row = row
                .as_ref()
                .context("request is unavailable at evaluation deadline")?;
            gents_session::request::interrupt::interrupt_request_by_doc_id_with_access(
                access,
                row.doc_id
                    .as_deref()
                    .context("request has no physical identity")?,
                row.node_did
                    .as_deref()
                    .context("request has no node identity")?,
                row.requester_did.as_deref(),
            )
            .await
            .context(if at_deadline {
                "interrupt request after evaluation deadline"
            } else {
                "interrupt request parked for its backend"
            })?;
            interrupted_on_deadline |= at_deadline;
            interrupted_while_parked |= parked_for_backend;
            interrupted_for_backend = true;
        }
        let boundary = deadline.map(|deadline| {
            if interrupted_on_deadline {
                deadline.saturating_add(grace)
            } else {
                deadline
            }
        });
        if interrupted_on_deadline && boundary.is_some_and(|boundary| elapsed >= boundary) {
            return Ok(TerminalObservation {
                terminal_state,
                session_id,
                interrupted_on_deadline: true,
                parked_for_backend: interrupted_while_parked,
                elapsed: started.elapsed(),
            });
        }
        match boundary {
            Some(boundary) => {
                let remaining = boundary.saturating_sub(started.elapsed());
                if let Ok(None) = nuclei::time::timeout(remaining, changes.recv()).await {
                    nuclei::time::sleep(remaining).await;
                }
            }
            None => {
                if changes.recv().await.is_none() {
                    anyhow::bail!("the request change stream closed before {request_id} ended");
                }
            }
        }
    }
}

fn observed_terminal_state(state: Option<&str>) -> Option<RequestLifecycleState> {
    RequestLifecycleState::parse_opt(state).filter(|state| state.is_terminal())
}

pub(crate) async fn collect_request_evidence_with_access(
    access: &ConfigAccess,
    request_id: &str,
) -> Result<RequestEvidence> {
    let query = evidence_query(request_id);
    let response = access.execute(&query).await?;
    let data = response
        .get("data")
        .cloned()
        .context("collect request evidence returned no data")?;
    let timeline = gents_observe::observe::run_timeline_fetch::load_settled_run_timeline_rows(
        access,
        request_id,
        gents_observe::observe::run_timeline_fetch::RUN_TIMELINE_SETTLE_BOUND,
    )
    .await
    .context("load request run timeline")?;
    Ok(request_evidence_from_sources(&data, &timeline))
}

pub fn request_evidence_from_sources(data: &Value, timeline: &RunTimelineRows) -> RequestEvidence {
    let mut evidence = request_evidence_from_query_data(data);
    evidence.tool_calls = timeline
        .tool_calls
        .iter()
        .filter(|call| {
            timeline
                .request
                .doc_id
                .as_deref()
                .is_some_and(|id| call.request_doc_id.as_deref() == Some(id))
        })
        .map(tool_call_evidence)
        .collect();
    evidence.messages = assistant_messages(timeline);
    evidence
}

pub fn request_evidence_from_query_data(data: &Value) -> RequestEvidence {
    let requests = rows(data, "AgentRequest");
    let failure_reason = requests
        .first()
        .and_then(|row| field_string(row, "failure_reason"));
    let backend_id = requests
        .first()
        .and_then(|row| field_string(row, "backend_id"));
    let profile_id = requests
        .first()
        .and_then(|row| field_string(row, "executed_inference_profile_id"));
    RequestEvidence {
        failure_reason,
        backend_id,
        profile_id,
        tool_calls: rows(data, "AgentToolCall")
            .iter()
            .filter_map(|row| serde_json::from_value::<TimelineToolCallRow>(row.clone()).ok())
            .map(|row| tool_call_evidence(&row))
            .collect(),
        inference_calls: rows(data, "InferenceCall")
            .iter()
            .map(|row| InferenceCallEvidence {
                call_seq: field_i64(row, "call_seq").unwrap_or(0),
                backend_id: field_string(row, "backend_id"),
                profile_id: field_string(row, "profile_id"),
                call_state: field_string(row, "call_state"),
                failure_reason: field_string(row, "failure_reason"),
                provider_limit: field_string(row, "provider_limit")
                    .and_then(|value| serde_json::from_value(Value::String(value)).ok()),
                prompt_tokens: field_u64(row, "prompt_tokens"),
                completion_tokens: field_u64(row, "completion_tokens"),
                queued_at: field_string(row, "queued_at"),
                started_at: field_string(row, "started_at"),
                ended_at: field_string(row, "ended_at"),
            })
            .collect(),
        responses: Vec::new(),
        messages: Vec::new(),
    }
}

fn tool_call_evidence(row: &TimelineToolCallRow) -> ToolCallEvidence {
    ToolCallEvidence {
        doc_id: row.doc_id.clone(),
        plugin_parent_tool_call_doc_id: row.plugin_parent_tool_call_doc_id.clone(),
        tool_name: row.tool_name.clone(),
        status: Some(row.status.clone()).filter(|status| !status.is_empty()),
        lifecycle_state: row.lifecycle_state.clone(),
        tool_failure_class: row.tool_failure_class.clone(),
        started_at: row.started_at.clone(),
        completed_at: row.completed_at.clone(),
        args: if row.args.is_empty() {
            Value::Null
        } else {
            Value::String(row.args.clone())
        },
        result: row.result.clone().map_or(Value::Null, Value::String),
        payload_unavailable: row.payload_unavailable.clone(),
    }
}

fn assistant_messages(timeline: &RunTimelineRows) -> Vec<MessageEvidence> {
    let Some(request_doc_id) = timeline.request.doc_id.as_deref() else {
        return Vec::new();
    };
    let mut messages = timeline
        .messages
        .iter()
        .filter(|row| {
            row.request_doc_id.as_deref() == Some(request_doc_id)
                && row.header.role == MessageRole::Assistant
        })
        .collect::<Vec<_>>();
    messages.sort_by_key(|row| row.sequence);
    messages
        .into_iter()
        .map(|row| MessageEvidence {
            role: "assistant".to_string(),
            content: present_message(&row.message).body_markdown,
            created_at: row.timestamp.clone(),
        })
        .collect()
}

pub fn classify_request_outcome(
    terminal_state: Option<RequestLifecycleState>,
    interrupted_on_deadline: bool,
    evidence: &RequestEvidence,
) -> Option<&'static str> {
    if interrupted_on_deadline {
        return Some("deadline");
    }
    let Some(terminal_state) = terminal_state else {
        return Some("infrastructure");
    };
    if terminal_state == RequestLifecycleState::Completed {
        return None;
    }
    let budget_exhausted = evidence.failure_reason.as_deref().is_some_and(|reason| {
        reason.contains("invalid_tool_call_budget_exhausted")
            || reason.contains(gents::runtime::agent::REPEATED_TOOL_FAILURE_PREFIX)
    });
    if budget_exhausted {
        return Some("tool");
    }
    if evidence
        .failure_reason
        .iter()
        .chain(
            evidence
                .inference_calls
                .iter()
                .filter_map(|call| call.failure_reason.as_ref()),
        )
        .any(|reason| {
            matches!(
                reason.as_str(),
                "execution lease expired"
                    | "execution lease expired or ownership was revoked"
                    | "request execution lease: execution lease expired or ownership was revoked"
            )
        })
    {
        return Some("infrastructure");
    }
    let inference_failed = evidence.inference_calls.iter().any(|call| {
        matches!(call.call_state.as_deref(), Some("failed" | "error"))
            || call
                .failure_reason
                .as_deref()
                .is_some_and(|reason| !reason.is_empty())
    });
    let tool_failed = evidence
        .tool_calls
        .iter()
        .any(|call| matches!(call.lifecycle_state.as_deref(), Some("failed")));
    // Failed tool execution can terminate an otherwise healthy provider stream.
    // Co-occurrence does not establish which boundary caused termination.
    if inference_failed && tool_failed {
        return Some("unknown");
    }
    if inference_failed {
        return Some("provider");
    }
    if tool_failed {
        return Some("tool");
    }
    match terminal_state {
        RequestLifecycleState::Failed
        | RequestLifecycleState::Interrupted
        | RequestLifecycleState::Dead
        | RequestLifecycleState::Superseded => Some("runtime"),
        _ => Some("unknown"),
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct RequestPollRow {
    #[serde(default, rename = "_docID")]
    pub(crate) doc_id: Option<String>,
    #[serde(default)]
    pub(crate) node_did: Option<String>,
    #[serde(default)]
    pub(crate) requester_did: Option<String>,
    #[serde(default)]
    pub(crate) lifecycle_state: Option<String>,
    #[serde(default)]
    pub(crate) session_id: Option<String>,
}

#[cfg(test)]
pub(crate) async fn poll_request(
    node: &EmbeddedNode,
    request_id: &str,
) -> Result<Option<RequestPollRow>> {
    let response =
        graphql_with_transaction_retry(node, &poll_query(request_id), "await terminal").await?;
    Ok(first_row(&response, "AgentRequest")?)
}

pub(crate) async fn poll_request_with_access(
    access: &ConfigAccess,
    request_id: &str,
) -> Result<Option<RequestPollRow>> {
    let response = access.execute(&poll_query(request_id)).await?;
    response
        .pointer("/data/AgentRequest/0")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(Into::into)
}

fn poll_query(request_id: &str) -> String {
    let escaped = escape_graphql_string(request_id);
    format!(
        r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{escaped}" }} }}, limit: 1) {{ _docID node_did requester_did lifecycle_state session_id }} }}"#
    )
}

pub fn evidence_query(request_id: &str) -> String {
    let request_id = escape_graphql_string(request_id);
    format!(
        r#"{{
            AgentRequest(filter: {{ request_id: {{ _eq: "{request_id}" }} }}) {{ failure_reason backend_id executed_inference_profile_id }}
            InferenceCall(filter: {{ request_id: {{ _eq: "{request_id}" }} }}) {{
                call_seq backend_id profile_id call_state failure_reason provider_limit prompt_tokens completion_tokens queued_at started_at ended_at
            }}
        }}"#
    )
}

pub fn inference_sample_query(request_id: &str) -> String {
    let request_id = escape_graphql_string(request_id);
    format!(
        r#"{{
            InferenceCall(filter: {{ request_id: {{ _eq: "{request_id}" }} }}) {{
                call_seq backend_id profile_id call_state failure_reason provider_limit prompt_tokens completion_tokens queued_at started_at ended_at
            }}
        }}"#
    )
}

fn rows<'a>(data: &'a Value, key: &str) -> &'a [Value] {
    data.get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn field_string(row: &Value, key: &str) -> Option<String> {
    match row.get(key) {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(other) => Some(other.to_string()),
    }
}

fn field_i64(row: &Value, key: &str) -> Option<i64> {
    let value = row.get(key)?;
    value
        .as_i64()
        .or_else(|| value.as_u64().and_then(|number| i64::try_from(number).ok()))
}

fn field_u64(row: &Value, key: &str) -> Option<u64> {
    let value = row.get(key)?;
    value
        .as_u64()
        .or_else(|| value.as_i64().and_then(|number| u64::try_from(number).ok()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::embedded::EmbeddedHome;

    async fn await_terminal(
        node: &Arc<EmbeddedNode>,
        request_id: &str,
        deadline: Option<Duration>,
        grace: Duration,
    ) -> Result<TerminalObservation> {
        let access = ConfigAccess::local(node.clone());
        await_terminal_with_access(&access, request_id, deadline, grace, &NoHook).await
    }
    use gents_protocol::request_lifecycle::RequestLifecycleState;
    use serde_json::Value;

    #[test]
    fn request_outcomes_match_generated_native_failure_contract() {
        #[derive(Debug, Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Case {
            state: Option<String>,
            observed_terminal_state: Option<String>,
            deadline: bool,
            inference_failed: bool,
            tool_failed: bool,
            request_reason: Option<String>,
            inference_reason: Option<String>,
            outcome: Option<String>,
        }
        let cases: Vec<Case> = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../gents/tests/fixtures/eval_request_outcome.json"
        )))
        .unwrap();
        assert_eq!(cases.len(), 656);
        let native_ownership_loss =
            gents_automation::test_support::execution_ownership_lost_reason();
        assert!(cases.iter().any(|case| {
            case.request_reason.as_deref() == Some(native_ownership_loss.as_str())
                && case.outcome.as_deref() == Some("infrastructure")
        }));
        for case in cases {
            assert_eq!(
                observed_terminal_state(case.state.as_deref()),
                case.observed_terminal_state
                    .as_deref()
                    .map(|state| RequestLifecycleState::parse(state).unwrap()),
                "{case:?}"
            );
            let mut evidence = evidence(
                case.inference_failed,
                case.tool_failed,
                case.request_reason.as_deref(),
            );
            if evidence.inference_calls.is_empty() {
                evidence.inference_calls.push(InferenceCallEvidence {
                    call_seq: 1,
                    backend_id: None,
                    profile_id: None,
                    call_state: Some("running".into()),
                    failure_reason: case.inference_reason.clone(),
                    provider_limit: None,
                    prompt_tokens: None,
                    completion_tokens: None,
                    queued_at: None,
                    started_at: None,
                    ended_at: None,
                });
            } else {
                evidence.inference_calls[0].failure_reason = case.inference_reason.clone();
            }
            assert_eq!(
                classify_request_outcome(
                    case.state
                        .as_deref()
                        .map(|state| RequestLifecycleState::parse(state).unwrap()),
                    case.deadline,
                    &evidence,
                ),
                case.outcome.as_deref(),
                "{case:?}"
            );
        }
    }

    #[test]
    fn stage_tools_exclude_earlier_turns_children_and_unbound_rows() {
        let mut timeline = RunTimelineRows::default();
        timeline.request.doc_id = Some("exercise-doc".into());
        timeline.tool_calls = [
            (Some("setup-doc"), "config"),
            (Some("exercise-doc"), "save_record"),
            (Some("child-doc"), "config"),
            (None, "config"),
        ]
        .into_iter()
        .map(|(doc, name)| TimelineToolCallRow {
            request_doc_id: doc.map(str::to_owned),
            tool_name: name.into(),
            ..Default::default()
        })
        .collect();
        let evidence = request_evidence_from_sources(&serde_json::json!({}), &timeline);
        assert_eq!(evidence.tool_calls.len(), 1);
        assert_eq!(evidence.tool_calls[0].tool_name, "save_record");
        timeline.request.doc_id = None;
        assert!(
            request_evidence_from_sources(&serde_json::json!({}), &timeline)
                .tool_calls
                .is_empty()
        );
    }

    #[nuclei::test]
    async fn every_query_observe_issues_is_valid_against_the_home_schema() {
        let home = EmbeddedHome::create_temp("observe-queries").await.unwrap();
        for query in [
            poll_query("req-\"quoted\""),
            evidence_query("req-\"quoted\""),
            inference_sample_query("req-\"quoted\""),
        ] {
            let response = home.node.execute(&query).await;
            assert!(response.errors.is_empty(), "{query}: {:?}", response.errors);
        }
        home.node.shutdown().await.expect("shutdown node");
    }

    async fn insert_request(home: &EmbeddedHome, request_id: &str, lifecycle_state: &str) {
        let request_id = gents_store::graphql::escape_graphql_string(request_id);
        let node_did = gents_store::graphql::escape_graphql_string(home.did());
        let lifecycle_state = gents_store::graphql::escape_graphql_string(lifecycle_state);
        let mutation = format!(
            r#"mutation {{ create_AgentRequest(input: {{ request_id: "{request_id}", node_did: "{node_did}", requester_did: "{node_did}", agent_did: "observe", session_id: "s-1", content: "x", execution_origin: "interactive", lifecycle_state: "{lifecycle_state}", created_at: "2026-01-01T00:00:00Z" }}) {{ _docID }} }}"#
        );
        let response = home.node.execute(&mutation).await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
    }

    #[nuclei::test]
    async fn request_evidence_maps_every_source_it_reads() {
        use gents_loop::tool_call_lifecycle::FailureClass;
        use gents_protocol::message::{AssistantContent, Message, Text};
        use gents_protocol::output::TerminalOutput;
        use gents_protocol::tool_call::AwaitMode;
        use gents_session::request::lifecycle::RequestTerminalOutcome;
        use gents_session::request::streaming::DefraStreamWriter;
        use gents_store::identity::NodeIdentity;
        use gents_toolcalls::call::lifecycle::admission_fixture::{
            publish_accepted_on_claimed_request, AcceptedFixtureCall,
        };
        let db = crate::support::trial_store("observe-evidence").await;
        let signed_home =
            gents_documents::test_support::SignedHome::enroll(db, "observe-evidence").await;
        let binding = gents_inference::test_support::default_agent(&signed_home).await;
        let (db, user, client) = signed_home.into_parts();
        let did = db.node_identity.did().to_owned();
        crate::runner::embedded::executor::install::grant_trial_operations(&db, &binding.agent_did)
            .await
            .unwrap();
        let agent_identity =
            gents_store::identity::resolve_agent_identity(db.node_identity.as_ref(), &binding)
                .unwrap();
        let agent_access = ConfigAccess::local_managed_agent(
            db.node.clone(),
            identity::Did::new(&binding.agent_did).unwrap(),
            agent_identity.as_ref(),
        )
        .unwrap();
        let create = gents_protocol::request_admission::AgentRequestCreate::base(
            gents_protocol::request_admission::RequestPurpose::Normal,
            "req-evidence",
            gents_protocol::request_admission::RequestScope::new(
                &did,
                user.did(),
                &binding.agent_did,
                "s-evidence",
            ),
            "x",
            "interactive",
            "2026-01-01T00:00:00Z".to_owned(),
            gents_protocol::request_admission::AgentRequestAdmissionRecord::client(user.did()),
        );
        let mut request = gents_session::test_support::pending_client_fixture_request(
            &db.node,
            &client,
            db.node_identity.clone(),
            &user,
            agent_identity.as_ref(),
            create,
        )
        .await
        .unwrap();
        assert_eq!(
            request.claim_with_identity().await.unwrap(),
            gents_session::request::lifecycle::ClaimOutcome::Claimed
        );
        let sessions = client
            .execute("{ AgentSession(filter: {session_id: {_eq: \"s-evidence\"}}) { _docID } }")
            .await
            .unwrap();
        let session_doc = sessions["data"]["AgentSession"][0]["_docID"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut tool = publish_accepted_on_claimed_request(
            db.node.clone(),
            &mut request,
            &did,
            AcceptedFixtureCall {
                turn: 0,
                tool_name: "fs_read",
                tool_call_id: "call-1",
                arguments: serde_json :: json ! ({ "path" : "x" }),
                await_mode: AwaitMode::Foreground,
                start_running: true,
            },
        )
        .await
        .unwrap();
        tool.fail("denied", FailureClass::ArgumentInvalid)
            .await
            .unwrap();
        let writer = DefraStreamWriter::new_for_lifecycle(
            db.node.clone(),
            &request,
            Duration::from_millis(1),
        )
        .unwrap();
        let answer = gents_session::test_support::publish_provider_message(
            &writer,
            &request,
            1,
            &Message::Assistant {
                request_id: None,
                id: Some("final".into()),
                content: vec![AssistantContent::Text(Text {
                    text: "the answer".into(),
                })],
            },
        )
        .await
        .unwrap();
        let request_doc_id = escape_graphql_string(&request.request().doc_id);
        let did_literal = escape_graphql_string(&did);
        let mutation = format!(
            r#"mutation {{ create_InferenceCall(input: {{ request_id: "req-evidence", request_doc_id: "{request_doc_id}", node_did: "{did_literal}", call_id: "inference-1", call_kind: "inference", attempt: 0, call_seq: 3, call_state: "failed", failure_reason: "HTTP 503", prompt_tokens: 11, completion_tokens: 7, queued_at: "2026-01-01T00:00:00Z", started_at: "2026-01-01T00:00:01Z", ended_at: "2026-01-01T00:00:02Z" }}) {{ _docID }} }}"#
        );
        agent_access
            .transact_write("test.observe.inference", |txn| {
                let mutation = &mutation;
                let session_doc = &session_doc;
                Box::pin(async move {
                    let response = txn.execute(mutation).await?;
                    let doc = gents_store::graphql::created_doc_id(&response, "InferenceCall")?;
                    txn.add_resource_relationship(
                        "InferenceCall",
                        &doc,
                        "parent",
                        "sessions",
                        session_doc,
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await
            .unwrap();
        request
            .terminalize_owned(
                RequestTerminalOutcome::Failed,
                TerminalOutput::Message {
                    message_doc_id: answer,
                },
                Some("invalid_tool_call_budget_exhausted: limit=8, used=8"),
            )
            .await
            .unwrap();
        let evidence = collect_request_evidence_with_access(&agent_access, "req-evidence")
            .await
            .unwrap();
        assert!(
            evidence
                .failure_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("invalid_tool_call_budget_exhausted")),
            "{:?}",
            evidence.failure_reason
        );
        assert_eq!(evidence.tool_calls.len(), 1, "{:?}", evidence.tool_calls);
        let tool_call = &evidence.tool_calls[0];
        assert_eq!(tool_call.tool_name, "fs_read");
        assert_eq!(tool_call.status.as_deref(), Some("failed"));
        assert_eq!(tool_call.lifecycle_state.as_deref(), Some("failed"));
        assert_eq!(
            tool_call.tool_failure_class.as_deref(),
            Some("argumentInvalid")
        );
        assert_eq!(
            tool_call
                .args
                .as_str()
                .map(|args| serde_json::from_str::<Value>(args).unwrap()),
            Some(serde_json :: json ! ({ "path" : "x" }))
        );
        assert!(
            tool_call
                .result
                .as_str()
                .is_some_and(|result| result.contains("denied")),
            "{:?}",
            tool_call.result
        );
        for (field, at) in [
            ("started_at", tool_call.started_at.as_deref()),
            ("completed_at", tool_call.completed_at.as_deref()),
        ] {
            assert!(at.is_some_and(|at| !at.is_empty()), "{field}: {at:?}");
        }
        assert_eq!(evidence.inference_calls.len(), 1);
        let call = &evidence.inference_calls[0];
        assert_eq!(
            (call.call_seq, call.prompt_tokens, call.completion_tokens),
            (3, Some(11), Some(7))
        );
        assert_eq!(call.call_state.as_deref(), Some("failed"));
        assert_eq!(call.failure_reason.as_deref(), Some("HTTP 503"));
        assert_eq!(call.queued_at.as_deref(), Some("2026-01-01T00:00:00Z"));
        assert_eq!(call.started_at.as_deref(), Some("2026-01-01T00:00:01Z"));
        assert_eq!(call.ended_at.as_deref(), Some("2026-01-01T00:00:02Z"));
        assert!(evidence.responses.is_empty());
        assert_eq!(
            evidence
                .messages
                .iter()
                .map(|message| (message.role.as_str(), message.content.as_str()))
                .collect::<Vec<_>>(),
            [("assistant", ""), ("assistant", "the answer")],
            "the request's assistant messages arrive in sequence order, tool results excluded"
        );
        assert!(
            evidence.messages.iter().all(|message| message
                .created_at
                .as_deref()
                .is_some_and(|at| !at.is_empty())),
            "a message's created_at is its canonical header's: {:?}",
            evidence.messages
        );
        assert_eq!(
            classify_request_outcome(Some(RequestLifecycleState::Failed), false, &evidence),
            Some("tool")
        );
        db.node.shutdown().await.expect("shutdown node");
    }

    #[nuclei::test]
    async fn await_terminal_returns_when_the_request_is_already_terminal() {
        let home = EmbeddedHome::create_temp("observe").await.unwrap();
        let request_id = "req-terminal";
        insert_request(&home, request_id, "completed").await;
        let observed = await_terminal(
            &home.node,
            request_id,
            Some(Duration::from_secs(5)),
            Duration::from_secs(1),
        )
        .await
        .unwrap();
        assert_eq!(
            observed.terminal_state,
            Some(RequestLifecycleState::Completed)
        );
        assert_eq!(observed.session_id.as_deref(), Some("s-1"));
        assert!(!observed.interrupted_on_deadline);
    }

    fn evidence(
        inference_failed: bool,
        tool_failed: bool,
        failure_reason: Option<&str>,
    ) -> RequestEvidence {
        RequestEvidence {
            messages: vec![],
            tool_calls: if tool_failed {
                vec![ToolCallEvidence {
                    doc_id: None,
                    plugin_parent_tool_call_doc_id: None,
                    tool_name: "t".into(),
                    status: Some("failed".into()),
                    lifecycle_state: Some("failed".into()),
                    tool_failure_class: None,
                    started_at: None,
                    completed_at: None,
                    args: Value::Null,
                    result: Value::Null,
                    payload_unavailable: None,
                }]
            } else {
                vec![]
            },
            inference_calls: if inference_failed {
                vec![InferenceCallEvidence {
                    call_seq: 1,
                    backend_id: None,
                    profile_id: None,
                    call_state: Some("failed".into()),
                    failure_reason: None,
                    provider_limit: None,
                    prompt_tokens: None,
                    completion_tokens: None,
                    queued_at: None,
                    started_at: None,
                    ended_at: None,
                }]
            } else {
                vec![]
            },
            responses: vec![],
            failure_reason: failure_reason.map(str::to_string),
            backend_id: None,
            profile_id: None,
        }
    }

    #[nuclei::test]
    async fn an_expired_grace_never_invents_a_terminal_request_state() {
        let cases: Vec<Value> = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../gents/tests/fixtures/eval_request_outcome.json"
        )))
        .unwrap();
        let home = EmbeddedHome::create_temp("observe-unsettled")
            .await
            .unwrap();
        // The deadline interrupt ends a pending request before its claim and
        // passes a processing one's claim; the observation reports the state
        // it read, which the interrupt did not make terminal evidence.
        for (state, after) in [("pending", "interrupted"), ("processing", "processing")] {
            let case = cases
                .iter()
                .find(|case| {
                    case["state"] == state
                        && case["deadline"] == true
                        && case["request_reason"].is_null()
                        && case["inference_reason"].is_null()
                        && case["inference_failed"] == false
                        && case["tool_failed"] == false
                })
                .unwrap();
            let request_id = format!("req-unsettled-{state}");
            insert_request(&home, &request_id, state).await;
            let access =
                ConfigAccess::local_as(home.node.clone(), identity::Did::new(home.did()).unwrap());
            if state == "processing" {
                let row = poll_request(&home.node, &request_id)
                    .await
                    .unwrap()
                    .unwrap();
                gents_session::test_support::record_running_request_as(
                    &access,
                    row.doc_id.as_deref().unwrap(),
                )
                .await;
            }
            let observed = await_terminal_with_access(
                &access,
                &request_id,
                Some(Duration::ZERO),
                Duration::ZERO,
                &NoHook,
            )
            .await
            .unwrap();
            let stored = poll_request(&home.node, &request_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(stored.lifecycle_state.as_deref(), Some(after));
            assert!(observed.interrupted_on_deadline);
            assert_eq!(
                serde_json::to_value(&observed).unwrap()["terminal_state"],
                case["observed_terminal_state"]
            );
            assert_eq!(
                classify_request_outcome(
                    observed.terminal_state,
                    observed.interrupted_on_deadline,
                    &RequestEvidence::default()
                ),
                case["outcome"].as_str()
            );
        }
        home.node.shutdown().await.expect("shutdown node");
    }

    #[nuclei::test]
    async fn await_terminal_without_a_deadline_waits_for_the_request_change() {
        let home = EmbeddedHome::create_temp("observe-change").await.unwrap();
        let hook = crate::test_support::SubscribedObservationHook::new();
        let access = ConfigAccess::local(home.node.clone());
        let writer = async {
            hook.ready.notified().await;
            insert_request(&home, "req-later", "completed").await;
        };
        let (observed, ()) = nuclei::time::timeout(Duration::from_secs(10), async {
            nuclei::join!(
                await_terminal_with_access(&access, "req-later", None, Duration::ZERO, &hook,),
                writer,
            )
        })
        .await
        .expect("the committed terminal state wakes the observer");
        let observed = observed.unwrap();
        assert_eq!(
            observed.terminal_state,
            Some(RequestLifecycleState::Completed)
        );
        assert!(!observed.interrupted_on_deadline);
    }

    #[nuclei::test]
    async fn submitted_request_that_is_not_visible_returns_without_waiting() {
        let home = EmbeddedHome::create_temp("observe-unavailable")
            .await
            .unwrap();
        let access = ConfigAccess::local(home.node.clone());
        let result = nuclei::time::timeout(
            Duration::from_secs(2),
            await_submitted_terminal_with_access(
                &access,
                "unavailable",
                None,
                Duration::ZERO,
                &NoHook,
            ),
        )
        .await
        .expect("a missing submitted request must not wait indefinitely");
        assert_eq!(
            result.unwrap_err().to_string(),
            "submitted request is unavailable to the evaluator"
        );
        let cases: Vec<Value> = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../gents/tests/fixtures/eval_request_outcome.json"
        )))
        .unwrap();
        let modeled = cases
            .iter()
            .find(|case| {
                case["state"].is_null()
                    && case["deadline"] == false
                    && case["request_reason"].is_null()
                    && case["inference_reason"].is_null()
                    && case["inference_failed"] == false
                    && case["tool_failed"] == false
            })
            .unwrap();
        assert_eq!(
            classify_request_outcome(None, false, &RequestEvidence::default()),
            modeled["outcome"].as_str()
        );
        home.node.shutdown().await.unwrap();
    }

    #[nuclei::test]
    async fn submitted_request_that_loses_access_returns_unavailable_after_change() {
        let home = EmbeddedHome::create_temp("observe-revoked").await.unwrap();
        insert_request(&home, "req-revoked", "pending").await;
        let owner =
            ConfigAccess::local_as(home.node.clone(), identity::Did::new(home.did()).unwrap());
        let response = owner.execute("{ AgentRequest { _docID } }").await.unwrap();
        let doc = response["data"]["AgentRequest"][0]["_docID"]
            .as_str()
            .unwrap()
            .to_owned();
        let key_dir = tempfile::tempdir().unwrap();
        let reader = gents_store::identity::KeyIdentity::load_or_create(
            key_dir.path().join("reader.key"),
            None,
        )
        .unwrap();
        let reader_did =
            identity::Did::new(gents_store::identity::NodeIdentity::did(&reader)).unwrap();
        // The evaluator reads as an authenticated node reader, so only
        // document ACP decides whether the request stays available.
        for permission in [
            gents_store::config_client::NodePermission::CollectionGet,
            gents_store::config_client::NodePermission::DocumentRead,
        ] {
            owner
                .grant_node_permission(&reader_did, permission)
                .await
                .unwrap();
        }
        owner
            .add_actor_relationship("AgentRequest", &doc, "reader", &reader_did)
            .await
            .unwrap();
        let reader_access = ConfigAccess::local_as(home.node.clone(), reader_did.clone());
        let hook = crate::test_support::doubles::RevokeOnObservation {
            owner,
            reader: reader_did,
            doc,
            done: Default::default(),
        };
        let result = nuclei::time::timeout(
            Duration::from_secs(5),
            await_submitted_terminal_with_access(
                &reader_access,
                "req-revoked",
                None,
                Duration::ZERO,
                &hook,
            ),
        )
        .await
        .expect("a request that becomes unavailable must stop observation");
        assert_eq!(
            result.unwrap_err().to_string(),
            "submitted request is unavailable to the evaluator"
        );
        home.node.shutdown().await.unwrap();
    }

    #[nuclei::test]
    async fn await_terminal_interrupts_on_the_deadline_and_reports_it() {
        let home = EmbeddedHome::create_temp("observe-deadline").await.unwrap();
        insert_request(&home, "req-stuck", "pending").await;
        let observed = await_terminal(
            &home.node,
            "req-stuck",
            Some(Duration::from_millis(200)),
            Duration::from_millis(300),
        )
        .await
        .unwrap();
        assert!(observed.interrupted_on_deadline);
        assert_eq!(
            observed.terminal_state.map(|state| state.as_str()),
            Some("interrupted")
        );
        let request_id = gents_store::graphql::escape_graphql_string("req-stuck");
        let query = format!(
            r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{request_id}" }} }}) {{ lifecycle_state }} }}"#
        );
        let response = home.node.execute(&query).await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        assert_eq!(
            response.data.unwrap()["AgentRequest"][0]["lifecycle_state"],
            "interrupted",
            "the pending request is interrupted before its claim"
        );
    }

    #[nuclei::test]
    async fn await_terminal_with_reports_each_state_and_one_deadline_interrupt() {
        let home = EmbeddedHome::create_temp("observe-hook").await.unwrap();
        insert_request(&home, "req-stuck", "pending").await;
        let hook = crate::test_support::doubles::DeadlineHook {
            states: std::sync::atomic::AtomicUsize::new(0),
            interrupts: std::sync::atomic::AtomicUsize::new(0),
        };
        let observed = await_terminal_with_access(
            &ConfigAccess::local(home.node.clone()),
            "req-stuck",
            Some(Duration::from_millis(200)),
            Duration::from_millis(300),
            &hook,
        )
        .await
        .unwrap();
        assert!(observed.interrupted_on_deadline);
        assert!(
            hook.states.load(std::sync::atomic::Ordering::SeqCst) >= 1,
            "on_state was not called"
        );
        assert_eq!(hook.interrupts.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
