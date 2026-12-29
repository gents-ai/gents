//! Provider usage refusals that still stand, read from the calls the reader
//! may read (Lean `Identity.ProviderUsageEvidence`): an Agent's views read as
//! that Agent, the operator's as the User.

use chrono::{DateTime, Utc};
use gents_documents::InferenceProfile;
use gents_protocol::provider_limit::{ProviderLimitStatement, ProviderLimitVerdict};
use gents_store::config_client::ConfigRead;
use gents_store::views::{read_views, ViewError};
use serde::{Deserialize, Serialize};

use crate::views::usage_refusals::{LatestCall, LatestCallKind, LatestCallRow};

/// A provider usage limit that stopped a call on one backend and model and
/// still stands (Lean `InferenceCall.UsageRefusal.stands`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageRefusal {
    pub verdict: ProviderLimitVerdict,
    pub backend_id: String,
    pub model: String,
    pub profiles: Vec<String>,
    pub resets_at: Option<DateTime<Utc>>,
    #[serde(flatten)]
    pub statement: ProviderLimitStatement,
    pub refused_at: DateTime<Utc>,
    pub agent_did: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum UsageRefusalError {
    #[error(transparent)]
    Read(#[from] ViewError),
    #[error("InferenceCall {call_id} records {field} {value:?}, which is not an RFC 3339 time")]
    Time {
        call_id: String,
        field: &'static str,
        value: String,
    },
}

/// Lean `InferenceCall.UsageRefusal.stands`: a refusal stands until its
/// reported reset passes or a call on its backend and model queued strictly
/// after it completes.
pub fn stands(
    now: DateTime<Utc>,
    refused_at: DateTime<Utc>,
    resets_at: Option<DateTime<Utc>>,
    last_completion: Option<DateTime<Utc>>,
) -> bool {
    resets_at.is_none_or(|reset| now < reset)
        && last_completion.is_none_or(|completed| completed <= refused_at)
}

/// The standing refusals on the backends and models `profiles` select, read
/// as `reader` sees the calls.
pub async fn standing_refusals(
    reader: &dyn ConfigRead,
    node_did: &str,
    profiles: &[InferenceProfile],
    now: DateTime<Utc>,
) -> Result<Vec<UsageRefusal>, UsageRefusalError> {
    let mut keys: Vec<(&str, &str)> = profiles
        .iter()
        .map(|profile| (profile.backend_id.as_str(), profile.model_name.as_str()))
        .collect();
    keys.sort_unstable();
    keys.dedup();
    let views: Vec<LatestCall> = keys
        .iter()
        .flat_map(|(backend_id, model_name)| {
            [LatestCallKind::UsageLimited, LatestCallKind::Completed].map(|kind| LatestCall {
                node_did: node_did.to_owned(),
                backend_id: (*backend_id).to_owned(),
                model_name: (*model_name).to_owned(),
                kind,
            })
        })
        .collect();
    let rows = read_views(reader, &views).await?;
    let mut refusals = Vec::new();
    for ((backend_id, model), latest) in keys.iter().zip(rows.chunks(2)) {
        let [refused, completed] = latest else {
            continue;
        };
        let Some(refused) = refused.first() else {
            continue;
        };
        let refused_at = queued_at(refused)?;
        let resets_at = refused
            .provider_limit_resets_at
            .as_deref()
            .map(|value| time(refused, "provider_limit_resets_at", value))
            .transpose()?;
        let last_completion = completed.first().map(queued_at).transpose()?;
        if !stands(now, refused_at, resets_at, last_completion) {
            continue;
        }
        refusals.push(UsageRefusal {
            verdict: ProviderLimitVerdict::UsageLimited,
            backend_id: (*backend_id).to_owned(),
            model: (*model).to_owned(),
            profiles: profiles
                .iter()
                .filter(|profile| profile.backend_id == *backend_id && profile.model_name == *model)
                .map(|profile| profile.profile_id.clone())
                .collect(),
            resets_at,
            statement: ProviderLimitStatement {
                window_minutes: refused.provider_limit_window_minutes,
                tokens_used: refused.provider_limit_tokens_used,
                tokens_limit: refused.provider_limit_tokens_limit,
            },
            refused_at,
            agent_did: refused.agent_did.clone(),
        });
    }
    Ok(refusals)
}

#[cfg(feature = "embedded-node")]
async fn current_agent_backend_model_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    agent_did: &str,
) -> Result<Option<(String, String)>, gents_store::config_client::ConfigClientError> {
    use gents_protocol::document_query::{
        fields::{agent, inference_profile},
        Filter, Query, Selection,
    };
    let agent_query = Query::select(Selection::new().field(agent::INFERENCE_PROFILE_ID))
        .filter(Filter::eq(agent::NODE_DID, node_did))
        .filter(Filter::eq(agent::AGENT_DID, agent_did))
        .limit(1)
        .render();
    let agent_resp = txn.run(&agent_query).await?;
    let Some(profile_id) = agent_resp
        .pointer("/data/Agent/0/inference_profile_id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return Ok(None);
    };
    let profile_query = Query::select(
        Selection::new()
            .field(inference_profile::BACKEND_ID)
            .field(inference_profile::MODEL_NAME),
    )
    .filter(Filter::eq(inference_profile::NODE_DID, node_did))
    .filter(Filter::eq(inference_profile::PROFILE_ID, profile_id))
    .limit(1)
    .render();
    let profile_resp = txn.run(&profile_query).await?;
    let Some(row) = profile_resp
        .pointer("/data/InferenceProfile/0")
        .and_then(serde_json::Value::as_object)
    else {
        return Ok(None);
    };
    let backend_id = row
        .get("backend_id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let model_name = row
        .get("model_name")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    Ok(backend_id
        .zip(model_name)
        .map(|(b, m)| (b.to_owned(), m.to_owned())))
}

#[cfg(feature = "embedded-node")]
async fn latest_call_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    backend_id: &str,
    model_name: &str,
    kind: LatestCallKind,
) -> Result<Option<LatestCallRow>, gents_store::config_client::ConfigClientError> {
    use gents_protocol::views::View as _;
    let view = LatestCall {
        node_did: node_did.to_owned(),
        backend_id: backend_id.to_owned(),
        model_name: model_name.to_owned(),
        kind,
    };
    let rendered = view.query("").render();
    let response = txn.run(&rendered).await?;
    let Some(row) = response.pointer("/data/InferenceCall/0") else {
        return Ok(None);
    };
    Ok(serde_json::from_value::<LatestCallRow>(row.clone()).ok())
}

