use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use defra_node::Node as EmbeddedNode;
use gents_protocol::row::AgentRequestRow;

use super::execution_policy::{
    authorize_progress_renewal, authorize_renewal, is_live, renewable_lifecycle,
    renewal_attempt_disposition, renewal_retry_delay_ms, LeaseObservation, RenewalAttemptResult,
    RenewalLoopAction,
};
use gents_store::graphql::response_has_documents;

/// Which authorization a wake asks for: the timer's bounded renewal, or a
/// committed-progress renewal that may extend before the timer comes due.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RenewalTrigger {
    Timer,
    Progress,
}

/// The owner's renewal decision for one wake: the model's `progress` step for a
/// heartbeat and its `renew` step for the timer.
pub(super) fn renewal_step(
    trigger: RenewalTrigger,
    observed: LeaseObservation,
    expected_generation: &str,
    expected_deadline_ms: i64,
    duration_ms: i64,
    now_ms: i64,
) -> Option<i64> {
    match trigger {
        RenewalTrigger::Timer => authorize_renewal(
            observed,
            expected_generation,
            expected_deadline_ms,
            duration_ms,
            now_ms,
        ),
        RenewalTrigger::Progress => authorize_progress_renewal(
            observed,
            expected_generation,
            expected_deadline_ms,
            duration_ms,
            now_ms,
        ),
    }
}

/// Committed-progress evidence for one lease. A pulse wakes the renewal loop;
/// the model still decides whether the observed lease may extend. Pulses are
/// spaced at least half a renewal interval apart so a busy turn cannot drive a
/// write per finished call.
pub struct LeaseHeartbeat {
    state: Arc<HeartbeatState>,
}

impl Clone for LeaseHeartbeat {
    fn clone(&self) -> Self {
        Self {
            state: Arc::clone(&self.state),
        }
    }
}

struct HeartbeatState {
    progress: nuclei::sync::Notify,
    min_interval_ms: i64,
    last_pulse_ms: AtomicI64,
}

impl LeaseHeartbeat {
    pub(super) fn for_duration_ms(duration_ms: u64) -> Self {
        let interval = i64::try_from(duration_ms)
            .ok()
            .and_then(super::execution_policy::renewal_interval_ms)
            .unwrap_or(1);
        Self {
            state: Arc::new(HeartbeatState {
                progress: nuclei::sync::Notify::new(),
                min_interval_ms: (interval / 2).max(1),
                last_pulse_ms: AtomicI64::new(0),
            }),
        }
    }

    /// Records progress evidence at the wall clock, keeping at most one pulse
    /// per half renewal interval.
    pub fn record_progress(&self) {
        self.pulse_at(Utc::now().timestamp_millis());
    }

    /// The same, observed at `now_ms`.
    pub(crate) fn pulse_at(&self, now_ms: i64) -> bool {
        let previous = self.state.last_pulse_ms.load(Ordering::Acquire);
        if previous != 0 && now_ms - previous < self.state.min_interval_ms {
            return false;
        }
        if self
            .state
            .last_pulse_ms
            .compare_exchange(previous, now_ms, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false;
        }
        self.state.progress.notify_one();
        true
    }

    pub(super) fn notified(&self) -> nuclei::sync::Notified<'_> {
        self.state.progress.notified()
    }
}

pub(super) struct RenewalTask {
    task: Option<nuclei::Task<()>>,
    lost: nuclei::sync::CancellationToken,
    /// Leaf gate shared with `RequestLifecycle` terminalization so a
    /// background renewal never opens or commits on `AgentRequest` while
    /// `terminalize_execution` is in flight (`tla/TerminalizeRenewalContention`).
    gate: Arc<nuclei::sync::Mutex<()>>,
    heartbeat: LeaseHeartbeat,
}

