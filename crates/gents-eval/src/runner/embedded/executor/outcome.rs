use anyhow::Context;
use serde_json::Value;

use super::scope::{resolve_trial_triggers, TrialScope};
use crate::runner::embedded::observe::{
    classify_request_outcome, InferenceCallEvidence, RequestEvidence, TerminalObservation,
};
use crate::runner::executor::InferenceBinding;
use crate::{OutcomeKind, ProviderReason};
use gents_documents::{
    BackendAuth, InferenceBackend, InferenceExecution, InferenceProfile, InferenceRetryPolicy,
    InferenceSampling, TriggerObservation,
};
use gents_protocol::document_query::{fields, Filter, Query, Selection};
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;

/// What a recorded inference failure says of its provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatedReason {
    pub reason: ProviderReason,
    /// The backend ended the request itself, whatever the subject did.
    pub ended_by_backend: bool,
}

/// External premise: an eval trial reads a request's persisted
/// `failure_reason`, the only record of why inference failed; the durable
/// AgentRequest schema carries no failure kind, so the provider's status and
/// wording are read from that text. Inference admission records exactly
/// `BackendGone` on a call of a backend it no longer serves.
pub fn provider_reason_from_failure(failure_reason: &str) -> Option<StatedReason> {
    if failure_reason == "BackendGone" {
        return Some(StatedReason {
            reason: ProviderReason::Unavailable,
            ended_by_backend: true,
        });
    }
    let worded = |reason| StatedReason {
        reason,
        ended_by_backend: false,
    };
    let reason = failure_reason.to_lowercase();
    if reason.contains("usage limit") {
        return Some(worded(ProviderReason::Unavailable));
    }
    if let Some(status) = http_status(&reason) {
        return Some(worded(match status {
            408 | 429 => ProviderReason::Unavailable,
            400..=499 => ProviderReason::Rejected,
            _ => ProviderReason::Unavailable,
        }));
    }
    if ["context", "policy", "content"]
        .iter()
        .any(|named| reason.contains(named))
    {
        return Some(worded(ProviderReason::Rejected));
    }
    if ["connect", "timeout", "timed out", "rate"]
        .iter()
        .any(|named| reason.contains(named))
    {
        return Some(worded(ProviderReason::Unavailable));
    }
    None
}

fn http_status(reason: &str) -> Option<u16> {
    reason
        .split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
        .filter(|token| token.len() == 3 && token.bytes().all(|byte| byte.is_ascii_digit()))
        .filter_map(|token| token.parse::<u16>().ok())
        .find(|status| (400..600).contains(status))
}

pub(super) fn stage_failure_kind(
    observed: Option<&TerminalObservation>,
    collected: bool,
    stopped: bool,
    evidence: &RequestEvidence,
) -> Option<OutcomeKind> {
    if !collected {
        return Some(OutcomeKind::Infrastructure);
    }
    if stopped {
        return Some(OutcomeKind::Runtime);
    }
    match observed {
        Some(observed) => classify_request_outcome(
            observed.terminal_state,
            observed.interrupted_on_deadline,
            evidence,
        )
        .map(outcome_kind),
        None => Some(OutcomeKind::Infrastructure),
    }
}

pub(super) fn outcome_kind(classification: &str) -> OutcomeKind {
    match classification {
        "deadline" => OutcomeKind::Deadline,
        "tool" => OutcomeKind::Tool,
        "provider" => OutcomeKind::Provider,
        "runtime" => OutcomeKind::Runtime,
        "infrastructure" => OutcomeKind::Infrastructure,
        _ => OutcomeKind::Unknown,
    }
}

pub(super) fn stated_provider_reason(evidence: &RequestEvidence) -> Option<StatedReason> {
    stated_provider_reason_of_calls(&evidence.inference_calls)
}

/// A Trigger's recorded failure of a fire that wrote no request, as Lean
/// `Eval.FireFailure` names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FireFailure {
    Error,
    BudgetExhausted,
    Unacknowledged,
}

impl FireFailure {
    fn parse(status: &str) -> Option<Self> {
        match status {
            "error" => Some(Self::Error),
            gents_documents::BUDGET_EXHAUSTED_STATUS => Some(Self::BudgetExhausted),
            gents_automation::triggers::UNACKNOWLEDGED_STATUS => Some(Self::Unacknowledged),
            _ => None,
        }
    }
}

