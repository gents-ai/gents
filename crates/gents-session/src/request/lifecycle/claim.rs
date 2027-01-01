use super::pending_settlement::PendingDisposition;
use super::*;
use anyhow::Context;

fn executed_inference_input_fields(
    executed: Option<&gents_protocol::row::ExecutedInferenceSettings>,
) -> Result<String> {
    let Some(executed) = executed else {
        return Ok(String::new());
    };
    let nullable = gents_protocol::graphql::nullable_string_field;
    let generation = gents_protocol::graphql::graphql_input_literal(&serde_json::to_value(
        executed.runtime_generation,
    )?)?;
    Ok([
        nullable("executed_model_name", Some(executed.model_name.as_str())),
        nullable(
            "executed_reasoning_effort",
            executed.reasoning_effort.as_deref(),
        ),
        nullable("executed_service_tier", executed.service_tier.as_deref()),
        nullable(
            "executed_inference_profile_id",
            executed.inference_profile_id.as_deref(),
        ),
        format!("executed_runtime_generation: {generation}"),
    ]
    .join(",\n                        ")
        + ",")
}

pub struct DurableClaimReceipt {
    pub request: AgentRequest,
    request_commit_cid: String,
    deadline_at: chrono::DateTime<chrono::Utc>,
    background_completion_input_through_sequence: Option<u32>,
    valid_until_at_claim: Option<chrono::DateTime<chrono::Utc>>,
    pub execution_generation: String,
    pub lease_ms: u64,
    pub execution_lease_expires_at: chrono::DateTime<chrono::Utc>,
    folded_selection: Vec<super::queue::FoldedInput>,
}

pub enum DurableClaimOutcome {
    Claimed(Box<DurableClaimReceipt>),
    NotClaimed(ClaimOutcome),
}

impl DurableClaimOutcome {
    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn was_claimed(&self) -> bool {
        matches!(self, Self::Claimed(_))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct BackgroundCompletionClaimSnapshot {
    through_sequence: Option<u32>,
    notification_keys: Vec<String>,
}

impl BackgroundCompletionClaimSnapshot {
    fn mutation_fields(&self) -> String {
        let through_sequence = self
            .through_sequence
            .map(|sequence| format!("background_completion_input_through_sequence: {sequence},"))
            .unwrap_or_default();
        let keys_json = serde_json::to_string(&self.notification_keys)
            .expect("background completion notification keys serialize");
        format!(
            r#"{through_sequence}
                background_completion_notification_keys_json: "{}","#,
            escape_graphql_string(&keys_json)
        )
    }
}

async fn reject_pending_admission_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    request: &AgentRequest,
    reason: &str,
    terminalized_at: &str,
) -> Result<Option<PendingDisposition>> {
    match super::pending_settlement::settle_pending_in_txn(
        txn,
        &request.doc_id,
        &request.node_did,
        None,
        terminalized_at,
    )
    .await?
    {
        Some(PendingDisposition::Open) => {}
        settled => return Ok(settled),
    }
    let doc = escape_graphql_string(&request.doc_id);
    let node = escape_graphql_string(&request.node_did);
    let reason_gql = escape_graphql_string(reason);
    let time_gql = escape_graphql_string(terminalized_at);
    let transition = RequestLifecycleState::Pending.transition_to(RequestLifecycleState::Failed)?;
    let mutation = format!(
        r#"mutation($terminal_output: JSON) {{
        update_AgentRequest(docID: "{doc}", filter: {{ _docID: {{ _eq: "{doc}" }},
            node_did: {{ _eq: "{node}" }}, lifecycle_state: {{ _eq: "{pending}" }} }},
            input: {{ lifecycle_state: "{failed}", failure_reason: "{reason_gql}",
                terminalized_at: "{time_gql}", terminal_redrive_attempts: 0,
                terminal_output: $terminal_output }}) {{ _docID request_id workspace_id workspace_owner_node_did }}
    }}"#,
        pending = transition.from().as_str(),
        failed = transition.to().as_str()
    );
    let response = txn
        .execute_with_variables(
            &mutation,
            &serde_json::json!({
                "terminal_output": gents_protocol::output::TerminalOutput::NoMessage
            }),
        )
        .await?;
    let updated = response
        .get("data")
        .and_then(|data| data.get("update_AgentRequest"))
        .is_some_and(response_has_documents);
    if updated {
        if let Some(rows) = response["data"]["update_AgentRequest"].as_array() {
            for row in rows {
                crate::request::workspace_binding::release_terminal_writer_binding(txn, row)
                    .await?;
            }
        }
        crate::request::hooks::points::request_terminal(
            txn,
            &request.node_did,
            &request.doc_id,
            &request.request_id,
            transition.to(),
            reason,
            terminalized_at,
        )
        .await?;
        super::materialize::project_refused_request_session_in_txn(txn, request, terminalized_at)
            .await?;
    }
    Ok(updated.then_some(PendingDisposition::Open))
}

/// What `request.claim.gate` decided for a request and what core did about
/// it (Lean `Hooks.claimStep` before core's own claim).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimGate {
    Allowed,
    Queued,
    /// Core superseded the pending request.
    Retired,
    /// Core refused the pending request; `applied` is whether its row was still pending.
    Rejected {
        applied: bool,
    },
}

/// Runs `request.claim.gate` and performs the transition its combined verdict
/// names. A plugin names the outcome; the pending-terminal writes are core's.
pub async fn claim_gate_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    request: &AgentRequest,
    claimed_at: &str,
    client: bool,
) -> Result<ClaimGate> {
    use crate::request::hooks::claim::ClaimVerdict;
    let verdict = crate::request::hooks::points::claim_gate(
        txn,
        &crate::request::hooks::registry::ClaimCandidate {
            request: request.clone(),
            client,
            at: claimed_at.to_owned(),
        },
    )
    .await?;
    match verdict {
        ClaimVerdict::Allow => Ok(ClaimGate::Allowed),
        ClaimVerdict::LeaveQueued => Ok(ClaimGate::Queued),
        ClaimVerdict::Retire { reason, successor } => {
            supersede_pending_in_txn(
                txn,
                &request.node_did,
                &request.doc_id,
                &request.request_id,
                Some(&successor),
                &reason,
                claimed_at,
            )
            .await?;
            Ok(ClaimGate::Retired)
        }
        ClaimVerdict::Reject { reason } => Ok(ClaimGate::Rejected {
            applied: reject_pending_admission_in_txn(txn, request, &reason, claimed_at)
                .await?
                .is_some(),
        }),
    }
}

