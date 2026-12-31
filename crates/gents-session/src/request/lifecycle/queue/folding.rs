use super::*;
use gents_protocol::request_admission::RequestPurpose;

#[cfg(test)]
#[path = "folding/assignment_tests.rs"]
mod assignment_tests;

pub const FOLDED_REASON: &str = "folded into claimed request";

#[derive(Debug, thiserror::Error)]
#[error("pending input was changed before it was consumed")]
pub(crate) struct PendingInputChanged;

impl PendingInputChanged {
    pub(crate) fn occurs_in(error: &anyhow::Error) -> bool {
        gents_protocol::error_chain::find_source::<Self>(error.as_ref()).is_some()
    }
}

pub fn folded_input_key(folded_request_doc_id: &str) -> String {
    format!("folded:{folded_request_doc_id}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoldedInput {
    pub request_doc_id: String,
    pub(crate) request_id: String,
    pub(crate) content: String,
    pub(crate) input: gents_protocol::request_input::RequestInput,
}

impl FoldedInput {
    pub fn message(&self) -> Result<gents_protocol::message::Message> {
        Ok(self.input.authored_message(&self.content)?)
    }

    pub fn key(&self) -> String {
        folded_input_key(&self.request_doc_id)
    }
}

fn blank(value: Option<&str>) -> bool {
    value.is_none_or(|value| value.trim().is_empty())
}

/// Lean `QueuedSteering.steerFolderFits`.
pub(super) fn folder_fits(head: &AgentRequest, input: &RequestInput) -> bool {
    input.cwd.is_none() || input.cwd == head.input.cwd
}

pub(super) fn same_goal_assignment(head: &AgentRequest, row: &AgentRequestRow) -> bool {
    match (
        head.input.goal_assignment.as_ref(),
        row.input
            .as_ref()
            .and_then(|input| input.goal_assignment.as_ref()),
    ) {
        (None, None) => true,
        (Some(head_reference), Some(candidate_reference)) => {
            row.doc_id.as_deref().is_some_and(|doc| {
                head_reference.continuation(&head.doc_id) == candidate_reference.continuation(doc)
            })
        }
        _ => false,
    }
}

pub fn heads_user_turn(head: &AgentRequest) -> bool {
    head.purpose == RequestPurpose::Normal
        && head.execution_origin.as_deref() == Some(ExecutionOrigin::Interactive.as_str())
        && head.input.goal_continuation.is_none()
        && head.input.queue.as_ref().is_none_or(|queue| {
            queue.source == QueueSource::User && queue.policy == QueuePolicy::Append
        })
        && blank(head.caused_by_trigger_id.as_deref())
        && blank(head.caused_by_source_doc_id.as_deref())
        && blank(head.caused_by_parent_tool_call_doc_id.as_deref())
}

pub(crate) fn folded_request_doc_id(key: &str) -> Option<&str> {
    key.strip_prefix("folded:").filter(|doc| !doc.is_empty())
}

#[derive(Debug, Clone)]
#[cfg(feature = "embedded-node")]
pub struct FoldedConsumption {
    pub(crate) folded_request_doc_id: String,
    pub(crate) head_request_id: String,
    pub(crate) head_doc_id: String,
    pub(crate) node_did: String,
    head: AgentRequest,
    selected_at_claim: bool,
    client_admission: Option<(
        AgentRequest,
        crate::request::admission::ClientClaimAdmission,
    )>,
    verification_required: bool,
    verified: bool,
}

#[cfg(feature = "embedded-node")]
impl FoldedConsumption {
    pub(crate) fn for_key(
        head: &AgentRequest,
        key: &str,
        selected: &[FoldedInput],
    ) -> Option<Self> {
        folded_request_doc_id(key).map(|folded| Self {
            folded_request_doc_id: folded.to_owned(),
            head_request_id: head.request_id.clone(),
            head_doc_id: head.doc_id.clone(),
            node_did: head.node_did.clone(),
            head: head.clone(),
            selected_at_claim: selected.iter().any(|entry| entry.request_doc_id == folded),
            client_admission: None,
            verification_required: false,
            verified: false,
        })
    }

    pub(crate) fn bind_client_admission(
        &mut self,
        request: AgentRequest,
        admission: crate::request::admission::ClientClaimAdmission,
    ) {
        self.client_admission = Some((request, admission));
    }

    pub(crate) fn require_verification(&mut self) {
        self.verification_required = true;
    }

    pub(crate) fn mark_verified(&mut self) {
        self.verified = true;
    }
}

fn folds_into(
    head: &AgentRequest,
    row: &AgentRequestRow,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    let Some(input) = row.input.as_ref() else {
        return false;
    };
    let queued_user = input.queue.as_ref().is_some_and(|queue| {
        queue.source == QueueSource::User
            && queue.policy == QueuePolicy::Append
            && queue.delivery == gents_protocol::request_input::QueueDelivery::Steer
            && queue.key.is_none()
            && !blank(queue.queued_after_request_id.as_deref())
            && queue.interrupted_request_id.is_none()
            && queue.background_completion_wake_version.is_none()
    });
    let unexpired = matches!(
        crate::request::lifecycle::parse_valid_until(row.valid_until.as_deref(), now),
        crate::request::lifecycle::TtlOutcome::NotSet
            | crate::request::lifecycle::TtlOutcome::Live(_)
    );
    queued_user
        && unexpired
        && row.lifecycle_state == Some(RequestLifecycleState::Pending)
        && row.purpose == Some(RequestPurpose::Normal)
        && row.execution_origin.as_deref() == Some(ExecutionOrigin::Interactive.as_str())
        && row.node_did.as_deref() == Some(head.node_did.as_str())
        && row.session_id.as_deref() == Some(head.session_id.as_str())
        && row.requester_did == head.requester_did
        && row.agent_did.as_deref() == Some(head.agent_did.as_str())
        && folder_fits(head, input)
        && input.selected_skill_ids == head.input.selected_skill_ids
        && input.unrestricted_run == head.input.unrestricted_run
        && input.withhold_ask == head.input.withhold_ask
        && input.question_reply.is_none()
        && input.initial_title.is_none()
        && input.goal_continuation.is_none()
        && same_goal_assignment(head, row)
        && row.workspace_id == head.workspace_id
        && row.workspace_owner_node_did == head.workspace_owner_node_did
        && row.workspace_authority == head.workspace_authority
        && row.workspace_seal_hash == head.workspace_seal_hash
        && row.execution_generation.is_none()
        && blank(row.retry_parent_request.as_deref())
        && blank(row.caused_by_trigger_id.as_deref())
        && blank(row.caused_by_source_doc_id.as_deref())
        && blank(row.caused_by_parent_tool_call_doc_id.as_deref())
        && input.has_authored_input(row.content.as_deref().unwrap_or_default())
}

#[cfg(feature = "embedded-node")]
pub async fn fold_candidates(
    node: &std::sync::Arc<EmbeddedNode>,
    head: &AgentRequest,
) -> Result<Vec<AgentRequest>> {
    if !heads_user_turn(head) {
        return Ok(Vec::new());
    }
    let rows = gents_store::config_client::ConfigAccess::transact_local_readonly(
        node,
        Some(identity::Did::new(head.agent_did.clone())?),
        "queue.fold_candidates",
        |txn| {
            Box::pin(async move {
                super::intake::pending_rows_in_txn(txn, &head.node_did, &head.session_id).await
            })
        },
    )
    .await?;
    let now = chrono::Utc::now();
    rows.into_iter()
        .filter(|row| row.doc_id.as_deref() != Some(head.doc_id.as_str()))
        .filter(|row| folds_into(head, row, now))
        .map(|row| AgentRequest::try_from(row).map_err(anyhow::Error::from))
        .collect()
}

#[cfg(feature = "embedded-node")]
pub(crate) async fn select_fold_in_claim_txn(
    txn: &ConfigApplyTxn<'_>,
    head: &AgentRequest,
    admitted: &[String],
    claimed_at: &str,
) -> Result<Vec<FoldedInput>> {
    if admitted.is_empty() || !heads_user_turn(head) {
        return Ok(Vec::new());
    }
    let (rows, unreadable) =
        super::intake::pending_queue_in_txn(txn, &head.node_did, &head.session_id).await?;
    let rows: Vec<AgentRequestRow> = rows
        .into_iter()
        .filter(|row| row.doc_id.as_deref() != Some(head.doc_id.as_str()))
        .collect();
    let mut doc_ids = vec![head.doc_id.clone()];
    for row in &rows {
        doc_ids.push(
            row.doc_id
                .clone()
                .context("pending AgentRequest row is missing _docID")?,
        );
    }
    doc_ids.extend(unreadable);
    let order =
        crate::request::lifecycle::arrival_order::request_arrival_order(txn, &doc_ids).await?;
    let Some(head_position) = order.iter().position(|doc| doc == &head.doc_id) else {
        return Ok(Vec::new());
    };
    // An unarrived row leaves the run's contiguity unprovable.
    if order.len() != doc_ids.len() {
        return Ok(Vec::new());
    }
    let by_doc: rapidhash::RapidHashMap<&str, &AgentRequestRow> = rows
        .iter()
        .filter_map(|row| row.doc_id.as_deref().map(|doc| (doc, row)))
        .collect();
    let now = chrono::DateTime::parse_from_rfc3339(claimed_at)
        .context("claim time is not RFC 3339")?
        .with_timezone(&chrono::Utc);
    let mut selected = Vec::new();
    for doc in &order[head_position + 1..] {
        let Some(row) = by_doc.get(doc.as_str()) else {
            break;
        };
        if !admitted.contains(doc) || !folds_into(head, row, now) {
            break;
        }
        selected.push(FoldedInput {
            request_doc_id: doc.clone(),
            request_id: row.request_id.clone(),
            content: row.content.clone().unwrap_or_default(),
            input: row.input.clone().unwrap_or_default(),
        });
    }
    Ok(selected)
}

#[cfg(feature = "embedded-node")]
pub(crate) async fn consume_folded_in_txn(
    txn: &ConfigApplyTxn<'_>,
    consumption: &FoldedConsumption,
    published_at: &str,
    expected: &gents_protocol::message::Message,
) -> Result<()> {
    let (rows, unreadable) = super::intake::pending_queue_in_txn(
        txn,
        &consumption.head.node_did,
        &consumption.head.session_id,
    )
    .await?;
    let mut ids = rows
        .iter()
        .map(|row| {
            row.doc_id
                .clone()
                .context("pending input lacks physical identity")
        })
        .collect::<Result<Vec<_>>>()?;
    ids.extend(unreadable);
    if consumption.selected_at_claim {
        ids.push(consumption.head_doc_id.clone());
    }
    let order = crate::request::lifecycle::arrival_order::request_arrival_order(txn, &ids).await?;
    anyhow::ensure!(
        order.len() == ids.len(),
        "pending input arrival order is incomplete"
    );
    let first_id = if consumption.selected_at_claim {
        order
            .iter()
            .position(|id| id == &consumption.head_doc_id)
            .and_then(|index| order.get(index + 1))
    } else {
        None
    };
    let now = chrono::Utc::now();
    let first = if consumption.selected_at_claim {
        first_id.and_then(|id| rows.iter().find(|row| row.doc_id.as_ref() == Some(id)))
    } else {
        let ordered = order
            .iter()
            .map(|id| {
                rows.iter()
                    .find(|row| row.doc_id.as_ref() == Some(id))
                    .cloned()
                    .unwrap_or_else(|| super::intake::unreadable_marker(id.clone()))
            })
            .collect::<Vec<_>>();
        super::intake::steering_boundary(&consumption.head, &ordered, now)
            .and_then(|candidate| rows.iter().find(|row| row.doc_id == candidate.doc_id))
    };
    let Some(row) = first else {
        return Err(PendingInputChanged.into());
    };
    let selected = if consumption.selected_at_claim {
        folds_into(&consumption.head, row, now)
    } else {
        super::intake::steering_compatible(&consumption.head, row, now)
    };
    if row.doc_id.as_deref() != Some(consumption.folded_request_doc_id.as_str())
        || !selected
        || expected
            != &row
                .input
                .as_ref()
                .unwrap_or(&RequestInput::default())
                .authored_message(row.content.as_deref().unwrap_or_default())?
    {
        return Err(PendingInputChanged.into());
    }
    if consumption.verification_required && !consumption.verified {
        return Err(PendingInputChanged.into());
    }
    if let Some((request, admission)) = consumption.client_admission.as_ref() {
        if request.doc_id != consumption.folded_request_doc_id
            || !matches!(
                admission.authorize_in_txn(txn, request).await?,
                crate::request::admission::ClientClaimAuthorization::Allowed
            )
        {
            return Err(PendingInputChanged.into());
        }
    } else if row.admission_kind.as_deref() == Some("client") {
        return Err(PendingInputChanged.into());
    }
    use gents_protocol::document_query::{
        fields::agent_request as fields, Filter, Input, Selection, Update,
    };
    let transition =
        RequestLifecycleState::Pending.transition_to(RequestLifecycleState::Superseded)?;
    let mutation = Update::doc(
        consumption.folded_request_doc_id.as_str(),
        Input::new()
            .set(fields::LIFECYCLE_STATE, transition.to().as_str())
            .set(
                fields::SUPERSEDED_BY_REQUEST,
                consumption.head_request_id.as_str(),
            )
            .set(
                fields::SUPERSEDED_BY_REQUEST_DOC_ID,
                consumption.head_doc_id.as_str(),
            )
            .set(fields::FAILURE_REASON, FOLDED_REASON)
            .set(fields::TERMINALIZED_AT, published_at)
            .set(fields::TERMINAL_REDRIVE_ATTEMPTS, 0),
    )
    .filter(
        Filter::eq(fields::DOC_ID, consumption.folded_request_doc_id.as_str())
            .and(Filter::eq(fields::NODE_DID, consumption.node_did.as_str()))
            .and(Filter::eq(
                fields::LIFECYCLE_STATE,
                transition.from().as_str(),
            )),
    )
    .returning(
        Selection::doc_id()
            .field(fields::REQUEST_ID)
            .field(fields::WORKSPACE_ID)
            .field(fields::WORKSPACE_OWNER_NODE_DID),
    )
    .render();
    let response = txn.run(&mutation).await?;
    let updated = response["data"]["update_AgentRequest"]
        .as_array()
        .context("folded input publication omitted affected rows")?;
    if updated.is_empty() {
        return Err(PendingInputChanged.into());
    }
    anyhow::ensure!(
        updated.len() == 1,
        "folded input publication changed multiple rows"
    );
    let request_id = updated[0]["request_id"]
        .as_str()
        .context("folded request receipt omitted request_id")?
        .to_owned();
    crate::request::workspace_binding::release_terminal_writer_binding(txn, &updated[0]).await?;
    crate::request::hooks::points::request_terminal(
        txn,
        &consumption.node_did,
        &consumption.folded_request_doc_id,
        &request_id,
        RequestLifecycleState::Superseded,
        FOLDED_REASON,
        published_at,
    )
    .await?;
    Ok(())
}

#[cfg(feature = "embedded-node")]
pub(crate) async fn ensure_folded_consumed_in_txn(
    txn: &ConfigApplyTxn<'_>,
    consumption: &FoldedConsumption,
) -> Result<()> {
    use gents_protocol::document_query::{
        fields::agent_request as fields, Filter, Query, Selection,
    };
    let query = Query::select(
        Selection::new()
            .field(fields::REQUEST_ID)
            .field(fields::LIFECYCLE_STATE)
            .field(fields::SUPERSEDED_BY_REQUEST_DOC_ID)
            .field(fields::FAILURE_REASON),
    )
    .filter(Filter::eq(
        fields::DOC_ID,
        consumption.folded_request_doc_id.as_str(),
    ))
    .filter(Filter::eq(fields::NODE_DID, consumption.node_did.as_str()))
    .render();
    let response = txn.run(&query).await?;
    let rows: Vec<AgentRequestRow> =
        serde_json::from_value(response["data"]["AgentRequest"].clone())?;
    anyhow::ensure!(
        rows.len() == 1
            && rows[0].lifecycle_state == Some(RequestLifecycleState::Superseded)
            && rows[0].superseded_by_request_doc_id.as_deref()
                == Some(consumption.head_doc_id.as_str())
            && rows[0].failure_reason.as_deref() == Some(FOLDED_REASON),
        "replayed folded publication was not consumed by its request"
    );
    Ok(())
}

/// The inputs claimed with a user turn or steered into it, which its attempts
/// publish again.
pub async fn load_consumed_folded_inputs(
    access: &gents_store::config_client::ConfigAccess,
    head: &AgentRequest,
) -> Result<Vec<FoldedInput>> {
    if !heads_user_turn(head) {
        return Ok(Vec::new());
    }
    load_inputs_folded_into(access, head).await
}

/// Every input absorbed by `head` or by a request it retries, oldest attempt
/// first: a retry continues from their history.
pub async fn load_inputs_folded_into_retry_chain(
    access: &gents_store::config_client::ConfigAccess,
    head: &AgentRequest,
) -> Result<Vec<FoldedInput>> {
    use gents_protocol::document_query::{
        fields::agent_request as fields, Filter, Query, Selection,
    };
    let mut attempts = vec![head.clone()];
    while let Some(parent) = attempts
        .last()
        .and_then(|attempt| attempt.retry_parent_request_doc_id.clone())
    {
        anyhow::ensure!(
            attempts.iter().all(|attempt| attempt.doc_id != parent),
            "retry parent chain contains a cycle"
        );
        let query = Query::select(Selection::doc_id().field(fields::RETRY_PARENT_REQUEST_DOC_ID))
            .filter(Filter::eq(fields::DOC_ID, parent.as_str()))
            .filter(Filter::eq(fields::NODE_DID, head.node_did.as_str()))
            .filter(Filter::eq(fields::SESSION_ID, head.session_id.as_str()))
            .render();
        let response = access.read(&query).await?;
        // A retry into another session starts without the parent's history.
        let Some(row) = response["data"]["AgentRequest"]
            .as_array()
            .context("retried request query omitted rows")?
            .first()
        else {
            break;
        };
        let mut attempt = head.clone();
        attempt.doc_id = parent;
        attempt.retry_parent_request_doc_id = row["retry_parent_request_doc_id"]
            .as_str()
            .map(str::to_owned);
        attempts.push(attempt);
    }
    let mut inputs = Vec::new();
    for attempt in attempts.iter().rev() {
        inputs.extend(load_inputs_folded_into(access, attempt).await?);
    }
    Ok(inputs)
}

/// Every input `head` has absorbed so far, whatever kind of request it is, in
/// arrival order.
///
/// Reads as the claimed Agent through `access`, which carries its managed
/// signer: the arrival read runs in a local write transaction, and a local
/// non-node transaction without that signer is refused.
pub async fn load_inputs_folded_into(
    access: &gents_store::config_client::ConfigAccess,
    head: &AgentRequest,
) -> Result<Vec<FoldedInput>> {
    use gents_protocol::document_query::{
        fields::agent_request as fields, filed_under_session, Filter, Query, Selection,
    };
    let query = Query::select(
        Selection::doc_id()
            .field(fields::REQUEST_ID)
            .field(fields::REQUESTER_DID)
            .field(fields::CONTENT),
    )
    .filter(Filter::eq(fields::NODE_DID, head.node_did.as_str()))
    .filter(Filter::eq(fields::SESSION_ID, head.session_id.as_str()))
    .filter(filed_under_session(&head.node_did, &head.session_id))
    .filter(Filter::eq(
        fields::SUPERSEDED_BY_REQUEST_DOC_ID,
        head.doc_id.as_str(),
    ))
    .filter(Filter::eq(
        fields::LIFECYCLE_STATE,
        RequestLifecycleState::Superseded.as_str(),
    ))
    .filter(Filter::eq(fields::FAILURE_REASON, FOLDED_REASON))
    .render();
    anyhow::ensure!(
        access.actor_did().as_deref() == Some(head.agent_did.as_str()),
        "folded inputs are read by the claimed Agent"
    );
    let observed = access.read(&query).await?;
    let rows: Vec<AgentRequestRow> =
        serde_json::from_value(observed["data"]["AgentRequest"].clone())
            .context("decode folded requests")?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let query = &query;
    access
        .transact_readonly("lifecycle.load_folded_inputs", move |txn| {
            Box::pin(async move {
                let response = txn.run(query).await?;
                let rows: Vec<AgentRequestRow> =
                    serde_json::from_value(response["data"]["AgentRequest"].clone())
                        .context("decode folded requests")?;
                let mut by_doc = rapidhash::RapidHashMap::default();
                for row in rows {
                    anyhow::ensure!(
                        row.requester_did == head.requester_did,
                        "folded request {} crossed its claimed request's requester",
                        row.request_id
                    );
                    let doc = row
                        .doc_id
                        .clone()
                        .context("folded AgentRequest row is missing _docID")?;
                    by_doc.insert(doc, row);
                }
                let docs = by_doc.keys().cloned().collect::<Vec<_>>();
                let order =
                    crate::request::lifecycle::arrival_order::request_arrival_order(txn, &docs)
                        .await?;
                anyhow::ensure!(
                    order.len() == docs.len(),
                    "folded requests of {} lack a queue arrival",
                    head.request_id
                );
                order
                    .into_iter()
                    .map(|doc| {
                        let row = by_doc.remove(&doc).context("folded arrival is ambiguous")?;
                        Ok(FoldedInput {
                            request_doc_id: doc,
                            request_id: row.request_id,
                            content: row.content.unwrap_or_default(),
                            input: row.input.unwrap_or_default(),
                        })
                    })
                    .collect()
            })
        })
        .await
}