/// Lean `Eval.fireFailureKind`.
pub(crate) fn fire_failure_kind(failures: &[FireFailure]) -> Option<OutcomeKind> {
    if failures
        .iter()
        .any(|failure| *failure != FireFailure::Unacknowledged)
    {
        Some(OutcomeKind::Runtime)
    } else if failures.is_empty() {
        None
    } else {
        Some(OutcomeKind::Infrastructure)
    }
}

/// The stage's own request inference identifiers and calls, captured BEFORE
/// `extend_with_later_requests` appends follow-up session requests.
#[derive(Clone, Debug, Default)]
pub(super) struct StageInferenceSnapshot {
    pub(super) backend_id: Option<String>,
    pub(super) profile_id: Option<String>,
    pub(super) inference_calls: Vec<InferenceCallEvidence>,
}

impl StageInferenceSnapshot {
    pub(super) fn from_evidence(evidence: &RequestEvidence) -> Self {
        Self {
            backend_id: evidence.backend_id.clone(),
            profile_id: evidence.profile_id.clone(),
            inference_calls: evidence.inference_calls.clone(),
        }
    }
}

fn stated_provider_reason_of_call(call: &InferenceCallEvidence) -> Option<StatedReason> {
    if call.failure_reason.as_deref() == Some("BackendGone") {
        return Some(StatedReason {
            reason: ProviderReason::Unavailable,
            ended_by_backend: true,
        });
    }
    if call.provider_limit.is_some() {
        return Some(StatedReason {
            reason: ProviderReason::Unavailable,
            ended_by_backend: false,
        });
    }
    call.failure_reason
        .as_deref()
        .and_then(provider_reason_from_failure)
}

pub(super) fn stated_provider_reason_of_calls(
    calls: &[InferenceCallEvidence],
) -> Option<StatedReason> {
    let mut stated = calls.iter().filter_map(stated_provider_reason_of_call);
    let first = stated.next()?;
    Some(StatedReason {
        ended_by_backend: first.ended_by_backend || stated.any(|later| later.ended_by_backend),
        ..first
    })
}

/// True when the failed request and every failed inference call targeted
/// `frozen_backend_id` (and `frozen_profile_id` when known) rather than a
/// subject-created backend or profile. Fails closed when neither a failed call
/// nor the request carries the expected harness identifier.
pub(super) fn targets_harness_inference(
    frozen_backend_id: &str,
    frozen_profile_id: Option<&str>,
    snapshot: &StageInferenceSnapshot,
) -> bool {
    if snapshot
        .backend_id
        .as_deref()
        .is_some_and(|id| !id.is_empty() && id != frozen_backend_id)
    {
        return false;
    }
    if let Some(expected_profile) = frozen_profile_id {
        if snapshot
            .profile_id
            .as_deref()
            .is_some_and(|id| !id.is_empty() && id != expected_profile)
        {
            return false;
        }
    }
    let mut saw_failed_call = false;
    for call in &snapshot.inference_calls {
        let failed = matches!(call.call_state.as_deref(), Some("failed" | "error"))
            || call
                .failure_reason
                .as_deref()
                .is_some_and(|reason| !reason.is_empty());
        if failed {
            saw_failed_call = true;
            if call.backend_id.as_deref() != Some(frozen_backend_id) {
                return false;
            }
            if let Some(expected_profile) = frozen_profile_id {
                if call.profile_id.as_deref() != Some(expected_profile) {
                    return false;
                }
            }
        }
    }
    if saw_failed_call {
        return true;
    }
    snapshot.backend_id.as_deref() == Some(frozen_backend_id)
        && frozen_profile_id.is_none_or(|expected| {
            snapshot
                .profile_id
                .as_deref()
                .is_none_or(|id| id == expected)
        })
}

fn backend_auth_matches(frozen: &BackendAuth, live: &BackendAuth) -> bool {
    if frozen == live {
        return true;
    }
    // `prepare_backend_metadata_in_txn` moves inline authoring credentials into
    // a Credential reference on persistence.
    matches!(
        (frozen, live),
        (
            BackendAuth::ApiKey { .. }
                | BackendAuth::AwsCredentials { .. }
                | BackendAuth::GoogleCredentials { .. },
            BackendAuth::Credential { .. }
        )
    )
}