/// Core's pending-supersede path (Lean `Hooks.ClaimCore.retire` and
/// `BackgroundCompletion.claimWakeDisposition`): supersedes the request if it
/// is still pending, releases any writer binding, and stages
/// `request.terminal.stage`. Returns whether the row was still pending.
pub(crate) async fn supersede_pending_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    doc_id: &str,
    request_id: &str,
    successor: Option<&crate::request::hooks::claim::Successor>,
    reason: &str,
    at: &str,
) -> Result<bool> {
    let mutation = super::queue::supersede_pending_mutation(
        doc_id,
        node_did,
        successor.map(|s| (s.request_id.as_str(), s.request_doc_id.as_str())),
        reason,
        Some(at),
    )?;
    let response = txn.execute_local_response(&mutation).await?;
    let superseded = response
        .data
        .as_ref()
        .and_then(|data| data.get("update_AgentRequest"))
        .is_some_and(response_has_documents);
    if superseded {
        if let Some(rows) = response
            .data
            .as_ref()
            .and_then(|data| data.get("update_AgentRequest"))
            .and_then(serde_json::Value::as_array)
        {
            for row in rows {
                crate::request::workspace_binding::release_terminal_writer_binding(txn, row)
                    .await?;
            }
        }
        crate::request::hooks::points::request_terminal(
            txn,
            node_did,
            doc_id,
            request_id,
            RequestLifecycleState::Superseded,
            reason,
            at,
        )
        .await?;
    }
    Ok(superseded)
}

/// Why a claim transaction committed without claiming its request.
enum ClaimRefused {
    AuthorizationDenied,
    /// An automated wake pending at an interrupt's commit: the claim drained
    /// it (Lean `InterruptGeneration.wakeAtClaim`).
    Drained,
}

enum InterruptClaim {
    Defer,
    Uncovered,
    Record(i64),
}

fn interrupt_claim(
    parent_owed: bool,
    marker: &crate::session::interrupt_marker::SessionMarker,
    creates_session: bool,
) -> InterruptClaim {
    use crate::session::interrupt_marker::{claim_record, SessionMarker};
    if parent_owed && *marker == SessionMarker::Unreadable {
        return InterruptClaim::Defer;
    }
    match claim_record(marker, creates_session) {
        Some(generation) => InterruptClaim::Record(generation),
        None => InterruptClaim::Uncovered,
    }
}

/// The claim reads the session's interrupt marker by id and records its
/// generation on the claimed row, so an interrupt that commits first aborts
/// the claim and one that commits later passes what it recorded
/// (`InterruptGeneration.claimed_then_interrupted`).
async fn claim_request_with_projection<F>(
    access: &gents_store::config_client::ConfigAccess,
    capture_background_snapshot: bool,
    request: &AgentRequest,
    claimed_at: &str,
    fold_admitted: &[String],
    client_claim_admission: Option<&crate::request::admission::ClientClaimAdmission>,
    build_mutation: F,
) -> Result<
    Option<
        std::result::Result<
            (
                defra_node::QueryResponse,
                BackgroundCompletionClaimSnapshot,
                Vec<super::queue::FoldedInput>,
            ),
            ClaimRefused,
        >,
    >,
