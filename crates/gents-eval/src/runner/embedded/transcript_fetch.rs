use std::collections::BTreeMap;

use anyhow::{Context, Result};
use gents_observe::observe::run_timeline::rows::{
    TimelineCompactionRow, TimelineInferenceCallRow, TimelineMessageRow,
    TimelineProviderContextReductionRow, TimelineRenderedRequestRow, TimelineRequestRow,
};
use gents_observe::observe::run_timeline_fetch::RUN_TIMELINE_SETTLE_BOUND;
use gents_protocol::document_query::{fields, Direction, Filter, Query, QuerySet, Selection};
use gents_protocol::output::rows::{decode_transcript_message_row, AGENT_MESSAGE_FIELDS};
use gents_protocol::row::AgentRequestRow;
use gents_session::session::{canonical_read_loading, TxnCanonicalReader};
use gents_store::config_client::ConfigAccess;
use rapidhash::{RapidHashMap, RapidHashSet};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;

const REQUEST_BATCH_SIZE: usize = 128;
const CAPTURE_BODY_BATCH_SIZE: usize = 32;
const SETTLE_RETRY_INTERVAL: std::time::Duration = std::time::Duration::from_millis(50);

#[derive(Clone, Debug, Deserialize)]
pub(super) struct ToolCallSummaryRow {
    #[serde(default)]
    pub(super) request_doc_id: Option<String>,
    #[serde(default)]
    pub(super) tool_name: String,
    #[serde(default)]
    pub(super) lifecycle_state: Option<String>,
}

#[derive(Clone, Debug)]
pub(super) struct ChildLink {
    pub(super) request_id: String,
    pub(super) session_id: Option<String>,
    pub(super) lifecycle_state: Option<String>,
    pub(super) caused_by_tool_call_id: Option<String>,
    pub(super) load_error: Option<String>,
}

pub(super) struct RequestForest {
    pub(super) requests_by_id: RapidHashMap<String, Result<TimelineRequestRow, String>>,
    pub(super) children_by_parent_doc: RapidHashMap<String, Vec<ChildLink>>,
    pub(super) ordered_doc_ids: Vec<String>,
    pub(super) request_by_doc_id: RapidHashMap<String, TimelineRequestRow>,
}

impl RequestForest {
    pub(super) fn empty() -> Self {
        Self {
            requests_by_id: RapidHashMap::default(),
            children_by_parent_doc: RapidHashMap::default(),
            ordered_doc_ids: Vec::new(),
            request_by_doc_id: RapidHashMap::default(),
        }
    }

    pub(super) async fn load_roots_and_descendants(
        &mut self,
        access: &ConfigAccess,
        request_ids: &[String],
    ) -> Result<()> {
        let missing_ids = request_ids
            .iter()
            .filter(|id| !self.requests_by_id.contains_key(id.as_str()))
            .cloned()
            .collect::<RapidHashSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        if missing_ids.is_empty() {
            return Ok(());
        }
        let fetched = load_requests_by_ids(access, &missing_ids).await?;
        let mut grouped: RapidHashMap<String, Vec<TimelineRequestRow>> = RapidHashMap::default();
        for row in fetched {
            grouped.entry(row.request_id.clone()).or_default().push(row);
        }
        let mut frontier = Vec::new();
        for request_id in missing_ids {
            match grouped.remove(&request_id).unwrap_or_default() {
                mut rows if rows.len() == 1 => {
                    let row = rows.remove(0);
                    if let Some(doc_id) = row.doc_id.clone() {
                        if !self.request_by_doc_id.contains_key(&doc_id) {
                            self.ordered_doc_ids.push(doc_id.clone());
                            self.request_by_doc_id.insert(doc_id.clone(), row.clone());
                            frontier.push(doc_id);
                        }
                    }
                    self.requests_by_id.insert(request_id, Ok(row));
                }
                rows if rows.is_empty() => {
                    self.requests_by_id.insert(
                        request_id.clone(),
                        Err(format!("request {request_id} not found")),
                    );
                }
                rows => {
                    let count = rows.len();
                    self.requests_by_id.insert(
                        request_id.clone(),
                        Err(format!(
                            "request_id {request_id} is ambiguous across {count} AgentRequest documents"
                        )),
                    );
                }
            }
        }
        self.expand_children(access, frontier).await
    }