fn harness_backend_matches(frozen: &InferenceBackend, live: &InferenceBackend) -> bool {
    frozen.backend_id == live.backend_id
        && frozen.provider_kind == live.provider_kind
        && frozen.openai_wire_api == live.openai_wire_api
        && frozen.endpoint == live.endpoint
        && backend_auth_matches(&frozen.auth, &live.auth)
        && frozen.claude_platform == live.claude_platform
        && frozen.client_version == live.client_version
        && frozen.connect_timeout_secs == live.connect_timeout_secs
        && frozen.discovery_timeout_secs == live.discovery_timeout_secs
        && frozen.request_timeout_secs == live.request_timeout_secs
        && frozen.max_concurrent == live.max_concurrent
        && frozen.max_queue_depth == live.max_queue_depth
        && frozen.enabled == live.enabled
}

fn harness_profile_matches(frozen: &InferenceProfile, live: &InferenceProfile) -> bool {
    frozen.profile_id == live.profile_id
        && frozen.backend_id == live.backend_id
        && frozen.model_name == live.model_name
        && frozen.reasoning_effort == live.reasoning_effort
        && frozen.service_tier == live.service_tier
        && frozen.replay_plaintext_reasoning == live.replay_plaintext_reasoning
        && frozen.context_window == live.context_window
        && frozen.max_output_tokens == live.max_output_tokens
        && frozen.sampling_id == live.sampling_id
        && frozen.execution_id == live.execution_id
}

fn harness_sampling_matches(frozen: &InferenceSampling, live: &InferenceSampling) -> bool {
    frozen.sampling_id == live.sampling_id
        && frozen.temperature == live.temperature
        && frozen.top_p == live.top_p
        && frozen.top_k == live.top_k
        && frozen.seed == live.seed
        && frozen.min_p == live.min_p
        && frozen.frequency_penalty == live.frequency_penalty
        && frozen.presence_penalty == live.presence_penalty
        && frozen.repetition_penalty == live.repetition_penalty
}

fn harness_execution_matches(frozen: &InferenceExecution, live: &InferenceExecution) -> bool {
    frozen.execution_id == live.execution_id
        && frozen.max_turns == live.max_turns
        && frozen.max_total_tokens == live.max_total_tokens
        && frozen.max_invalid_tool_calls == live.max_invalid_tool_calls
        && frozen.repeated_tool_failure_limit == live.repeated_tool_failure_limit
        && frozen.max_request_retries == live.max_request_retries
        && frozen.stream_batch_ms == live.stream_batch_ms
        && frozen.stream_liveness_timeout_secs == live.stream_liveness_timeout_secs
        && frozen.provider_idle_timeout_secs == live.provider_idle_timeout_secs
        && frozen.title_timeout_secs == live.title_timeout_secs
        && frozen.deadline_duration_secs == live.deadline_duration_secs
        && frozen.retry_policy_id == live.retry_policy_id
}

fn harness_retry_policy_matches(
    frozen: &InferenceRetryPolicy,
    live: &InferenceRetryPolicy,
) -> bool {
    frozen.retry_policy_id == live.retry_policy_id
        && frozen.max_transport_retries == live.max_transport_retries
        && frozen.backoff_ms == live.backoff_ms
        && frozen.max_resample_retries == live.max_resample_retries
        && frozen.allow_repair == live.allow_repair
        && frozen.interactive_max_retries == live.interactive_max_retries
        && frozen.max_rate_limit_wait_ms == live.max_rate_limit_wait_ms
}

fn strip_store_meta(value: &Value) -> Value {
    let mut cleaned = gents_documents::strip_tenant_metadata(value);
    if let Some(object) = cleaned.as_object_mut() {
        for field in ["_docID", "_deleted", "updated_at"] {
            object.remove(field);
        }
    }
    cleaned
}

fn with_node_did(value: &Value, node_did: &str) -> Value {
    let mut owned = value.clone();
    if let Some(object) = owned.as_object_mut() {
        object.insert("node_did".to_owned(), Value::String(node_did.to_owned()));
    }
    owned
}

struct ExpectedHarnessInference {
    backend: InferenceBackend,
    profile: InferenceProfile,
    sampling: InferenceSampling,
    execution: Option<InferenceExecution>,
    retry_policy: Option<InferenceRetryPolicy>,
}