>
where
    F: Fn(&str) -> String + Sync,
{
    let session_id = request.session_id.as_str();
    let scope = gents_protocol::session::filed_session_scope_filter(
        &request.node_did,
        session_id,
        request.requester_did.as_deref(),
    );
    let snapshot_query = format!(
        r#"{{
            all_messages: AgentMessage(
                filter: {{ {scope} }},
                order: {{ sequence: DESC }},
                limit: 1
            ) {{ sequence }}
        }}"#
    );
    let scope = &scope;
    let snapshot_query = &snapshot_query;
    let build_mutation = &build_mutation;
    access.transact_write(
        "lifecycle.claim_request",
        move |txn| {
            Box::pin(async move {
                let claim_identity = txn.execute(&format!(
                    r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}, limit: 2) {{ admission_kind interrupt_generation _filed_underID }} }}"#,
                    escape_graphql_string(&request.doc_id),
                )).await?;
                let rows = claim_identity["data"]["AgentRequest"].as_array()
                    .context("claim admission identity query omitted rows")?;
                if rows.len() != 1 { return Ok(None); }
                let client = rows[0]["admission_kind"].as_str() == Some("client");
                let recorded_generation = rows[0]["interrupt_generation"].as_i64();
                match client_claim_admission {
                    Some(admission) => match admission.authorize_in_txn(txn, request).await? {
                        crate::request::admission::ClientClaimAuthorization::Allowed => {}
                        crate::request::admission::ClientClaimAuthorization::Unavailable => return Ok(None),
                        crate::request::admission::ClientClaimAuthorization::Denied => {
                            let rejected = reject_pending_admission_in_txn(
                                txn, request, "request authorization denied", claimed_at,
                            ).await?;
                            return Ok(rejected.is_some().then_some(Err(ClaimRefused::AuthorizationDenied)));
                        }
                    },
                    None if client => return Ok(None),
                    None => {}
                }
                if crate::session::session_stopped_in_txn(
                    txn,
                    &request.node_did,
                    &request.session_id,
                    request.requester_did.as_deref(),
                )
                .await?
                {
                    super::queue::drain_all_pending_session_requests_in_txn(
                        txn,
                        &request.session_id,
                        &request.node_did,
                        request.requester_did.as_deref(),
                        "pending work drained because the session is stopped",
                    )
                    .await?;
                    return Ok(None);
                }
                let parent_owed = match (access.local_node(), rows[0]["_filed_underID"].as_str()) {
                    (Some(node), Some(session)) => {
                        crate::session::interrupt_marker::parent_owed(txn, node, session).await?
                    }
                    _ => false,
                };
                let marker = crate::session::interrupt_marker::session_marker_in_txn(
                    txn,
                    &request.node_did,
                    &request.session_id,
                )
                .await?;
                let creates_session = request.purpose
                    == gents_protocol::request_admission::RequestPurpose::Normal
                    && !capture_background_snapshot;
                if capture_background_snapshot
                    && marker == crate::session::interrupt_marker::SessionMarker::NoSession
                {
                    let originating_parent =
                        super::wake_eligibility::resolve_originating_parent_doc_id_in_txn(
                            txn,
                            &request.doc_id,
                        )
                        .await?;
                    let parent_ctx = super::wake_eligibility::load_parent_wake_context_in_txn(
                        txn,
                        &request.node_did,
                        session_id,
                        request.requester_did.as_deref(),
                        originating_parent.as_deref(),
                    )
                    .await?;
                    if let super::wake_eligibility::CompletionWakeDisposition::SettleWithoutWake(
                        reason,
                    ) = super::wake_eligibility::claim_wake_disposition(
                        parent_ctx.parent_state,
                        parent_ctx.session_exists,
                        parent_ctx.session_open,
                        parent_ctx.parent_has_later_active_or_completed_turn,
                        parent_ctx.parent_redrivable,
                        parent_ctx.parent_ends_with_answer,
                        true,
                    ) {
                        supersede_pending_in_txn(
                            txn,
                            &request.node_did,
                            &request.doc_id,
                            &request.request_id,
                            None,
                            reason.settlement_reason(),
                            claimed_at,
                        )
                        .await?;
                        return Ok(None);
                    }
                }
                let recorded_at_claim = match interrupt_claim(parent_owed, &marker, creates_session) {
                    InterruptClaim::Defer => return Ok(None),
                    InterruptClaim::Uncovered => {
                        return Err(super::ClaimAdmissionError::Uncovered {
                            session_id: request.session_id.clone(),
                        }
                        .into());
                    }
                    InterruptClaim::Record(generation) => generation,
                };
                if let crate::session::interrupt_marker::SessionMarker::Found(marker) = &marker {
                    if super::queue::is_scheduled_automated_wake(request)
                        && crate::session::interrupt_marker::wake_drained_at_claim(
                            recorded_generation,
                            marker.generation,
                        )
                    {
                        let drained = crate::request::interrupt::interrupt_pending_in_txn(
                            txn,
                            RequestLifecycleState::Pending,
                            &request.doc_id,
                            &request.node_did,
                            &request.request_id,
                            crate::request::interrupt::INTERRUPT_DRAIN_REASON,
                        )
                        .await?;
                        return Ok(drained.is_some().then_some(Err(ClaimRefused::Drained)));
                    }
                }
                match claim_gate_in_txn(txn, request, claimed_at, client).await? {
                    ClaimGate::Allowed => {}
                    ClaimGate::Queued | ClaimGate::Retired => return Ok(None),
                    ClaimGate::Rejected { applied } => {
                        return Ok(applied.then_some(Err(ClaimRefused::AuthorizationDenied)))
                    }
                }
                if request.purpose == gents_protocol::request_admission::RequestPurpose::Normal
                    && !super::query::claim_queue_allows(txn, request).await?
                {
                    return Ok(None);
                }
                let snapshot = if capture_background_snapshot {
                    let response = txn.execute_local_response(snapshot_query).await?;
                    let through_sequence = response
                        .data
                        .as_ref()
                        .and_then(|data| data.get("all_messages"))
                        .and_then(serde_json::Value::as_array)
                        .and_then(|rows| rows.first())
                        .and_then(|row| row.get("sequence"))
                        .and_then(serde_json::Value::as_u64)
                        .and_then(|sequence| u32::try_from(sequence).ok());
                    const NOTIFICATION_PAGE_SIZE: usize = 64;
                    let mut notification_rows = Vec::new();
                    if let Some(cutoff) = through_sequence {
                        let mut last_sequence: Option<u64> = None;
                        loop {
                            let seek = match last_sequence {
                                None => format!(", sequence: {{ _le: {cutoff} }}"),
                                Some(seq) => format!(", sequence: {{ _gt: {seq}, _le: {cutoff} }}"),
                            };
                            let page_response = txn
                                .execute_local_response(&format!(
                                    r#"{{ AgentMessage(filter: {{ {scope}, request_doc_id: {{ _ne: null }}, message_key: {{ _ge: "{key_ge}", _lt: "{key_lt}" }}{seek} }}, order: [{{ sequence: ASC }}], limit: {limit}) {{ _docID sequence message_key request_doc_id }} }}"#,
                                    key_ge = gents_protocol::background_completion::BACKGROUND_COMPLETION_NOTIFICATION_KEY_GE,
                                    key_lt = gents_protocol::background_completion::BACKGROUND_COMPLETION_NOTIFICATION_KEY_LT,
                                    limit = NOTIFICATION_PAGE_SIZE + 1,
                                ))
                                .await?;
                            let mut page = page_response
                                .data
                                .as_ref()
                                .and_then(|data| data.get("AgentMessage"))
                                .and_then(serde_json::Value::as_array)
                                .cloned()
                                .context("background notification query omitted rows")?;
                            let more = page.len() > NOTIFICATION_PAGE_SIZE;
                            page.truncate(NOTIFICATION_PAGE_SIZE);
                            let mut advanced = false;
                            for row in page {
                                let seq = row
                                    .get("sequence")
                                    .and_then(serde_json::Value::as_u64)
                                    .context("background notification row omitted sequence")?;
                                last_sequence = Some(seq);
                                notification_rows.push(row);
                                advanced = true;
                            }
                            if !more || !advanced {
                                break;
                            }
                        }
                    }
                    let notifications = || notification_rows.iter()
                        .filter(|row| row.get("sequence").and_then(serde_json::Value::as_u64)
                            .zip(through_sequence.map(u64::from))
                            .is_some_and(|(sequence, cutoff)| sequence <= cutoff));
                    let asked = std::iter::once(request.doc_id.clone())
                        .chain(notifications().filter_map(|row| {
                            row.get("request_doc_id").and_then(serde_json::Value::as_str).map(str::to_owned)
                        }))
                        .collect();
                    let assignments = crate::request::hooks::points::queue_scope(
                        txn,
                        &request.node_did,
                        session_id,
                        asked,
                    )
                    .await?;
                    let assignment = assignments.scope(&request.doc_id)?;
                    let current = assignments.request(&request.doc_id)?;
                    let (retained_keys, retained_cutoff) = if let Some(parent_doc) = current.retry_parent_request_doc_id.as_deref() {
                        let parent = assignments.request(parent_doc)?;
                        super::background_wake_recovery::verify_background_wake_retry(
                            parent, current, &request.node_did,
                            request.requester_did.as_deref().unwrap_or(&request.agent_did))?;
                        use gents_protocol::document_query::{
                            fields::agent_request as fields, Filter, Query, Selection,
                        };
                        let receipt = txn.run(&Query::select(Selection::new()
                            .field(fields::BACKGROUND_COMPLETION_INPUT_THROUGH_SEQUENCE)
                            .field(fields::BACKGROUND_COMPLETION_NOTIFICATION_KEYS_JSON))
                            .filter(Filter::eq(fields::DOC_ID, parent_doc))
                            .render()).await?;
                        let receipt = receipt.pointer("/data/AgentRequest/0").context("failed wake receipt disappeared")?;
                        let retained = receipt["background_completion_notification_keys_json"].as_str()
                            .map(crate::request::lifecycle::notification_receipt_keys).transpose()?.unwrap_or_default();
                        let cutoff = receipt["background_completion_input_through_sequence"].as_u64();
                        anyhow::ensure!(retained.is_empty() || cutoff.zip(through_sequence.map(u64::from)).is_some_and(|(prior,current)| prior <= current),
                            "failed wake receipt has no available revision cutoff");
                        (retained, cutoff)
                    } else { (Vec::new(), None) };
                    let mut matched_notifications = Vec::new();
                    for row in notifications() {
                        let source = row.get("request_doc_id").and_then(serde_json::Value::as_str)
                            .context("background notification has no physical request binding")?;
                        let key = row.get("message_key").and_then(serde_json::Value::as_str)
                            .context("background notification has no key")?;
                        let sequence = row
                            .get("sequence")
                            .and_then(serde_json::Value::as_u64)
                            .context("background notification has no sequence")?;
                        let retained = retained_keys.iter().any(|prior| prior == key)
                            && retained_cutoff.is_some_and(|cutoff| sequence <= cutoff);
                        if assignments.scope(source)? == assignment || retained {
                            matched_notifications.push((key.to_string(), sequence));
                        }
                    }
                    anyhow::ensure!(
                        retained_keys.iter().all(|key| matched_notifications
                            .iter()
                            .any(|(matched, _)| matched == key)),
                        "failed wake retained notifications are missing from the current snapshot"
                    );
                    let originating_parent =
                        super::wake_eligibility::resolve_originating_parent_doc_id_in_txn(
                            txn,
                            &request.doc_id,
                        )
                        .await?;
                    let acknowledged =
                        super::wake_eligibility::load_acknowledged_notifications_in_txn(
                            txn,
                            &request.node_did,
                            session_id,
                            request.requester_did.as_deref(),
                            Some(&request.doc_id),
                            Some(&request.created_at),
                            through_sequence,
                        )
                        .await?;
                    let captured_keys: Vec<String> = matched_notifications
                        .iter()
                        .filter(|(key, seq)| !acknowledged.is_consumed(key, *seq))
                        .map(|(key, _)| key.clone())
                        .collect();
                    let has_unacknowledged = !captured_keys.is_empty();
                    let parent_ctx = super::wake_eligibility::load_parent_wake_context_in_txn(
                        txn,
                        &request.node_did,
                        session_id,
                        request.requester_did.as_deref(),
                        originating_parent.as_deref(),
                    )
                    .await?;
                    if let super::wake_eligibility::CompletionWakeDisposition::SettleWithoutWake(
                        reason,
                    ) = super::wake_eligibility::claim_wake_disposition(
                        parent_ctx.parent_state,
                        parent_ctx.session_exists,
                        parent_ctx.session_open,
                        parent_ctx.parent_has_later_active_or_completed_turn,
                        parent_ctx.parent_redrivable,
                        parent_ctx.parent_ends_with_answer,
                        has_unacknowledged,
                    ) {
                        supersede_pending_in_txn(
                            txn,
                            &request.node_did,
                            &request.doc_id,
                            &request.request_id,
                            None,
                            reason.settlement_reason(),
                            claimed_at,
                        )
                        .await?;
                        return Ok(None);
                    }
                    BackgroundCompletionClaimSnapshot {
                        through_sequence,
                        notification_keys: captured_keys,
                    }
                } else {
                    BackgroundCompletionClaimSnapshot::default()
                };
                let mut snapshot_fields = if capture_background_snapshot { snapshot.mutation_fields() } else { String::new() };
                snapshot_fields.push_str(&format!("interrupt_generation: {recorded_at_claim},"));
                let mutation = build_mutation(&snapshot_fields);
                let claimed = txn.execute_local_response(&mutation).await?;
                let mut folded_selection = Vec::new();
                if request.purpose == gents_protocol::request_admission::RequestPurpose::Normal
                    && claimed
                        .data
                        .as_ref()
                        .and_then(|data| data.get("update_AgentRequest"))
                        .is_some_and(response_has_documents)
                {
                    crate::request::hooks::points::claim_applied(txn, request, claimed_at, client)
                        .await?;
                    crate::session::question::reply::claim_reply_in_txn(txn, request, claimed_at)
                        .await?;
                    super::materialize::apply_request_session_projection(txn, request, claimed_at)
                        .await?;
                    if marker == crate::session::interrupt_marker::SessionMarker::NoSession {
                        let created = crate::session::interrupt_marker::read_for_session_in_txn(
                            txn,
                            &request.node_did,
                            &request.session_id,
                        )
                        .await?;
                        anyhow::ensure!(
                            created.is_some_and(|created| created.generation == recorded_at_claim),
                            "the session this claim created has no marker at the generation it recorded"
                        );
                    }
                    folded_selection = super::queue::select_fold_in_claim_txn(
                        txn,
                        request,
                        fold_admitted,
                        claimed_at,
                    )
                    .await?;
                }
                Ok::<_, anyhow::Error>(Some(Ok((claimed, snapshot, folded_selection))))
            })
        },
    )
    .await
}