#[cfg(feature = "embedded-node")]
async fn target_refusal_stands_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    backend_id: &str,
    model_name: &str,
    now: DateTime<Utc>,
) -> Result<bool, gents_store::config_client::ConfigClientError> {
    let Some(refused) = latest_call_in_txn(
        txn,
        node_did,
        backend_id,
        model_name,
        LatestCallKind::UsageLimited,
    )
    .await?
    else {
        return Ok(false);
    };
    let Some(refused_at) = refused
        .queued_at
        .as_deref()
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        .map(|at| at.with_timezone(&Utc))
    else {
        return Ok(false);
    };
    let resets_at = refused
        .provider_limit_resets_at
        .as_deref()
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        .map(|at| at.with_timezone(&Utc));
    let last_completion = latest_call_in_txn(
        txn,
        node_did,
        backend_id,
        model_name,
        LatestCallKind::Completed,
    )
    .await?
    .and_then(|row| row.queued_at)
    .and_then(|value| DateTime::parse_from_rfc3339(&value).ok())
    .map(|at| at.with_timezone(&Utc));
    Ok(stands(now, refused_at, resets_at, last_completion))
}

/// Whether the failed physical `AgentRequest` (`request_doc_id`) was stopped
/// by a provider usage refusal that still stands on the Agent's effective
/// `(backend_id, model_name)` (`InferenceCall.UsageRefusal.stands`).
#[cfg(feature = "embedded-node")]
pub async fn request_usage_limit_standing_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    agent_did: &str,
    request_doc_id: &str,
    now: DateTime<Utc>,
) -> Result<bool, gents_store::config_client::ConfigClientError> {
    use gents_protocol::document_query::{
        fields::inference_call, filed_under_session, Filter, Query, Selection,
    };

    let failed_query = Query::select(
        Selection::new()
            .field(inference_call::ATTEMPT)
            .field(inference_call::BACKEND_ID)
            .field(inference_call::ENDED_AT)
            .field(inference_call::MODEL_NAME)
            .field(inference_call::PROVIDER_LIMIT)
            .field(inference_call::PROVIDER_LIMIT_RESETS_AT)
            .field(inference_call::QUEUED_AT),
    )
    .filter(Filter::eq(inference_call::NODE_DID, node_did))
    .filter(filed_under_session(node_did, session_id))
    .filter(Filter::eq(inference_call::REQUEST_DOC_ID, request_doc_id))
    .filter(Filter::eq(inference_call::CALL_STATE, "failed"))
    .filter(Filter::not_null(inference_call::QUEUED_AT))
    .render();
    let response = txn.run(&failed_query).await?;
    let Some(call) = response
        .pointer("/data/InferenceCall")
        .and_then(serde_json::Value::as_array)
        .and_then(|rows| {
            rows.iter()
                .filter_map(serde_json::Value::as_object)
                .max_by_key(|row| {
                    let ended_at = row
                        .get("ended_at")
                        .and_then(serde_json::Value::as_str)
                        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
                        .map(|at| at.with_timezone(&Utc));
                    let attempt = row
                        .get("attempt")
                        .and_then(serde_json::Value::as_i64)
                        .unwrap_or_default();
                    (ended_at, attempt)
                })
        })
    else {
        return Ok(false);
    };
    if call
        .get("provider_limit")
        .and_then(serde_json::Value::as_str)
        != Some(ProviderLimitVerdict::UsageLimited.as_str())
    {
        return Ok(false);
    }
    let Some(refused_at) = call
        .get("queued_at")
        .and_then(serde_json::Value::as_str)
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        .map(|at| at.with_timezone(&Utc))
    else {
        return Ok(false);
    };
    let resets_at = call
        .get("provider_limit_resets_at")
        .and_then(serde_json::Value::as_str)
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        .map(|at| at.with_timezone(&Utc));
    let call_target = call
        .get("backend_id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .zip(
            call.get("model_name")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty()),
        );
    if let Some((cur_backend, cur_model)) =
        current_agent_backend_model_in_txn(txn, node_did, agent_did).await?
    {
        if call_target != Some((cur_backend.as_str(), cur_model.as_str())) {
            return target_refusal_stands_in_txn(txn, node_did, &cur_backend, &cur_model, now)
                .await;
        }
    }
    let Some((backend_id, model_name)) = call_target else {
        return Ok(resets_at.is_some_and(|reset| now < reset));
    };
    let last_completion = latest_call_in_txn(
        txn,
        node_did,
        backend_id,
        model_name,
        LatestCallKind::Completed,
    )
    .await?
    .and_then(|row| row.queued_at)
    .and_then(|value| DateTime::parse_from_rfc3339(&value).ok())
    .map(|at| at.with_timezone(&Utc));
    Ok(stands(now, refused_at, resets_at, last_completion))
}