fn expected_harness_inference(
    binding: &InferenceBinding,
    node_did: &str,
    pooled_wave_concurrency: Option<usize>,
) -> anyhow::Result<ExpectedHarnessInference> {
    let mut backend_value = with_node_did(&binding.backend, node_did);
    if let Some(wave_concurrency) = pooled_wave_concurrency {
        super::pooled_provisioner::scale_shared_backend_concurrency(
            &mut backend_value,
            wave_concurrency,
        )
        .context("scaling expected pooled trial InferenceBackend")?;
    }
    let backend = InferenceBackend::from_value(&backend_value)
        .context("decoding frozen trial InferenceBackend")?;
    let wire = gents_inference::backends::registry::backend_fields(&backend);
    let mut sampling: InferenceSampling = match &binding.sampling {
        Some(value) => serde_json::from_value(with_node_did(value, node_did))
            .context("decoding frozen trial InferenceSampling")?,
        None => InferenceSampling {
            node_did: node_did.to_owned(),
            sampling_id: format!("{node_did}:default-sampling"),
            ..Default::default()
        },
    };
    if gents_inference::resolved::supports_sampling_seed(
        wire.backend_provider_kind,
        wire.openai_wire_api,
    ) {
        sampling.seed = Some(binding.seed);
    }
    let mut profile: InferenceProfile =
        serde_json::from_value(with_node_did(&binding.profile, node_did))
            .context("decoding frozen trial InferenceProfile")?;
    profile.sampling_id = Some(sampling.sampling_id.clone());
    let execution = binding
        .execution
        .as_ref()
        .map(|value| {
            serde_json::from_value::<InferenceExecution>(with_node_did(value, node_did))
                .context("decoding frozen trial InferenceExecution")
        })
        .transpose()?;
    let retry_policy = binding
        .retry_policy
        .as_ref()
        .map(|value| {
            serde_json::from_value::<InferenceRetryPolicy>(with_node_did(value, node_did))
                .context("decoding frozen trial InferenceRetryPolicy")
        })
        .transpose()?;
    Ok(ExpectedHarnessInference {
        backend,
        profile,
        sampling,
        execution,
        retry_policy,
    })
}

fn decode_store_row<T>(row: &Value) -> Option<T>
where
    T: serde::de::DeserializeOwned,
{
    serde_json::from_value(strip_store_meta(row)).ok()
}

fn verify_harness_record<T, D, M>(
    kind: &'static str,
    id: &str,
    live_row: Option<(String, Value)>,
    decode: D,
    matches: M,
) -> bool
where
    D: FnOnce(&Value) -> Option<T>,
    M: FnOnce(&T) -> bool,
{
    let Some((_, row)) = live_row else {
        tracing::debug!(
            kind,
            id,
            "harness inference verification failed: live record missing"
        );
        return false;
    };
    let Some(live) = decode(&row) else {
        tracing::debug!(
            kind,
            id,
            "harness inference verification failed: live record failed to decode"
        );
        return false;
    };
    if !matches(&live) {
        tracing::debug!(
            kind,
            id,
            "harness inference verification failed: live record differs from expected harness config"
        );
        return false;
    }
    true
}

async fn read_harness_record_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    collection: Collection,
    node_did: &str,
    tenant_id: Option<&str>,
    id: &str,
) -> anyhow::Result<Option<(String, Value)>> {
    match tenant_id {
        Some(tenant_id) => {
            gents_documents::read_desired_state_record_scoped_in_txn(
                txn, collection, node_did, tenant_id, id,
            )
            .await
        }
        None => {
            gents_documents::read_desired_state_record_in_txn(txn, collection, node_did, id).await
        }
    }
}

