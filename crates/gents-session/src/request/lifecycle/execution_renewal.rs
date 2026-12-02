use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use defra_node::Node as EmbeddedNode;
use gents_protocol::row::{AgentRequest, AgentRequestRow};

use super::execution_policy::{authorize_renewal, is_live, renewable_lifecycle, LeaseObservation};
use gents_store::graphql::response_has_documents;

pub(super) struct RenewalTask {
    task: tokio::task::JoinHandle<()>,
    lost: tokio_util::sync::CancellationToken,
    /// Leaf gate shared with `RequestLifecycle` terminalization so a
    /// background renewal never opens or commits on `AgentRequest` while
    /// `terminalize_execution` is in flight (`tla/TerminalizeRenewalContention`).
    gate: Arc<tokio::sync::Mutex<()>>,
}

impl Drop for RenewalTask {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl RenewalTask {
    pub(super) fn start(
        node: Arc<EmbeddedNode>,
        actor: identity::Did,
        signer: Option<gents_store::identity::ManagedAgentSigner>,
        request: &AgentRequest,
        generation: String,
        duration_ms: u64,
        initial_deadline_ms: i64,
    ) -> Self {
        let lost = tokio_util::sync::CancellationToken::new();
        let observed_lost = lost.clone();
        let gate = Arc::new(tokio::sync::Mutex::new(()));
        let task_gate = Arc::clone(&gate);
        let request = RenewalRequest {
            doc_id: request.doc_id.clone(),
            request_id: request.request_id.clone(),
            node_did: request.node_did.clone(),
            execution_origin: request.execution_origin.clone(),
        };
        let task = tokio::spawn(async move {
            run_renewal_loop(
                node,
                actor,
                signer,
                request,
                generation,
                duration_ms,
                initial_deadline_ms,
                observed_lost,
                task_gate,
            )
            .await;
        });
        Self { task, lost, gate }
    }

    pub(super) fn ownership_lost(&self) -> tokio_util::sync::CancellationToken {
        self.lost.clone()
    }

    pub(super) fn gate(&self) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(&self.gate)
    }
}

struct RenewalRequest {
    doc_id: String,
    request_id: String,
    node_did: String,
    execution_origin: Option<String>,
}

#[expect(clippy::too_many_arguments, reason = "internal renewal task runner")]
async fn run_renewal_loop(
    node: Arc<EmbeddedNode>,
    actor: identity::Did,
    signer: Option<gents_store::identity::ManagedAgentSigner>,
    request: RenewalRequest,
    generation: String,
    duration_ms: u64,
    initial_deadline_ms: i64,
    observed_lost: tokio_util::sync::CancellationToken,
    task_gate: Arc<tokio::sync::Mutex<()>>,
) {
    let request_doc_id = &request.doc_id;
    let process_id = std::process::id();
    let error_backoff = Duration::from_millis((duration_ms / 4).max(1));
    let mut next_due_ms = i64::try_from(duration_ms)
        .ok()
        .and_then(|dur| super::execution_policy::renewal_due_ms(dur, initial_deadline_ms));
    let mut min_backoff_ms = 0u64;
    loop {
        let poll_delay_ms = sleep_until_renewal_due(
            next_due_ms,
            duration_ms,
            error_backoff,
            min_backoff_ms,
            request_doc_id,
            &generation,
        )
        .await;
        min_backoff_ms = 0;
        tracing::debug!(
            process_id, %request_doc_id, %generation,
            request_id = %request.request_id,
            node_did = %request.node_did,
            execution_origin = request.execution_origin.as_deref(),
            due_at_ms = next_due_ms,
            poll_delay_ms,
            lease_duration_ms = duration_ms,
            "execution lease renewal poll started"
        );
        let started = Instant::now();
        let mut gate_wait = Duration::ZERO;
        let result = renew_once_observed(
            &node,
            Some(actor.clone()),
            signer.clone(),
            request_doc_id,
            &generation,
            RenewalTimeOverride::default(),
            Some((&task_gate, &mut gate_wait)),
        )
        .await;
        let elapsed = started.elapsed();
        tracing::debug!(
            process_id, %request_doc_id, %generation,
            outcome = ?result.as_ref().ok().map(|observed| observed.outcome),
            deadline_at_ms = result.as_ref().ok().and_then(|observed| observed.deadline_ms),
            gate_wait_ms = gate_wait.as_millis() as u64,
            elapsed_ms = elapsed.as_millis() as u64,
            "execution lease renewal poll finished"
        );
        if elapsed >= error_backoff {
            tracing::warn!(
                %request_doc_id, %generation,
                elapsed_ms = elapsed.as_millis() as u64,
                lease_duration_ms = duration_ms,
                "execution lease renewal attempt was slow"
            );
        }
        match result {
            Ok(ObservedRenewal {
                outcome: RenewalAttemptOutcome::Lost,
                ..
            }) => {
                observed_lost.cancel();
                break;
            }
            Ok(ObservedRenewal {
                outcome: RenewalAttemptOutcome::Committed,
                deadline_ms: Some(new_deadline),
                duration_ms: Some(dur),
            }) => {
                next_due_ms = super::execution_policy::renewal_due_ms(dur, new_deadline);
            }
            Ok(ObservedRenewal {
                outcome: RenewalAttemptOutcome::Skipped,
                deadline_ms: Some(obs_deadline),
                duration_ms: Some(dur),
            }) => {
                next_due_ms = super::execution_policy::renewal_due_ms(dur, obs_deadline);
                if next_due_ms.is_some_and(|due| due <= Utc::now().timestamp_millis()) {
                    min_backoff_ms = 10;
                }
            }
            Ok(other) => {
                tracing::warn!(
                    ?other, %request_doc_id, %generation,
                    "execution lease renewal returned unexpected outcome metadata"
                );
                next_due_ms = None;
            }
            Err(error) => {
                tracing::warn!(%error, %request_doc_id, %generation, "execution lease renewal failed");
                next_due_ms = None;
            }
        }
    }
}

