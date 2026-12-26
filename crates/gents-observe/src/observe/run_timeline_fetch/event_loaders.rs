use super::query_helpers::query_rows;
use super::*;
use gents_protocol::output::rows::{decode_transcript_message_row, AGENT_MESSAGE_FIELDS};
use gents_session::session::load_canonical_message;
use gents_session::session::TxnCanonicalReader;
use rapidhash::{HashSetExt, RapidHashMap, RapidHashSet};

const REQUEST_DOC_BATCH_SIZE: usize = 128;

async fn reconstruct_timeline_message_headers(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    mut headers: Vec<gents_protocol::output::rows::TranscriptMessageRow>,
) -> Result<Vec<TimelineMessageRow>> {
    for header in &headers {
        anyhow::ensure!(
            header.message.session_id == session_id
                && header.message.node_did == node_did
                && header.message.requester_did.as_deref() == requester_did,
            "canonical AgentMessage {} crossed the requested session scope",
            header.doc_id
        );
    }
    headers.sort_by(|left, right| {
        left.message
            .sequence
            .cmp(&right.message.sequence)
            .then_with(|| left.doc_id.cmp(&right.doc_id))
    });
    let header_order = headers
        .iter()
        .map(|header| header.doc_id.clone())
        .collect::<Vec<_>>();
    let mut reader = TxnCanonicalReader::new(txn, node_did, requester_did);
    reader.observe_headers(&headers);
    let mut groups = BTreeMap::<String, Vec<_>>::new();
    let mut unbound_headers = Vec::new();
    for header in headers {
        if let Some(request_doc_id) = &header.message.request_doc_id {
            groups
                .entry(request_doc_id.clone())
                .or_default()
                .push(header);
        } else {
            unbound_headers.push(header);
        }
    }
    let mut resolved = BTreeMap::new();
    let grouped_headers = groups
        .into_values()
        .chain(unbound_headers.into_iter().map(|header| vec![header]));
    for group in grouped_headers {
        for header in group {
            let physical_id = header.doc_id.clone();
            let (canonical_header, message) =
                reader.load_message(&physical_id).await.with_context(|| {
                    format!("resolving canonical AgentMessage {physical_id} for timeline")
                })?;
            anyhow::ensure!(
                canonical_header == header.message,
                "canonical AgentMessage {physical_id} changed during timeline reconstruction"
            );
            resolved.insert(
                physical_id.clone(),
                TimelineMessageRow::from_canonical(physical_id, canonical_header, message),
            );
        }
        reader.clear_output_cache();
    }
    let mut rows = Vec::with_capacity(resolved.len());
    for header_doc_id in header_order {
        let row = resolved
            .remove(&header_doc_id)
            .with_context(|| format!("canonical AgentMessage {header_doc_id} was not resolved"))?;
        rows.push(row);
    }
    Ok(rows)
}