/// Verifies that the failed stage request targeted the trial's frozen harness
/// inference chain (`InferenceBackend`, `InferenceProfile`, `InferenceSampling`,
/// `InferenceExecution`, `InferenceRetryPolicy`) and that none of those
/// documents were edited or deleted by the subject.
///
/// Returns `Ok(true)` when the entire harness chain is intact and targeted,
/// `Ok(false)` when the subject targeted another backend/profile or mutated or
/// deleted any document in the frozen chain, and `Err` when verification
/// itself could not read the store (which fails closed as `Infrastructure`).
pub(super) async fn is_untouched_harness_inference(
    access: &ConfigAccess,
    node_did: &str,
    tenant_id: Option<&str>,
    pooled_wave_concurrency: Option<usize>,
    binding: &InferenceBinding,
    snapshot: &StageInferenceSnapshot,
) -> anyhow::Result<bool> {
    let expected = expected_harness_inference(binding, node_did, pooled_wave_concurrency)?;
    if !targets_harness_inference(
        &expected.backend.backend_id,
        Some(&expected.profile.profile_id),
        snapshot,
    ) {
        tracing::debug!(
            expected_backend_id = %expected.backend.backend_id,
            expected_profile_id = %expected.profile.profile_id,
            snapshot_backend_id = ?snapshot.backend_id,
            snapshot_profile_id = ?snapshot.profile_id,
            "harness inference verification failed: failed request/calls did not target frozen harness backend/profile"
        );
        return Ok(false);
    }
    let node_did = node_did.to_owned();
    let tenant_id = tenant_id.map(str::to_owned);
    let backend_id = expected.backend.backend_id.clone();
    let profile_id = expected.profile.profile_id.clone();
    let sampling_id = expected.sampling.sampling_id.clone();
    let execution_id = expected.execution.as_ref().map(|e| e.execution_id.clone());
    let retry_policy_id = expected
        .retry_policy
        .as_ref()
        .map(|r| r.retry_policy_id.clone());
    let (live_backend, live_profile, live_sampling, live_execution, live_retry) = access
        .transact_readonly("eval.trial.verify_harness_inference", |txn| {
            let node_did = &node_did;
            let tenant_id = tenant_id.as_deref();
            let backend_id = &backend_id;
            let profile_id = &profile_id;
            let sampling_id = &sampling_id;
            let execution_id = &execution_id;
            let retry_policy_id = &retry_policy_id;
            Box::pin(async move {
                let backend = read_harness_record_in_txn(
                    txn,
                    Collection::InferenceBackend,
                    node_did,
                    tenant_id,
                    backend_id,
                )
                .await?;
                let profile = read_harness_record_in_txn(
                    txn,
                    Collection::InferenceProfile,
                    node_did,
                    tenant_id,
                    profile_id,
                )
                .await?;
                let sampling = read_harness_record_in_txn(
                    txn,
                    Collection::InferenceSampling,
                    node_did,
                    tenant_id,
                    sampling_id,
                )
                .await?;
                let execution = match execution_id.as_deref() {
                    Some(id) => {
                        read_harness_record_in_txn(
                            txn,
                            Collection::InferenceExecution,
                            node_did,
                            tenant_id,
                            id,
                        )
                        .await?
                    }
                    None => None,
                };
                let retry = match retry_policy_id.as_deref() {
                    Some(id) => {
                        read_harness_record_in_txn(
                            txn,
                            Collection::InferenceRetryPolicy,
                            node_did,
                            tenant_id,
                            id,
                        )
                        .await?
                    }
                    None => None,
                };
                Ok::<_, anyhow::Error>((backend, profile, sampling, execution, retry))
            })
        })
        .await?;

    Ok(verify_harness_record(
        "InferenceBackend",
        &expected.backend.backend_id,
        live_backend,
        |row| InferenceBackend::from_value(row).ok(),
        |live| harness_backend_matches(&expected.backend, live),
    ) && verify_harness_record(
        "InferenceProfile",
        &expected.profile.profile_id,
        live_profile,
        decode_store_row,
        |live| harness_profile_matches(&expected.profile, live),
    ) && verify_harness_record(
        "InferenceSampling",
        &expected.sampling.sampling_id,
        live_sampling,
        decode_store_row,
        |live| harness_sampling_matches(&expected.sampling, live),
    ) && expected.execution.as_ref().is_none_or(|expected_exec| {
        verify_harness_record(
            "InferenceExecution",
            &expected_exec.execution_id,
            live_execution,
            decode_store_row,
            |live| harness_execution_matches(expected_exec, live),
        )
    }) && expected.retry_policy.as_ref().is_none_or(|expected_retry| {
        verify_harness_record(
            "InferenceRetryPolicy",
            &expected_retry.retry_policy_id,
            live_retry,
            decode_store_row,
            |live| harness_retry_policy_matches(expected_retry, live),
        )
    }))
}