    async fn expand_children(
        &mut self,
        access: &ConfigAccess,
        mut frontier: Vec<String>,
    ) -> Result<()> {
        while !frontier.is_empty() {
            let children = load_child_requests_for_parents(access, &frontier).await?;
            let mut by_parent: RapidHashMap<String, Vec<TimelineRequestRow>> =
                RapidHashMap::default();
            for child in children {
                if let Some(parent_doc_id) = child.caused_by_parent_request_doc_id.clone() {
                    by_parent.entry(parent_doc_id).or_default().push(child);
                }
            }
            let mut next_frontier = Vec::new();
            for parent_doc_id in frontier {
                let parent_request_id = self
                    .request_by_doc_id
                    .get(&parent_doc_id)
                    .map(|row| row.request_id.clone())
                    .unwrap_or_default();
                let mut links = Vec::new();
                for child in by_parent.remove(&parent_doc_id).unwrap_or_default() {
                    if child.caused_by_parent_request_id.as_deref()
                        != Some(parent_request_id.as_str())
                    {
                        links.push(ChildLink {
                            request_id: child.request_id.clone(),
                            session_id: child.session_id.clone(),
                            lifecycle_state: child
                                .lifecycle_state
                                .map(|state| state.as_str().to_owned()),
                            caused_by_tool_call_id: child.caused_by_parent_tool_call_id.clone(),
                            load_error: Some(format!(
                                "child AgentRequest {} physical parent is {}, but logical parent is {:?}",
                                child.request_id, parent_doc_id, child.caused_by_parent_request_id
                            )),
                        });
                        continue;
                    }
                    links.push(ChildLink {
                        request_id: child.request_id.clone(),
                        session_id: child.session_id.clone(),
                        lifecycle_state: child
                            .lifecycle_state
                            .map(|state| state.as_str().to_owned()),
                        caused_by_tool_call_id: child.caused_by_parent_tool_call_id.clone(),
                        load_error: None,
                    });
                    if let Some(child_doc_id) = child.doc_id.clone() {
                        if !self.request_by_doc_id.contains_key(&child_doc_id) {
                            self.ordered_doc_ids.push(child_doc_id.clone());
                            self.request_by_doc_id
                                .insert(child_doc_id.clone(), child.clone());
                            next_frontier.push(child_doc_id);
                        }
                    }
                    self.requests_by_id
                        .entry(child.request_id.clone())
                        .or_insert_with(|| Ok(child));
                }
                self.children_by_parent_doc.insert(parent_doc_id, links);
            }
            frontier = next_frontier;
        }
        Ok(())
    }

    pub(super) fn collect_reachable_ids(
        &self,
        root_ids: &[String],
        seen: &mut RapidHashSet<String>,
    ) {
        let mut stack = root_ids.to_vec();
        while let Some(request_id) = stack.pop() {
            if !seen.insert(request_id.clone()) {
                continue;
            }
            let Some(Ok(request)) = self.requests_by_id.get(&request_id) else {
                continue;
            };
            let Some(doc_id) = request.doc_id.as_deref() else {
                continue;
            };
            if let Some(children) = self.children_by_parent_doc.get(doc_id) {
                for child in children {
                    stack.push(child.request_id.clone());
                }
            }
        }
    }
}

pub(super) struct TrialTranscriptRows {
    pub(super) inference_calls_by_doc: RapidHashMap<String, Vec<TimelineInferenceCallRow>>,
    pub(super) tool_calls_by_doc: RapidHashMap<String, Vec<ToolCallSummaryRow>>,
    pub(super) compactions_by_doc: RapidHashMap<String, Vec<TimelineCompactionRow>>,
    pub(super) reductions_by_doc: RapidHashMap<String, Vec<TimelineProviderContextReductionRow>>,
    pub(super) rendered_requests_by_doc: RapidHashMap<String, Vec<TimelineRenderedRequestRow>>,
    pub(super) assistant_messages_by_doc:
        RapidHashMap<String, Result<Vec<TimelineMessageRow>, String>>,
}