fn decode_message_headers_response(
    response: &Value,
) -> Result<Vec<gents_protocol::output::rows::TranscriptMessageRow>> {
    anyhow::ensure!(
        response.get("errors").is_none_or(|errors| {
            errors.is_null() || errors.as_array().is_some_and(Vec::is_empty)
        }),
        "timeline AgentMessage query failed: {}",
        response["errors"]
    );
    let raw_headers = response
        .get("data")
        .and_then(|data| data.get("AgentMessage"))
        .and_then(serde_json::Value::as_array)
        .context("timeline query omitted required AgentMessage row array")?;
    anyhow::ensure!(
        raw_headers.iter().all(serde_json::Value::is_object),
        "timeline AgentMessage query returned a non-document row"
    );
    raw_headers
        .iter()
        .map(|row| decode_transcript_message_row(row).map_err(anyhow::Error::from))
        .collect()
}

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn resolve_timeline_messages_for_session(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<Vec<TimelineMessageRow>> {
    let node_did = node_did.to_owned();
    let session_id = session_id.to_owned();
    let requester_did = requester_did.map(str::to_owned);
    access
        .transact_readonly("timeline.canonical_session_messages", move |txn| {
            let node_did = node_did.clone();
            let session_id = session_id.clone();
            let requester_did = requester_did.clone();
            Box::pin(async move {
                use gents_protocol::document_query::{
                    fields::agent_message as fields, session_scope, Direction, Query, Selection,
                };
                let query = Query::select(Selection::owned(AGENT_MESSAGE_FIELDS))
                    .filter(session_scope(
                        &node_did,
                        &session_id,
                        requester_did.as_deref(),
                    ))
                    .order_by(fields::SEQUENCE, Direction::Asc)
                    .render();
                let response = txn.run(&query).await?;
                let headers = decode_message_headers_response(&response)?;
                reconstruct_timeline_message_headers(
                    txn,
                    &node_did,
                    &session_id,
                    requester_did.as_deref(),
                    headers,
                )
                .await
            })
        })
        .await
}

pub(super) async fn resolve_timeline_messages_for_requests(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    request_doc_ids: &[String],
    include_unbound: bool,
) -> Result<Vec<TimelineMessageRow>> {
    if request_doc_ids.is_empty() && !include_unbound {
        return Ok(Vec::new());
    }
    let node_did = node_did.to_owned();
    let session_id = session_id.to_owned();
    let requester_did = requester_did.map(str::to_owned);
    let request_doc_ids = request_doc_ids.to_vec();
    access
        .transact_readonly("timeline.canonical_session_messages", move |txn| {
            let node_did = node_did.clone();
            let session_id = session_id.clone();
            let requester_did = requester_did.clone();
            let request_doc_ids = request_doc_ids.clone();
            Box::pin(async move {
                use gents_protocol::document_query::{
                    fields::agent_message as fields, session_scope, Direction, Filter, Query,
                    Selection,
                };
                let mut filters = Vec::new();
                if request_doc_ids.is_empty() {
                    filters.push(Filter::is_null(fields::REQUEST_DOC_ID));
                } else {
                    for (idx, batch) in request_doc_ids.chunks(REQUEST_DOC_BATCH_SIZE).enumerate() {
                        if batch.is_empty() {
                            continue;
                        }
                        let batch_filter = Filter::any_of(fields::REQUEST_DOC_ID, batch);
                        filters.push(if idx == 0 && include_unbound {
                            Filter::any([batch_filter, Filter::is_null(fields::REQUEST_DOC_ID)])
                        } else {
                            batch_filter
                        });
                    }
                }
                let allowed_docs: RapidHashSet<&str> =
                    request_doc_ids.iter().map(String::as_str).collect();
                let mut seen = RapidHashSet::new();
                let mut headers = Vec::new();
                for filter in filters {
                    let query = Query::select(Selection::owned(AGENT_MESSAGE_FIELDS))
                        .filter(
                            session_scope(&node_did, &session_id, requester_did.as_deref())
                                .and(filter),
                        )
                        .order_by(fields::SEQUENCE, Direction::Asc)
                        .render();
                    let response = txn.run(&query).await?;
                    for header in decode_message_headers_response(&response)? {
                        let valid_binding = match header.message.request_doc_id.as_deref() {
                            Some(doc_id) => allowed_docs.contains(doc_id),
                            None => include_unbound,
                        };
                        anyhow::ensure!(
                            valid_binding,
                            "timeline AgentMessage {} returned outside requested request_doc_id batch",
                            header.doc_id
                        );
                        if seen.insert(header.doc_id.clone()) {
                            headers.push(header);
                        }
                    }
                }
                reconstruct_timeline_message_headers(
                    txn,
                    &node_did,
                    &session_id,
                    requester_did.as_deref(),
                    headers,
                )
                .await
            })
        })
        .await
}

pub(super) async fn resolve_timeline_messages_at_sequences(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    sequences: &[i64],
) -> Result<Vec<TimelineMessageRow>> {
    if sequences.is_empty() {
        return Ok(Vec::new());
    }
    let sequence_filter = sequences
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let header_doc_ids = load_message_header_ids(
        access,
        node_did,
        session_id,
        requester_did,
        &format!(", sequence: {{ _in: [{sequence_filter}] }}"),
    )
    .await?;
    resolve_timeline_messages(access, node_did, session_id, requester_did, header_doc_ids).await
}

async fn resolve_timeline_messages(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    header_doc_ids: Vec<String>,
) -> Result<Vec<TimelineMessageRow>> {
    let mut rows = Vec::with_capacity(header_doc_ids.len());
    for header_doc_id in header_doc_ids {
        let (header, message) =
            load_canonical_message(access, &header_doc_id, node_did, requester_did)
                .await
                .with_context(|| {
                    format!("resolving canonical AgentMessage {header_doc_id} for timeline")
                })?;
        anyhow::ensure!(
            header.session_id == session_id
                && header.node_did == node_did
                && header.requester_did.as_deref() == requester_did,
            "canonical AgentMessage {header_doc_id} crossed the requested session scope"
        );
        rows.push(TimelineMessageRow::from_canonical(
            header_doc_id,
            header,
            message,
        ));
    }
    Ok(rows)
}

async fn load_message_header_ids(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    extra_filter: &str,
) -> Result<Vec<String>> {
    let scope =
        gents_protocol::session::filed_session_scope_filter(node_did, session_id, requester_did);
    let query = format!(
        r#"{{
            AgentMessage(
                filter: {{ {scope}{extra_filter} }},
                order: {{ sequence: ASC }}
            ) {{
                _docID
            }}
        }}"#,
    );
    query_rows(access, "AgentMessage", &query)
        .await?
        .into_iter()
        .map(|row| {
            row.get("_docID")
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .map(str::to_owned)
                .context("AgentMessage row omitted _docID")
        })
        .collect::<Result<Vec<_>>>()
}

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn load_timeline_tool_observations_for_session(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<Vec<ToolLifecycleObservation>> {
    load_tool_observations(access, node_did, session_id, requester_did, "", "").await
}

pub(super) async fn load_timeline_tool_observations_for_requests(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    request_doc_ids: &[String],
) -> Result<Vec<ToolLifecycleObservation>> {
    if request_doc_ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut rows = Vec::new();
    for batch in request_doc_ids.chunks(REQUEST_DOC_BATCH_SIZE) {
        if batch.is_empty() {
            continue;
        }
        let doc_ids = gents_protocol::graphql::graphql_string_list_literal(batch);
        let requested: RapidHashSet<&str> = batch.iter().map(String::as_str).collect();
        let batch_rows = load_tool_observations(
            access,
            node_did,
            session_id,
            requester_did,
            "",
            &format!(", request_doc_id: {{ _in: {doc_ids} }}"),
        )
        .await?;
        for row in &batch_rows {
            anyhow::ensure!(
                row.row
                    .request_doc_id
                    .as_deref()
                    .is_some_and(|doc_id| requested.contains(doc_id)),
                "timeline AgentToolCall returned a row outside its request batch"
            );
        }
        rows.extend(batch_rows);
    }
    rows.sort_by(|left, right| {
        left.row
            .started_at
            .cmp(&right.row.started_at)
            .then_with(|| left.row.doc_id.cmp(&right.row.doc_id))
    });
    Ok(rows)
}

pub(super) async fn load_timeline_tool_observations(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    tool_doc_ids: &[String],
) -> Result<Vec<ToolLifecycleObservation>> {
    if tool_doc_ids.is_empty() {
        return Ok(Vec::new());
    }
    let doc_ids = gents_protocol::graphql::graphql_string_list_literal(tool_doc_ids);
    load_tool_observations(
        access,
        node_did,
        session_id,
        requester_did,
        &format!(r#"docIDs: {doc_ids},"#),
        "",
    )
    .await
}

async fn load_tool_observations(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    extra_args: &str,
    extra_filter: &str,
) -> Result<Vec<ToolLifecycleObservation>> {
    let scope =
        gents_protocol::session::filed_session_scope_filter(node_did, session_id, requester_did);
    let query = format!(
        r#"{{
            AgentToolCall(
                {extra_args}
                filter: {{ {scope}{extra_filter} }},
                order: {{ started_at: ASC }}
            ) {{
                _docID
                request_id
                request_doc_id
                session_id
                message_sequence
                tool_name
                tool_call_id
                spawned_by_tool_call_doc_id
                plugin_parent_tool_call_doc_id
                plugin_effect_ordinal
                status
                lifecycle_state
                started_at
                deadline_at
                completed_at
                selected_service_id
                selected_tool_name
                tool_failure_class
                denial_reason
                denied_argv
                denied_command
                denied_argument
                denied_subcommand
                denied_prefix
                policy_mode
                policy_network
                latency_ms
                await_mode
                cancel_cause
            }}
        }}"#,
    );
    load_rows(access, "AgentToolCall", &query).await
}