/// Lean `Eval.stageOutcome`; `fires` is `None` when the trigger record could
/// not be read.
pub(super) fn stage_outcome(
    harness_backend: bool,
    ended_by_backend: bool,
    request: Option<OutcomeKind>,
    stated: Option<ProviderReason>,
    fires: Option<&[FireFailure]>,
) -> Option<(OutcomeKind, Option<ProviderReason>)> {
    match request {
        Some(kind)
            if !harness_backend
                && (kind == OutcomeKind::Provider
                    || (ended_by_backend && kind == OutcomeKind::Unknown)) =>
        {
            Some((OutcomeKind::Runtime, None))
        }
        Some(kind)
            if ended_by_backend && matches!(kind, OutcomeKind::Provider | OutcomeKind::Unknown) =>
        {
            Some((OutcomeKind::Provider, Some(ProviderReason::Unavailable)))
        }
        Some(kind) => Some((kind, stated.filter(|_| kind == OutcomeKind::Provider))),
        None => fires
            .map_or(Some(OutcomeKind::Infrastructure), fire_failure_kind)
            .map(|kind| (kind, None)),
    }
}

/// The fires recorded as failed since a stage began, with each Trigger's
/// recorded error for the verdict to carry.
#[derive(Debug, Default)]
pub(super) struct FailedFires {
    pub(super) failures: Vec<FireFailure>,
    pub(super) detail: Option<String>,
}

pub(super) async fn failed_fires(
    access: &ConfigAccess,
    scope: &TrialScope,
    since: &str,
    source_doc_id: Option<&str>,
) -> anyhow::Result<FailedFires> {
    use fields::trigger;
    let extra = source_doc_id.map(|doc_id| Filter::eq(trigger::LAST_FIRED_SOURCE_DOC_ID, doc_id));
    failed_fires_where(access, scope, since, extra).await
}

/// The failed fires of one Trigger since a stage began.
pub(super) async fn failed_fires_of_trigger(
    access: &ConfigAccess,
    scope: &TrialScope,
    since: &str,
    trigger_id: &str,
) -> anyhow::Result<FailedFires> {
    use fields::trigger;
    failed_fires_where(
        access,
        scope,
        since,
        Some(Filter::eq(trigger::TRIGGER_ID, trigger_id)),
    )
    .await
}

async fn failed_fires_where(
    access: &ConfigAccess,
    scope: &TrialScope,
    since: &str,
    extra: Option<Filter<fields::trigger::Doc>>,
) -> anyhow::Result<FailedFires> {
    use fields::trigger;
    let statuses = [
        "error",
        gents_automation::triggers::UNACKNOWLEDGED_STATUS,
        gents_documents::BUDGET_EXHAUSTED_STATUS,
    ];
    let mut filter = Filter::eq(trigger::NODE_DID, &scope.node_did)
        .and(Filter::any_of(trigger::LAST_STATUS, statuses))
        .and(Filter::ge(trigger::LAST_ATTEMPT_AT, since));
    if let Some(extra) = extra {
        filter = filter.and(extra);
    }
    let query = Query::select(
        Selection::new()
            .field(trigger::TRIGGER_ID)
            .field(trigger::LAST_ATTEMPT_AT)
            .field(trigger::LAST_FIRED_SOURCE_DOC_ID)
            .field(trigger::LAST_STATUS)
            .field(trigger::LAST_ERROR),
    )
    .filter(filter)
    .render();
    let response = access.read(&query).await?;
    let failing = errored_triggers(response.get("data"))
        .context("the trigger status read had no Trigger list or a row that did not parse")?;
    let failing = if failing.is_empty()
        || failing
            .iter()
            .all(|trigger| scope.trigger_ids.contains(&trigger.trigger_id))
    {
        failing
    } else {
        let owned = resolve_trial_triggers(access, scope).await?;
        failing
            .into_iter()
            .filter(|trigger| owned.contains(&trigger.trigger_id))
            .collect()
    };
    let failures = failing
        .iter()
        .map(|trigger| {
            trigger
                .last_status
                .as_deref()
                .and_then(FireFailure::parse)
                .with_context(|| format!("trigger {} has no failed status", trigger.trigger_id))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let detail = (!failing.is_empty()).then(|| {
        failing
            .iter()
            .map(|trigger| {
                format!(
                    "trigger {} {}: {}",
                    trigger.trigger_id,
                    trigger.last_status.as_deref().unwrap_or_default(),
                    trigger.last_error.as_deref().unwrap_or("no error recorded")
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    });
    Ok(FailedFires { failures, detail })
}

fn errored_triggers(data: Option<&Value>) -> Option<Vec<TriggerObservation>> {
    serde_json::from_value(data?.get("Trigger")?.clone()).ok()
}

#[cfg(test)]
mod tests;
