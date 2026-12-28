use std::collections::BTreeSet;

use anyhow::{Context, Result};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use serde_json::Value;

use crate::runtime::agent::loop_stream::TaggedMessage;
use gents_store::config_client::ConfigAccess;
#[cfg(test)]
use gents_store::graphql::escape_graphql_string;

mod notice;

pub(in crate::runtime::agent::daemon) use notice::project_history;

fn current_keys(claimed: &[String], acknowledged: &[String]) -> Vec<String> {
    let acknowledged = acknowledged.iter().collect::<BTreeSet<_>>();
    claimed
        .iter()
        .filter(|key| !acknowledged.contains(key))
        .cloned()
        .collect()
}

/// Lean `CurrentInput.wakeEntry`. The caller persists only its authored
/// prompt; these notification rows already have their canonical publications.
pub(super) fn project(
    history: Vec<TaggedMessage>,
    notifications: &[TaggedMessage],
) -> Vec<TaggedMessage> {
    let headers = notifications
        .iter()
        .filter_map(|row| row.physical_header.as_deref())
        .collect::<BTreeSet<_>>();
    history
        .into_iter()
        .filter(|row| {
            !row.physical_header
                .as_deref()
                .is_some_and(|header| headers.contains(header))
        })
        .chain(notifications.iter().cloned())
        .collect()
}

fn rows<'a>(response: &'a Value, collection: &str) -> Result<&'a [Value]> {
    response["data"][collection]
        .as_array()
        .map(Vec::as_slice)
        .with_context(|| format!("wake input query omitted {collection}"))
}

fn receipt_keys(row: &Value) -> Result<Vec<String>> {
    gents_session::request::lifecycle::notification_receipt_keys(
        row["background_completion_notification_keys_json"]
            .as_str()
            .context("wake claim lacks its notification receipt")?,
    )
}