type AcceptanceKey<'a> = (&'a str, &'a str, i64, &'a str);
type AcceptanceHit<'a> = (&'a TimelineMessageRow, usize);
type AcceptanceIndex<'a> = RapidHashMap<AcceptanceKey<'a>, Vec<AcceptanceHit<'a>>>;
type DeliveryIndex<'a> = RapidHashMap<(&'a str, &'a str), Vec<&'a TimelineMessageRow>>;

pub(super) struct MessageIndex<'a> {
    acceptance: AcceptanceIndex<'a>,
    deliveries: DeliveryIndex<'a>,
}

impl<'a> MessageIndex<'a> {
    pub(super) fn new(messages: &'a [TimelineMessageRow]) -> Self {
        use gents_protocol::output::{
            MessageBlock, MessagePublication, MessageRole, OutputOutcome,
        };
        let mut acceptance: AcceptanceIndex<'a> = RapidHashMap::default();
        let mut deliveries: DeliveryIndex<'a> = RapidHashMap::default();
        for message in messages {
            let header = &message.header;
            if header.role == MessageRole::Assistant
                && header.outcome == OutputOutcome::Complete
                && matches!(
                    header.publication,
                    MessagePublication::RequestExecution { .. }
                )
            {
                if let Some(request_doc_id) = header.request_doc_id.as_deref() {
                    let sequence = i64::from(header.sequence);
                    for (index, block) in header.blocks.iter().enumerate() {
                        if let MessageBlock::ToolCall {
                            tool_call_doc_id, ..
                        } = block
                        {
                            acceptance
                                .entry((
                                    header.session_id.as_str(),
                                    request_doc_id,
                                    sequence,
                                    tool_call_doc_id.as_str(),
                                ))
                                .or_default()
                                .push((message, index));
                        }
                    }
                }
            } else if header.role == MessageRole::User {
                if let MessagePublication::ToolDelivery { tool_call_doc_id } = &header.publication {
                    deliveries
                        .entry((header.session_id.as_str(), tool_call_doc_id.as_str()))
                        .or_default()
                        .push(message);
                }
            }
        }
        Self {
            acceptance,
            deliveries,
        }
    }
}