impl TrialTranscriptRows {
    pub(super) async fn load(access: &ConfigAccess, forest: &RequestForest) -> Result<Self> {
        let mut rows = Self {
            inference_calls_by_doc: RapidHashMap::default(),
            tool_calls_by_doc: RapidHashMap::default(),
            compactions_by_doc: RapidHashMap::default(),
            reductions_by_doc: RapidHashMap::default(),
            rendered_requests_by_doc: RapidHashMap::default(),
            assistant_messages_by_doc: RapidHashMap::default(),
        };
        if forest.ordered_doc_ids.is_empty() {
            return Ok(rows);
        }
        load_metadata_batches(access, &forest.ordered_doc_ids, &mut rows).await?;
        rows.assistant_messages_by_doc =
            load_settled_assistant_messages(access, forest, RUN_TIMELINE_SETTLE_BOUND).await?;
        Ok(rows)
    }
}

pub(super) async fn load_capture_bodies(
    access: &ConfigAccess,
    doc_ids: &[String],
) -> Result<RapidHashMap<String, String>> {
    use fields::rendered_request as rr;
    let unique = doc_ids
        .iter()
        .cloned()
        .collect::<RapidHashSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let mut bodies = RapidHashMap::default();
    for batch in unique.chunks(CAPTURE_BODY_BATCH_SIZE) {
        if batch.is_empty() {
            continue;
        }
        let query = Query::select(Selection::doc_id().field(rr::REQUEST_JSON))
            .filter(Filter::any_of(rr::DOC_ID, batch))
            .render();
        let response = access.read(&query).await?;
        ensure_no_graphql_errors(&response, "RenderedRequest")?;
        let raw_rows = response
            .pointer("/data/RenderedRequest")
            .and_then(Value::as_array)
            .context("batched capture body query omitted its rows")?;
        for row in raw_rows {
            let doc_id = row
                .get("_docID")
                .and_then(Value::as_str)
                .context("capture body row omitted _docID")?;
            let stored = row
                .get("request_json")
                .and_then(Value::as_str)
                .with_context(|| format!("capture {doc_id} has no stored request_json"))?;
            anyhow::ensure!(
                bodies
                    .insert(doc_id.to_owned(), stored.to_owned())
                    .is_none(),
                "capture {doc_id} did not resolve uniquely"
            );
        }
    }
    Ok(bodies)
}

async fn load_requests_by_ids(
    access: &ConfigAccess,
    request_ids: &[String],
) -> Result<Vec<TimelineRequestRow>> {
    use fields::agent_request as f;
    let mut rows = Vec::new();
    for batch in request_ids.chunks(REQUEST_BATCH_SIZE) {
        if batch.is_empty() {
            continue;
        }
        let query = Query::select(
            Selection::doc_id()
                .field(f::REQUEST_ID)
                .field(f::NODE_DID)
                .field(f::REQUESTER_DID)
                .field(f::AGENT_DID)
                .field(f::SESSION_ID)
                .field(f::LIFECYCLE_STATE)
                .field(f::CREATED_AT)
                .field(f::CAUSED_BY_PARENT_REQUEST_ID)
                .field(f::CAUSED_BY_PARENT_REQUEST_DOC_ID)
                .field(f::CAUSED_BY_PARENT_TOOL_CALL_ID)
                .field(f::CAUSED_BY_PARENT_TOOL_CALL_DOC_ID),
        )
        .filter(Filter::eq(f::PURPOSE, "normal").and(Filter::any_of(f::REQUEST_ID, batch)))
        .order_by(f::CREATED_AT, Direction::Desc)
        .render();
        let response = access.read(&query).await?;
        let batch_rows: Vec<AgentRequestRow> = decode_collection(&response, "AgentRequest")?;
        rows.extend(batch_rows.into_iter().map(TimelineRequestRow::from));
    }
    Ok(rows)
}

