use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use gents_protocol::node_readiness::is_behavior_unavailable_rejection;
use gents_protocol::provider_limit::ProviderLimitVerdict;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::AgentRequestRow;
use gents_protocol::session::filed_under_filter;
use serde::{Deserialize, Serialize};

use gents_documents::{ConfigReferences, InferenceBackend};
use gents_inference::auth::credential::{
    account_failure_state, backend_account, list_accounts, serving_account, AccountState,
    AccountSummary, ServingAccount,
};
use gents_store::collection::Collection;
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn};
use gents_store::graphql::escape_graphql_string;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct FailedCall {
    pub backend_id: Option<String>,
    pub agent_did: Option<String>,
    pub call_kind: Option<String>,
    pub failure_reason: Option<String>,
    pub provider_limit: Option<ProviderLimitVerdict>,
    pub provider_limit_resets_at: Option<String>,
    pub queued_at: Option<String>,
    pub started_at: Option<String>,
}

/// A failed call's recorded provider usage limit: its failure reason, which
/// the permit rendered from the limit, and the reset the provider reported.
pub struct CallUsageLimit<'a> {
    pub reason: &'a str,
    pub resets_at: Option<DateTime<Utc>>,
}

/// What the admission permit records for a failed call whose provider error
/// rendered as `text`, under the default rate-limit wait cap: the failure
/// reason, the verdict and the reset. A recorded rendering yields the verdict
/// and reset it was rendered from.
#[cfg(any(test, feature = "test-fixtures"))]
pub fn permit_recorded(
    text: &str,
    now: DateTime<Utc>,
) -> (String, Option<ProviderLimitVerdict>, Option<String>) {
    let (reason, limit) = gents_inference::admission::recovery_fixtures::recorded_failure(
        text,
        now,
        gents_loop::provider_limit::LONG_RATE_LIMIT_WAIT,
    );
    (
        reason,
        limit.map(|limit| limit.verdict),
        limit
            .and_then(|limit| limit.resets_at)
            .map(|at| at.to_rfc3339()),
    )
}