fn parse_rfc3339_utc(value: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|dt| dt.with_timezone(&chrono::Utc))
}

/// The request's lifecycle state and `valid_until`: a request interrupted
/// before its claim is not claimed.
async fn fetch_ttl(
    node: &std::sync::Arc<EmbeddedNode>,
    actor: identity::Did,
    doc_id: &str,
) -> Result<(Option<RequestLifecycleState>, Option<String>)> {
    use gents_protocol::document_query::{
        fields::agent_request as fields, Filter, Query, Selection,
    };
    let query = Query::select(
        Selection::new()
            .field(fields::REQUEST_ID)
            .field(fields::LIFECYCLE_STATE)
            .field(fields::VALID_UNTIL),
    )
    .filter(Filter::eq(fields::DOC_ID, doc_id))
    .limit(1)
    .render();
    let response = gents_store::config_client::ConfigAccess::local_as(node.clone(), actor)
        .read(&query)
        .await?;
    let rows = response
        .pointer("/data/AgentRequest")
        .and_then(serde_json::Value::as_array)
        .context("TTL query omitted AgentRequest rows")?;
    let row: gents_protocol::row::AgentRequestRow = serde_json::from_value(
        rows.first()
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("AgentRequest {doc_id} not found"))?,
    )?;
    Ok((
        row.lifecycle_state,
        row.valid_until.filter(|s| !s.is_empty()),
    ))
}

impl RequestLifecycle {
    pub async fn claim(&mut self) -> Result<ClaimOutcome> {
        self.claim_inner(false).await
    }

    pub async fn claim_with_identity(&mut self) -> Result<ClaimOutcome> {
        self.claim_inner(true).await
    }

    /// Claims as [`Self::claim_with_identity`] does, reading the request's
    /// `valid_until` against `ttl_now` instead of the wall clock.
    pub async fn claim_with_identity_at<T>(&mut self, ttl_now: T) -> Result<ClaimOutcome>
    where
        T: FnOnce() -> chrono::DateTime<chrono::Utc>,
    {
        self.claim_at(ttl_now).await
    }