pub async fn resolve_timeline_tool_observations(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    observations: Vec<ToolLifecycleObservation>,
    messages: &[TimelineMessageRow],
) -> Result<Vec<TimelineToolCallRow>> {
    let index = MessageIndex::new(messages);
    let mut rows = Vec::with_capacity(observations.len());
    for observation in observations {
        if observation.is_derived() {
            let mut row = observation.row;
            row.status = row
                .lifecycle_state
                .clone()
                .filter(|state| !state.trim().is_empty())
                .context("timeline AgentToolCall omits authoritative lifecycle_state")?;
            match gents_session::tool_call::query::result::load_tool_call_presentation(
                access,
                row.doc_id
                    .as_deref()
                    .context("derived timeline tool lacks physical identity")?,
                node_did,
                session_id,
                requester_did,
            )
            .await
            {
                Ok(presentation) => {
                    row.args = presentation.arguments;
                    row.result = presentation.result;
                }
                Err(error) => {
                    tracing::warn!(tool_call_id = %row.tool_call_id, error = %format!("{error:#}"),
                        "derived timeline tool payload is unreadable");
                    row.payload_unavailable = Some(format!("{error:#}"));
                }
            }
            rows.push(row);
        } else {
            rows.push(resolve_tool_payloads_indexed(observation, &index)?);
        }
    }
    Ok(rows)
}