async fn load_child_requests_for_parents(
    access: &ConfigAccess,
    parent_doc_ids: &[String],
) -> Result<Vec<TimelineRequestRow>> {
    use fields::agent_request as f;
    let mut rows = Vec::new();
    for batch in parent_doc_ids.chunks(REQUEST_BATCH_SIZE) {
        if batch.is_empty() {
            continue;
        }
        let query = Query::select(
            Selection::doc_id()
                .field(f::REQUEST_ID)
                .field(f::NODE_DID)
                .field(f::REQUESTER_DID)
                .field(f::AGENT_DID)
                .field(f::SESSION_ID)
                .field(f::LIFECYCLE_STATE)
                .field(f::CREATED_AT)
                .field(f::CAUSED_BY_PARENT_REQUEST_ID)
                .field(f::CAUSED_BY_PARENT_REQUEST_DOC_ID)
                .field(f::CAUSED_BY_PARENT_TOOL_CALL_ID)
                .field(f::CAUSED_BY_PARENT_TOOL_CALL_DOC_ID),
        )
        .filter(
            Filter::eq(f::PURPOSE, "normal")
                .and(Filter::any_of(f::CAUSED_BY_PARENT_REQUEST_DOC_ID, batch)),
        )
        .order_by(f::CREATED_AT, Direction::Asc)
        .render();
        let response = access.read(&query).await?;
        let batch_rows: Vec<AgentRequestRow> = decode_collection(&response, "AgentRequest")?;
        rows.extend(batch_rows.into_iter().map(TimelineRequestRow::from));
    }
    Ok(rows)
}