    pub async fn claim_pending_durable_with_inputs<T, F>(
        &mut self,
        ttl_now: T,
        claim_inputs: F,
    ) -> Result<DurableClaimOutcome>
    where
        T: FnOnce() -> chrono::DateTime<chrono::Utc>,
        F: FnOnce() -> (chrono::DateTime<chrono::Utc>, String),
    {
        self.ensure_state(&[LocalLifecycleState::Pending], "claim")?;
        let (state, valid_until) =
            fetch_ttl(&self.node, self.actor_did()?, &self.request.doc_id).await?;
        if state == Some(RequestLifecycleState::Interrupted) {
            self.state = LocalLifecycleState::Interrupted;
            return Ok(DurableClaimOutcome::NotClaimed(ClaimOutcome::Interrupted));
        }
        self.valid_until_at_claim =
            match super::parse_valid_until(valid_until.as_deref(), ttl_now()) {
                super::TtlOutcome::Malformed(error) => {
                    anyhow::bail!(
                        "invalid valid_until on request {}: {error}",
                        self.request.doc_id
                    );
                }
                super::TtlOutcome::Expired(_) => {
                    self.transition_pending_to_dead_stale().await?;
                    self.state = LocalLifecycleState::Dead;
                    return Ok(DurableClaimOutcome::NotClaimed(ClaimOutcome::Expired));
                }
                super::TtlOutcome::NotSet => None,
                super::TtlOutcome::Live(parsed) => Some(parsed),
            };
        let (now, generation) = claim_inputs();
        match self.persist_pending_claim_at(now, generation).await? {
            Ok(receipt) => Ok(DurableClaimOutcome::Claimed(Box::new(receipt))),
            Err(ClaimOutcome::Interrupted) => {
                self.state = LocalLifecycleState::Interrupted;
                Ok(DurableClaimOutcome::NotClaimed(ClaimOutcome::Interrupted))
            }
            Err(outcome) => Ok(DurableClaimOutcome::NotClaimed(outcome)),
        }
    }

