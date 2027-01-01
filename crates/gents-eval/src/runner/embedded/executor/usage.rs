//! What a trial is charged for and which of it is the subject's own work
//! (Lean `Runtime.EvalUsage`).

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Deserializer};

use super::scope::{
    agent_ref_query, decode_rows, non_empty, request_row_query, resolve_requests_from_data,
    session_ref_query, task_ref_query, trigger_ref_query, RequestRow, TrialRequestSet, TrialScope,
};
use crate::report::subject::median;
use crate::runner::embedded::observe::SCRIPT_TOOL_NAME;
use crate::{
    CallTotals, FirstRequest, PromptEstimate, SubjectUsage, ToolCallSplit, ToolCount, TrialUsage,
};
use gents_loop::provider_call::admission::CallKind;
use gents_protocol::document_query::{fields, Query, QuerySet, Selection};
use gents_protocol::rendered_request::ContextAccounting;
use gents_protocol::request_admission::RequestPurpose;
use gents_store::config_client::ConfigAccess;

fn null_as_empty_string<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(in crate::runner::embedded) struct CallRow {
    #[serde(default, rename = "_docID")]
    pub(in crate::runner::embedded) doc_id: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) call_id: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) request_id: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) request_doc_id: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) session_id: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) agent_did: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) node_did: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) call_kind: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) call_seq: Option<i64>,
    #[serde(default)]
    pub(in crate::runner::embedded) queued_at: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) started_at: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) ended_at: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) first_token_at: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) prompt_tokens: Option<u64>,
    #[serde(default)]
    pub(in crate::runner::embedded) completion_tokens: Option<u64>,
    #[serde(default)]
    pub(in crate::runner::embedded) cached_input_tokens: Option<u64>,
    #[serde(default)]
    pub(in crate::runner::embedded) cache_creation_input_tokens: Option<u64>,
    #[serde(default)]
    pub(in crate::runner::embedded) reasoning_output_tokens: Option<u64>,
    #[serde(default)]
    pub(in crate::runner::embedded) context_accounting_json: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(in crate::runner::embedded) struct ToolRow {
    #[serde(default, rename = "_docID")]
    pub(in crate::runner::embedded) doc_id: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) tool_call_key: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) request_id: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) request_doc_id: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) session_id: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) agent_did: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) node_did: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) requester_did: Option<String>,
    #[serde(default, deserialize_with = "null_as_empty_string")]
    pub(in crate::runner::embedded) tool_name: String,
    #[serde(default)]
    pub(in crate::runner::embedded) lifecycle_state: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) started_at: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) completed_at: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) plugin_parent_tool_call_doc_id: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) spawned_by_tool_call_doc_id: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub(in crate::runner::embedded) struct TrialRows {
    pub(in crate::runner::embedded) requests: Vec<RequestRow>,
    pub(in crate::runner::embedded) calls: Vec<CallRow>,
    pub(in crate::runner::embedded) tools: Vec<ToolRow>,
    pub(in crate::runner::embedded) existing_agent_docs: usize,
    pub(in crate::runner::embedded) existing_trigger_docs: usize,
}

