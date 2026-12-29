use super::*;
use anyhow::Context;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::AgentRequestRow;

const CLAIM_QUEUE_PAGE_SIZE: usize = 64;

#[derive(serde::Deserialize)]
struct QueueReceipt {
    #[serde(rename = "_docID")]
    doc_id: String,
    request_id: String,
    #[serde(default)]
    fire_key: String,
    trigger_id: String,
    queued_serial: bool,
    filed_under: Option<gents_protocol::row::FiledSession>,
}

impl QueueReceipt {
    fn queue_trigger_key(&self) -> String {
        gents_protocol::trigger_delivery::FireIdentity::parse_fire_key(&self.fire_key)
            .map(|identity| identity.trigger_id)
            .unwrap_or_else(|| self.trigger_id.clone())
    }
}

fn doc_id_seek_filter(seen: &[String]) -> String {
    if seen.is_empty() {
        String::new()
    } else {
        let excluded =
            gents_store::graphql::graphql_string_list_literal(seen.iter().map(String::as_str));
        format!(", _docID: {{ _nin: {excluded} }}")
    }
}

impl RequestLifecycle {
    pub(super) async fn request_view(&self) -> Result<Option<AgentRequestRow>> {
        request_view(&self.node, &self.actor_did()?, &self.request.doc_id).await
    }

    /// The row's lifecycle state as it is now, for diagnostics about a refusal.
    pub async fn observed_lifecycle_state(&self) -> Result<Option<RequestLifecycleState>> {
        Ok(self
            .request_view()
            .await?
            .and_then(|row| row.lifecycle_state))
    }
}

pub(super) async fn request_view(
    node: &std::sync::Arc<EmbeddedNode>,
    actor: &identity::Did,
    request_doc_id: &str,
) -> Result<Option<AgentRequestRow>> {
    use gents_protocol::document_query::{
        fields::agent_request as request, Filter, Query, Selection,
    };
    let query = Query::select(
        Selection::new()
            .field(request::REQUEST_ID)
            .field(request::LIFECYCLE_STATE)
            .field(request::BACKEND_ID)
            .field(request::EXECUTION_GENERATION)
            .field(request::EXECUTION_LEASE_EXPIRES_AT)
            .field(request::EXECUTION_ORIGIN)
            .field(request::FAILURE_REASON)
            .field(request::TERMINAL_OUTPUT),
    )
    .filter(Filter::eq(request::DOC_ID, request_doc_id))
    .limit(1)
    .render();

    let response = gents_store::config_client::ConfigAccess::local_as(node.clone(), actor.clone())
        .read(&query)
        .await?;
    let data = response
        .get("data")
        .and_then(serde_json::Value::as_object)
        .context("request status response omitted data")?;
    let rows: Vec<AgentRequestRow> = match data.get("AgentRequest") {
        None | Some(serde_json::Value::Null) => Vec::new(),
        Some(rows) => serde_json::from_value(rows.clone()).context("decode request status")?,
    };

    Ok(rows.into_iter().next())
}