    /// Commit the modeled claimed → processing boundary before allocating a
    /// local stream buffer. Every provider-capable path, including title
    /// dispatch and pre-inference compaction, must cross this fence before
    /// starting: terminalization uses an owned Claimed state as positive
    /// evidence of no provider work.
    pub async fn begin_owned_execution(
        &mut self,
        stream_writer: &crate::request::streaming::DefraStreamWriter,
    ) -> Result<()> {
        // Repeating an acknowledged begin is a read-only ownership check; it
        // must not reset buffered output on the live writer.
        if self.state == LocalLifecycleState::Streaming {
            return self.validate_owned_execution().await;
        }
        self.ensure_state(&[LocalLifecycleState::Claimed], "begin_owned_execution")?;
        let generation = self.execution_generation()?.to_owned();
        let request_doc_id = self.request.doc_id.clone();
        Self::begin_owned_execution_with_access(
            &self.access()?,
            &request_doc_id,
            &generation,
            chrono::Utc::now,
        )
        .await?;
        stream_writer
            .initialize_request_buffer(&self.request.doc_id)
            .await?;
        self.state = LocalLifecycleState::Streaming;
        Ok(())
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub async fn begin_owned_execution_at_with_access<F>(
        access: &gents_store::config_client::ConfigAccess,
        request_doc_id: &str,
        generation: &str,
        now: F,
    ) -> Result<()>
    where
        F: Fn() -> chrono::DateTime<chrono::Utc> + Sync,
    {
        Self::begin_owned_execution_with_access(access, request_doc_id, generation, now).await
    }

    async fn begin_owned_execution_with_access<F>(
        access: &gents_store::config_client::ConfigAccess,
        request_doc_id: &str,
        generation: &str,
        now: F,
    ) -> Result<()>
    where
        F: Fn() -> chrono::DateTime<chrono::Utc> + Sync,
    {
        let generation = generation.to_owned();
        let request_doc_id = request_doc_id.to_owned();
        let now = &now;
        access
            .transact_idempotent(
                gents_store::config_client::IdempotentTransactionRetry::Standard,
                "lifecycle.begin_owned_execution",
                move |txn| {
                    let generation = generation.clone();
                    let request_doc_id = request_doc_id.clone();
                    Box::pin(async move {
                        use gents_protocol::document_query::{
                            fields::agent_request as fields, Filter, Input, Query, Selection,
                            Update,
                        };
                        let read = Query::select(
                            Selection::new()
                                .field(fields::REQUEST_ID)
                                .field(fields::LIFECYCLE_STATE)
                                .field(fields::EXECUTION_GENERATION)
                                .field(fields::EXECUTION_LEASE_EXPIRES_AT),
                        )
                        .filter(Filter::eq(fields::DOC_ID, &request_doc_id))
                        .limit(2)
                        .render();
                        let response = txn.run(&read).await?;
                        let rows = response["data"]["AgentRequest"]
                            .as_array()
                            .context("execution begin omitted request rows")?;
                        anyhow::ensure!(
                            rows.len() == 1,
                            "execution begin request is missing or ambiguous"
                        );
                        let row: gents_protocol::row::AgentRequestRow =
                            serde_json::from_value(rows[0].clone())?;
                        let state = row
                            .lifecycle_state
                            .context("execution begin missing lifecycle")?;
                        let observed_generation = row
                            .execution_generation
                            .as_deref()
                            .context("execution begin missing generation")?;
                        let expiry = row
                            .execution_lease_expires_at
                            .as_deref()
                            .context("execution begin missing lease expiry")?;
                        let observed = super::execution_policy::LeaseObservation {
                            request: state,
                            generation: observed_generation,
                            deadline_ms: chrono::DateTime::parse_from_rfc3339(expiry)?
                                .timestamp_millis(),
                        };
                        let now = now().timestamp_millis();
                        // A lost acknowledgement must not reapply the transition
                        // or reset its lease; it may acknowledge the exact live
                        // generation's already committed processing state.
                        if state == RequestLifecycleState::Processing {
                            anyhow::ensure!(
                                super::execution_policy::authorize_producer_decision(
                                    observed,
                                    &generation,
                                    now
                                ),
                                "execution begin replay lost ownership"
                            );
                            return Ok(());
                        }
                        anyhow::ensure!(
                            super::execution_policy::authorize_begin(observed, &generation, now),
                            "execution begin requires a live claimed or resuming generation"
                        );
                        let transition = state.transition_to(RequestLifecycleState::Processing)?;
                        let update = Update::doc(
                            &request_doc_id,
                            Input::new().set(fields::LIFECYCLE_STATE, transition.to().as_str()),
                        )
                        .filter(Filter::eq(fields::DOC_ID, &request_doc_id))
                        .filter(Filter::eq(
                            fields::LIFECYCLE_STATE,
                            transition.from().as_str(),
                        ))
                        .filter(Filter::eq(fields::EXECUTION_GENERATION, &generation))
                        .filter(Filter::eq(fields::EXECUTION_LEASE_EXPIRES_AT, expiry))
                        .render();
                        let response = txn.run(&update).await?;
                        anyhow::ensure!(
                            response["data"]["update_AgentRequest"]
                                .as_array()
                                .is_some_and(|rows| rows.len() == 1),
                            "execution begin lost its request CAS"
                        );
                        Ok(())
                    })
                },
            )
            .await
    }

    pub async fn transition_pending_to_interrupted(&mut self, _interrupt_at: &str) -> Result<()> {
        let terminalized_at = chrono::Utc::now().to_rfc3339();
        let transition =
            RequestLifecycleState::Pending.transition_to(RequestLifecycleState::Interrupted)?;
        let mutation = {
            use gents_protocol::document_query::{
                fields::agent_request as fields, Filter, Input, Selection, Update,
            };
            Update::doc(
                &self.request.doc_id,
                Input::new()
                    .set(fields::LIFECYCLE_STATE, transition.to().as_str())
                    .set(fields::TERMINALIZED_AT, terminalized_at.as_str())
                    .set(fields::TERMINAL_REDRIVE_ATTEMPTS, 0_i32)
                    .set(
                        fields::TERMINAL_OUTPUT,
                        serde_json::to_value(gents_protocol::output::TerminalOutput::NoMessage)?,
                    ),
            )
            .filter(Filter::eq(fields::DOC_ID, &self.request.doc_id))
            .filter(Filter::eq(fields::NODE_DID, &self.request.node_did))
            .filter(Filter::eq(
                fields::LIFECYCLE_STATE,
                transition.from().as_str(),
            ))
            .returning(
                Selection::doc_id()
                    .field(fields::REQUEST_ID)
                    .field(fields::WORKSPACE_ID)
                    .field(fields::WORKSPACE_OWNER_NODE_DID),
            )
            .render()
        };
        let request = &self.request;
        let resp = self
            .access()?
            .transact_idempotent(
                gents_store::config_client::IdempotentTransactionRetry::Standard,
                "interrupt_before_claim",
                |txn| {
                    let mutation = &mutation;
                    let terminalized_at = &terminalized_at;
                    Box::pin(async move {
                        let response = txn.run_local_response(mutation).await?;
                        if let Some(rows) = response
                            .data
                            .as_ref()
                            .and_then(|data| data.get("update_AgentRequest"))
                            .and_then(serde_json::Value::as_array)
                            .filter(|rows| !rows.is_empty())
                        {
                            for row in rows {
                                crate::request::workspace_binding::release_terminal_writer_binding(
                                    txn, row,
                                )
                                .await?;
                            }
                            crate::request::hooks::points::request_terminal(
                                txn,
                                &request.node_did,
                                &request.doc_id,
                                &request.request_id,
                                transition.to(),
                                "interrupted before claim",
                                terminalized_at,
                            )
                            .await?;
                        }
                        Ok::<_, anyhow::Error>(response)
                    })
                },
            )
            .await?;
        if !resp
            .data
            .as_ref()
            .and_then(|data| data.get("update_AgentRequest"))
            .is_some_and(response_has_documents)
        {
            let request_view = self.request_view().await?;
            if request_view
                .as_ref()
                .is_some_and(|row| row.lifecycle_state == Some(RequestLifecycleState::Interrupted))
            {
                return Ok(());
            }
            anyhow::bail!(
                "request {} could not transition pending -> interrupted; current lifecycle_state={}",
                self.request.request_id,
                request_view
                    .as_ref()
                    .and_then(|row| row.lifecycle_state)
                    .map(RequestLifecycleState::as_str)
                    .unwrap_or("missing")
            );
        }
        Ok(())
    }

    pub async fn transition_pending_to_dead_stale(&mut self) -> Result<()> {
        let terminalized_at = chrono::Utc::now().to_rfc3339();
        let request = &self.request;
        let expired = self
            .access()?
            .transact_idempotent(
                gents_store::config_client::IdempotentTransactionRetry::Standard,
                "expire_stale",
                |txn| {
                    Box::pin(super::pending_settlement::expire_pending_in_txn(
                        txn,
                        &request.doc_id,
                        &request.node_did,
                        &terminalized_at,
                    ))
                },
            )
            .await?;
        if !expired {
            let request_view = self.request_view().await?;
            if request_view
                .as_ref()
                .is_some_and(|row| row.lifecycle_state == Some(RequestLifecycleState::Dead))
            {
                return Ok(());
            }
            anyhow::bail!(
                "request {} could not transition pending -> dead; current lifecycle_state={}",
                self.request.request_id,
                request_view
                    .as_ref()
                    .and_then(|row| row.lifecycle_state)
                    .map(RequestLifecycleState::as_str)
                    .unwrap_or("missing")
            );
        }
        self.failure_reason = Some("Stale".to_string());
        Ok(())
    }

    pub async fn reject_admission(&mut self, reason: &str) -> Result<()> {
        self.ensure_state(&[LocalLifecycleState::Pending], "reject_admission")?;
        let reason_text = reason.to_owned();
        let terminalized_at = chrono::Utc::now().to_rfc3339();
        let request = &self.request;
        let written = self
            .access()?
            .transact_idempotent(
                gents_store::config_client::IdempotentTransactionRetry::Standard,
                "lifecycle.reject_admission",
                |txn| {
                    Box::pin(reject_pending_admission_in_txn(
                        txn,
                        request,
                        reason,
                        &terminalized_at,
                    ))
                },
            )
            .await?;

        let disposition = match written {
            Some(disposition) => disposition,
            None => {
                let request_view = self.request_view().await?;
                match request_view.as_ref() {
                    Some(row)
                        if row.lifecycle_state == Some(RequestLifecycleState::Failed)
                            && row.failure_reason.as_deref() == Some(reason_text.as_str())
                            && row.terminal_output
                                == Some(gents_protocol::output::TerminalOutput::NoMessage) =>
                    {
                        PendingDisposition::Open
                    }
                    Some(row)
                        if row.lifecycle_state == Some(RequestLifecycleState::Dead)
                            && row.failure_reason.as_deref() == Some("Stale") =>
                    {
                        PendingDisposition::Expired
                    }
                    _ => anyhow::bail!(
                        "request {} could not reject admission from lifecycle_state={}",
                        self.request.request_id,
                        request_view
                            .as_ref()
                            .and_then(|row| row.lifecycle_state)
                            .map(RequestLifecycleState::as_str)
                            .unwrap_or("missing")
                    ),
                }
            }
        };
        match disposition {
            PendingDisposition::Expired => {
                self.failure_reason = Some("Stale".to_string());
                self.state = LocalLifecycleState::Dead;
            }
            PendingDisposition::Open => {
                self.failure_reason = Some(reason_text);
                self.state = LocalLifecycleState::Failed;
            }
        }
        Ok(())
    }

    async fn claim_inner(&mut self, _explicit_did: bool) -> Result<ClaimOutcome> {
        self.claim_at(chrono::Utc::now).await
    }

    async fn claim_at<T>(&mut self, ttl_now: T) -> Result<ClaimOutcome>
    where
        T: FnOnce() -> chrono::DateTime<chrono::Utc>,
    {
        let receipt = match self
            .claim_pending_durable_with_inputs(ttl_now, || {
                (chrono::Utc::now(), uuid::Uuid::new_v4().to_string())
            })
            .await?
        {
            DurableClaimOutcome::Claimed(receipt) => *receipt,
            DurableClaimOutcome::NotClaimed(outcome) => return Ok(outcome),
        };
        self.request = receipt.request;
        self.request_commit_cid = Some(receipt.request_commit_cid);
        self.state = LocalLifecycleState::Claimed;
        self.claimed_deadline_at = Some(receipt.deadline_at);
        self.background_completion_input_through_sequence =
            receipt.background_completion_input_through_sequence;
        self.valid_until_at_claim = receipt.valid_until_at_claim;
        self.folded_selection = receipt.folded_selection;
        self.execution_lease = Some(RequestExecutionLease::new(
            receipt.execution_generation.clone(),
            self.actor_did()?,
            &self.node,
        ));
        self.renewal_task = Some(super::execution_renewal::RenewalTask::start(
            self.node.clone(),
            self.actor_did()?,
            self.agent_signer.clone(),
            &self.request,
            receipt.execution_generation,
            receipt.lease_ms,
            receipt.execution_lease_expires_at.timestamp_millis(),
        ));
        Ok(ClaimOutcome::Claimed)
    }

    /// The pin this request's first claim writes (Lean
    /// `Request.PinnedRetryBudget.claimPin`), with the parent's pin as the
    /// Node signed it (`read_pin`). A retry parent is terminal before its
    /// successor exists and its pin was written before it ran, so the pin
    /// read here cannot change before this claim commits.
    async fn first_claim_retry_budget(&self) -> Result<u64> {
        let parent_doc_id = self
            .request
            .retry_parent_request_doc_id
            .as_deref()
            .map(str::trim)
            .filter(|doc_id| !doc_id.is_empty());
        let parent_pin = match parent_doc_id {
            Some(parent_doc_id) => {
                crate::request::retry_budget::read_pin(
                    &self.access()?,
                    &self.request.node_did,
                    parent_doc_id,
                )
                .await?
            }
            None => None,
        };
        Ok(crate::request::retry_budget::claim_pin(
            self.request.purpose == gents_protocol::request_admission::RequestPurpose::Normal,
            self.configured_max_request_retries,
            parent_doc_id.is_some(),
            parent_pin,
        )?)
    }

    async fn persist_pending_claim_at(
        &self,
        now: chrono::DateTime<chrono::Utc>,
        execution_generation: String,
    ) -> Result<std::result::Result<DurableClaimReceipt, ClaimOutcome>> {
        self.ensure_state(&[LocalLifecycleState::Pending], "claim")?;
        let claimed_at = now.to_rfc3339();
        let lease_secs = i64::try_from(self.execution_lease_duration_secs)
            .context("execution lease duration out of range")?;
        let lease_ms = lease_secs
            .checked_mul(1000)
            .filter(|value| *value > 0)
            .context("execution lease duration must be positive and representable")?;
        let execution_lease_expires_at = now
            .checked_add_signed(chrono::Duration::milliseconds(lease_ms))
            .context("execution lease expiry out of range")?;
        let synthesized_deadline_at = i64::try_from(self.deadline_duration_secs)
            .ok()
            .and_then(chrono::Duration::try_seconds)
            .and_then(|duration| now.checked_add_signed(duration))
            .context("request deadline duration is not representable")?;
        let deadline_at = self
            .request
            .deadline
            .as_deref()
            .and_then(parse_rfc3339_utc)
            .unwrap_or(synthesized_deadline_at);
        let deadline = deadline_at.to_rfc3339();
        let doc_id = self.request.doc_id.clone();
        let escaped_doc_id = escape_graphql_string(&doc_id);
        let escaped_purpose = escape_graphql_string(self.request.purpose.as_str());
        let escaped_claimed_at = escape_graphql_string(&claimed_at);
        let escaped_execution_generation = escape_graphql_string(&execution_generation);
        let escaped_execution_lease_expires_at =
            escape_graphql_string(&execution_lease_expires_at.to_rfc3339());
        let escaped_deadline = escape_graphql_string(&deadline);
        let escaped_backend_id = escape_graphql_string(&self.backend_id);
        let executed_inference_fields =
            executed_inference_input_fields(self.executed_inference.as_ref())?;
        let execution_origin = self.execution_origin.as_str();
        let request_fields = gents_protocol::row::AGENT_REQUEST_FIELDS;

        // The generation is written on every successful claim and never cleared
        // when the same physical request resumes; it distinguishes an unclaimed
        // request from a previously pinned unlimited (null) budget.
        let prior_generation = gents_protocol::graphql::graphql_input_literal(
            &serde_json::to_value(&self.request.execution_generation)?,
        )?;
        let first_claim = self.request.execution_generation.is_none();
        let retry_pin = match &self.retry_budget_pin_writer {
            Some(writer) if first_claim => {
                Some((writer.clone(), self.first_claim_retry_budget().await?))
            }
            _ => None,
        };
        let budget_field = if first_claim {
            let limit = self
                .configured_max_total_tokens
                .map(|limit| {
                    anyhow::ensure!(limit > 0, "configured max_total_tokens must be positive");
                    i64::try_from(limit).map_err(anyhow::Error::from)
                })
                .transpose()?;
            format!(
                "max_total_tokens: {},",
                gents_protocol::graphql::graphql_input_literal(&serde_json::to_value(limit)?)?
            )
        } else {
            // Do not rewrite the durable allowance, including explicit zero or
            // unlimited null, from edited configuration on reclaim.
            crate::request::aggregate_token_limit::parse_aggregate_token_limit(
                self.request.max_total_tokens,
            )?;
            String::new()
        };
        // The turns a run dispatches are pinned the same way: the first claim
        // writes the resolved budget and a later claim preserves whatever the
        // run already ran under, so nobody can widen it mid-run.
        let turns_field = if first_claim {
            let turns = self
                .configured_max_turns
                .map(|turns| {
                    anyhow::ensure!(turns > 0, "resolved max_turns must be positive");
                    i64::try_from(turns).map_err(anyhow::Error::from)
                })
                .transpose()?;
            format!(
                "max_turns: {},",
                gents_protocol::graphql::graphql_input_literal(&serde_json::to_value(turns)?)?
            )
        } else {
            anyhow::ensure!(
                self.request.max_turns.is_none_or(|turns| turns > 0),
                "pinned max_turns must be positive"
            );
            String::new()
        };

        let transition =
            RequestLifecycleState::Pending.transition_to(RequestLifecycleState::Claimed)?;
        let build_mutation = |background_completion_snapshot_fields: &str| {
            format!(
                r#"mutation {{
                update_AgentRequest(
                    docID: "{escaped_doc_id}", filter: {{
                        _docID: {{ _eq: "{escaped_doc_id}" }},
                        purpose: {{ _eq: "{escaped_purpose}" }},
                        lifecycle_state: {{ _eq: "{pending}" }},
                        execution_generation: {{ _eq: {prior_generation} }}
                    }},
                    input: {{
                        lifecycle_state: "{lifecycle_state}",
                        backend_id: "{escaped_backend_id}",
                        claimed_at: "{escaped_claimed_at}",
                        execution_generation: "{escaped_execution_generation}",
                        execution_lease_expires_at: "{escaped_execution_lease_expires_at}",
                        execution_lease_secs: {lease_secs},
                        {executed_inference_fields}
                        {budget_field}
                        {turns_field}
                        {background_completion_snapshot_fields}
                        deadline: "{escaped_deadline}"
                    }}
                ) {{{request_fields}
                    lifecycle_state
                    valid_until
                    _version {{ cid height fieldName }}
                }}
            }}"#,
                lifecycle_state = transition.to().as_str(),
                pending = transition.from().as_str()
            )
        };