pub(super) async fn load(
    access: &ConfigAccess,
    request: &crate::AgentRequest,
    cutoff: Option<u32>,
) -> Result<Vec<TaggedMessage>> {
    gents_store::config_client::ensure_access_for_runtime_path(
        access,
        &request.node_did,
        gents_store::config_client::RuntimePath::WakeInputLoad,
    )?;
    let Some(cutoff) = cutoff else {
        return Ok(Vec::new());
    };
    let notifications = access
        .transact_readonly("request.wake_input", |txn| {
            Box::pin(async move {
                let mut assignments = gents_observe::goal::load_request_assignment_scopes(
                    txn,
                    &request.node_did,
                    &request.session_id,
                )
                .await?;
                let validate_wake = |row: &gents_protocol::row::AgentRequestRow| -> Result<()> {
                    anyhow::ensure!(
                        row.input.as_ref().is_some_and(
                            gents_session::request::lifecycle::is_background_completion_request
                        ),
                        "notification receipt does not belong to a background wake"
                    );
                    gents_store::identity::request_receipt::verify_runtime_local_control_receipt(
                        row,
                        &request.node_did,
                        row.caused_by_parent_request_id
                            .as_deref()
                            .context("background wake receipt has no signed parent")?,
                        request
                            .requester_did
                            .as_deref()
                            .unwrap_or(&request.node_did),
                    )?;
                    Ok(())
                };
                validate_wake(assignments.request(&request.doc_id)?)?;
                assignments.scope(&request.doc_id).await?;
                let response = {
                    use gents_protocol::document_query::{
                        fields::agent_request as fields, session_scope, Filter, Query, QuerySet,
                        Selection,
                    };
                    let current_query = Query::select(
                        Selection::new()
                            .field(fields::BACKGROUND_COMPLETION_NOTIFICATION_KEYS_JSON),
                    )
                    .filter(session_scope(
                        &request.node_did,
                        &request.session_id,
                        request.requester_did.as_deref(),
                    ))
                    .filter(Filter::eq(fields::DOC_ID, &request.doc_id))
                    .filter(Filter::eq(
                        fields::BACKGROUND_COMPLETION_INPUT_THROUGH_SEQUENCE,
                        cutoff,
                    ))
                    .limit(1);
                    let acknowledged_query = Query::select(
                        Selection::doc_id()
                            .field(fields::BACKGROUND_COMPLETION_INPUT_THROUGH_SEQUENCE)
                            .field(fields::BACKGROUND_COMPLETION_NOTIFICATION_KEYS_JSON),
                    )
                    .filter(session_scope(
                        &request.node_did,
                        &request.session_id,
                        request.requester_did.as_deref(),
                    ))
                    .filter(Filter::ne(fields::DOC_ID, &request.doc_id))
                    .filter(Filter::eq(
                        fields::LIFECYCLE_STATE,
                        RequestLifecycleState::Completed.as_str(),
                    ))
                    .filter(Filter::not_null(
                        fields::BACKGROUND_COMPLETION_NOTIFICATION_KEYS_JSON,
                    ))
                    .filter(Filter::le(
                        fields::BACKGROUND_COMPLETION_INPUT_THROUGH_SEQUENCE,
                        cutoff,
                    ));
                    let rendered = QuerySet::new()
                        .root("current", &current_query)
                        .root("acknowledged", &acknowledged_query)
                        .render();
                    txn.run(&rendered).await?
                };
                let current = rows(&response, "current")?
                    .first()
                    .context("current wake claim receipt is unavailable")?;
                let claimed = receipt_keys(current)?;
                if claimed.is_empty() {
                    return Ok(Vec::new());
                }
                let mut acknowledged = rapidhash::RapidHashMap::<String, u64>::default();
                for receipt in rows(&response, "acknowledged")? {
                    let keys = receipt_keys(receipt)?;
                    if !keys.iter().any(|key| claimed.contains(key)) {
                        continue;
                    }
                    let receipt_doc = receipt["_docID"]
                        .as_str()
                        .context("completed wake receipt has no physical request")?;
                    validate_wake(assignments.request(receipt_doc)?)?;
                    assignments.scope(receipt_doc).await?;
                    let through = receipt["background_completion_input_through_sequence"]
                        .as_u64()
                        .context("completed wake receipt lacks its revision cutoff")?;
                    for key in keys {
                        acknowledged
                            .entry(key)
                            .and_modify(|prior| *prior = (*prior).max(through))
                            .or_insert(through);
                    }
                }
                let keys = &claimed;
                let mut headers = Vec::new();
                for batch in keys.chunks(128) {
                    let response = {
                        use gents_protocol::document_query::{
                            fields::agent_message as message, session_scope, Filter, Query,
                            Selection,
                        };
                        let rendered = Query::select(Selection::owned(
                            gents_protocol::output::rows::AGENT_MESSAGE_FIELDS,
                        ))
                        .filter(session_scope(
                            &request.node_did,
                            &request.session_id,
                            request.requester_did.as_deref(),
                        ))
                        .filter(Filter::le(message::SEQUENCE, cutoff))
                        .filter(Filter::any_of(
                            message::MESSAGE_KEY,
                            batch.iter().map(String::as_str),
                        ))
                        .render();
                        txn.run(&rendered).await?
                    };
                    headers.extend(
                        rows(&response, "AgentMessage")?
                            .iter()
                            .map(|row| {
                                gents_protocol::output::rows::decode_transcript_message_row(row)
                                    .map_err(anyhow::Error::from)
                            })
                            .collect::<Result<Vec<_>>>()?,
                    );
                }
                anyhow::ensure!(
                    headers.len() == keys.len()
                        && headers
                            .iter()
                            .map(|row| &row.message.message_key)
                            .collect::<BTreeSet<_>>()
                            .len()
                            == keys.len(),
                    "current wake notifications are missing or ambiguous"
                );
                headers.sort_by_key(|row| row.message.sequence);
                anyhow::ensure!(
                    headers
                        .windows(2)
                        .all(|pair| pair[0].message.sequence < pair[1].message.sequence),
                    "current wake notifications have ambiguous sequence order"
                );
                let interactive_max_seq =
                    gents_session::request::lifecycle::wake_eligibility::load_completed_interactive_max_user_sequence_in_txn(
                        txn,
                        &request.node_did,
                        &request.session_id,
                        request.requester_did.as_deref(),
                        Some(&request.doc_id),
                        Some(&request.created_at),
                        Some(cutoff),
                    )
                    .await?;
                let ack =
                    gents_session::request::lifecycle::wake_eligibility::AcknowledgedNotifications::from_maps(
                        acknowledged,
                        interactive_max_seq,
                    );
                let settled = headers
                    .iter()
                    .filter(|header| {
                        ack.is_consumed(
                            &header.message.message_key,
                            u64::from(header.message.sequence),
                        )
                    })
                    .map(|header| header.message.message_key.clone())
                    .collect::<Vec<_>>();
                let current = current_keys(&claimed, &settled)
                    .into_iter()
                    .collect::<BTreeSet<_>>();
                headers.retain(|header| current.contains(&header.message.message_key));
                let mut reader = gents_session::session::TxnCanonicalReader::new(
                    txn,
                    &request.node_did,
                    request.requester_did.as_deref(),
                );
                reader.observe_headers(&headers);
                let mut notifications = Vec::with_capacity(headers.len());
                for header in headers {
                    let (_, message) = reader.load_message(&header.doc_id).await?;
                    anyhow::ensure!(
                        matches!(message, gents_inference::llm::message::Message::User { .. }),
                        "wake notification is not user input"
                    );
                    let mut row = TaggedMessage::unassociated(message);
                    row.physical_header = Some(header.doc_id);
                    notifications.push((header.message.completion_notice(), row));
                }
                Ok(notifications)
            })
        })
        .await?;
    let mut projected = Vec::with_capacity(notifications.len());
    for (notice, mut row) in notifications {
        if let Some(notice) = notice {
            row.message = notice::project(access, request, &notice, &row.message, false).await?;
        }
        projected.push(row);
    }
    Ok(projected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_wake_input_matches_lean_owner() {
        gents_lean_vocab::families::contracts_wake_input_projection::replay(|case| {
            let current = current_keys(&case.claimed, &case.acknowledged);
            let native = |row: &gents_lean_vocab::families::contracts_wake_input_projection::WakeInputRow| {
                if let Some(key) = &row.notification_key {
                    assert!(case.claimed.contains(key) || !current.contains(key));
                }
                let mut native = TaggedMessage::unassociated(
                    gents_inference::llm::message::Message::user("equal content"),
                );
                native.physical_header = Some(row.header.clone());
                native
            };
            let history = case.rows.iter().map(native).collect();
            let notifications = case.notifications.iter().map(native).collect::<Vec<_>>();
            gents_lean_vocab::families::contracts_wake_input_projection::WakeInputOutput {
                expected_order: project(history, &notifications)
                    .into_iter()
                    .map(|row| row.physical_header.unwrap())
                    .collect(),
                current_keys: current,
            }
        });
    }
}

#[cfg(test)]
#[path = "wake_input_scope_tests.rs"]
mod scope_tests;