#[derive(serde::Deserialize)]
pub struct ToolLifecycleObservation {
    #[serde(flatten)]
    pub(super) row: TimelineToolCallRow,
    pub(super) spawned_by_tool_call_doc_id: Option<String>,
    #[serde(default)]
    pub(super) plugin_effect_ordinal: Option<i64>,
}

impl ToolLifecycleObservation {
    pub(super) fn is_derived(&self) -> bool {
        self.spawned_by_tool_call_doc_id.is_some()
            || self.row.plugin_parent_tool_call_doc_id.is_some()
            || self.plugin_effect_ordinal.is_some()
    }
}

pub(super) async fn resolve_derived_accepted_tool(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    observation: ToolLifecycleObservation,
) -> Result<TimelineToolCallRow> {
    let mut row = observation.row;
    let tool_doc_id = row
        .doc_id
        .as_deref()
        .context("derived timeline tool lacks physical identity")?;
    let read = gents_session::tool_call::query::result::load_tool_call_read(
        access,
        tool_doc_id,
        node_did,
        session_id,
        requester_did,
    )
    .await?;
    anyhow::ensure!(
        row.request_doc_id.as_deref() == Some(read.request_doc_id.as_str())
            && row.tool_name == read.tool_name,
        "derived accepted tool changed its physical identity"
    );
    let lifecycle_state = read.lifecycle_state.as_str().to_owned();
    row.lifecycle_state = Some(lifecycle_state.clone());
    row.status = lifecycle_state;
    row.args = read.arguments;
    row.result = read
        .result
        .as_ref()
        .map(gents_session::tool_call::query::result::render_tool_result)
        .transpose()?;
    Ok(row)
}

#[cfg(test)]
pub(super) fn resolve_tool_payloads(
    observation: ToolLifecycleObservation,
    messages: &[TimelineMessageRow],
) -> Result<TimelineToolCallRow> {
    let index = MessageIndex::new(messages);
    resolve_tool_payloads_indexed(observation, &index)
}

pub(super) fn resolve_tool_payloads_indexed(
    observation: ToolLifecycleObservation,
    message_index: &MessageIndex<'_>,
) -> Result<TimelineToolCallRow> {
    use gents_protocol::message::{AssistantContent, Message};
    use gents_protocol::output::MessageBlock;
    anyhow::ensure!(
        !observation.is_derived(),
        "derived timeline tool must resolve through canonical ancestry"
    );
    let mut row = observation.row;
    let lifecycle_state = row
        .lifecycle_state
        .as_deref()
        .filter(|state| !state.trim().is_empty())
        .context("timeline AgentToolCall omits authoritative lifecycle_state")?;
    row.status = lifecycle_state.to_owned();
    let tool_doc = row
        .doc_id
        .as_deref()
        .context("timeline tool lacks physical identity")?;
    let request_doc = row
        .request_doc_id
        .as_deref()
        .context("timeline tool lacks physical request binding")?;
    let accepted_call_id;
    {
        let mut bindings = Vec::new();
        if let Some(sequence) = row.message_sequence {
            if let Some(matches) = message_index.acceptance.get(&(
                row.session_id.as_str(),
                request_doc,
                sequence,
                tool_doc,
            )) {
                for &(message, index) in matches {
                    let header = &message.header;
                    let MessageBlock::ToolCall {
                        id, call_id, name, ..
                    } = &header.blocks[index]
                    else {
                        continue;
                    };
                    let Message::Assistant { content, .. } = &message.message else {
                        anyhow::bail!(
                            "accepted tool header reconstructed as a non-assistant message"
                        )
                    };
                    let Some(AssistantContent::ToolCall(native)) = content.get(index) else {
                        anyhow::bail!(
                            "accepted physical tool does not match its native block position"
                        )
                    };
                    anyhow::ensure!(
                        native.id == *id
                            && native.call_id == *call_id
                            && native.function.name == *name,
                        "accepted tool native identity disagrees with its header"
                    );
                    anyhow::ensure!(
                        id == &row.tool_call_id && name == &row.tool_name,
                        "timeline tool row disagrees with accepted native identity"
                    );
                    bindings.push((
                        serde_json::to_string(&native.function.arguments)?,
                        call_id.clone(),
                    ));
                }
            }
        }
        anyhow::ensure!(
            bindings.len() == 1,
            "timeline tool lacks one exact accepted physical binding"
        );
        let (arguments, call_id) = bindings.pop().expect("one binding");
        row.args = arguments;
        accepted_call_id = call_id;
    }

    let mut deliveries = Vec::new();
    if let Some(matches) = message_index
        .deliveries
        .get(&(row.session_id.as_str(), tool_doc))
    {
        for &message in matches {
            let header = &message.header;
            if gents_session::request::lifecycle::is_exact_invocation_reply(
                header,
                request_doc,
                &row.session_id,
                tool_doc,
                &row.tool_call_id,
                &accepted_call_id,
            ) {
                deliveries.push(gents_session::tool_call::query::result::render_tool_result(
                    &message.message,
                )?);
            }
        }
    }
    anyhow::ensure!(
        deliveries.len() <= 1,
        "timeline tool has conflicting canonical deliveries"
    );
    row.result = deliveries.pop();
    Ok(row)
}

