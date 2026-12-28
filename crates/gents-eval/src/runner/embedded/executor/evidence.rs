use anyhow::{Context, Result};
use serde_json::Value;

use super::scope::TrialScope;
use super::usage::{total, trial_charge, trial_rows};
use crate::runner::embedded::observe::InferenceCallEvidence;
use crate::runner::executor::StageEvidence;
use crate::{Anchor, TrialUsage};
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;

pub(in crate::runner::embedded) struct SessionRequest {
    pub(in crate::runner::embedded) request_id: String,
    pub(in crate::runner::embedded) lifecycle_state: String,
}

pub(in crate::runner::embedded) async fn session_requests_with_access(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
) -> Result<Vec<SessionRequest>> {
    let scope = gents_session::session::public_request_filter(&format!(
        r#"node_did: {{ _eq: "{}" }}, session_id: {{ _eq: "{}" }}, {}"#,
        escape_graphql_string(node_did),
        escape_graphql_string(session_id),
        gents_protocol::session::filed_under_filter(node_did, session_id),
    ));
    let query = format!(
        r#"{{ AgentRequest(filter: {{ {scope} }}, order: {{ created_at: ASC }}) {{ request_id lifecycle_state }} }}"#
    );
    let response = access.execute(&query).await?;
    Ok(response
        .get("data")
        .and_then(|data| data.get("AgentRequest"))
        .and_then(Value::as_array)
        .context("trial session query omitted request rows")?
        .iter()
        .filter_map(|row| {
            Some(SessionRequest {
                request_id: row.get("request_id")?.as_str()?.to_string(),
                lifecycle_state: row
                    .get("lifecycle_state")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            })
        })
        .collect())
}

pub(in crate::runner::embedded) async fn trial_usage_with_access(
    access: &ConfigAccess,
    scope: &TrialScope,
) -> Result<TrialUsage> {
    Ok(trial_charge(&trial_rows(access, scope).await?).usage)
}

pub(in crate::runner::embedded) fn usage_of(calls: &[InferenceCallEvidence]) -> TrialUsage {
    TrialUsage {
        input_tokens: total(calls.iter().map(|call| call.prompt_tokens)),
        output_tokens: total(calls.iter().map(|call| call.completion_tokens)),
        database_ms: None,
    }
}

pub(super) fn anchor(stages: &[StageEvidence]) -> Anchor {
    Anchor {
        terminal_states: stages
            .iter()
            .filter_map(|stage| stage.terminal_state)
            .collect(),
        requests: count(
            stages
                .iter()
                .filter(|stage| stage.request_id.is_some())
                .count(),
        ),
        inference_calls: count(
            stages
                .iter()
                .map(|stage| stage.inference_calls.len())
                .sum::<usize>(),
        ),
    }
}

fn count(total: usize) -> u32 {
    u32::try_from(total).unwrap_or(u32::MAX)
}
