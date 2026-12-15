//! `job_calls`: the round service that serves a job step's children and a
//! job row's stored result. Requests and answers are `gents_protocol::job`'s
//! [`JobCall`] and [`RoundResult`], keyed by request id under `job_results`.

use std::collections::BTreeSet;
use std::sync::Arc;

use gents_protocol::job::{JobCall, JobProgress, JobState};
use gents_protocol::tool_call::ToolCallState;
use serde_json::{Map, Value};

use super::data::{Invocation, StampContext};

const MAX_REQUESTS_PER_ROUND: usize = 16;

/// Lean `resultOffered`: tool-call invocations, job steps and non-job calls
/// alike; a callback has no caller session.
pub fn result_offer(invocation: &StampContext) -> bool {
    matches!(
        invocation.invocation(),
        Invocation::ToolCall | Invocation::JobStep
    )
}

/// The job state of a plugin job row: the native mirror of Lean
/// `JobState.of` (`Proofs/ToolCalls/PluginJob/Types.lean`). `job_progress.state` alone
/// is not the state of an ended row, because a settle rewrites it only for a
/// pause or an await.
pub fn job_state(lifecycle: ToolCallState, progress: Option<&JobProgress>) -> JobState {
    match lifecycle {
        ToolCallState::Pending | ToolCallState::Running => JobState::Running,
        ToolCallState::Completed => progress
            .map(|progress| progress.state)
            .filter(|state| matches!(state, JobState::Paused | JobState::AwaitingUser))
            .unwrap_or(JobState::Completed),
        ToolCallState::Failed => JobState::Failed,
        ToolCallState::TimedOut => JobState::TimedOut,
        ToolCallState::Cancelled => JobState::Cancelled,
    }
}

/// The requests of one `job_calls` round.
pub struct Batch {
    pub requests: Vec<JobCall>,
    pub state: Option<Value>,
}

fn id_of(call: &JobCall) -> &str {
    match call {
        JobCall::ChildOutput { id, .. } | JobCall::Result { id, .. } => id,
    }
}

/// The output's `job_calls.requests` array of [`JobCall`] and its optional
/// sibling `job_calls.state`; a `job_calls` that is not an object (an echoed
/// `true`) is no request.
pub fn parse_batch(output: &Value) -> Result<Option<Batch>, String> {
    let Some(calls) = output.get("job_calls").and_then(Value::as_object) else {
        return Ok(None);
    };
    let requests = calls
        .get("requests")
        .filter(|requests| requests.is_array())
        .ok_or("job_calls.requests must be an array")?;
    let requests: Vec<JobCall> = serde_json::from_value(requests.clone()).map_err(|error| {
        format!(
            "job_calls.requests needs JobCall requests {{id, child_output: {{slots, offset, limit}}}} or {{id, result: {{row_doc_id, offset, limit}}}}: {error}"
        )
    })?;
    let mut ids = BTreeSet::new();
    if requests.is_empty()
        || requests.len() > MAX_REQUESTS_PER_ROUND
        || requests
            .iter()
            .any(|request| id_of(request).is_empty() || !ids.insert(id_of(request)))
    {
        return Err(format!(
            "job_calls.requests needs 1 to {MAX_REQUESTS_PER_ROUND} requests with distinct nonempty ids"
        ));
    }
    Ok(Some(Batch {
        requests,
        state: calls.get("state").filter(|state| !state.is_null()).cloned(),
    }))
}

/// Host implementation of `job_calls` round requests, supplied by the
/// tool-calls layer above `gents-plugin-exec`.
#[async_trait::async_trait]
pub trait JobRoundHost: Send + Sync {
    /// Whether this invocation is offered `job_calls` (`result_offer`).
    fn result_offered(&self) -> bool;

    /// Whether this invocation is a job step whose input `state` is the host's
    /// stored guest state.
    fn is_step(&self) -> bool;

    /// Answers by request id; a refused request is its own error result,
    /// never the call's.
    async fn serve(
        &self,
        coordinate: &str,
        requests: Vec<JobCall>,
        max_output_bytes: usize,
    ) -> Map<String, Value>;
}

/// `job_calls` for one call of a plugin that declares `job`.
pub struct Session {
    host: Arc<dyn JobRoundHost>,
    coordinate: String,
}

impl Session {
    /// Offered when the plugin declares `job`, the caller supplied its context
    /// and the invocation is offered the service.
    pub fn for_call(
        declared: bool,
        coordinate: &str,
        host: Option<Arc<dyn JobRoundHost>>,
    ) -> Option<Self> {
        let host = host.filter(|host| declared && host.result_offered())?;
        Some(Self {
            host,
            coordinate: coordinate.to_owned(),
        })
    }

    /// The call is a job step, whose input `state` is the host's stored guest state.
    pub fn is_step(&self) -> bool {
        self.host.is_step()
    }

    /// Answers by request id; a refused request is its own error result,
    /// never the call's.
    pub async fn serve(
        &self,
        requests: Vec<JobCall>,
        max_output_bytes: usize,
    ) -> Map<String, Value> {
        self.host
            .serve(&self.coordinate, requests, max_output_bytes)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_offer_is_false_only_for_callbacks() {
        let node_did = "node".to_owned();
        assert!(result_offer(&StampContext::ToolOutput {
            caller_did: node_did.clone(),
            session_id: "s".to_owned(),
            request_doc_id: "r".to_owned(),
            tool_call_doc_id: "t".to_owned(),
        }));
        assert!(result_offer(&StampContext::JobStep {
            caller_did: node_did.clone(),
            session_id: "s".to_owned(),
            request_doc_id: "r".to_owned(),
            tool_call_doc_id: "t".to_owned(),
            job_row_doc_id: "j".to_owned(),
            chain_root_doc_id: "c".to_owned(),
        }));
        assert!(!result_offer(&StampContext::Callback {
            caller_did: node_did
        }));
    }
}