impl FailedCall {
    /// The provider usage limit that stopped this call, as its admission
    /// permit recorded the owned loop's verdict under the agent's
    /// rate-limit wait cap.
    pub fn usage_limit(&self) -> Option<CallUsageLimit<'_>> {
        (self.provider_limit == Some(ProviderLimitVerdict::UsageLimited)).then(|| CallUsageLimit {
            reason: self.failure_reason.as_deref().unwrap_or_default(),
            resets_at: self
                .provider_limit_resets_at
                .as_deref()
                .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                .map(|at| at.with_timezone(&Utc)),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockedReason {
    UsageLimit,
    AccountDisabled,
    AccountRemoved,
    AccountSignedOut,
}

/// An account as a blocked turn names it: a label, never an identity or token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BlockedAccount {
    pub label: String,
    pub provider: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BlockedTurn {
    pub reason: BlockedReason,
    pub account: Option<BlockedAccount>,
    pub profile: Option<String>,
    pub agents_on_profile: Vec<String>,
    pub resets_at: Option<DateTime<Utc>>,
    pub switch_command: Option<String>,
}

pub(crate) fn blocked_turn_from(
    references: &ConfigReferences,
    accounts: &[AccountSummary],
    request: &AgentRequestRow,
    call: Option<&FailedCall>,
) -> Option<BlockedTurn> {
    if !matches!(
        request.lifecycle_state,
        Some(RequestLifecycleState::Failed | RequestLifecycleState::Dead)
    ) {
        return None;
    }
    let agent_did = call
        .and_then(|call| call.agent_did.as_deref())
        .or(request.agent_did.as_deref())
        .unwrap_or_default();
    let profiles = references.agent_profiles(agent_did);
    let stopped_by_call = call.and_then(|call| {
        let text = call.failure_reason.as_deref()?;
        let (reason, resets_at) = match call.usage_limit() {
            Some(limit) => (BlockedReason::UsageLimit, limit.resets_at),
            None => match account_failure_state(text)? {
                "disabled" => (BlockedReason::AccountDisabled, None),
                "removed from this node" => (BlockedReason::AccountRemoved, None),
                "signed out (expired or revoked)" => (BlockedReason::AccountSignedOut, None),
                _ => return None,
            },
        };
        let backend_id = call.backend_id.as_deref();
        let profile = served_profile(references, agent_did, call);
        let started_at = call
            .started_at
            .as_deref()
            .or(call.queued_at.as_deref())
            .and_then(|at| DateTime::parse_from_rfc3339(at).ok());
        let account = references
            .documents()
            .find(|((collection, id), _)| {
                *collection == Collection::InferenceBackend && Some(id.as_str()) == backend_id
            })
            .and_then(|(_, value)| serde_json::from_value::<InferenceBackend>(value.clone()).ok())
            .filter(|backend| {
                let since = backend_account(backend, accounts)
                    .flatten()
                    .and_then(|account| account.connected_at);
                started_at.is_some_and(|at| since.is_none_or(|since| at >= since))
            })
            .map(|backend| named(&backend, serving_account(&backend, accounts)));
        Some((reason, account, profile, resets_at))
    });
    let (reason, account, profile, resets_at) = match stopped_by_call {
        Some(stopped) => stopped,
        None if request
            .failure_reason
            .as_deref()
            .is_some_and(is_behavior_unavailable_rejection) =>
        {
            profiles.iter().find_map(|profile| {
                let (_, backend) = references.profile_with_backend(profile).ok()??;
                let serving = serving_account(&backend, accounts);
                let reason = match serving.state {
                    AccountState::Enabled => return None,
                    AccountState::Disabled => BlockedReason::AccountDisabled,
                    AccountState::Missing => BlockedReason::AccountRemoved,
                };
                Some((
                    reason,
                    Some(named(&backend, serving)),
                    Some(profile.clone()),
                    None,
                ))
            })?
        }
        None => return None,
    };
    Some(BlockedTurn {
        reason,
        account,
        agents_on_profile: profile
            .as_deref()
            .map(|profile| references.agents_on_profile(profile))
            .unwrap_or_default(),
        switch_command: profile
            .as_deref()
            .map(|profile| format!("gents config profile set-account {profile}")),
        profile,
        resets_at,
    })
}

pub(crate) fn served_profile(
    references: &ConfigReferences,
    agent_did: &str,
    call: &FailedCall,
) -> Option<String> {
    let profiles = references.agent_profiles(agent_did);
    let served = if call.call_kind.as_deref() == Some("compaction") {
        profiles.last()
    } else {
        profiles.first()
    };
    served
        .filter(|profile| {
            references
                .profile_with_backend(profile)
                .ok()
                .flatten()
                .is_some_and(|(profile, _)| Some(&profile.backend_id) == call.backend_id.as_ref())
        })
        .cloned()
}

fn named(backend: &InferenceBackend, serving: ServingAccount) -> BlockedAccount {
    BlockedAccount {
        label: serving.label,
        provider: serving
            .provider
            .unwrap_or(backend.provider_kind.as_str())
            .to_owned(),
    }
}

pub async fn blocked_turn(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    request_id: &str,
) -> Result<Option<BlockedTurn>> {
    let (accounts, references, request, call) =
        stopped_request(access, node_did, session_id, request_id)
            .await?
            .with_context(|| format!("request {request_id:?} not found"))?;
    Ok(blocked_turn_from(
        &references,
        &accounts,
        &request,
        call.as_ref(),
    ))
}

/// `None` when the session holds no such request.
pub(crate) async fn stopped_request(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    request_id: &str,
) -> Result<
    Option<(
        Vec<AccountSummary>,
        ConfigReferences,
        AgentRequestRow,
        Option<FailedCall>,
    )>,
> {
    let accounts = list_accounts(access, node_did).await?;
    let stopped = access
        .transact_readonly("blocked_turn.request", |txn| {
            Box::pin(async move {
                let filter = format!(
                    r#"{}, request_id: {{ _eq: "{}" }}"#,
                    filed_under_filter(node_did, session_id),
                    escape_graphql_string(request_id)
                );
                let Some(request) = requests_in_txn(txn, node_did, &filter)
                    .await?
                    .into_iter()
                    .next()
                else {
                    return Ok(None);
                };
                stopped_in_txn(txn, node_did, session_id, request)
                    .await
                    .map(Some)
            })
        })
        .await?;
    Ok(stopped.map(|(references, request, call)| (accounts, references, request, call)))
}

pub async fn blocked_goal_turn(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
) -> Result<Option<BlockedTurn>> {
    let accounts = list_accounts(access, node_did).await?;
    let stopped = access
        .transact_readonly("blocked_turn.goal", |txn| {
            Box::pin(goal_stopped_in_txn(txn, node_did, session_id))
        })
        .await?;
    Ok(stopped.and_then(|(_, references, request, call)| {
        blocked_turn_from(&references, &accounts, &request, call.as_ref())
    }))
}

pub(crate) async fn goal_stopped_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
) -> Result<
    Option<(
        crate::goal::GoalDocument,
        ConfigReferences,
        AgentRequestRow,
        Option<FailedCall>,
    )>,
> {
    let Some(goal) = crate::goal::load_canonical_goal_in_txn(txn, node_did, session_id).await?
    else {
        return Ok(None);
    };
    let filter = filed_under_filter(node_did, session_id);
    let requests = requests_in_txn(txn, node_did, &filter).await?;
    let Some(request) = crate::goal::latest_goal_request(&goal, &requests).cloned() else {
        return Ok(None);
    };
    let (references, request, call) = stopped_in_txn(txn, node_did, session_id, request).await?;
    Ok(Some((goal, references, request, call)))
}

async fn requests_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    filter: &str,
) -> Result<Vec<AgentRequestRow>> {
    let fields = crate::goal::request_selection_fields();
    let response = txn
        .execute(&format!(
            r#"{{ AgentRequest(
                filter: {{ node_did: {{ _eq: "{}" }}, {filter} }},
                order: [{{ created_at: DESC }}, {{ request_id: DESC }}]
            ) {{ {fields} }} }}"#,
            escape_graphql_string(node_did)
        ))
        .await?;
    serde_json::from_value(
        response
            .pointer("/data/AgentRequest")
            .cloned()
            .context("AgentRequest query omitted rows")?,
    )
    .context("decoding AgentRequest rows")
}