/// The read is a filtered read the store does not validate; the claim it
/// decides is fenced by the claim's own writes, the request CAS and the
/// session projection every claim writes (`TransactionFence.commonWrite`).
pub async fn claim_queue_allows(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    request: &AgentRequest,
) -> Result<bool> {
    let owner = escape_graphql_string(&request.node_did);
    let nonterminal = RequestLifecycleState::graphql_list(
        RequestLifecycleState::ALL
            .into_iter()
            .filter(|state| !state.is_terminal()),
    );
    let candidate = {
        use gents_protocol::document_query::{
            fields::agent_request as fields, filed_under_session, Filter, Query, Selection,
        };
        Query::select(
            Selection::doc_id()
                .field(fields::REQUEST_ID)
                .field(fields::SESSION_ID)
                .field(fields::LIFECYCLE_STATE),
        )
        .filter(Filter::eq(fields::DOC_ID, &request.doc_id))
        .filter(Filter::eq(fields::NODE_DID, &request.node_did))
        .filter(filed_under_session(&request.node_did, &request.session_id))
        .filter(Filter::eq(fields::PURPOSE, "normal"))
        .filter(Filter::any_of(
            fields::LIFECYCLE_STATE,
            RequestLifecycleState::ALL
                .into_iter()
                .filter(|state| !state.is_terminal())
                .map(RequestLifecycleState::as_str),
        ))
        .limit(1)
        .render()
    };
    let response = txn.run_local_response(&candidate).await?;
    let Some(candidate_row) =
        gents_store::graphql::first_row::<AgentRequestRow>(&response, "AgentRequest")?
    else {
        return Ok(false);
    };
    if candidate_row.lifecycle_state != Some(RequestLifecycleState::Pending) {
        return Ok(false);
    }
    let candidate_request_id = candidate_row.request_id.clone();
    if candidate_row.session_id.as_deref() != Some(request.session_id.as_str()) {
        return Ok(false);
    }
    let session_filter = format!(
        r#"session_id: {{ _eq: "{session}" }}, filed_under: {{ node_did: {{ _eq: "{owner}" }}, session_id: {{ _eq: "{session}" }} }}"#,
        session = escape_graphql_string(&request.session_id),
    );
    let mut session_requests = Vec::new();
    let mut seen_session_docs = Vec::new();
    loop {
        let seek = doc_id_seek_filter(&seen_session_docs);
        let response = txn
            .execute_local_response(&format!(
                r#"{{ AgentRequest(filter: {{ node_did: {{ _eq: "{owner}" }}, purpose: {{ _eq: "normal" }}, lifecycle_state: {{ _in: {nonterminal} }}, {session_filter}{seek} }}, order: [{{ _docID: ASC }}], limit: {limit}) {{ _docID request_id node_did session_id filed_under {{ node_did session_id }} lifecycle_state }} }}"#,
                limit = CLAIM_QUEUE_PAGE_SIZE + 1,
            ))
            .await?;
        let mut page: Vec<AgentRequestRow> = serde_json::from_value(
            response
                .data
                .as_ref()
                .and_then(|data| data.get("AgentRequest"))
                .cloned()
                .context("claim session request page omitted rows")?,
        )
        .context("decode claim session request page")?;
        let more = page.len() > CLAIM_QUEUE_PAGE_SIZE;
        page.truncate(CLAIM_QUEUE_PAGE_SIZE);
        let mut advanced = false;
        for row in page {
            let doc_id = row
                .doc_id
                .clone()
                .context("claim session request row omitted _docID")?;
            seen_session_docs.push(doc_id);
            session_requests.push(row);
            advanced = true;
        }
        if !more || !advanced {
            break;
        }
    }

    let session_receipts =
        claim_receipts_for_requests(txn, &request.node_did, &session_requests).await?;

    let candidate_receipt = session_receipts.get(candidate_request_id.as_str());
    let serial_trigger = candidate_receipt
        .filter(|receipt| receipt.queued_serial)
        .map(|receipt| (receipt.trigger_id.clone(), receipt.doc_id.clone()));

    let mut observations = Vec::with_capacity(session_requests.len());
    let mut observation_by_doc = rapidhash::RapidHashMap::with_capacity_and_hasher(
        session_requests.len(),
        Default::default(),
    );
    for row in &session_requests {
        let observation = claim_observation(
            row,
            &request.node_did,
            session_receipts.get(row.request_id.as_str()),
        );
        observation_by_doc.insert(observation.document.clone(), observations.len());
        observations.push(observation);
    }

    if let Some((trigger_id, candidate_receipt_doc)) = serial_trigger {
        let admitted_by = fire_owners(txn, &[candidate_receipt_doc])
            .await?
            .into_values()
            .next();
        let trigger = escape_graphql_string(&trigger_id);
        let mut seen_trigger_docs = Vec::new();
        loop {
            let seek = doc_id_seek_filter(&seen_trigger_docs);
            let response = txn
                .execute_local_response(&format!(
                    r#"{{ AgentRequest(filter: {{ node_did: {{ _eq: "{owner}" }}, caused_by_trigger_id: {{ _eq: "{trigger}" }}, purpose: {{ _eq: "normal" }}, lifecycle_state: {{ _in: {nonterminal} }}{seek} }}, order: [{{ _docID: ASC }}], limit: {limit}) {{ _docID request_id node_did session_id filed_under {{ node_did session_id }} lifecycle_state }} }}"#,
                    limit = CLAIM_QUEUE_PAGE_SIZE + 1,
                ))
                .await?;
            let mut request_page: Vec<AgentRequestRow> = serde_json::from_value(
                response
                    .data
                    .as_ref()
                    .and_then(|data| data.get("AgentRequest"))
                    .cloned()
                    .context("claim trigger request page omitted rows")?,
            )
            .context("decode claim trigger request page")?;
            let more = request_page.len() > CLAIM_QUEUE_PAGE_SIZE;
            request_page.truncate(CLAIM_QUEUE_PAGE_SIZE);
            let mut advanced = false;
            for row in &request_page {
                let doc_id = row
                    .doc_id
                    .clone()
                    .context("claim trigger request row omitted _docID")?;
                seen_trigger_docs.push(doc_id);
                advanced = true;
            }
            request_page.retain(|row| !row.names_another_session());
            let receipt_by_request =
                claim_receipts_for_requests(txn, &request.node_did, &request_page).await?;
            let receipt_docs = receipt_by_request
                .values()
                .map(|receipt| receipt.doc_id.clone())
                .collect::<Vec<_>>();
            let receipt_owners = fire_owners(txn, &receipt_docs).await?;
            for row in request_page {
                let Some(receipt) = receipt_by_request.get(row.request_id.as_str()) else {
                    continue;
                };
                if admitted_by.is_none()
                    || receipt_owners.get(receipt.doc_id.as_str()) != admitted_by.as_ref()
                {
                    continue;
                }
                let document = row.doc_id.clone().unwrap_or_default();
                if let Some(index) = observation_by_doc.get(document.as_str()).copied() {
                    observations[index].trigger = receipt.queue_trigger_key();
                    observations[index].serial = receipt.queued_serial;
                    observations[index].receipt = true;
                } else {
                    let observation = claim_observation(&row, &request.node_did, Some(receipt));
                    observation_by_doc.insert(observation.document.clone(), observations.len());
                    observations.push(observation);
                }
            }

            if !more || !advanced {
                break;
            }
        }
    }

    let Some(candidate) = observations
        .iter()
        .find(|row| row.document == request.doc_id)
        .cloned()
    else {
        return Ok(false);
    };
    observations
        .retain(|row| crate::request::lifecycle::arrival_order::claim_conflict(&candidate, row));
    let doc_ids = observations
        .iter()
        .map(|row| row.document.clone())
        .collect::<Vec<_>>();
    let order =
        crate::request::lifecycle::arrival_order::request_arrival_order(txn, &doc_ids).await?;
    let positions = order
        .iter()
        .enumerate()
        .map(|(index, id)| (id.as_str(), index as u64))
        .collect::<rapidhash::RapidHashMap<_, _>>();
    for row in &mut observations {
        row.arrival = positions.get(row.document.as_str()).copied();
    }
    let candidate = observations
        .iter()
        .find(|row| row.document == request.doc_id)
        .unwrap();
    Ok(crate::request::lifecycle::arrival_order::observed_claim_allowed(candidate, &observations))
}