/// The requests in batches that each share one session, with the filter for the
/// rows filed under it. A request the reader cannot see has no session here,
/// so nothing is read for it.
async fn filed_request_batches(
    access: &ConfigAccess,
    request_doc_ids: &[String],
) -> Result<Vec<(String, Vec<String>)>> {
    use gents_protocol::document_query::{
        fields::agent_request as fields, Filter, Query, Selection,
    };
    let mut sessions = BTreeMap::<(String, String), BTreeSet<String>>::new();
    for batch in request_doc_ids.chunks(REQUEST_DOC_BATCH_SIZE) {
        let query = Query::select(
            Selection::doc_id()
                .field(fields::NODE_DID)
                .field(fields::SESSION_ID),
        )
        .filter(Filter::any_of(fields::DOC_ID, batch))
        .render();
        let response = access.read(&query).await?;
        for row in response
            .pointer("/data/AgentRequest")
            .and_then(serde_json::Value::as_array)
            .context("timeline request sessions query omitted rows")?
        {
            let text = |field: &str| row.get(field).and_then(serde_json::Value::as_str);
            if let (Some(doc_id), Some(node_did), Some(session_id)) =
                (text("_docID"), text("node_did"), text("session_id"))
            {
                sessions
                    .entry((node_did.to_owned(), session_id.to_owned()))
                    .or_default()
                    .insert(doc_id.to_owned());
            }
        }
    }
    Ok(sessions
        .into_iter()
        .flat_map(|((node_did, session_id), requests)| {
            let filed_under = gents_protocol::session::filed_under_filter(&node_did, &session_id);
            requests
                .into_iter()
                .collect::<Vec<_>>()
                .chunks(REQUEST_DOC_BATCH_SIZE)
                .map(|batch| (filed_under.clone(), batch.to_vec()))
                .collect::<Vec<_>>()
        })
        .collect())
}