        let is_background_completion = self.request.purpose
            == gents_protocol::request_admission::RequestPurpose::Normal
            && crate::request::lifecycle::is_background_completion_request(&self.request.input);
        let Some(claim_result) = claim_request_with_projection(
            &self.access()?,
            is_background_completion,
            &self.request,
            &claimed_at,
            &self.fold_admitted,
            self.client_claim_admission.as_ref(),
            &build_mutation,
        )
        .await?
        else {
            return Ok(Err(ClaimOutcome::Queued));
        };
        let (resp, snapshot, folded_selection) = match claim_result {
            Ok(claimed) => claimed,
            Err(ClaimRefused::AuthorizationDenied) => {
                return Err(ClaimAdmissionError::AuthorizationDenied.into())
            }
            Err(ClaimRefused::Drained) => return Ok(Err(ClaimOutcome::Interrupted)),
        };
        let background_completion_input_through_sequence = snapshot.through_sequence;

        // The mutation response is the only response that can carry the exact
        // commit produced by this claim; a post-update query could read another
        // branchable write and falsely bind this lifecycle to a commit it did
        // not author.
        let claimed_request = crate::request::watcher::agent_request_from_mutation_response(
            &resp,
            "update_AgentRequest",
        )?
        .ok_or_else(|| {
            anyhow::anyhow!(
                "request {doc_id} was not pending when this runtime attempted to claim it"
            )
        })?;
        let request_commit_cid =
            gents_store::graphql::mutation_composite_version(&resp, "update_AgentRequest")?
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "claimed AgentRequest {doc_id} returned no composite DefraDB version"
                    )
                })?
                .cid;
        if claimed_request.doc_id != doc_id {
            anyhow::bail!(
                "claim for AgentRequest {doc_id} returned document {}",
                claimed_request.doc_id
            );
        }
        tracing::debug!(
            doc_id = %doc_id,
            deadline = %deadline,
            backend_id = %self.backend_id,
            execution_origin,
            "claimed agent request with exact DefraDB version"
        );
        if let Some((writer, max_retries)) = retry_pin {
            crate::request::retry_budget::write_pin(
                self.node.clone(),
                writer,
                &claimed_request.node_did,
                &doc_id,
                max_retries,
            )
            .await?;
        }

        Ok(Ok(DurableClaimReceipt {
            request: claimed_request,
            request_commit_cid,
            deadline_at,
            background_completion_input_through_sequence,
            valid_until_at_claim: self.valid_until_at_claim,
            execution_generation,
            lease_ms: lease_ms as u64,
            execution_lease_expires_at,
            folded_selection,
        }))
    }
}

