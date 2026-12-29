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
const SEGMENT_PRELOAD_CHUNK: usize = 32;
const SETTLE_RETRY_INTERVAL: std::time::Duration = std::time::Duration::from_millis(50);

#[derive(Clone, Debug, Deserialize)]
pub(super) struct ToolCallSummaryRow {
    #[serde(default, rename = "_docID")]
    pub(super) doc_id: Option<String>,
    #[serde(default)]
    pub(super) request_id: Option<String>,
    #[serde(default)]
    pub(super) request_doc_id: Option<String>,
    #[serde(default)]
    pub(super) node_did: Option<String>,
    #[serde(default)]
    pub(super) session_id: Option<String>,
    #[serde(default)]
    pub(super) requester_did: Option<String>,
    #[serde(default)]
    pub(super) tool_call_id: String,
    #[serde(default)]
    pub(super) tool_name: String,
    #[serde(default)]
    pub(super) lifecycle_state: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct ScopedCompactionRow {
    #[serde(flatten)]
    row: TimelineCompactionRow,
    #[serde(default)]
    node_did: Option<String>,
    #[serde(default)]
    requester_did: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct ScopedRenderedRequestRow {
    #[serde(flatten)]
    row: TimelineRenderedRequestRow,
    #[serde(default)]
    node_did: Option<String>,
    #[serde(default)]
    requester_did: Option<String>,
    #[serde(default)]
    request_json: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct RequestIdRefRow {
    #[serde(default, rename = "_docID")]
    doc_id: Option<String>,
    #[serde(default)]
    request_id: String,
}

#[derive(Clone, Debug)]
pub(super) struct ChildLink {
    pub(super) doc_id: Option<String>,
    pub(super) request_id: String,
    pub(super) session_id: Option<String>,
    pub(super) lifecycle_state: Option<String>,
    pub(super) caused_by_tool_call_id: Option<String>,
    pub(super) caused_by_tool_call_doc_id: Option<String>,
    pub(super) same_session: bool,
}

pub(super) struct RequestForest {
    pub(super) root_doc_by_id: RapidHashMap<String, Result<String, String>>,
    pub(super) ambiguous_request_ids: RapidHashMap<String, usize>,
    pub(super) parent_errors_by_doc: RapidHashMap<String, String>,
    pub(super) children_by_parent_doc: RapidHashMap<String, Vec<ChildLink>>,
    pub(super) request_by_doc_id: RapidHashMap<String, TimelineRequestRow>,
    checked_ambiguity_ids: RapidHashSet<String>,
}

impl RequestForest {
    pub(super) fn empty() -> Self {
        Self {
            root_doc_by_id: RapidHashMap::default(),
            ambiguous_request_ids: RapidHashMap::default(),
            parent_errors_by_doc: RapidHashMap::default(),
            children_by_parent_doc: RapidHashMap::default(),
            request_by_doc_id: RapidHashMap::default(),
            checked_ambiguity_ids: RapidHashSet::default(),
        }
    }

    /// Loads `request_ids` and all of their causal descendants, returning the
    /// newly discovered physical document IDs in BFS order.
    pub(super) async fn load_roots_and_descendants(
        &mut self,
        access: &ConfigAccess,
        request_ids: &[String],
    ) -> Result<Vec<String>> {
        let missing_ids = request_ids
            .iter()
            .filter(|id| !self.root_doc_by_id.contains_key(id.as_str()))
            .cloned()
            .collect::<RapidHashSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        if missing_ids.is_empty() {
            return Ok(Vec::new());
        }
        let fetched = load_requests_by_ids(access, &missing_ids).await?;
        let mut grouped: RapidHashMap<String, Vec<TimelineRequestRow>> = RapidHashMap::default();
        for row in fetched {
            grouped.entry(row.request_id.clone()).or_default().push(row);
        }
        let mut newly_discovered = Vec::new();
        let mut frontier = Vec::new();
        for request_id in missing_ids {
            self.checked_ambiguity_ids.insert(request_id.clone());
            match grouped.remove(&request_id).unwrap_or_default() {
                mut rows if rows.len() == 1 => {
                    let row = rows.remove(0);
                    let Some(doc_id) = row.doc_id.clone().filter(|id| !id.trim().is_empty()) else {
                        self.root_doc_by_id.insert(
                            request_id,
                            Err("timeline root AgentRequest has no _docID".to_owned()),
                        );
                        continue;
                    };
                    if !self.request_by_doc_id.contains_key(&doc_id) {
                        self.request_by_doc_id.insert(doc_id.clone(), row);
                        newly_discovered.push(doc_id.clone());
                        frontier.push(doc_id.clone());
                    }
                    self.root_doc_by_id.insert(request_id, Ok(doc_id));
                }
                rows if rows.is_empty() => {
                    self.root_doc_by_id.insert(
                        request_id.clone(),
                        Err(format!("request {request_id} not found")),
                    );
                }
                rows => {
                    let count = rows.len();
                    self.ambiguous_request_ids.insert(request_id.clone(), count);
                    self.root_doc_by_id.insert(
                        request_id.clone(),
                        Err(format!(
                            "request_id {request_id} is ambiguous across {count} AgentRequest documents"
                        )),
                    );
                }
            }
        }
        let child_docs = self.expand_children(access, frontier).await?;
        newly_discovered.extend(child_docs);
        self.check_child_ambiguities(access, &newly_discovered)
            .await?;
        Ok(newly_discovered)
    }

    async fn expand_children(
        &mut self,
        access: &ConfigAccess,
        mut frontier: Vec<String>,
    ) -> Result<Vec<String>> {
        let mut discovered = Vec::new();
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
                let Some(parent) = self.request_by_doc_id.get(&parent_doc_id).cloned() else {
                    continue;
                };
                let mut same_session = Vec::new();
                let mut other_session = Vec::new();
                let mut parent_mismatch = None;
                for child in by_parent.remove(&parent_doc_id).unwrap_or_default() {
                    if child.caused_by_parent_request_id.as_deref()
                        != Some(parent.request_id.as_str())
                    {
                        if parent_mismatch.is_none() {
                            parent_mismatch = Some(format!(
                                "child AgentRequest {} physical parent is {}, but logical parent is {:?}",
                                child.request_id, parent_doc_id, child.caused_by_parent_request_id
                            ));
                        }
                        continue;
                    }
                    let same = parent.session_id.is_some()
                        && child.session_id == parent.session_id
                        && child.node_did == parent.node_did
                        && child.requester_did == parent.requester_did;
                    let link = ChildLink {
                        doc_id: child.doc_id.clone(),
                        request_id: child.request_id.clone(),
                        session_id: child.session_id.clone(),
                        lifecycle_state: child
                            .lifecycle_state
                            .map(|state| state.as_str().to_owned()),
                        caused_by_tool_call_id: child.caused_by_parent_tool_call_id.clone(),
                        caused_by_tool_call_doc_id: child.caused_by_parent_tool_call_doc_id.clone(),
                        same_session: same,
                    };
                    if let Some(child_doc_id) = child.doc_id.clone() {
                        if !self.request_by_doc_id.contains_key(&child_doc_id) {
                            self.request_by_doc_id
                                .insert(child_doc_id.clone(), child.clone());
                            discovered.push(child_doc_id.clone());
                            next_frontier.push(child_doc_id);
                        }
                    }
                    if same {
                        same_session.push(link);
                    } else {
                        other_session.push(link);
                    }
                }
                if let Some(error) = parent_mismatch {
                    self.parent_errors_by_doc
                        .entry(parent_doc_id.clone())
                        .or_insert(error);
                }
                same_session.extend(other_session);
                self.children_by_parent_doc
                    .insert(parent_doc_id, same_session);
            }
            frontier = next_frontier;
        }
        Ok(discovered)
    }

    async fn check_child_ambiguities(
        &mut self,
        access: &ConfigAccess,
        new_doc_ids: &[String],
    ) -> Result<()> {
        let unchecked = new_doc_ids
            .iter()
            .filter_map(|doc_id| self.request_by_doc_id.get(doc_id))
            .map(|row| row.request_id.clone())
            .filter(|request_id| !self.checked_ambiguity_ids.contains(request_id.as_str()))
            .collect::<RapidHashSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        if unchecked.is_empty() {
            return Ok(());
        }
        let refs = load_request_id_refs(access, &unchecked).await?;
        let mut docs_by_id: RapidHashMap<String, RapidHashSet<String>> = RapidHashMap::default();
        for row in refs {
            if let Some(doc_id) = row.doc_id {
                docs_by_id.entry(row.request_id).or_default().insert(doc_id);
            }
        }
        for request_id in unchecked {
            self.checked_ambiguity_ids.insert(request_id.clone());
            if let Some(docs) = docs_by_id.get(&request_id) {
                if docs.len() > 1 {
                    self.ambiguous_request_ids.insert(request_id, docs.len());
                }
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct TrialTranscriptRows {
    pub(super) inference_calls_by_doc: RapidHashMap<String, Vec<TimelineInferenceCallRow>>,
    pub(super) tool_calls_by_doc: RapidHashMap<String, Vec<ToolCallSummaryRow>>,
    pub(super) compactions_by_doc: RapidHashMap<String, Vec<TimelineCompactionRow>>,
    pub(super) reductions_by_doc: RapidHashMap<String, Vec<TimelineProviderContextReductionRow>>,
    pub(super) rendered_requests_by_doc: RapidHashMap<String, Vec<TimelineRenderedRequestRow>>,
    pub(super) capture_bodies_by_doc: RapidHashMap<String, String>,
    pub(super) assistant_messages_by_doc:
        RapidHashMap<String, Result<Vec<TimelineMessageRow>, String>>,
    pub(super) request_errors_by_doc: RapidHashMap<String, String>,
}

impl TrialTranscriptRows {
    pub(super) async fn load_more(
        &mut self,
        access: &ConfigAccess,
        forest: &RequestForest,
        doc_ids: &[String],
    ) -> Result<()> {
        if doc_ids.is_empty() {
            return Ok(());
        }
        let (meta, assistant_messages) = futures::try_join!(
            load_metadata_batches(access, forest, doc_ids),
            load_settled_assistant_messages(access, forest, doc_ids, RUN_TIMELINE_SETTLE_BOUND),
        )?;
        self.inference_calls_by_doc
            .extend(meta.inference_calls_by_doc);
        self.tool_calls_by_doc.extend(meta.tool_calls_by_doc);
        self.compactions_by_doc.extend(meta.compactions_by_doc);
        self.reductions_by_doc.extend(meta.reductions_by_doc);
        self.rendered_requests_by_doc
            .extend(meta.rendered_requests_by_doc);
        self.capture_bodies_by_doc
            .extend(meta.capture_bodies_by_doc);
        self.request_errors_by_doc
            .extend(meta.request_errors_by_doc);
        self.assistant_messages_by_doc.extend(assistant_messages);
        Ok(())
    }
}

#[derive(Default)]
struct MetadataBatchResult {
    inference_calls_by_doc: RapidHashMap<String, Vec<TimelineInferenceCallRow>>,
    tool_calls_by_doc: RapidHashMap<String, Vec<ToolCallSummaryRow>>,
    compactions_by_doc: RapidHashMap<String, Vec<TimelineCompactionRow>>,
    reductions_by_doc: RapidHashMap<String, Vec<TimelineProviderContextReductionRow>>,
    rendered_requests_by_doc: RapidHashMap<String, Vec<TimelineRenderedRequestRow>>,
    capture_bodies_by_doc: RapidHashMap<String, String>,
    request_errors_by_doc: RapidHashMap<String, String>,
}

fn agent_request_selection() -> Selection<fields::agent_request::Doc> {
    use fields::agent_request as f;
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
        .field(f::CAUSED_BY_PARENT_TOOL_CALL_DOC_ID)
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
        let query = Query::select(agent_request_selection())
            .filter(Filter::eq(f::PURPOSE, "normal").and(Filter::any_of(f::REQUEST_ID, batch)))
            .order_by(f::CREATED_AT, Direction::Desc)
            .render();
        let mut response = access.read(&query).await?;
        let batch_rows: Vec<AgentRequestRow> = decode_collection(&mut response, "AgentRequest")?;
        rows.extend(batch_rows.into_iter().map(TimelineRequestRow::from));
    }
    Ok(rows)
}

async fn load_request_id_refs(
    access: &ConfigAccess,
    request_ids: &[String],
) -> Result<Vec<RequestIdRefRow>> {
    use fields::agent_request as f;
    let mut rows = Vec::new();
    for batch in request_ids.chunks(REQUEST_BATCH_SIZE) {
        if batch.is_empty() {
            continue;
        }
        let query = Query::select(Selection::doc_id().field(f::REQUEST_ID))
            .filter(Filter::eq(f::PURPOSE, "normal").and(Filter::any_of(f::REQUEST_ID, batch)))
            .render();
        let mut response = access.read(&query).await?;
        rows.extend(decode_collection::<RequestIdRefRow>(
            &mut response,
            "AgentRequest",
        )?);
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
        let query = Query::select(agent_request_selection())
            .filter(
                Filter::eq(f::PURPOSE, "normal")
                    .and(Filter::any_of(f::CAUSED_BY_PARENT_REQUEST_DOC_ID, batch)),
            )
            .order_by(f::CREATED_AT, Direction::Asc)
            .render();
        let mut response = access.read(&query).await?;
        let batch_rows: Vec<AgentRequestRow> = decode_collection(&mut response, "AgentRequest")?;
        rows.extend(batch_rows.into_iter().map(TimelineRequestRow::from));
    }
    Ok(rows)
}

async fn load_metadata_batches(
    access: &ConfigAccess,
    forest: &RequestForest,
    request_doc_ids: &[String],
) -> Result<MetadataBatchResult> {
    let mut out = MetadataBatchResult::default();
    for doc_id in request_doc_ids {
        if let Some(request) = forest.request_by_doc_id.get(doc_id) {
            if request.session_id.is_some() && nonempty(request.node_did.as_deref()).is_none() {
                out.request_errors_by_doc.insert(
                    doc_id.clone(),
                    "timeline session request has no owner".to_owned(),
                );
            }
        }
    }
    for batch in request_doc_ids.chunks(REQUEST_BATCH_SIZE) {
        if batch.is_empty() {
            continue;
        }
        let mut response = access.read(&metadata_batch_query(batch)).await?;
        let requested: RapidHashSet<&str> = batch.iter().map(String::as_str).collect();
        ingest_inference_calls(&mut response, forest, &requested, &mut out)?;
        ingest_tool_calls(&mut response, forest, &requested, &mut out)?;
        ingest_compactions(&mut response, forest, &requested, &mut out)?;
        ingest_reductions(&mut response, forest, &requested, &mut out)?;
        ingest_rendered_requests(&mut response, forest, &requested, &mut out)?;
    }
    validate_parent_tool_bridges(forest, request_doc_ids, &mut out);
    sort_metadata_rows(&mut out);
    Ok(out)
}

fn metadata_batch_query(batch: &[String]) -> gents_protocol::document_query::Rendered {
    use fields::{
        agent_tool_call as tool, compaction_entry as comp, inference_call as call,
        provider_context_reduction as pcr, rendered_request as rr,
    };
    QuerySet::new()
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
                Selection::doc_id()
                    .field(tool::REQUEST_ID)
                    .field(tool::REQUEST_DOC_ID)
                    .field(tool::NODE_DID)
                    .field(tool::SESSION_ID)
                    .field(tool::REQUESTER_DID)
                    .field(tool::TOOL_CALL_ID)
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
                    .field(comp::NODE_DID)
                    .field(comp::SESSION_ID)
                    .field(comp::REQUESTER_DID)
                    .field(comp::SEQUENCE)
                    .field(comp::MESSAGES_COMPACTED)
                    .field(comp::COMPACTED_THROUGH_SEQUENCE)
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
                    .field(rr::NODE_DID)
                    .field(rr::SESSION_ID)
                    .field(rr::REQUESTER_DID)
                    .field(rr::CAPTURE_SCOPE)
                    .field(rr::TURN_INDEX)
                    .field(rr::ATTEMPT)
                    .field(rr::CAPTURE_VERSION)
                    .field(rr::MODEL_NAME)
                    .field(rr::SOURCE)
                    .field(rr::PROVENANCE_JSON)
                    .field(rr::REQUEST_JSON)
                    .field(rr::CREATED_AT),
            )
            .filter(Filter::any_of(rr::REQUEST_DOC_ID, batch))
            .order_by(rr::CREATED_AT, Direction::Asc),
        )
        .render()
}

fn ingest_inference_calls(
    response: &mut Value,
    forest: &RequestForest,
    requested: &RapidHashSet<&str>,
    out: &mut MetadataBatchResult,
) -> Result<()> {
    let calls: Vec<TimelineInferenceCallRow> = decode_collection(response, "InferenceCall")?;
    for row in calls {
        let Some(doc_id) = row
            .request_doc_id
            .as_deref()
            .filter(|doc_id| requested.contains(doc_id))
        else {
            continue;
        };
        let Some(request) = forest.request_by_doc_id.get(doc_id) else {
            continue;
        };
        if nonempty(Some(row.request_id.as_str())) != Some(request.request_id.as_str()) {
            let label = row.doc_id.as_deref().unwrap_or(&row.call_id);
            record_request_error(
                &mut out.request_errors_by_doc,
                doc_id,
                format!(
                    "InferenceCall {label} request_doc_id {doc_id} belongs to {}, not {}",
                    request.request_id, row.request_id
                ),
            );
            continue;
        }
        out.inference_calls_by_doc
            .entry(doc_id.to_owned())
            .or_default()
            .push(row);
    }
    Ok(())
}

fn ingest_tool_calls(
    response: &mut Value,
    forest: &RequestForest,
    requested: &RapidHashSet<&str>,
    out: &mut MetadataBatchResult,
) -> Result<()> {
    let tools: Vec<ToolCallSummaryRow> = decode_collection(response, "AgentToolCall")?;
    for row in tools {
        let Some(doc_id) = row
            .request_doc_id
            .as_deref()
            .filter(|doc_id| requested.contains(doc_id))
        else {
            continue;
        };
        let Some(request) = forest.request_by_doc_id.get(doc_id) else {
            continue;
        };
        if !matches_session_scope(
            request,
            row.node_did.as_deref(),
            row.session_id.as_deref(),
            row.requester_did.as_deref(),
        ) {
            continue;
        }
        if let Err(error) = check_optional_request_binding(
            "AgentToolCall",
            row.doc_id.as_deref().unwrap_or(&row.tool_call_id),
            &request.request_id,
            doc_id,
            row.request_id.as_deref(),
        ) {
            record_request_error(&mut out.request_errors_by_doc, doc_id, error);
            continue;
        }
        if nonempty(row.lifecycle_state.as_deref()).is_none() {
            record_request_error(
                &mut out.request_errors_by_doc,
                doc_id,
                "timeline AgentToolCall omits authoritative lifecycle_state".to_owned(),
            );
            continue;
        }
        out.tool_calls_by_doc
            .entry(doc_id.to_owned())
            .or_default()
            .push(row);
    }
    Ok(())
}

fn ingest_compactions(
    response: &mut Value,
    forest: &RequestForest,
    requested: &RapidHashSet<&str>,
    out: &mut MetadataBatchResult,
) -> Result<()> {
    let compactions: Vec<ScopedCompactionRow> = decode_collection(response, "CompactionEntry")?;
    for scoped in compactions {
        let row = scoped.row;
        let Some(doc_id) = row
            .request_doc_id
            .as_deref()
            .filter(|doc_id| requested.contains(doc_id))
        else {
            continue;
        };
        let Some(request) = forest.request_by_doc_id.get(doc_id) else {
            continue;
        };
        if !matches_session_scope(
            request,
            scoped.node_did.as_deref(),
            Some(row.session_id.as_str()),
            scoped.requester_did.as_deref(),
        ) {
            continue;
        }
        if let Err(error) = check_optional_request_binding(
            "CompactionEntry",
            row.doc_id.as_deref().unwrap_or(&row.compaction_key),
            &request.request_id,
            doc_id,
            row.request_id.as_deref(),
        ) {
            record_request_error(&mut out.request_errors_by_doc, doc_id, error);
            continue;
        }
        out.compactions_by_doc
            .entry(doc_id.to_owned())
            .or_default()
            .push(row);
    }
    Ok(())
}

fn ingest_reductions(
    response: &mut Value,
    forest: &RequestForest,
    requested: &RapidHashSet<&str>,
    out: &mut MetadataBatchResult,
) -> Result<()> {
    let reductions: Vec<TimelineProviderContextReductionRow> =
        decode_collection(response, "ProviderContextReduction")?;
    for row in reductions {
        if !requested.contains(row.request_doc_id.as_str()) {
            continue;
        }
        let doc_id = row.request_doc_id.clone();
        let Some(request) = forest.request_by_doc_id.get(&doc_id) else {
            continue;
        };
        if nonempty(Some(row.request_id.as_str())) != Some(request.request_id.as_str()) {
            record_request_error(
                &mut out.request_errors_by_doc,
                &doc_id,
                format!(
                    "ProviderContextReduction {} request_doc_id {doc_id} belongs to {}, not {}",
                    row.reduction_key, request.request_id, row.request_id
                ),
            );
            continue;
        }
        out.reductions_by_doc.entry(doc_id).or_default().push(row);
    }
    Ok(())
}

fn ingest_rendered_requests(
    response: &mut Value,
    forest: &RequestForest,
    requested: &RapidHashSet<&str>,
    out: &mut MetadataBatchResult,
) -> Result<()> {
    let rendered: Vec<ScopedRenderedRequestRow> = decode_collection(response, "RenderedRequest")?;
    for scoped in rendered {
        let row = scoped.row;
        let Some(doc_id) = row
            .request_doc_id
            .as_deref()
            .filter(|doc_id| requested.contains(doc_id))
        else {
            continue;
        };
        let Some(request) = forest.request_by_doc_id.get(doc_id) else {
            continue;
        };
        if request.session_id.is_some()
            && !matches_rendered_scope(
                request,
                scoped.node_did.as_deref(),
                row.session_id.as_deref(),
                scoped.requester_did.as_deref(),
            )
        {
            continue;
        }
        if let Err(error) = check_optional_request_binding(
            "RenderedRequest",
            row.doc_id.as_deref().unwrap_or(&row.capture_key),
            &request.request_id,
            doc_id,
            row.request_id.as_deref(),
        ) {
            record_request_error(&mut out.request_errors_by_doc, doc_id, error);
            continue;
        }
        if let (Some(capture_doc_id), Some(request_json)) =
            (row.doc_id.as_deref(), scoped.request_json)
        {
            out.capture_bodies_by_doc
                .insert(capture_doc_id.to_owned(), request_json);
        }
        out.rendered_requests_by_doc
            .entry(doc_id.to_owned())
            .or_default()
            .push(row);
    }
    Ok(())
}

fn validate_parent_tool_bridges(
    forest: &RequestForest,
    request_doc_ids: &[String],
    out: &mut MetadataBatchResult,
) {
    for parent_doc_id in request_doc_ids {
        let Some(parent) = forest.request_by_doc_id.get(parent_doc_id) else {
            continue;
        };
        let Some(children) = forest.children_by_parent_doc.get(parent_doc_id) else {
            continue;
        };
        let tools = out
            .tool_calls_by_doc
            .get(parent_doc_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        for child in children {
            let tool_doc_id = nonempty(child.caused_by_tool_call_doc_id.as_deref());
            let logical_tool_id = nonempty(child.caused_by_tool_call_id.as_deref());
            let (tool_doc_id, logical_tool_id) = match (tool_doc_id, logical_tool_id) {
                (None, None) => continue,
                (Some(tool_doc_id), Some(logical_tool_id)) => (tool_doc_id, logical_tool_id),
                _ => {
                    record_request_error(
                        &mut out.request_errors_by_doc,
                        parent_doc_id,
                        format!(
                            "child AgentRequest {} has incomplete parent tool lineage",
                            child.request_id
                        ),
                    );
                    continue;
                }
            };
            let Some(tool) = tools
                .iter()
                .find(|tool| nonempty(tool.doc_id.as_deref()) == Some(tool_doc_id))
            else {
                record_request_error(
                    &mut out.request_errors_by_doc,
                    parent_doc_id,
                    format!(
                        "child AgentRequest {} points to missing AgentToolCall {tool_doc_id}",
                        child.request_id
                    ),
                );
                continue;
            };
            if nonempty(tool.request_doc_id.as_deref()) != Some(parent_doc_id.as_str())
                || nonempty(tool.request_id.as_deref()) != Some(parent.request_id.as_str())
                || tool.tool_call_id != logical_tool_id
            {
                record_request_error(
                    &mut out.request_errors_by_doc,
                    parent_doc_id,
                    format!(
                        "child AgentRequest {} has a mismatched physical AgentToolCall bridge {tool_doc_id}",
                        child.request_id
                    ),
                );
            }
        }
    }
}

fn sort_metadata_rows(out: &mut MetadataBatchResult) {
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
}

fn matches_session_scope(
    request: &TimelineRequestRow,
    node_did: Option<&str>,
    session_id: Option<&str>,
    requester_did: Option<&str>,
) -> bool {
    let Some(expected_session) = request.session_id.as_deref() else {
        return false;
    };
    let Some(expected_node) = nonempty(request.node_did.as_deref()) else {
        return false;
    };
    node_did == Some(expected_node)
        && session_id == Some(expected_session)
        && requester_did == request.requester_did.as_deref()
}

fn matches_rendered_scope(
    request: &TimelineRequestRow,
    node_did: Option<&str>,
    session_id: Option<&str>,
    requester_did: Option<&str>,
) -> bool {
    let Some(expected_session) = request.session_id.as_deref() else {
        return false;
    };
    let Some(expected_node) = nonempty(request.node_did.as_deref()) else {
        return false;
    };
    let expected_requester = request.requester_did.as_deref().unwrap_or_default();
    let actual_requester = requester_did.unwrap_or_default();
    node_did == Some(expected_node)
        && session_id == Some(expected_session)
        && actual_requester == expected_requester
}

fn check_optional_request_binding(
    collection: &str,
    label: &str,
    expected_request_id: &str,
    request_doc_id: &str,
    actual_request_id: Option<&str>,
) -> std::result::Result<(), String> {
    match nonempty(actual_request_id) {
        Some(actual) if actual == expected_request_id => Ok(()),
        Some(actual) => Err(format!(
            "{collection} {label} request_doc_id {request_doc_id} belongs to {expected_request_id}, not {actual}"
        )),
        None => Err(format!(
            "{collection} {label} has incomplete request lineage: request_id={actual_request_id:?} request_doc_id={request_doc_id:?}"
        )),
    }
}

fn record_request_error(errors: &mut RapidHashMap<String, String>, doc_id: &str, error: String) {
    errors.entry(doc_id.to_owned()).or_insert(error);
}

fn nonempty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

type RequestScopeMap = RapidHashMap<String, (Option<String>, Option<String>, Option<String>)>;

enum AssistantDocOutcome {
    Resolved(Vec<TimelineMessageRow>),
    Incomplete(String),
    Failed(String),
}

async fn load_settled_assistant_messages(
    access: &ConfigAccess,
    forest: &RequestForest,
    doc_ids: &[String],
    bound: std::time::Duration,
) -> Result<RapidHashMap<String, Result<Vec<TimelineMessageRow>, String>>> {
    let mut resolved: RapidHashMap<String, Result<Vec<TimelineMessageRow>, String>> =
        RapidHashMap::default();
    let mut pending = doc_ids.to_vec();
    let deadline = nuclei::time::Instant::now() + bound;
    loop {
        let batch_outcomes = load_assistant_messages_once(access, forest, &pending).await?;
        let mut still_incomplete = Vec::new();
        let mut last_incomplete_errors: RapidHashMap<String, String> = RapidHashMap::default();
        for (doc_id, outcome) in batch_outcomes {
            match outcome {
                AssistantDocOutcome::Resolved(messages) => {
                    resolved.insert(doc_id, Ok(messages));
                }
                AssistantDocOutcome::Failed(error) => {
                    resolved.insert(doc_id, Err(error));
                }
                AssistantDocOutcome::Incomplete(error) => {
                    last_incomplete_errors.insert(doc_id.clone(), error);
                    still_incomplete.push(doc_id);
                }
            }
        }
        if still_incomplete.is_empty() {
            return Ok(resolved);
        }
        if nuclei::time::Instant::now() >= deadline {
            for doc_id in still_incomplete {
                let error = last_incomplete_errors
                    .remove(&doc_id)
                    .unwrap_or_else(|| "canonical transcript reconstruction incomplete".to_owned());
                resolved.insert(doc_id, Err(error));
            }
            return Ok(resolved);
        }
        pending = still_incomplete;
        nuclei::time::sleep(SETTLE_RETRY_INTERVAL).await;
    }
}

async fn load_assistant_messages_once(
    access: &ConfigAccess,
    forest: &RequestForest,
    doc_ids: &[String],
) -> Result<RapidHashMap<String, AssistantDocOutcome>> {
    let request_scopes: RequestScopeMap = doc_ids
        .iter()
        .filter_map(|doc_id| {
            let request = forest.request_by_doc_id.get(doc_id)?;
            Some((
                doc_id.clone(),
                (
                    request.node_did.clone(),
                    request.session_id.clone(),
                    request.requester_did.clone(),
                ),
            ))
        })
        .collect();
    let doc_ids = doc_ids.to_vec();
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

/// Transcript headers by the document of the request that published them.
type HeadersByRequest = BTreeMap<String, Vec<gents_protocol::output::rows::TranscriptMessageRow>>;

async fn reconstruct_assistant_headers(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    headers: Vec<gents_protocol::output::rows::TranscriptMessageRow>,
) -> Result<RapidHashMap<String, AssistantDocOutcome>> {
    let mut by_scope: BTreeMap<(String, String, Option<String>), HeadersByRequest> =
        BTreeMap::new();
    for header in headers {
        let Some(req_doc_id) = header.message.request_doc_id.clone() else {
            continue;
        };
        by_scope
            .entry((
                header.message.node_did.clone(),
                header.message.session_id.clone(),
                header.message.requester_did.clone(),
            ))
            .or_default()
            .entry(req_doc_id)
            .or_default()
            .push(header);
    }
    let mut resolved = RapidHashMap::default();
    for ((node_did, session_id, requester_did), by_request) in by_scope {
        let mut reader = TxnCanonicalReader::new(txn, &node_did, requester_did.as_deref());
        for group in by_request.values() {
            reader.observe_headers(group);
        }
        let entries: Vec<(
            String,
            Vec<gents_protocol::output::rows::TranscriptMessageRow>,
        )> = by_request.into_iter().collect();
        for chunk in entries.chunks(SEGMENT_PRELOAD_CHUNK) {
            let chunk_doc_ids: Vec<String> =
                chunk.iter().map(|(doc_id, _)| doc_id.clone()).collect();
            let _ = reader
                .preload_request_output_segments(&session_id, &chunk_doc_ids)
                .await;
            for (req_doc_id, group) in chunk {
                let outcome = reconstruct_request_assistant_messages(&mut reader, group).await;
                resolved.insert(req_doc_id.clone(), outcome);
            }
            reader.clear_output_cache();
        }
    }
    Ok(resolved)
}

async fn reconstruct_request_assistant_messages(
    reader: &mut TxnCanonicalReader<'_, '_>,
    group: &[gents_protocol::output::rows::TranscriptMessageRow],
) -> AssistantDocOutcome {
    let mut messages = Vec::with_capacity(group.len());
    for header in group {
        let physical_id = header.doc_id.clone();
        match reader.load_message(&physical_id).await {
            Ok((canonical_header, message)) => {
                if canonical_header != header.message {
                    return AssistantDocOutcome::Failed(format!(
                        "canonical AgentMessage {physical_id} changed during transcript reconstruction"
                    ));
                }
                messages.push(TimelineMessageRow::from_canonical(
                    physical_id,
                    canonical_header,
                    message,
                ));
            }
            Err(error) if canonical_read_loading(&error) => {
                return AssistantDocOutcome::Incomplete(format!(
                    "resolving canonical AgentMessage {physical_id} for transcript: {error:#}"
                ));
            }
            Err(error) => {
                return AssistantDocOutcome::Failed(format!(
                    "resolving canonical AgentMessage {physical_id} for transcript: {error:#}"
                ));
            }
        }
    }
    messages.sort_by(|left, right| {
        left.sequence
            .cmp(&right.sequence)
            .then_with(|| left.header.message_key.cmp(&right.header.message_key))
    });
    AssistantDocOutcome::Resolved(messages)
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

fn decode_collection<T>(response: &mut Value, collection: &str) -> Result<Vec<T>>
where
    T: DeserializeOwned,
{
    ensure_no_graphql_errors(response, collection)?;
    let rows = response
        .get_mut("data")
        .and_then(|data| data.get_mut(collection))
        .map(Value::take)
        .with_context(|| format!("transcript query omitted {collection} rows"))?;
    serde_json::from_value(rows).with_context(|| format!("decoding transcript {collection} rows"))
}