async fn load_metadata_batches(
    access: &ConfigAccess,
    request_doc_ids: &[String],
    out: &mut TrialTranscriptRows,
) -> Result<()> {
    use fields::{
        agent_tool_call as tool, compaction_entry as comp, inference_call as call,
        provider_context_reduction as pcr, rendered_request as rr,
    };
    for batch in request_doc_ids.chunks(REQUEST_BATCH_SIZE) {
        if batch.is_empty() {
            continue;
        }
        let requested: RapidHashSet<&str> = batch.iter().map(String::as_str).collect();
        let query = QuerySet::new()
            .plain(
                &Query::select(
                    Selection::doc_id()
                        .field(call::CALL_ID)
                        .field(call::REQUEST_ID)
                        .field(call::REQUEST_DOC_ID)
                        .field(call::CALL_SEQ)
                        .field(call::ATTEMPT)
                        .field(call::CALL_STATE)
                        .field(call::BACKEND_ID)
                        .field(call::AGENT_DID)
                        .field(call::NODE_DID)
                        .field(call::CALL_KIND)
                        .field(call::PROMPT_TOKENS)
                        .field(call::COMPLETION_TOKENS)
                        .field(call::CACHED_INPUT_TOKENS)
                        .field(call::CACHE_CREATION_INPUT_TOKENS)
                        .field(call::REASONING_OUTPUT_TOKENS),
                )
                .filter(Filter::any_of(call::REQUEST_DOC_ID, batch)),
            )
            .plain(
                &Query::select(
                    Selection::new()
                        .field(tool::REQUEST_DOC_ID)
                        .field(tool::TOOL_NAME)
                        .field(tool::LIFECYCLE_STATE),
                )
                .filter(Filter::any_of(tool::REQUEST_DOC_ID, batch)),
            )
            .plain(
                &Query::select(
                    Selection::doc_id()
                        .field(comp::COMPACTION_KEY)
                        .field(comp::REQUEST_ID)
                        .field(comp::REQUEST_DOC_ID)
                        .field(comp::SESSION_ID)
                        .field(comp::SEQUENCE)
                        .field(comp::SUMMARY)
                        .field(comp::MESSAGES_COMPACTED)
                        .field(comp::COMPACTED_THROUGH_SEQUENCE)
                        .field(comp::SOURCE_MESSAGE_VERSIONS)
                        .field(comp::ORIGINAL_TOKENS)
                        .field(comp::COMPACTED_TOKENS)
                        .field(comp::CREATED_AT),
                )
                .filter(Filter::any_of(comp::REQUEST_DOC_ID, batch))
                .order_by(comp::SEQUENCE, Direction::Asc),
            )
            .plain(
                &Query::select(
                    Selection::doc_id()
                        .field(pcr::REDUCTION_KEY)
                        .field(pcr::REQUEST_ID)
                        .field(pcr::REQUEST_DOC_ID)
                        .field(pcr::SESSION_ID)
                        .field(pcr::REDUCTION_INDEX)
                        .field(pcr::TURN_INDEX)
                        .field(pcr::PARENT_REDUCTION_KEY)
                        .field(pcr::PRODUCER_CALL_ID)
                        .field(pcr::PRODUCER_CALL_SEQ)
                        .field(pcr::MESSAGES_COMPACTED)
                        .field(pcr::ORIGINAL_TOKENS)
                        .field(pcr::COMPACTED_TOKENS)
                        .field(pcr::CREATED_AT),
                )
                .filter(Filter::any_of(pcr::REQUEST_DOC_ID, batch)),
            )
            .plain(
                &Query::select(
                    Selection::doc_id()
                        .field(rr::CAPTURE_KEY)
                        .field(rr::REQUEST_DOC_ID)
                        .field(rr::REQUEST_ID)
                        .field(rr::SESSION_ID)
                        .field(rr::CAPTURE_SCOPE)
                        .field(rr::TURN_INDEX)
                        .field(rr::ATTEMPT)
                        .field(rr::CAPTURE_VERSION)
                        .field(rr::MODEL_NAME)
                        .field(rr::SOURCE)
                        .field(rr::PROVENANCE_JSON)
                        .field(rr::CREATED_AT),
                )
                .filter(Filter::any_of(rr::REQUEST_DOC_ID, batch))
                .order_by(rr::CREATED_AT, Direction::Asc),
            )
            .render();
        let response = access.read(&query).await?;
        let calls: Vec<TimelineInferenceCallRow> = decode_collection(&response, "InferenceCall")?;
        for row in calls {
            if let Some(doc_id) = row
                .request_doc_id
                .as_deref()
                .filter(|doc_id| requested.contains(doc_id))
            {
                out.inference_calls_by_doc
                    .entry(doc_id.to_owned())
                    .or_default()
                    .push(row);
            }
        }
        let tools: Vec<ToolCallSummaryRow> = decode_collection(&response, "AgentToolCall")?;
        for row in tools {
            if let Some(doc_id) = row
                .request_doc_id
                .as_deref()
                .filter(|doc_id| requested.contains(doc_id))
            {
                out.tool_calls_by_doc
                    .entry(doc_id.to_owned())
                    .or_default()
                    .push(row);
            }
        }
        let compactions: Vec<TimelineCompactionRow> =
            decode_collection(&response, "CompactionEntry")?;
        for row in compactions {
            if let Some(doc_id) = row
                .request_doc_id
                .as_deref()
                .filter(|doc_id| requested.contains(doc_id))
            {
                out.compactions_by_doc
                    .entry(doc_id.to_owned())
                    .or_default()
                    .push(row);
            }
        }
        let reductions: Vec<TimelineProviderContextReductionRow> =
            decode_collection(&response, "ProviderContextReduction")?;
        for row in reductions {
            if requested.contains(row.request_doc_id.as_str()) {
                out.reductions_by_doc
                    .entry(row.request_doc_id.clone())
                    .or_default()
                    .push(row);
            }
        }
        let rendered: Vec<TimelineRenderedRequestRow> =
            decode_collection(&response, "RenderedRequest")?;
        for row in rendered {
            if let Some(doc_id) = row
                .request_doc_id
                .as_deref()
                .filter(|doc_id| requested.contains(doc_id))
            {
                out.rendered_requests_by_doc
                    .entry(doc_id.to_owned())
                    .or_default()
                    .push(row);
            }
        }
    }
    for calls in out.inference_calls_by_doc.values_mut() {
        calls.sort_by_key(|row| row.call_seq);
    }
    for compactions in out.compactions_by_doc.values_mut() {
        compactions.sort_by(|left, right| {
            left.sequence
                .cmp(&right.sequence)
                .then_with(|| left.compaction_key.cmp(&right.compaction_key))
        });
    }
    for reductions in out.reductions_by_doc.values_mut() {
        reductions.sort_by_key(|row| row.reduction_index);
    }
    for rendered in out.rendered_requests_by_doc.values_mut() {
        rendered.sort_by(|left, right| {
            left.created_at
                .cmp(&right.created_at)
                .then_with(|| left.capture_key.cmp(&right.capture_key))
        });
    }
    Ok(())
}