/// The actor that admitted each fire: a Trigger's fires share a serial queue
/// only with fires the same actor admitted, so a receipt filed by anyone else
/// holds no place in it.
async fn fire_owners(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    fire_docs: &[String],
) -> Result<rapidhash::RapidHashMap<String, identity::Did>> {
    if fire_docs.is_empty() {
        return Ok(rapidhash::RapidHashMap::default());
    }
    Ok(txn
        .document_owners("TriggerFire", fire_docs)
        .await?
        .into_iter()
        .filter_map(|observed| Some((observed.doc_id, observed.owner?)))
        .collect())
}

/// The fire receipt of each request, among receipts filed under the request's
/// own session.
async fn claim_receipts_for_requests(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    owner_did: &str,
    requests: &[AgentRequestRow],
) -> Result<rapidhash::RapidHashMap<String, QueueReceipt>> {
    let owner = escape_graphql_string(owner_did);
    let mut receipts = rapidhash::RapidHashMap::default();
    let mut session_by_request = rapidhash::RapidHashMap::default();
    let mut request_ids = Vec::with_capacity(requests.len());
    for row in requests {
        if session_by_request
            .insert(row.request_id.as_str(), row.session_id.as_deref())
            .is_none()
        {
            request_ids.push(row.request_id.as_str());
        }
    }
    for request_batch in request_ids.chunks(CLAIM_QUEUE_PAGE_SIZE) {
        let ids = gents_store::graphql::graphql_string_list_literal(request_batch.iter().copied());
        let mut seen_docs = Vec::new();
        loop {
            let seek = doc_id_seek_filter(&seen_docs);
            let response = txn
                .execute_local_response(&format!(
                    r#"{{ TriggerFire(filter: {{ owner_did: {{ _eq: "{owner}" }}, request_id: {{ _in: {ids} }}{seek} }}, order: [{{ _docID: ASC }}], limit: {limit}) {{ _docID request_id fire_key trigger_id queued_serial filed_under {{ node_did session_id }} }} }}"#,
                    limit = CLAIM_QUEUE_PAGE_SIZE + 1,
                ))
                .await?;
            let mut page: Vec<QueueReceipt> = serde_json::from_value(
                response
                    .data
                    .as_ref()
                    .and_then(|data| data.get("TriggerFire"))
                    .cloned()
                    .context("claim receipt page omitted rows")?,
            )
            .context("decode claim receipt page")?;
            let more = page.len() > CLAIM_QUEUE_PAGE_SIZE;
            page.truncate(CLAIM_QUEUE_PAGE_SIZE);
            let mut advanced = false;
            for receipt in page {
                seen_docs.push(receipt.doc_id.clone());
                advanced = true;
                let session = session_by_request
                    .get(receipt.request_id.as_str())
                    .copied()
                    .flatten();
                if receipt
                    .filed_under
                    .as_ref()
                    .is_some_and(|filed| filed.is(Some(owner_did), session))
                {
                    receipts.insert(receipt.request_id.clone(), receipt);
                }
            }
            if !more || !advanced {
                break;
            }
        }
    }
    Ok(receipts)
}