impl Drop for RenewalTask {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl RenewalTask {
    pub(super) fn start(
        node: Arc<EmbeddedNode>,
        actor: identity::Did,
        signer: Option<gents_store::identity::ManagedAgentSigner>,
        request: &gents_protocol::row::AgentRequest,
        generation: String,
        duration_ms: u64,
        initial_deadline_ms: i64,
    ) -> Self {
        let request_doc_id = request.doc_id.clone();
        tracing::debug!(
            process_id = std::process::id(), %request_doc_id, %generation,
            request_id = %request.request_id, node_did = %request.node_did,
            execution_origin = request.execution_origin.as_deref(),
            lease_duration_ms = duration_ms, deadline_at_ms = initial_deadline_ms,
            "execution lease renewal started"
        );
        let lost = nuclei::sync::CancellationToken::new();
        let observed_lost = lost.clone();
        let gate = Arc::new(nuclei::sync::Mutex::new(()));
        let task_gate = Arc::clone(&gate);
        let heartbeat = LeaseHeartbeat::for_duration_ms(duration_ms);
        let task_heartbeat = heartbeat.clone();
        let task = nuclei::spawn(async move {
            run_renewal_loop(
                node,
                actor,
                signer,
                request_doc_id,
                generation,
                duration_ms,
                initial_deadline_ms,
                observed_lost,
                task_gate,
                task_heartbeat,
            )
            .await;
        });
        Self {
            task: Some(task),
            lost,
            gate,
            heartbeat,
        }
    }

    /// Cancels the renewer and waits for its future to be dropped, so no
    /// renewal write is in flight when the caller opens its own transaction.
    pub(super) async fn stop(mut self) {
        if let Some(task) = self.task.take() {
            let _ = task.cancel().await;
        }
    }

    pub(super) fn ownership_lost(&self) -> nuclei::sync::CancellationToken {
        self.lost.clone()
    }

    pub(super) fn gate(&self) -> Arc<nuclei::sync::Mutex<()>> {
        Arc::clone(&self.gate)
    }