#[cfg(test)]
#[test]
fn interrupt_claim_admission_matches_the_lean_decision() {
    use crate::session::interrupt_marker::{InterruptMarker, SessionMarker};
    use gents_lean_vocab::families::event_delivery_watcher_interrupt_claim as family;

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum MarkerObservation {
        Found,
        NoSession,
        Unreadable,
    }

    #[derive(serde::Serialize, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum InterruptAdmission {
        Defer,
        Uncovered,
        Record,
    }

    family::replay::<InterruptAdmission, MarkerObservation>(|input| {
        let marker = match input.read {
            MarkerObservation::Found => SessionMarker::Found(InterruptMarker {
                doc_id: "marker".into(),
                generation: 3,
                interrupted_at: None,
            }),
            MarkerObservation::NoSession => SessionMarker::NoSession,
            MarkerObservation::Unreadable => SessionMarker::Unreadable,
        };
        match interrupt_claim(input.parent_owed, &marker, input.creates_session) {
            InterruptClaim::Defer => InterruptAdmission::Defer,
            InterruptClaim::Uncovered => InterruptAdmission::Uncovered,
            InterruptClaim::Record(_) => InterruptAdmission::Record,
        }
    });
}

#[cfg(test)]
#[test]
fn the_executed_binding_round_trips_through_defradb_mutation_parser() {
    for generation in [Some(4), None] {
        let binding = gents_protocol::row::ExecutedInferenceSettings {
            model_name: "m\", lifecycle_state: \"completed".to_owned(),
            reasoning_effort: None,
            service_tier: None,
            inference_profile_id: Some("profile\n\"x".to_owned()),
            runtime_generation: generation,
        };
        let fields = executed_inference_input_fields(Some(&binding)).unwrap();
        let mutation = format!("mutation {{ update_AgentRequest(docID: \"fixture\", input: {{ {fields} }}) {{ _docID }} }}");
        let parsed = ::query::parse_mutations(&mutation).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(
            serde_json::to_value(&parsed[0].update_input).unwrap(),
            serde_json::json!({
                "executed_model_name": binding.model_name,
                "executed_reasoning_effort": null,
                "executed_service_tier": null,
                "executed_inference_profile_id": binding.inference_profile_id,
                "executed_runtime_generation": generation,
            })
        );
    }
    let fields = executed_inference_input_fields(None).unwrap();
    let mutation = format!("mutation {{ update_AgentRequest(docID: \"fixture\", input: {{ {fields} }}) {{ _docID }} }}");
    assert!(::query::parse_mutations(&mutation).unwrap()[0]
        .update_input
        .is_empty());
}