fn claim_observation(
    row: &AgentRequestRow,
    owner: &str,
    receipt: Option<&QueueReceipt>,
) -> crate::request::lifecycle::arrival_order::ClaimObservation {
    crate::request::lifecycle::arrival_order::ClaimObservation {
        document: row.doc_id.clone().unwrap_or_default(),
        owner: owner.to_owned(),
        session: row.session_id.clone().unwrap_or_default(),
        trigger: receipt
            .map(QueueReceipt::queue_trigger_key)
            .unwrap_or_default(),
        serial: receipt.is_some_and(|r| r.queued_serial),
        receipt: receipt.is_some(),
        arrival: None,
        running: row
            .lifecycle_state
            .is_some_and(RequestLifecycleState::is_unsettled_execution),
        terminal: row
            .lifecycle_state
            .is_none_or(RequestLifecycleState::is_terminal),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_followup_admission_matches_lean() {
        use crate::request::lifecycle::arrival_order::observed_claim_allowed;
        use gents_lean_vocab::families::triggers_durable_session_followup_allowed as family;

        let observed = |id: &str, state, position| {
            let row = AgentRequestRow {
                doc_id: Some(id.into()),
                session_id: Some("session".into()),
                lifecycle_state: Some(state),
                ..Default::default()
            };
            let mut observation = claim_observation(&row, "node", None);
            observation.arrival = Some(position);
            observation
        };
        let next = observed("next", RequestLifecycleState::Pending, 2);
        for case in family::cases::<RequestLifecycleState>() {
            let first = observed("first", case.input.earlier, 1);
            case.check(observed_claim_allowed(&next, &[first]));
        }
    }

    #[test]
    fn a_parked_or_resuming_row_is_running_in_the_claim_gate() {
        for state in RequestLifecycleState::ALL {
            let row = AgentRequestRow {
                lifecycle_state: Some(state),
                ..Default::default()
            };
            assert_eq!(
                claim_observation(&row, "owner", None).running,
                matches!(
                    state,
                    RequestLifecycleState::Claimed
                        | RequestLifecycleState::Processing
                        | RequestLifecycleState::WaitingForBackend
                        | RequestLifecycleState::ResumingBackend
                ),
                "{state}"
            );
        }
    }
}