    pub(super) fn heartbeat(&self) -> LeaseHeartbeat {
        self.heartbeat.clone()
    }
}

fn renewal_jitter_slot(request_doc_id: &str, generation: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = rapidhash::fast::RapidHasher::default();
    request_doc_id.hash(&mut hasher);
    generation.hash(&mut hasher);
    hasher.finish()
}

#[expect(clippy::too_many_arguments, reason = "internal renewal task runner")]
async fn run_renewal_loop(
    node: Arc<EmbeddedNode>,
    actor: identity::Did,
    signer: Option<gents_store::identity::ManagedAgentSigner>,
    request_doc_id: String,
    generation: String,
    duration_ms: u64,
    initial_deadline_ms: i64,
    observed_lost: nuclei::sync::CancellationToken,
    task_gate: Arc<nuclei::sync::Mutex<()>>,
    heartbeat: LeaseHeartbeat,
) {
    let slow_threshold = Duration::from_millis((duration_ms / 4).max(1));
    let jitter_slot = renewal_jitter_slot(&request_doc_id, &generation);
    let mut known_deadline_ms = initial_deadline_ms;
    let mut next_due_ms = i64::try_from(duration_ms)
        .ok()
        .and_then(|dur| super::execution_policy::renewal_due_ms(dur, initial_deadline_ms));
    let mut consecutive_errors: u32 = 0;
    let mut min_backoff_ms = 0u64;
    loop {
        let trigger = wait_for_wake(
            &heartbeat,
            next_due_ms,
            duration_ms,
            known_deadline_ms,
            jitter_slot,
            min_backoff_ms,
            consecutive_errors,
            &request_doc_id,
            &generation,
        )
        .await;
        min_backoff_ms = 0;
        let started = std::time::Instant::now();
        let now_ms = Utc::now().timestamp_millis();
        tracing::debug!(
            %request_doc_id, %generation, ?trigger,
            due_at_ms = next_due_ms, deadline_at_ms = known_deadline_ms,
            poll_delay_ms = next_due_ms.map(|due| now_ms.saturating_sub(due)),
            "execution lease renewal poll started"
        );
        let remaining_ms = known_deadline_ms.saturating_sub(now_ms);
        if remaining_ms <= 0 {
            tracing::warn!(
                %request_doc_id, %generation,
                expired_by_ms = now_ms.saturating_sub(known_deadline_ms),
                lease_duration_ms = duration_ms,
                "execution lease confirmed deadline already passed before renewal attempt; revoking owner"
            );
            observed_lost.cancel();
            break;
        }
        let outcome = {
            let renewal = renew_once_observed(
                &node,
                Some(actor.clone()),
                signer.clone(),
                &request_doc_id,
                &generation,
                RenewalTimeOverride::default(),
                Some(&task_gate),
                trigger,
            );
            let deadline_timer = nuclei::time::sleep_until(
                nuclei::time::Instant::now() + Duration::from_millis(remaining_ms as u64),
            );
            futures::pin_mut!(renewal);
            futures::pin_mut!(deadline_timer);
            match futures::future::select(renewal, deadline_timer).await {
                futures::future::Either::Left((result, _)) => Some(result),
                futures::future::Either::Right((_, _)) => None,
            }
        };
        let Some(result) = outcome else {
            tracing::warn!(
                %request_doc_id, %generation,
                elapsed_ms = started.elapsed().as_millis() as u64,
                lease_duration_ms = duration_ms,
                "execution lease renewal did not finish before confirmed deadline passed; revoking owner"
            );
            observed_lost.cancel();
            break;
        };
        let elapsed = started.elapsed();
        if elapsed >= slow_threshold {
            tracing::warn!(
                %request_doc_id, %generation,
                elapsed_ms = elapsed.as_millis() as u64,
                lease_duration_ms = duration_ms,
                "execution lease renewal attempt was slow"
            );
        }
        let now_ms = Utc::now().timestamp_millis();
        let (attempt_result, effective_deadline_ms) = match &result {
            Ok(
                observed @ (ObservedRenewal::Committed { deadline_ms, .. }
                | ObservedRenewal::Skipped { deadline_ms, .. }),
            ) => (observed.attempt_result(), *deadline_ms),
            Ok(ObservedRenewal::Lost) => (RenewalAttemptResult::Lost, known_deadline_ms),
            Err(_) => (RenewalAttemptResult::TransientError, known_deadline_ms),
        };
        tracing::debug!(
            %request_doc_id, %generation, outcome = ?attempt_result,
            deadline_at_ms = effective_deadline_ms, elapsed_ms = elapsed.as_millis() as u64,
            "execution lease renewal poll finished"
        );
        let before_deadline = now_ms < effective_deadline_ms;
        match renewal_attempt_disposition(attempt_result, before_deadline) {
            RenewalLoopAction::RevokeOwner => {
                if let Err(error) = &result {
                    tracing::warn!(
                        %error, %request_doc_id, %generation,
                        "execution lease renewal failed after confirmed deadline passed"
                    );
                }
                observed_lost.cancel();
                break;
            }
            RenewalLoopAction::WaitUntilDue => {
                consecutive_errors = 0;
                match result {
                    Ok(ObservedRenewal::Committed {
                        deadline_ms: new_deadline,
                        duration_ms: dur,
                    }) => {
                        known_deadline_ms = new_deadline;
                        next_due_ms = super::execution_policy::renewal_due_ms(dur, new_deadline);
                    }
                    Ok(ObservedRenewal::Skipped {
                        deadline_ms: obs_deadline,
                        duration_ms: dur,
                    }) => {
                        known_deadline_ms = obs_deadline;
                        next_due_ms = super::execution_policy::renewal_due_ms(dur, obs_deadline);
                        if next_due_ms.is_some_and(|due| due <= now_ms) {
                            min_backoff_ms = 10;
                        }
                    }
                    Ok(ObservedRenewal::Lost) | Err(_) => unreachable!(
                        "renewalAttemptDisposition never returns WaitUntilDue for Lost or TransientError"
                    ),
                }
            }
            RenewalLoopAction::RetrySoon => {
                consecutive_errors = consecutive_errors.saturating_add(1);
                if let Err(error) = &result {
                    tracing::warn!(
                        %error, %request_doc_id, %generation,
                        consecutive_errors,
                        "execution lease renewal failed transiently; retrying before lease expiry"
                    );
                }
            }
        }
    }
}

#[expect(clippy::too_many_arguments, reason = "internal renewal wake waiter")]
async fn wait_for_wake(
    heartbeat: &LeaseHeartbeat,
    due_ms: Option<i64>,
    duration_ms: u64,
    known_deadline_ms: i64,
    jitter_slot: u64,
    min_backoff_ms: u64,
    consecutive_errors: u32,
    request_doc_id: &str,
    generation: &str,
) -> RenewalTrigger {
    let now_ms = Utc::now().timestamp_millis();
    let wait_ms = if consecutive_errors > 0 {
        let remaining_ms = (known_deadline_ms - now_ms).max(0) as u64;
        renewal_retry_delay_ms(
            duration_ms,
            remaining_ms,
            consecutive_errors.saturating_sub(1),
            jitter_slot,
        )
    } else {
        match due_ms {
            Some(due_ms) => ((due_ms - now_ms).max(0) as u64).max(min_backoff_ms),
            None => {
                let remaining_ms = (known_deadline_ms - now_ms).max(0) as u64;
                renewal_retry_delay_ms(duration_ms, remaining_ms, 0, jitter_slot)
            }
        }
    };
    let mut notified = std::pin::pin!(heartbeat.notified());
    notified.as_mut().enable();
    let timer =
        nuclei::time::sleep_until(nuclei::time::Instant::now() + Duration::from_millis(wait_ms));
    futures::pin_mut!(timer);
    match futures::future::select(notified, timer).await {
        futures::future::Either::Left(_) => RenewalTrigger::Progress,
        futures::future::Either::Right(_) => {
            if consecutive_errors == 0 {
                if let Some(due_ms) = due_ms {
                    let delay_ms = (Utc::now().timestamp_millis() - due_ms).max(0) as u64;
                    if delay_ms >= (duration_ms / 2).max(1) {
                        tracing::warn!(
                            %request_doc_id, %generation,
                            poll_delay_ms = delay_ms,
                            lease_duration_ms = duration_ms,
                            "execution lease renewal wake was delayed"
                        );
                    }
                }
            }
            RenewalTrigger::Timer
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenewalAttemptOutcome {
    Committed,
    Skipped,
    Lost,
}

#[derive(Debug, Clone, Copy)]
enum ObservedRenewal {
    Committed { deadline_ms: i64, duration_ms: i64 },
    Skipped { deadline_ms: i64, duration_ms: i64 },
    Lost,
}

impl ObservedRenewal {
    #[cfg(any(test, feature = "test-fixtures"))]
    fn outcome(self) -> RenewalAttemptOutcome {
        match self {
            Self::Committed { .. } => RenewalAttemptOutcome::Committed,
            Self::Skipped { .. } => RenewalAttemptOutcome::Skipped,
            Self::Lost => RenewalAttemptOutcome::Lost,
        }
    }

    fn attempt_result(self) -> RenewalAttemptResult {
        match self {
            Self::Committed { .. } => RenewalAttemptResult::Committed,
            Self::Skipped { .. } => RenewalAttemptResult::Skipped,
            Self::Lost => RenewalAttemptResult::Lost,
        }
    }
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
        None,
    )
    .await
}

#[cfg(test)]
nuclei::task_local! {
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

/// One due poll. Other writes of the request row can abort every attempt, so an exhausted
/// poll is re-driven at once while the lease is live (`tla/BackgroundAdmissionContention`).
#[cfg(any(test, feature = "test-fixtures"))]
async fn renew_once_with_time(
    node: &std::sync::Arc<EmbeddedNode>,
    actor: Option<identity::Did>,
    signer: Option<gents_store::identity::ManagedAgentSigner>,
    request_doc_id: &str,
    generation: &str,
    time_override: RenewalTimeOverride,
    gate: Option<&nuclei::sync::Mutex<()>>,
) -> Result<RenewalAttemptOutcome> {
    renew_once_observed(
        node,
        actor,
        signer,
        request_doc_id,
        generation,
        time_override,
        gate,
        RenewalTrigger::Timer,
    )
    .await
    .map(ObservedRenewal::outcome)
}

#[expect(clippy::too_many_arguments, reason = "internal renewal attempt runner")]
async fn renew_once_observed(
    node: &std::sync::Arc<EmbeddedNode>,
    actor: Option<identity::Did>,
    signer: Option<gents_store::identity::ManagedAgentSigner>,
    request_doc_id: &str,
    generation: &str,
    time_override: RenewalTimeOverride,
    gate: Option<&nuclei::sync::Mutex<()>>,
    trigger: RenewalTrigger,
) -> Result<ObservedRenewal> {
    loop {
        let attempt = {
            let _guard = match gate {
                Some(gate) => {
                    let started = std::time::Instant::now();
                    let guard = gate.lock().await;
                    tracing::debug!(
                        %request_doc_id, %generation, gate_wait_ms = started.elapsed().as_millis() as u64,
                        "execution lease renewal gate acquired"
                    );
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
                        trigger,
                    ))
                },
            )
            .await
        };
        match attempt {
            Err(RenewalError::Expired) => return Ok(ObservedRenewal::Lost),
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
        RenewalTrigger::Timer,
    )
    .await
    .map(ObservedRenewal::outcome)
}

async fn renew_in_transaction_observed(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    request_doc_id: &str,
    generation: &str,
    expected_deadline: Option<DateTime<Utc>>,
    fixture_now: Option<DateTime<Utc>>,
    trigger: RenewalTrigger,
) -> std::result::Result<ObservedRenewal, RenewalError> {
    use gents_protocol::document_query::{
        fields::agent_request as fields, Filter, Input, Query, Selection, Update,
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
        return Ok(ObservedRenewal::Lost);
    };
    let state = row.lifecycle_state.context("missing execution lifecycle")?;
    if !renewable_lifecycle(state) || row.execution_generation.as_deref() != Some(generation) {
        return Ok(ObservedRenewal::Lost);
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
        return Ok(ObservedRenewal::Lost);
    }
    let expected = expected_deadline
        .as_ref()
        .map_or(deadline, DateTime::timestamp_millis);
    if expected != deadline {
        return Ok(ObservedRenewal::Lost);
    }
    let Some(next_ms) = renewal_step(trigger, observed, generation, expected, duration, now) else {
        return Ok(ObservedRenewal::Skipped {
            deadline_ms: deadline,
            duration_ms: duration,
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
    Ok(ObservedRenewal::Committed {
        deadline_ms: next_ms,
        duration_ms: duration,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::Utc;

    use super::{run_renewal_loop, LeaseHeartbeat};

    /// A busy turn must not drive a write per finished call: the owner admits at
    /// most one renewal per half renewal interval.
    #[test]
    fn progress_pulses_are_capped_at_half_a_renewal_interval() {
        let heartbeat = LeaseHeartbeat::for_duration_ms(60_000);
        assert!(heartbeat.pulse_at(1_000));
        assert!(!heartbeat.pulse_at(1_000 + 1));
        assert!(!heartbeat.pulse_at(1_000 + 14_999));
        assert!(heartbeat.pulse_at(1_000 + 15_000));
        assert!(!heartbeat.pulse_at(1_000 + 15_001));
    }

    #[nuclei::test]
    async fn renewal_loop_revokes_immediately_when_deadline_already_passed() {
        let store = gents_store::test_support::TestStore::start(
            "renewal-deadline-passed",
            gents_store::node_extension::Extensions::default(),
        )
        .await;
        let node = store.node.clone();
        let actor = identity::Did::new(
            node.node_identity_did()
                .expect("test store node has an identity"),
        )
        .unwrap();
        let gate = Arc::new(nuclei::sync::Mutex::new(()));
        // Hold the gate so an unbounded `renewal.await` fallback would stall forever.
        let _held = gate.lock().await;
        let lost = nuclei::sync::CancellationToken::new();
        let heartbeat = LeaseHeartbeat::for_duration_ms(60_000);
        let past_deadline_ms = Utc::now().timestamp_millis() - 1_000;

        let runner = nuclei::spawn(run_renewal_loop(
            node,
            actor,
            None,
            "bae-expired".to_owned(),
            "gen-expired".to_owned(),
            60_000,
            past_deadline_ms,
            lost.clone(),
            Arc::clone(&gate),
            heartbeat,
        ));
        nuclei::time::timeout(gents_store::test_support::STALL_CEILING, lost.cancelled())
            .await
            .expect("expired deadline must revoke ownership without blocking on renewal");
        nuclei::time::timeout(gents_store::test_support::STALL_CEILING, runner)
            .await
            .expect("renewal loop must exit after revoking ownership");
    }

    #[nuclei::test]
    async fn renewal_loop_revokes_when_attempt_stalls_past_deadline() {
        let store = gents_store::test_support::TestStore::start(
            "renewal-stalled-past-deadline",
            gents_store::node_extension::Extensions::default(),
        )
        .await;
        let node = store.node.clone();
        let actor = identity::Did::new(
            node.node_identity_did()
                .expect("test store node has an identity"),
        )
        .unwrap();
        let gate = Arc::new(nuclei::sync::Mutex::new(()));
        // Hold the gate so `renew_once_observed` enters and blocks until the deadline timer fires.
        let _held = gate.lock().await;
        let lost = nuclei::sync::CancellationToken::new();
        let heartbeat = LeaseHeartbeat::for_duration_ms(60_000);
        let near_deadline_ms = Utc::now().timestamp_millis() + 100;

        let runner = nuclei::spawn(run_renewal_loop(
            node,
            actor,
            None,
            "bae-stalled".to_owned(),
            "gen-stalled".to_owned(),
            60_000,
            near_deadline_ms,
            lost.clone(),
            Arc::clone(&gate),
            heartbeat,
        ));
        nuclei::time::timeout(gents_store::test_support::STALL_CEILING, lost.cancelled())
            .await
            .expect("stalled renewal must revoke ownership once the confirmed deadline passes");
        nuclei::time::timeout(gents_store::test_support::STALL_CEILING, runner)
            .await
            .expect("renewal loop must exit after deadline timeout");
    }
}