impl TrialRows {
    /// Adds the rows another node of the trial's cluster read, keeping one
    /// row of each a replicated store shows on both.
    pub(in crate::runner::embedded) fn absorb(&mut self, node: TrialRows) {
        let seen: BTreeSet<String> = self
            .requests
            .iter()
            .map(|request| request.doc_id.clone())
            .collect();
        self.requests.extend(
            node.requests
                .into_iter()
                .filter(|request| !seen.contains(&request.doc_id)),
        );
        self.calls = deduplicate_calls(
            std::mem::take(&mut self.calls)
                .into_iter()
                .chain(node.calls),
        );
        let mut seen: BTreeSet<String> = self
            .tools
            .iter()
            .filter_map(|tool| tool_stable_id(tool).map(str::to_owned))
            .collect();
        self.tools.extend(
            node.tools
                .into_iter()
                .filter(|tool| tool_stable_id(tool).is_none_or(|id| seen.insert(id.to_owned()))),
        );
        self.existing_agent_docs += node.existing_agent_docs;
        self.existing_trigger_docs += node.existing_trigger_docs;
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::runner::embedded) struct TrialCharge {
    pub(in crate::runner::embedded) calls: u64,
    pub(in crate::runner::embedded) usage: TrialUsage,
    pub(in crate::runner::embedded) reported_input_tokens: u64,
    pub(in crate::runner::embedded) reported_output_tokens: u64,
}

fn inference_call_query() -> Query<fields::inference_call::Doc> {
    use fields::inference_call as call;
    Query::select(
        Selection::doc_id()
            .field(call::CALL_ID)
            .field(call::REQUEST_ID)
            .field(call::REQUEST_DOC_ID)
            .field(call::SESSION_ID)
            .field(call::AGENT_DID)
            .field(call::NODE_DID)
            .field(call::CALL_KIND)
            .field(call::CALL_SEQ)
            .field(call::QUEUED_AT)
            .field(call::STARTED_AT)
            .field(call::ENDED_AT)
            .field(call::FIRST_TOKEN_AT)
            .field(call::PROMPT_TOKENS)
            .field(call::COMPLETION_TOKENS)
            .field(call::CACHED_INPUT_TOKENS)
            .field(call::CACHE_CREATION_INPUT_TOKENS)
            .field(call::REASONING_OUTPUT_TOKENS)
            .field(call::CONTEXT_ACCOUNTING_JSON),
    )
}

/// Reads the trial's own requests and inference calls without fetching tool rows.
pub(in crate::runner::embedded) async fn trial_call_rows(
    access: &ConfigAccess,
    scope: &TrialScope,
) -> Result<(Vec<RequestRow>, Vec<CallRow>)> {
    let read = QuerySet::new()
        .plain(&agent_ref_query(&scope.node_did))
        .plain(&task_ref_query(&scope.node_did))
        .plain(&trigger_ref_query(&scope.node_did))
        .plain(&session_ref_query(&scope.node_did))
        .plain(&request_row_query())
        .plain(&inference_call_query())
        .render();
    let response = access.read(&read).await?;
    let data = response
        .get("data")
        .context("trial usage read omitted data")?;
    let request_set = resolve_requests_from_data(access, scope, data).await?;
    let all_calls: Vec<CallRow> = decode_rows(data, "InferenceCall")?;
    let calls = deduplicate_calls(
        all_calls
            .into_iter()
            .filter(|call| call_belongs_to_trial(call, &request_set, &scope.node_did)),
    );
    Ok((request_set.requests, calls))
}

/// Reads the trial's own requests, inference calls, and tool calls through
/// authenticated `access`, scoped strictly to `scope`'s causal lineage.
pub(in crate::runner::embedded) async fn trial_rows(
    access: &ConfigAccess,
    scope: &TrialScope,
) -> Result<TrialRows> {
    use fields::agent_tool_call as tool;
    let read = QuerySet::new()
        .plain(&agent_ref_query(&scope.node_did))
        .plain(&task_ref_query(&scope.node_did))
        .plain(&trigger_ref_query(&scope.node_did))
        .plain(&session_ref_query(&scope.node_did))
        .plain(&request_row_query())
        .plain(&inference_call_query())
        .plain(&Query::select(
            Selection::doc_id()
                .field(tool::TOOL_CALL_KEY)
                .field(tool::REQUEST_ID)
                .field(tool::REQUEST_DOC_ID)
                .field(tool::SESSION_ID)
                .field(tool::AGENT_DID)
                .field(tool::NODE_DID)
                .field(tool::REQUESTER_DID)
                .field(tool::TOOL_NAME)
                .field(tool::LIFECYCLE_STATE)
                .field(tool::STARTED_AT)
                .field(tool::COMPLETED_AT)
                .field(tool::PLUGIN_PARENT_TOOL_CALL_DOC_ID)
                .field(tool::SPAWNED_BY_TOOL_CALL_DOC_ID),
        ))
        .render();
    let response = access.read(&read).await?;
    let data = response
        .get("data")
        .context("trial usage read omitted data")?;
    let request_set = resolve_requests_from_data(access, scope, data).await?;
    let all_calls: Vec<CallRow> = decode_rows(data, "InferenceCall")?;
    let all_tools: Vec<ToolRow> = decode_rows(data, "AgentToolCall")?;

    let calls = deduplicate_calls(
        all_calls
            .into_iter()
            .filter(|call| call_belongs_to_trial(call, &request_set, &scope.node_did)),
    );

    let mut seen_tools = BTreeSet::new();
    let tools = all_tools
        .into_iter()
        .filter(|tool| tool_belongs_to_trial(tool, &request_set, &scope.node_did))
        .filter(|tool| match tool_stable_id(tool) {
            Some(id) => seen_tools.insert(id.to_owned()),
            None => true,
        })
        .collect();

    Ok(TrialRows {
        requests: request_set.requests,
        calls,
        tools,
        existing_agent_docs: request_set.existing_agent_docs,
        existing_trigger_docs: request_set.existing_trigger_docs,
    })
}

fn call_stable_id(call: &CallRow) -> Option<&str> {
    non_empty(&call.call_id).or_else(|| non_empty(&call.doc_id))
}

fn tool_stable_id(tool: &ToolRow) -> Option<&str> {
    non_empty(&tool.tool_call_key).or_else(|| non_empty(&tool.doc_id))
}

fn call_completeness(call: &CallRow) -> u8 {
    u8::from(call.prompt_tokens.is_some())
        + u8::from(call.completion_tokens.is_some())
        + u8::from(call.ended_at.is_some())
}

/// Deduplicates store-observed calls by stable ID (`call_id` or `_docID`),
/// preferring the more complete observation when duplicates exist.
pub(super) fn deduplicate_calls(calls: impl IntoIterator<Item = CallRow>) -> Vec<CallRow> {
    let mut out: Vec<CallRow> = Vec::new();
    let mut by_id: BTreeMap<String, usize> = BTreeMap::new();
    for call in calls {
        let Some(id) = call_stable_id(&call).map(str::to_owned) else {
            out.push(call);
            continue;
        };
        match by_id.get(&id).copied() {
            Some(index) => {
                if call_completeness(&call) > call_completeness(&out[index]) {
                    out[index] = call;
                }
            }
            None => {
                by_id.insert(id, out.len());
                out.push(call);
            }
        }
    }
    out
}

fn row_belongs_to_trial(
    node_did: &Option<String>,
    request_doc_id: &Option<String>,
    request_id: &Option<String>,
    session_id: &Option<String>,
    agent_did: &Option<String>,
    set: &TrialRequestSet,
    trial_node_did: &str,
) -> bool {
    if let Some(doc_id) = non_empty(request_doc_id) {
        let Some(owner_node) = set.request_doc_nodes.get(doc_id) else {
            return false;
        };
        return match (non_empty(node_did), non_empty(owner_node)) {
            (Some(actual), Some(expected)) => actual == expected,
            _ => true,
        };
    }
    if non_empty(node_did).is_some_and(|did| did != trial_node_did) {
        return false;
    }
    if let Some(request_id) = non_empty(request_id) {
        return set.request_ids.contains(request_id);
    }
    non_empty(session_id).is_some_and(|id| set.session_ids.contains(id))
        || non_empty(agent_did).is_some_and(|did| set.agent_dids.contains(did))
}

fn call_belongs_to_trial(call: &CallRow, set: &TrialRequestSet, trial_node_did: &str) -> bool {
    row_belongs_to_trial(
        &call.node_did,
        &call.request_doc_id,
        &call.request_id,
        &call.session_id,
        &call.agent_did,
        set,
        trial_node_did,
    )
}

fn tool_belongs_to_trial(tool: &ToolRow, set: &TrialRequestSet, trial_node_did: &str) -> bool {
    row_belongs_to_trial(
        &tool.node_did,
        &tool.request_doc_id,
        &tool.request_id,
        &tool.session_id,
        &tool.agent_did,
        set,
        trial_node_did,
    )
}

/// Lean `Runtime.EvalUsage.total`.
pub(in crate::runner::embedded) fn total(
    counts: impl IntoIterator<Item = Option<u64>>,
) -> Option<u64> {
    counts
        .into_iter()
        .try_fold(0u64, |sum, count| Some(sum.saturating_add(count?)))
}

/// Lean `Runtime.EvalUsage.charged`.
pub(in crate::runner::embedded) fn charged(
    requests: &[RequestRow],
    request_doc_id: Option<&str>,
) -> bool {
    !requests.iter().any(|request| {
        request_doc_id == Some(request.doc_id.as_str())
            && [RequestPurpose::TitleAudit, RequestPurpose::Recap]
                .iter()
                .any(|purpose| request.purpose.as_deref() == Some(purpose.as_str()))
    })
}

/// Lean `Runtime.EvalUsage.homeUsage` over the trial's lineage-scoped rows.
pub(in crate::runner::embedded) fn trial_charge(rows: &TrialRows) -> TrialCharge {
    let calls: Vec<&CallRow> = rows
        .calls
        .iter()
        .filter(|call| charged(&rows.requests, call.request_doc_id.as_deref()))
        .collect();
    let reported = |count: fn(&CallRow) -> Option<u64>| {
        calls
            .iter()
            .filter_map(|call| count(call))
            .fold(0u64, u64::saturating_add)
    };
    TrialCharge {
        calls: calls.len() as u64,
        usage: TrialUsage {
            input_tokens: total(calls.iter().map(|call| call.prompt_tokens)),
            output_tokens: total(calls.iter().map(|call| call.completion_tokens)),
            database_ms: None,
        },
        reported_input_tokens: reported(|call| call.prompt_tokens),
        reported_output_tokens: reported(|call| call.completion_tokens),
    }
}

/// Lean `Runtime.EvalUsage.subjectUsage`; `stage_request_ids` in stage order.
pub(in crate::runner::embedded) fn subject_usage(
    rows: &TrialRows,
    session_id: &str,
    stage_request_ids: &[&str],
) -> Option<SubjectUsage> {
    let requests: Vec<&RequestRow> = rows
        .requests
        .iter()
        .filter(|request| {
            request.purpose.as_deref() == Some(RequestPurpose::PUBLIC.as_str())
                && (request.session_id.as_deref() == Some(session_id)
                    || request
                        .request_id
                        .as_deref()
                        .is_some_and(|id| stage_request_ids.contains(&id)))
        })
        .collect();
    if requests.is_empty() {
        return None;
    }
    let own: BTreeSet<&str> = requests
        .iter()
        .map(|request| request.doc_id.as_str())
        .collect();
    let is_own = |doc_id: &Option<String>| doc_id.as_deref().is_some_and(|id| own.contains(id));
    let calls: Vec<&CallRow> = rows
        .calls
        .iter()
        .filter(|call| is_own(&call.request_doc_id))
        .collect();
    let of_kind = |kind: CallKind| -> Vec<&CallRow> {
        calls
            .iter()
            .copied()
            .filter(|call| call.call_kind.as_deref() == Some(kind.as_str()))
            .collect()
    };
    let turns = of_kind(CallKind::Inference);
    let tools: Vec<&ToolRow> = rows
        .tools
        .iter()
        .filter(|tool| is_own(&tool.request_doc_id) && tool.spawned_by_tool_call_doc_id.is_none())
        .collect();
    let mut first_tokens: Vec<u64> = turns
        .iter()
        .filter_map(|call| first_token_ms(call))
        .collect();
    first_tokens.sort_unstable();
    let first_doc = stage_request_ids.first().and_then(|first| {
        requests
            .iter()
            .find(|request| request.request_id.as_deref() == Some(*first))
            .map(|request| request.doc_id.as_str())
    });
    Some(SubjectUsage {
        requests: requests.len() as u64,
        first_request: first_doc.and_then(|doc_id| first_request(&turns, doc_id)),
        turns: call_totals(&turns),
        compaction: call_totals(&of_kind(CallKind::Compaction)),
        tool_calls: tool_split(&tools),
        wall_ms: union_ms(requests.iter().map(|request| {
            (
                request.claimed_at.as_deref(),
                request.terminalized_at.as_deref(),
            )
        })),
        model_ms: union_ms(
            turns
                .iter()
                .map(|call| (call.started_at.as_deref(), call.ended_at.as_deref())),
        ),
        tool_ms: union_ms(
            tools
                .iter()
                .filter(|tool| tool.plugin_parent_tool_call_doc_id.is_none())
                .map(|tool| (tool.started_at.as_deref(), tool.completed_at.as_deref())),
        ),
        median_first_token_ms: median(&first_tokens),
    })
}

/// Lean `Runtime.EvalUsage.firstTokenMs`.
fn first_token_ms(call: &CallRow) -> Option<u64> {
    let started = DateTime::parse_from_rfc3339(call.started_at.as_deref()?).ok()?;
    let token = DateTime::parse_from_rfc3339(call.first_token_at.as_deref()?).ok()?;
    u64::try_from((token - started).num_milliseconds().max(0)).ok()
}

fn first_request(turns: &[&CallRow], request_doc_id: &str) -> Option<FirstRequest> {
    let first = turns
        .iter()
        .filter(|call| call.request_doc_id.as_deref() == Some(request_doc_id))
        .min_by_key(|call| call.call_seq)?;
    Some(FirstRequest {
        prompt_tokens: first.prompt_tokens,
        first_token_ms: first_token_ms(first),
        estimate: first
            .context_accounting_json
            .as_deref()
            .and_then(|json| ContextAccounting::parse(json).ok()?.current())
            .map(|accounting| PromptEstimate {
                estimator: accounting.estimator,
                messages: accounting.components.messages as u64,
                documents: accounting.components.documents as u64,
                tool_schemas: accounting.components.tool_schemas as u64,
                additional_parameters: accounting.components.additional_parameters as u64,
                output_schema: accounting.components.output_schema as u64,
            }),
    })
}

fn call_totals(calls: &[&CallRow]) -> CallTotals {
    CallTotals {
        calls: calls.len() as u64,
        input_tokens: total(calls.iter().map(|call| call.prompt_tokens)),
        output_tokens: total(calls.iter().map(|call| call.completion_tokens)),
        cached_input_tokens: total(calls.iter().map(|call| call.cached_input_tokens)),
        unreported: calls
            .iter()
            .filter(|call| call.prompt_tokens.is_none() || call.completion_tokens.is_none())
            .count() as u64,
    }
}

fn tool_split(tools: &[&ToolRow]) -> ToolCallSplit {
    let mut split = ToolCallSplit::default();
    for tool in tools {
        let count: &mut ToolCount = if tool.plugin_parent_tool_call_doc_id.is_some() {
            &mut split.inside_script
        } else if tool.tool_name == SCRIPT_TOOL_NAME {
            &mut split.script
        } else {
            &mut split.direct
        };
        count.calls += 1;
        if matches!(tool.lifecycle_state.as_deref(), Some("failed" | "timedOut")) {
            count.failed += 1;
        }
    }
    split
}

/// Lean `Runtime.EvalUsage.unionLength`.
fn union_ms<'a>(
    intervals: impl Iterator<Item = (Option<&'a str>, Option<&'a str>)>,
) -> Option<u64> {
    let mut spans: Vec<(DateTime<FixedOffset>, DateTime<FixedOffset>)> = Vec::new();
    for (start, end) in intervals {
        let Some(start) = start else {
            continue;
        };
        let start = DateTime::parse_from_rfc3339(start).ok()?;
        let end = DateTime::parse_from_rfc3339(end?).ok()?;
        spans.push((start, end.max(start)));
    }
    spans.sort();
    let mut total = 0i64;
    let mut open: Option<(DateTime<FixedOffset>, DateTime<FixedOffset>)> = None;
    for (start, end) in spans {
        open = match open {
            Some((from, to)) if start <= to => Some((from, to.max(end))),
            Some((from, to)) => {
                total += (to - from).num_milliseconds();
                Some((start, end))
            }
            None => Some((start, end)),
        };
    }
    if let Some((from, to)) = open {
        total += (to - from).num_milliseconds();
    }
    u64::try_from(total).ok()
}

#[cfg(test)]
mod tests;