pub async fn load_timeline_inference_calls_for_requests(
    access: &ConfigAccess,
    request_doc_ids: &[String],
) -> Result<Vec<TimelineInferenceCallRow>> {
    let mut rows = Vec::new();
    for (filed_under, batch) in filed_request_batches(access, request_doc_ids).await? {
        let request_ids = batch
            .iter()
            .map(|id| format!("\"{}\"", escape_graphql_string(id)))
            .collect::<Vec<_>>()
            .join(", ");
        let query = format!(
            r#"{{
            InferenceCall(
                filter: {{ request_doc_id: {{ _in: [{request_ids}] }}, {filed_under} }}
            ) {{
                _docID
                call_id
                runtime_instance_id
                request_id
                request_doc_id
                call_seq
                attempt
                call_state
                failure_reason
                queued_at
                started_at
                ended_at
                backend_id
                agent_did
                node_did
                call_kind
                priority
                queue_depth_at_enqueue
                controller_generation
                backend_config_fingerprint
                prompt_tokens
                completion_tokens
                cached_input_tokens
                cache_creation_input_tokens
                reasoning_output_tokens
                provider_total_tokens
                usage_completeness
                context_accounting_json
                http_status
                bytes_received
                last_sse_event
                finish_reason
            }}
        }}"#,
        );
        let batch_rows =
            load_rows::<TimelineInferenceCallRow>(access, "InferenceCall", &query).await?;
        let requested = batch.iter().cloned().collect::<BTreeSet<_>>();
        for row in &batch_rows {
            anyhow::ensure!(
                row.request_doc_id
                    .as_ref()
                    .is_some_and(|request_doc_id| requested.contains(request_doc_id)),
                "timeline InferenceCall returned a row outside its request batch"
            );
        }
        rows.extend(batch_rows);
    }
    let requested = request_doc_ids.iter().cloned().collect::<BTreeSet<_>>();
    let mut by_request = BTreeMap::<String, Vec<TimelineInferenceCallRow>>::new();
    for row in rows {
        let request_doc_id = row
            .request_doc_id
            .as_deref()
            .context("timeline InferenceCall omitted request_doc_id")?;
        anyhow::ensure!(
            requested.contains(request_doc_id),
            "timeline InferenceCall returned an unrequested request document"
        );
        by_request
            .entry(request_doc_id.to_owned())
            .or_default()
            .push(row);
    }
    let mut ordered = Vec::new();
    for request_doc_id in request_doc_ids {
        let mut request_rows = by_request.remove(request_doc_id).unwrap_or_default();
        request_rows.sort_by_key(|row| row.call_seq);
        ordered.extend(request_rows);
    }
    Ok(ordered)
}

pub(super) async fn load_timeline_rendered_requests_for_requests(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    request_doc_ids: &[String],
) -> Result<Vec<TimelineRenderedRequestRow>> {
    if request_doc_ids.is_empty() {
        return Ok(Vec::new());
    }
    let requester_did = requester_did.unwrap_or_default();
    let scope = format!(
        r#"node_did: {{ _eq: "{}" }}, session_id: {{ _eq: "{}" }}, requester_did: {{ _eq: "{}" }}, {}"#,
        escape_graphql_string(node_did),
        escape_graphql_string(session_id),
        escape_graphql_string(requester_did),
        gents_protocol::session::filed_under_filter(node_did, session_id),
    );
    let mut rows = Vec::new();
    for batch in request_doc_ids.chunks(REQUEST_DOC_BATCH_SIZE) {
        if batch.is_empty() {
            continue;
        }
        let doc_ids = gents_protocol::graphql::graphql_string_list_literal(batch);
        let requested: RapidHashSet<&str> = batch.iter().map(String::as_str).collect();
        let query = format!(
            r#"{{
                RenderedRequest(
                    filter: {{ {scope}, request_doc_id: {{ _in: {doc_ids} }} }},
                    order: {{ created_at: ASC }}
                ) {{
                    _docID
                    capture_key
                    request_doc_id
                    request_id
                    session_id
                    capture_scope
                    turn_index
                    attempt
                    capture_version
                    model_name
                    source
                    provenance_json
                    created_at
                }}
            }}"#,
        );
        let batch_rows =
            load_rows::<TimelineRenderedRequestRow>(access, "RenderedRequest", &query).await?;
        for row in &batch_rows {
            anyhow::ensure!(
                row.request_doc_id
                    .as_deref()
                    .is_some_and(|doc_id| requested.contains(doc_id)),
                "timeline RenderedRequest returned a row outside its request batch"
            );
        }
        rows.extend(batch_rows);
    }
    rows.sort_by(|left, right| {
        left.created_at
            .cmp(&right.created_at)
            .then_with(|| left.capture_key.cmp(&right.capture_key))
    });
    Ok(rows)
}