async fn sleep_until_renewal_due(
    due_ms: Option<i64>,
    duration_ms: u64,
    error_backoff: Duration,
    min_backoff_ms: u64,
    request_doc_id: &str,
    generation: &str,
) -> Option<u64> {
    let Some(due_ms) = due_ms else {
        tokio::time::sleep(error_backoff).await;
        return None;
    };
    let wait_ms = ((due_ms - Utc::now().timestamp_millis()).max(0) as u64).max(min_backoff_ms);
    if wait_ms > 0 {
        let target = tokio::time::Instant::now() + Duration::from_millis(wait_ms);
        tokio::time::sleep_until(target).await;
    }
    let delay_ms = (Utc::now().timestamp_millis() - due_ms).max(0) as u64;
    if delay_ms >= (duration_ms / 2).max(1) {
        tracing::warn!(
            %request_doc_id, %generation,
            poll_delay_ms = delay_ms,
            lease_duration_ms = duration_ms,
            "execution lease renewal wake was delayed"
        );
    }
    Some(delay_ms)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenewalAttemptOutcome {
    Committed,
    Skipped,
    Lost,
}

#[derive(Debug, Clone, Copy)]
struct ObservedRenewal {
    outcome: RenewalAttemptOutcome,
    deadline_ms: Option<i64>,
    duration_ms: Option<i64>,
}

#[derive(Clone, Copy, Default)]
struct RenewalTimeOverride {
    expected_deadline: Option<DateTime<Utc>>,
    now: Option<DateTime<Utc>>,
}

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn renew_once_at_with_access(
    access: &gents_store::config_client::ConfigAccess,
    request_doc_id: &str,
    generation: &str,
    expected_deadline: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<RenewalAttemptOutcome> {
    let node = access
        .local_node()
        .context("fixture requires local access")?;
    let actor = identity::Did::new(access.actor_did().context("missing fixture actor")?)?;
    renew_once_with_time(
        node,
        Some(actor),
        access.managed_agent_signer(),
        request_doc_id,
        generation,
        RenewalTimeOverride {
            expected_deadline: Some(expected_deadline),
            now: Some(now),
        },
    )
    .await
}

#[cfg(test)]
tokio::task_local! {
    static RENEWAL_RECHECK_TIME: DateTime<Utc>;
}

#[cfg(test)]
pub(crate) async fn renew_with_recheck_at(
    access: &gents_store::config_client::ConfigAccess,
    request_doc_id: &str,
    generation: &str,
    expected_deadline: DateTime<Utc>,
    admission: DateTime<Utc>,
    recheck: DateTime<Utc>,
) -> Result<RenewalAttemptOutcome> {
    RENEWAL_RECHECK_TIME
        .scope(
            recheck,
            renew_once_at_with_access(
                access,
                request_doc_id,
                generation,
                expected_deadline,
                admission,
            ),
        )
        .await
}

fn renewal_recheck_time(fixture_now: Option<DateTime<Utc>>) -> DateTime<Utc> {
    #[cfg(test)]
    if let Ok(now) = RENEWAL_RECHECK_TIME.try_with(|now| *now) {
        return now;
    }
    fixture_now.unwrap_or_else(Utc::now)
}

/// One due poll. Every admission and background dispatch start writes the
/// request document, and DefraDB aborts a renewal when any write of that
/// document commits first, so a burst of sibling admissions can exhaust a
/// poll's attempts. After the poll that renewed it a lease period has one
/// due poll with margin (the next lands at the deadline), so an exhausted
/// poll is re-driven at once rather than at the next poll. Each re-drive
/// rereads the request and ends as `Lost` once the lease is no longer live,
/// so it never outlasts the lease (`tla/BackgroundAdmissionContention`,
/// `RedriveLostPoll`).
#[cfg(any(test, feature = "test-fixtures"))]
async fn renew_once_with_time(
    node: &std::sync::Arc<EmbeddedNode>,
    actor: Option<identity::Did>,
    signer: Option<gents_store::identity::ManagedAgentSigner>,
    request_doc_id: &str,
    generation: &str,
    time_override: RenewalTimeOverride,
) -> Result<RenewalAttemptOutcome> {
    renew_once_observed(
        node,
        actor,
        signer,
        request_doc_id,
        generation,
        time_override,
        None,
    )
    .await
    .map(|observed| observed.outcome)
}

async fn renew_once_observed(
    node: &std::sync::Arc<EmbeddedNode>,
    actor: Option<identity::Did>,
    signer: Option<gents_store::identity::ManagedAgentSigner>,
    request_doc_id: &str,
    generation: &str,
    time_override: RenewalTimeOverride,
    mut gate: Option<(&tokio::sync::Mutex<()>, &mut Duration)>,
) -> Result<ObservedRenewal> {
    loop {
        let attempt = {
            let _guard = match gate.as_mut() {
                Some((gate, gate_wait)) => {
                    let started = Instant::now();
                    let guard = gate.lock().await;
                    **gate_wait += started.elapsed();
                    Some(guard)
                }
                None => None,
            };
            gents_store::config_client::ConfigAccess::renew_execution_lease_with_signer(
                node,
                actor.clone(),
                signer.clone(),
                move |txn| {
                    Box::pin(renew_in_transaction_observed(
                        txn,
                        request_doc_id,
                        generation,
                        time_override.expected_deadline,
                        time_override.now,
                    ))
                },
            )
            .await
        };
        match attempt {
            Err(RenewalError::Expired) => {
                return Ok(ObservedRenewal {
                    outcome: RenewalAttemptOutcome::Lost,
                    deadline_ms: None,
                    duration_ms: None,
                })
            }
            Err(error)
                if gents_store::config_client::is_classified_transaction_conflict(&error) =>
            {
                tracing::warn!(
                    %error, %request_doc_id, %generation,
                    "execution lease renewal poll lost every attempt to concurrent request writes; re-driving"
                );
            }
            Err(RenewalError::Access(error)) => return Err(error.into()),
            Err(RenewalError::Other(error)) => return Err(error),
            Ok(observed) => return Ok(observed),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RenewalError {
    #[error("execution lease expired before renewal commit admission")]
    Expired,
    #[error(fmt = gents_protocol::error_chain::held)]
    Access(#[from] gents_store::config_client::ConfigClientError),
    #[error(fmt = gents_protocol::error_chain::held)]
    Other(#[from] anyhow::Error),
}

impl gents_store::config_client::TransactionFailure for RenewalError {
    fn config_client_error(&self) -> Option<&gents_store::config_client::ConfigClientError> {
        match self {
            Self::Access(error) => Some(error),
            Self::Other(error) => {
                gents_store::config_client::TransactionFailure::config_client_error(error)
            }
            Self::Expired => None,
        }
    }

    fn rerun_requested(&self) -> Option<&gents_store::config_client::RerunNote> {
        match self {
            Self::Access(error) => {
                gents_store::config_client::TransactionFailure::rerun_requested(error)
            }
            Self::Other(error) => {
                gents_store::config_client::TransactionFailure::rerun_requested(error)
            }
            Self::Expired => None,
        }
    }
}

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn renew_in_transaction(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    request_doc_id: &str,
    generation: &str,
    expected_deadline: Option<DateTime<Utc>>,
    fixture_now: Option<DateTime<Utc>>,
) -> std::result::Result<RenewalAttemptOutcome, RenewalError> {
    renew_in_transaction_observed(
        txn,
        request_doc_id,
        generation,
        expected_deadline,
        fixture_now,
    )
    .await
    .map(|observed| observed.outcome)
}

async fn renew_in_transaction_observed(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    request_doc_id: &str,
    generation: &str,
    expected_deadline: Option<DateTime<Utc>>,
    fixture_now: Option<DateTime<Utc>>,
) -> std::result::Result<ObservedRenewal, RenewalError> {
    use gents_protocol::document_query::{
        fields::agent_request as fields, Filter, Input, Query, Selection, Update,
    };
    let lost = ObservedRenewal {
        outcome: RenewalAttemptOutcome::Lost,
        deadline_ms: None,
        duration_ms: None,
    };
    let started = std::time::Instant::now();
    let rendered = Query::select(
        Selection::new()
            .field(fields::REQUEST_ID)
            .field(fields::LIFECYCLE_STATE)
            .field(fields::EXECUTION_GENERATION)
            .field(fields::EXECUTION_LEASE_EXPIRES_AT)
            .field(fields::EXECUTION_LEASE_SECS),
    )
    .filter(Filter::eq(fields::DOC_ID, request_doc_id))
    .limit(1)
    .render();
    let result = txn.run_local_response(&rendered).await?;
    let snapshot_read_ms = started.elapsed().as_millis() as u64;
    let Some(row) = gents_store::graphql::first_row::<AgentRequestRow>(&result, "AgentRequest")
        .map_err(anyhow::Error::from)?
    else {
        return Ok(lost);
    };
    let state = row.lifecycle_state.context("missing execution lifecycle")?;
    if !renewable_lifecycle(state) || row.execution_generation.as_deref() != Some(generation) {
        return Ok(lost);
    }
    let owner = row
        .execution_generation
        .as_deref()
        .context("missing execution generation")?;
    let expiry = row
        .execution_lease_expires_at
        .as_deref()
        .context("missing execution deadline")?;
    let deadline = DateTime::parse_from_rfc3339(expiry)
        .map_err(anyhow::Error::from)?
        .timestamp_millis();
    let duration = row
        .execution_lease_secs
        .context("missing execution duration")?
        .checked_mul(1000)
        .context("execution duration overflow")?;
    if duration <= 0 {
        return Err(anyhow::anyhow!("execution duration must be positive").into());
    }
    let now = fixture_now.unwrap_or_else(Utc::now).timestamp_millis();
    let observed = LeaseObservation {
        request: state,
        generation: owner,
        deadline_ms: deadline,
    };
    if !renewable_lifecycle(state) || !is_live(observed, generation, now) {
        tracing::warn!(
            %request_doc_id, %generation, snapshot_read_ms,
            expired_by_ms = now.saturating_sub(deadline),
            lease_duration_ms = duration,
            "execution lease renewal observed an expired lease"
        );
        return Ok(lost);
    }
    let expected = expected_deadline
        .as_ref()
        .map_or(deadline, DateTime::timestamp_millis);
    if expected != deadline {
        return Ok(lost);
    }
    let Some(next_ms) = authorize_renewal(observed, generation, expected, duration, now) else {
        return Ok(ObservedRenewal {
            outcome: RenewalAttemptOutcome::Skipped,
            deadline_ms: Some(deadline),
            duration_ms: Some(duration),
        });
    };
    let next = DateTime::<Utc>::from_timestamp_millis(next_ms).context("renewal date overflow")?;
    let next = next.to_rfc3339();
    let rendered = Update::doc(
        request_doc_id,
        Input::new().set(fields::EXECUTION_LEASE_EXPIRES_AT, next.as_str()),
    )
    .filter(
        Filter::eq(fields::DOC_ID, request_doc_id)
            .and(Filter::eq(fields::LIFECYCLE_STATE, state.as_str()))
            .and(Filter::eq(fields::EXECUTION_GENERATION, owner))
            .and(Filter::eq(fields::EXECUTION_LEASE_EXPIRES_AT, expiry)),
    )
    .render();
    let result = txn.run_local_response(&rendered).await?;
    if !result
        .data
        .as_ref()
        .and_then(|data| data.get("update_AgentRequest"))
        .is_some_and(response_has_documents)
    {
        return Err(anyhow::anyhow!("lease renewal lost deadline CAS").into());
    }
    let recheck = renewal_recheck_time(fixture_now).timestamp_millis();
    if !is_live(observed, generation, recheck) {
        tracing::warn!(
            %request_doc_id, %generation, snapshot_read_ms,
            expired_by_ms = recheck.saturating_sub(deadline),
            elapsed_ms = started.elapsed().as_millis() as u64,
            "execution lease expired during renewal commit admission"
        );
        return Err(RenewalError::Expired);
    }
    Ok(ObservedRenewal {
        outcome: RenewalAttemptOutcome::Committed,
        deadline_ms: Some(next_ms),
        duration_ms: Some(duration),
    })
}