async fn stopped_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    request: AgentRequestRow,
) -> Result<(ConfigReferences, AgentRequestRow, Option<FailedCall>)> {
    let call = last_failed_call_in_txn(txn, node_did, session_id, &request.request_id).await?;
    let references = ConfigReferences::load_in_txn(txn, node_did).await?;
    Ok((references, request, call))
}

/// The request's latest failed call by `ended_at`; a retried call with a
/// higher `attempt` can end before a later compaction call that stopped it.
pub async fn last_failed_call_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    request_id: &str,
) -> Result<Option<FailedCall>> {
    let request_id = escape_graphql_string(request_id);
    let filed_under = filed_under_filter(node_did, session_id);
    let node_did = escape_graphql_string(node_did);
    let query = format!(
        r#"{{
            InferenceCall(
                filter: {{ node_did: {{ _eq: "{node_did}" }}, {filed_under}, request_id: {{ _eq: "{request_id}" }}, call_state: {{ _eq: "failed" }} }},
                order: [{{ ended_at: DESC }}, {{ attempt: DESC }}],
                limit: 1
            ) {{ backend_id agent_did call_kind failure_reason provider_limit provider_limit_resets_at queued_at started_at }}
        }}"#
    );
    let response = txn.execute(&query).await?;
    let rows = response
        .pointer("/data/InferenceCall")
        .and_then(serde_json::Value::as_array)
        .context("InferenceCall query omitted rows")?;
    rows.first()
        .map(|row| serde_json::from_value(row.clone()).context("decode failed InferenceCall"))
        .transpose()
}

#[cfg(test)]
#[path = "blocked_turn/tests.rs"]
mod tests;