async fn load_settled_assistant_messages(
    access: &ConfigAccess,
    forest: &RequestForest,
    bound: std::time::Duration,
) -> Result<RapidHashMap<String, Result<Vec<TimelineMessageRow>, String>>> {
    let deadline = nuclei::time::Instant::now() + bound;
    loop {
        match load_assistant_messages_once(access, forest).await {
            Err(error)
                if canonical_read_loading(&error) && nuclei::time::Instant::now() < deadline =>
            {
                nuclei::time::sleep(SETTLE_RETRY_INTERVAL).await;
            }
            result => return result,
        }
    }
}

type RequestScopeMap = RapidHashMap<String, (Option<String>, Option<String>, Option<String>)>;

async fn load_assistant_messages_once(
    access: &ConfigAccess,
    forest: &RequestForest,
) -> Result<RapidHashMap<String, Result<Vec<TimelineMessageRow>, String>>> {
    let request_scopes: RequestScopeMap = forest
        .request_by_doc_id
        .iter()
        .map(|(doc_id, request)| {
            (
                doc_id.clone(),
                (
                    request.node_did.clone(),
                    request.session_id.clone(),
                    request.requester_did.clone(),
                ),
            )
        })
        .collect();
    let doc_ids = forest.ordered_doc_ids.clone();
    access
        .transact_readonly("eval.transcript.assistant_messages", move |txn| {
            let doc_ids = doc_ids.clone();
            let request_scopes = request_scopes.clone();
            Box::pin(async move {
                let headers = fetch_assistant_headers(txn, &doc_ids, &request_scopes).await?;
                reconstruct_assistant_headers(txn, headers).await
            })
        })
        .await
}

async fn fetch_assistant_headers(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    doc_ids: &[String],
    request_scopes: &RequestScopeMap,
) -> Result<Vec<gents_protocol::output::rows::TranscriptMessageRow>> {
    use fields::agent_message as f;
    let mut seen = RapidHashSet::default();
    let mut headers = Vec::new();
    for batch in doc_ids.chunks(REQUEST_BATCH_SIZE) {
        if batch.is_empty() {
            continue;
        }
        let query = Query::select(Selection::owned(AGENT_MESSAGE_FIELDS))
            .filter(Filter::any_of(f::REQUEST_DOC_ID, batch).and(Filter::eq(f::ROLE, "assistant")))
            .order_by(f::SEQUENCE, Direction::Asc)
            .render();
        let response = txn.run(&query).await?;
        ensure_no_graphql_errors(&response, "AgentMessage")?;
        let raw_headers = response
            .pointer("/data/AgentMessage")
            .and_then(Value::as_array)
            .context("transcript AgentMessage query omitted rows")?;
        for row in raw_headers {
            let header = decode_transcript_message_row(row)?;
            let Some(req_doc_id) = header.message.request_doc_id.as_deref() else {
                continue;
            };
            let Some((expected_node, expected_session, expected_requester)) =
                request_scopes.get(req_doc_id)
            else {
                continue;
            };
            if expected_node.as_deref() != Some(header.message.node_did.as_str())
                || expected_session.as_deref() != Some(header.message.session_id.as_str())
                || *expected_requester != header.message.requester_did
            {
                continue;
            }
            if seen.insert(header.doc_id.clone()) {
                headers.push(header);
            }
        }
    }
    headers.sort_by(|left, right| {
        left.message
            .sequence
            .cmp(&right.message.sequence)
            .then_with(|| left.doc_id.cmp(&right.doc_id))
    });
    Ok(headers)
}

