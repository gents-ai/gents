use anyhow::{Context, Result};
use chrono::DateTime;
use gents_protocol::document_query::{session_scope, Filter, Query, Selection};
use gents_protocol::message_time::{MessageTime, MessageTimeKind};
use gents_protocol::output::{MessagePublication, MessageRole};
use gents_protocol::row::AgentRequestRow;
use gents_protocol::session::SessionScope;
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn};
use rapidhash::{RapidHashMap, RapidHashSet};
use serde::Deserialize;

#[derive(Debug, thiserror::Error)]
pub enum MessageTimeReadError {
    #[error("reading recorded message times")]
    Read(#[source] anyhow::Error),
}

#[derive(Deserialize)]
struct Header {
    #[serde(rename = "_docID")]
    doc_id: String,
    role: MessageRole,
    session_id: String,
    sequence: u32,
    message_key: String,
    request_doc_id: Option<String>,
    #[serde(deserialize_with = "gents_protocol::output::storage::deserialize_stored_publication")]
    publication: MessagePublication,
    created_at: Option<String>,
}

impl Header {
    fn prompt_request(&self) -> Option<&str> {
        use gents_protocol::output::rows::authored_message_key;
        let owner = self.request_doc_id.as_deref()?;
        if self.role != MessageRole::User
            || !matches!(
                self.publication,
                MessagePublication::RequestExecution { .. }
            )
        {
            return None;
        }
        if self.message_key == authored_message_key(owner, "prompt") {
            return Some(owner);
        }
        let input_key = self
            .message_key
            .strip_prefix(&authored_message_key(owner, ""))?;
        crate::request::lifecycle::queue::folded_request_doc_id(input_key)
    }