fn queued_at(row: &LatestCallRow) -> Result<DateTime<Utc>, UsageRefusalError> {
    time(
        row,
        "queued_at",
        row.queued_at.as_deref().unwrap_or_default(),
    )
}

fn time(
    row: &LatestCallRow,
    field: &'static str,
    value: &str,
) -> Result<DateTime<Utc>, UsageRefusalError> {
    DateTime::parse_from_rfc3339(value)
        .map(|at| at.with_timezone(&Utc))
        .map_err(|_| UsageRefusalError::Time {
            call_id: row.call_id.clone(),
            field,
            value: value.to_owned(),
        })
}

/// A refusal as an Agent reads it: the refusal, then the call that moves the
/// refused profile to a backend and model that can serve it.
#[derive(Debug, Serialize)]
pub struct AgentUsageRefusal<'a> {
    #[serde(flatten)]
    pub refusal: &'a UsageRefusal,
    pub next_call: serde_json::Value,
}

impl UsageRefusal {
    pub fn for_agent(&self) -> AgentUsageRefusal<'_> {
        let mut args = serde_json::json!({
            "argv": ["profile", "preview", "edit"],
            "set": {"backend_id": "<BACKEND_ID>", "model_name": "<MODEL>"},
        });
        if let Some(agent) = &self.agent_did {
            args["options"] = serde_json::json!({ "agent": agent });
        }
        AgentUsageRefusal {
            refusal: self,
            next_call: serde_json::json!({"tool": "config", "args": args}),
        }
    }
}

#[cfg(test)]
#[path = "usage_refusal/tests.rs"]
mod tests;