async fn reconstruct_assistant_headers(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    headers: Vec<gents_protocol::output::rows::TranscriptMessageRow>,
) -> Result<RapidHashMap<String, Result<Vec<TimelineMessageRow>, String>>> {
    let mut by_scope: BTreeMap<
        (String, Option<String>),
        BTreeMap<String, Vec<gents_protocol::output::rows::TranscriptMessageRow>>,
    > = BTreeMap::new();
    for header in headers {
        let Some(req_doc_id) = header.message.request_doc_id.clone() else {
            continue;
        };
        by_scope
            .entry((
                header.message.node_did.clone(),
                header.message.requester_did.clone(),
            ))
            .or_default()
            .entry(req_doc_id)
            .or_default()
            .push(header);
    }
    let mut resolved = RapidHashMap::default();
    for ((node_did, requester_did), by_request) in by_scope {
        let mut reader = TxnCanonicalReader::new(txn, &node_did, requester_did.as_deref());
        for group in by_request.values() {
            reader.observe_headers(group);
        }
        for (req_doc_id, group) in by_request {
            let result = reconstruct_request_assistant_messages(&mut reader, group).await?;
            reader.clear_output_cache();
            resolved.insert(req_doc_id, result);
        }
    }
    Ok(resolved)
}

async fn reconstruct_request_assistant_messages(
    reader: &mut TxnCanonicalReader<'_, '_>,
    group: Vec<gents_protocol::output::rows::TranscriptMessageRow>,
) -> Result<Result<Vec<TimelineMessageRow>, String>> {
    let mut messages = Vec::with_capacity(group.len());
    for header in group {
        let physical_id = header.doc_id.clone();
        match reader.load_message(&physical_id).await {
            Ok((canonical_header, message)) => {
                if canonical_header != header.message {
                    return Ok(Err(format!(
                        "canonical AgentMessage {physical_id} changed during transcript reconstruction"
                    )));
                }
                messages.push(TimelineMessageRow {
                    doc_id: Some(physical_id),
                    session_id: canonical_header.session_id.clone(),
                    request_doc_id: canonical_header.request_doc_id.clone(),
                    sequence: i64::from(canonical_header.sequence),
                    timestamp: Some(canonical_header.created_at.clone()),
                    node_did: Some(canonical_header.node_did.clone()),
                    header: canonical_header,
                    message,
                });
            }
            Err(error) if canonical_read_loading(&error) => {
                return Err(error.context(format!(
                    "resolving canonical AgentMessage {physical_id} for transcript"
                )));
            }
            Err(error) => {
                return Ok(Err(format!(
                    "resolving canonical AgentMessage {physical_id} for transcript: {error:#}"
                )));
            }
        }
    }
    messages.sort_by(|left, right| {
        left.sequence
            .cmp(&right.sequence)
            .then_with(|| left.header.message_key.cmp(&right.header.message_key))
    });
    Ok(Ok(messages))
}

fn ensure_no_graphql_errors(response: &Value, collection: &str) -> Result<()> {
    anyhow::ensure!(
        response.get("errors").is_none_or(|errors| {
            errors.is_null() || errors.as_array().is_some_and(Vec::is_empty)
        }),
        "transcript {collection} query failed: {}",
        response["errors"]
    );
    Ok(())
}

fn decode_collection<T>(response: &Value, collection: &str) -> Result<Vec<T>>
where
    T: DeserializeOwned,
{
    ensure_no_graphql_errors(response, collection)?;
    let rows = response
        .get("data")
        .and_then(|data| data.get(collection))
        .cloned()
        .with_context(|| format!("transcript query omitted {collection} rows"))?;
    serde_json::from_value(rows).with_context(|| format!("decoding transcript {collection} rows"))
}