    fn completion_tool(&self) -> Option<&str> {
        let MessagePublication::ToolDelivery { tool_call_doc_id } = &self.publication else {
            return None;
        };
        let expected =
            gents_protocol::background_completion::background_completion_notification_message_key(
                tool_call_doc_id,
                "tool",
            );
        (self.role == MessageRole::User && self.message_key == expected).then_some(tool_call_doc_id)
    }
}

#[derive(Deserialize)]
struct ToolTime {
    #[serde(rename = "_docID")]
    doc_id: String,
    started_at: Option<String>,
    completed_at: Option<String>,
}

fn instant(timestamp: &str) -> Option<DateTime<chrono::FixedOffset>> {
    DateTime::parse_from_rfc3339(timestamp).ok()
}

fn seconds(timestamp: &str) -> Option<i64> {
    Some(instant(timestamp)?.timestamp())
}

pub(crate) fn assistant_time_from_rfc3339(created_at: &str) -> Option<MessageTime> {
    Some(MessageTime {
        kind: MessageTimeKind::Assistant,
        created: seconds(created_at)?,
        predecessor: None,
    })
}

struct OperatorEvidence {
    person_origin: bool,
    client_signer: bool,
    valid_receipt: bool,
    exact_header_binding: bool,
    parent_or_runtime_source: bool,
}

fn is_operator(evidence: OperatorEvidence) -> bool {
    evidence.person_origin
        && evidence.client_signer
        && evidence.valid_receipt
        && evidence.exact_header_binding
        && !evidence.parent_or_runtime_source
}

fn operator_header(row: &AgentRequestRow, header: &Header) -> bool {
    use crate::request::lifecycle::{
        input_message_owner, request_content_owns_user_projection, request_origin, RequestOrigin,
    };
    use gents_protocol::request_admission::{AgentRequestAdmissionKind, RequestPurpose};
    use gents_store::identity::request_receipt::{row_admission, verify_request_receipt_signature};

    let observed = OperatorEvidence {
        person_origin: row.purpose == Some(RequestPurpose::Normal)
            && matches!(request_origin(row), RequestOrigin::Person)
            && row
                .input
                .as_ref()
                .is_none_or(request_content_owns_user_projection),
        client_signer: row_admission(row).is_ok_and(|admission| {
            admission.kind == AgentRequestAdmissionKind::Client
                && row.requester_did.as_deref() == Some(admission.signer_did.as_str())
                && row.agent_did.as_deref() != Some(admission.signer_did.as_str())
        }),
        valid_receipt: verify_request_receipt_signature(row).is_ok(),
        exact_header_binding: input_message_owner(row).is_some_and(|(owner, key)| {
            header.request_doc_id.as_deref() == Some(owner.as_str()) && key == header.message_key
        }),
        parent_or_runtime_source: row.caused_by_parent_request_id.is_some()
            || row.caused_by_parent_request_doc_id.is_some()
            || row.caused_by_parent_tool_call_id.is_some()
            || row.caused_by_parent_tool_call_doc_id.is_some()
            || row.caused_by_source_doc_id.is_some(),
    };
    is_operator(observed)
}

pub async fn load(
    access: &ConfigAccess,
    scope: &SessionScope,
    through_sequence: Option<u32>,
) -> Result<RapidHashMap<String, MessageTime>, MessageTimeReadError> {
    access
        .transact_readonly("session.provider_message_times", |txn| {
            Box::pin(load_in_txn(txn, scope, through_sequence))
        })
        .await
        .map_err(MessageTimeReadError::Read)
}

async fn load_in_txn(
    txn: &ConfigApplyTxn<'_>,
    scope: &SessionScope,
    through_sequence: Option<u32>,
) -> Result<RapidHashMap<String, MessageTime>> {
    use gents_protocol::document_query::fields::{
        agent_message as message, agent_request as request, agent_tool_call as tool,
    };
    let mut query = Query::select(
        Selection::doc_id()
            .field(message::ROLE)
            .field(message::SESSION_ID)
            .field(message::SEQUENCE)
            .field(message::MESSAGE_KEY)
            .field(message::REQUEST_DOC_ID)
            .field(message::PUBLICATION)
            .field(message::CREATED_AT),
    )
    .filter(session_scope(
        &scope.node_did,
        &scope.session_id,
        scope.requester_did.as_deref(),
    ));
    if let Some(through) = through_sequence {
        query = query.filter(Filter::le(message::SEQUENCE, through));
    }
    let response = txn.run(&query.render()).await?;
    let mut headers = decode_rows::<Header>(&response, "AgentMessage")?;
    headers.sort_unstable_by_key(|header| header.sequence);
    anyhow::ensure!(
        headers
            .windows(2)
            .all(|pair| pair[0].sequence < pair[1].sequence),
        "ambiguous canonical message sequence"
    );
    let mut seen_keys = RapidHashSet::default();
    anyhow::ensure!(
        headers
            .iter()
            .all(|header| seen_keys.insert(header.message_key.as_str())),
        "ambiguous canonical message key"
    );

    let forks = headers
        .iter()
        .filter(|header| {
            matches!(header.role, MessageRole::User | MessageRole::Assistant)
                && matches!(header.publication, MessagePublication::Fork { .. })
        })
        .map(|header| header.doc_id.as_str())
        .collect::<Vec<_>>();
    let mut origins = super::output::visible_fork_origins(
        txn,
        &scope.node_did,
        scope.requester_did.as_deref(),
        &forks,
    )
    .await?;
    for header in &mut headers {
        if let Some(origin) = origins.remove(&header.doc_id) {
            header.session_id = origin.session_id;
            header.message_key = origin.message_key;
            header.request_doc_id = origin.request_doc_id;
            header.publication = origin.publication;
        }
    }

    let mut requests_by_session = RapidHashMap::<&str, Vec<&str>>::default();
    let mut tools_by_session = RapidHashMap::<&str, Vec<&str>>::default();
    for header in &headers {
        if let Some(request) = header.prompt_request() {
            requests_by_session
                .entry(&header.session_id)
                .or_default()
                .push(request);
        } else if let Some(tool) = header.completion_tool() {
            tools_by_session
                .entry(&header.session_id)
                .or_default()
                .push(tool);
        }
    }
    let mut requests = RapidHashMap::default();
    for (session, docs) in requests_by_session {
        for docs in docs.chunks(128) {
            let response = txn
                .run(
                    &Query::select(
                        Selection::owned(gents_protocol::request_admission::SIGNED_REQUEST_FIELDS)
                            .field(request::FAILURE_REASON)
                            .field(request::SUPERSEDED_BY_REQUEST)
                            .field(request::SUPERSEDED_BY_REQUEST_DOC_ID),
                    )
                    .filter(session_scope(
                        &scope.node_did,
                        session,
                        scope.requester_did.as_deref(),
                    ))
                    .filter(Filter::any_of(request::DOC_ID, docs.iter().copied()))
                    .render(),
                )
                .await?;
            for row in decode_rows::<AgentRequestRow>(&response, "AgentRequest")? {
                if let Some(id) = row.doc_id.clone() {
                    requests.insert((session.to_owned(), id), row);
                }
            }
        }
    }
    let mut tools = RapidHashMap::default();
    for (session, docs) in tools_by_session {
        for docs in docs.chunks(128) {
            let response = txn
                .run(
                    &Query::select(
                        Selection::doc_id()
                            .field(tool::STARTED_AT)
                            .field(tool::COMPLETED_AT),
                    )
                    .filter(session_scope(
                        &scope.node_did,
                        session,
                        scope.requester_did.as_deref(),
                    ))
                    .filter(Filter::any_of(tool::DOC_ID, docs.iter().copied()))
                    .render(),
                )
                .await?;
            for row in decode_rows::<ToolTime>(&response, "AgentToolCall")? {
                tools.insert(
                    (session.to_owned(), row.doc_id),
                    (row.started_at, row.completed_at),
                );
            }
        }
    }

    let mut previous_operator: Option<DateTime<chrono::FixedOffset>> = None;
    let mut timings = RapidHashMap::default();
    for header in headers {
        let recorded_instant = header.created_at.as_deref().and_then(instant);
        let recorded = recorded_instant.map(|dt| dt.timestamp());
        let timing = if header.role == MessageRole::Assistant {
            matches!(
                header.publication,
                MessagePublication::RequestExecution { .. }
            )
            .then(|| {
                header
                    .created_at
                    .as_deref()
                    .and_then(assistant_time_from_rfc3339)
            })
            .flatten()
        } else if header
            .prompt_request()
            .and_then(|doc| requests.get(&(header.session_id.clone(), doc.to_owned())))
            .is_some_and(|row| operator_header(row, &header))
        {
            let predecessor = match (previous_operator, recorded_instant) {
                (Some(prev), Some(curr)) if curr >= prev => Some(prev.timestamp()),
                _ => None,
            };
            previous_operator = recorded_instant;
            recorded.map(|created| MessageTime {
                kind: MessageTimeKind::Operator,
                created,
                predecessor,
            })
        } else if let Some((started, completed)) = header
            .completion_tool()
            .and_then(|doc| tools.get(&(header.session_id.clone(), doc.to_owned())))
        {
            let started_instant = started.as_deref().and_then(instant);
            let completed_instant = completed.as_deref().and_then(instant);
            completed_instant.map(|curr| MessageTime {
                kind: MessageTimeKind::Completion,
                created: curr.timestamp(),
                predecessor: started_instant
                    .filter(|prev| curr >= *prev)
                    .map(|prev| prev.timestamp()),
            })
        } else {
            None
        };
        if let Some(timing) = timing {
            timings.insert(header.doc_id, timing);
        }
    }
    Ok(timings)
}

pub(crate) fn decode_rows<T>(response: &serde_json::Value, collection: &str) -> Result<Vec<T>>
where
    T: serde::de::DeserializeOwned,
{
    let rows = response
        .get("data")
        .and_then(|data| data.get(collection))
        .with_context(|| format!("recorded message times query omitted {collection}"))?;
    Ok(serde_json::from_value(rows.clone())?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{AgentHome, ClaimedRequest, Stage};
    use gents_protocol::message::Message;

    #[test]
    fn operator_attribution_matches_lean() {
        gents_lean_vocab::families::message_time_operator_attribution::replay(|input| {
            is_operator(OperatorEvidence {
                person_origin: input.person_origin,
                client_signer: input.client_signer,
                valid_receipt: input.valid_receipt,
                exact_header_binding: input.exact_header_binding,
                parent_or_runtime_source: input.parent_or_runtime_source,
            })
        });
    }

    #[nuclei::test]
    async fn recorded_time_requires_a_signed_operator_prompt() {
        let home = AgentHome::start("trusted-provider-message-time").await;
        let authored = Message::user("[at: 1900-01-01T00:00:00Z] authored text");
        for (expected, builder) in [
            (true, ClaimedRequest::client_signed(&home, &home.binding)),
            (false, ClaimedRequest::self_signed(&home, &home.binding)),
        ] {
            let claimed = builder
                .deadline_secs(gents_store::test_support::UNREACHED_DEADLINE.as_secs())
                .drive(Stage::Executing)
                .await;
            let request = claimed.lifecycle.request();
            let scope = SessionScope {
                node_did: request.node_did.clone(),
                session_id: request.session_id.clone(),
                requester_did: request.requester_did.clone(),
            };
            let doc = claimed
                .writer()
                .publish_authored_message(&claimed.lifecycle, "prompt", &authored)
                .await
                .unwrap();
            let (header, recorded) = crate::session::load_canonical_message(
                &claimed.agent_access,
                &doc,
                &scope.node_did,
                scope.requester_did.as_deref(),
            )
            .await
            .unwrap();
            assert_eq!(recorded, authored);
            let before = load(&claimed.agent_access, &scope, Some(header.sequence))
                .await
                .unwrap();
            assert_eq!(
                before.get(&doc).copied(),
                expected.then(|| MessageTime {
                    kind: MessageTimeKind::Operator,
                    created: seconds(&header.created_at).unwrap(),
                    predecessor: None,
                })
            );
            assert_eq!(
                load(&claimed.agent_access, &scope, None).await.unwrap(),
                before
            );
        }
        home.node.shutdown().await.unwrap();
    }
}