pub(super) async fn load_timeline_compactions_for_requests(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    request_doc_ids: &[String],
) -> Result<Vec<TimelineCompactionRow>> {
    if request_doc_ids.is_empty() {
        return Ok(Vec::new());
    }
    let scope =
        gents_protocol::session::filed_session_scope_filter(node_did, session_id, requester_did);
    let mut rows = Vec::new();
    for batch in request_doc_ids.chunks(REQUEST_DOC_BATCH_SIZE) {
        if batch.is_empty() {
            continue;
        }
        let doc_ids = gents_protocol::graphql::graphql_string_list_literal(batch);
        let requested: RapidHashSet<&str> = batch.iter().map(String::as_str).collect();
        let query = format!(
            r#"{{
                CompactionEntry(
                    filter: {{ {scope}, request_doc_id: {{ _in: {doc_ids} }} }},
                    order: {{ sequence: ASC }}
                ) {{
                    _docID
                    compaction_key
                    request_id
                    request_doc_id
                    session_id
                    sequence
                    summary
                    messages_compacted
                    compacted_through_sequence
                    source_message_versions
                    original_tokens
                    compacted_tokens
                    created_at
                }}
            }}"#,
        );
        let batch_rows =
            load_rows::<TimelineCompactionRow>(access, "CompactionEntry", &query).await?;
        for row in &batch_rows {
            anyhow::ensure!(
                row.request_doc_id
                    .as_deref()
                    .is_some_and(|doc_id| requested.contains(doc_id)),
                "timeline CompactionEntry returned a row outside its request batch"
            );
        }
        rows.extend(batch_rows);
    }
    rows.sort_by(|left, right| {
        left.sequence
            .cmp(&right.sequence)
            .then_with(|| left.compaction_key.cmp(&right.compaction_key))
    });
    Ok(rows)
}

pub async fn load_timeline_provider_context_reductions_for_requests(
    access: &ConfigAccess,
    request_doc_ids: &[String],
) -> Result<Vec<TimelineProviderContextReductionRow>> {
    let mut rows = Vec::new();
    for (filed_under, batch) in filed_request_batches(access, request_doc_ids).await? {
        let request_ids = batch
            .iter()
            .map(|id| format!("\"{}\"", escape_graphql_string(id)))
            .collect::<Vec<_>>()
            .join(", ");
        let query = format!(
            r#"{{
            ProviderContextReduction(
                filter: {{ request_doc_id: {{ _in: [{request_ids}] }}, {filed_under} }}
            ) {{
                _docID
                reduction_key
                request_id
                request_doc_id
                session_id
                reduction_index
                turn_index
                parent_reduction_key
                producer_call_id
                producer_call_seq
                messages_compacted
                original_tokens
                compacted_tokens
                created_at
            }}
        }}"#,
        );
        let batch_rows = load_rows::<TimelineProviderContextReductionRow>(
            access,
            "ProviderContextReduction",
            &query,
        )
        .await?;
        let requested = batch.iter().cloned().collect::<BTreeSet<_>>();
        anyhow::ensure!(
            batch_rows
                .iter()
                .all(|row| requested.contains(&row.request_doc_id)),
            "timeline ProviderContextReduction returned a row outside its request batch"
        );
        rows.extend(batch_rows);
    }
    let requested = request_doc_ids.iter().cloned().collect::<BTreeSet<_>>();
    let mut by_request = BTreeMap::<String, Vec<TimelineProviderContextReductionRow>>::new();
    for row in rows {
        anyhow::ensure!(
            requested.contains(&row.request_doc_id),
            "timeline ProviderContextReduction returned an unrequested request document"
        );
        by_request
            .entry(row.request_doc_id.clone())
            .or_default()
            .push(row);
    }
    let mut ordered = Vec::new();
    for request_doc_id in request_doc_ids {
        let mut request_rows = by_request.remove(request_doc_id).unwrap_or_default();
        request_rows.sort_by_key(|row| row.reduction_index);
        ordered.extend(request_rows);
    }
    Ok(ordered)
}

pub(super) async fn load_timeline_rendered_request_refs(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    request_doc_id: &str,
) -> Result<Vec<TimelineRenderedRequestRef>> {
    let query = format!(
        r#"{{
            RenderedRequest(
                filter: {{ request_doc_id: {{ _eq: "{}" }}, {} }},
                order: {{ created_at: ASC }}
            ) {{
                _docID
                request_doc_id
                request_commit_cid
            }}
        }}"#,
        escape_graphql_string(request_doc_id),
        gents_protocol::session::filed_under_filter(node_did, session_id)
    );
    load_rows(access, "RenderedRequest", &query).await
}
