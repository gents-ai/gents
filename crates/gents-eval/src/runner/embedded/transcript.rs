//! A finished trial's provider transcripts, read from its retained home. Each
//! stage request yields the exact bodies it sent its provider and the
//! assistant messages it recorded, rendered as that provider's history renders
//! them, with each turn's reasoning, usage, tool calls and context reductions
//! behind them.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use futures::future::{BoxFuture, FutureExt};
use gents_documents::InferenceBackend;
use gents_inference::rendered_request::{
    decode_capture_json_from_cached, encoding::decode_capture_record, preload_manifest_trees,
    CapturePayloadKind, CaptureReadCache, CaptureReadError,
};
use gents_loop::provider_call::admission::CallKind;
use gents_loop::provider_input::ProviderInputCounter;
use gents_loop::rendered_request::RenderedRequestComponents;
use gents_observe::observe::adapter_projection::{redact_conversation, ProjectionRedactionMode};
use gents_observe::observe::run_timeline::events::TimelineRenderedRequestEvent;
use gents_observe::observe::run_timeline::rendered::{
    rendered_request_event, rendered_request_tiebreak,
};
use gents_observe::observe::run_timeline::rows::{
    TimelineInferenceCallRow, TimelineMessageRow, TimelineRenderedRequestRow, TimelineRequestRow,
};
use gents_protocol::output::OutputSource;
use gents_protocol::rendered_request::{
    CaptureScopeKind, HistoryStubbing, ParsedProvenance, ProvenanceManifest, RenderedRequestSource,
};
use gents_protocol::transcript::present_message;
use gents_store::config_client::ConfigAccess;
use rapidhash::RapidHashMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::executor::evidence::{session_requests_with_access, SessionRequest};
use super::inspect::read_retained_home;
use super::transcript_fetch::{RequestForest, ToolCallSummaryRow, TrialTranscriptRows};
use crate::runner::TrialLocator;

/// Body fields holding the conversation in each provider wire: `messages`
/// (Claude's `system` beside it), or Responses' `input` and `instructions`.
const CONVERSATION_FIELDS: &[&str] = &["messages", "system", "input", "instructions"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TranscriptCalls {
    /// Each stage's last inference call, whose body holds the whole
    /// conversation the stage ended on.
    Final,
    /// Every provider call each stage made, compaction calls included.
    All,
}

#[derive(Clone, Copy, Debug)]
pub struct TranscriptOptions {
    pub calls: TranscriptCalls,
    pub redaction: ProjectionRedactionMode,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrialTranscript {
    /// Every inference call the trial home recorded, title and compaction
    /// calls included, summed as the run report sums them.
    pub usage: TokenUsage,
    pub stages: Vec<StageTranscript>,
}

/// A total is absent once any call it sums left that count unreported.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub reasoning_output_tokens: Option<u64>,
    pub cached_input_tokens: Option<u64>,
    pub cache_creation_input_tokens: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StageTranscript {
    pub request_id: String,
    pub session_id: Option<String>,
    /// The agent that served the request: the subject, or one it delegated to.
    pub agent_did: Option<String>,
    pub lifecycle_state: Option<String>,
    /// This request's inference calls of every kind.
    pub inference_calls: usize,
    /// Its own completion loop's calls.
    pub model_turns: usize,
    pub usage: TokenUsage,
    pub tool_calls: ToolCallCounts,
    pub context: ContextReductions,
    /// Requests this stage caused or continued into: a background tool's
    /// completion, an in-stage follow-up prod in this session, or a delegated
    /// agent's request in its own session.
    pub child_requests: Vec<ChildRequest>,
    pub calls: Vec<ProviderCall>,
    /// Every assistant message the request recorded, in session sequence order.
    pub outputs: Vec<AssistantOutput>,
    /// The last assistant message the request recorded.
    pub final_output: Option<AssistantOutput>,
    /// Maps persisted native tool call IDs (`id`, e.g. Responses `fc_*`) to
    /// their wire `call_id` when the two differ.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tool_call_provider_ids: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ToolCallCounts {
    pub total: usize,
    pub by_tool: BTreeMap<String, usize>,
    pub by_state: BTreeMap<String, usize>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ContextReductions {
    /// Whether the last inference body was assembled over a compaction or a
    /// provider-context reduction instead of the verbatim session history.
    pub final_call_reduced: bool,
    /// Earlier tool outputs the last inference body carries as stubs, which
    /// is neither a compaction nor a reduction.
    pub final_call_history_stubbing: Option<HistoryStubbing>,
    pub compaction_calls: usize,
    pub compactions: Vec<Reduction>,
    pub provider_context_reductions: Vec<Reduction>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Reduction {
    pub key: String,
    pub messages_compacted: i64,
    pub original_tokens: i64,
    pub compacted_tokens: i64,
    pub created_at: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChildRequest {
    pub request_id: String,
    pub session_id: Option<String>,
    pub lifecycle_state: Option<String>,
    pub caused_by_tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub same_session: Option<bool>,
    pub transcript: Option<Box<StageTranscript>>,
    /// Why the child yielded no transcript; its parent's stays exported.
    pub transcript_error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProviderCall {
    pub capture_scope: Option<String>,
    pub turn_index: Option<i64>,
    pub attempt: Option<i64>,
    pub call_id: Option<String>,
    pub call_seq: Option<i64>,
    pub call_state: Option<String>,
    pub model_name: Option<String>,
    pub source: Option<String>,
    pub created_at: Option<String>,
    pub reduction_keys: Vec<String>,
    pub history_stubbing: Option<HistoryStubbing>,
    pub usage: Option<TokenUsage>,
    /// Temperature, top_p, maximum tokens and reasoning, read from the body.
    pub sampling: Value,
    /// The exact body sent to the provider.
    pub request: Value,
    /// The assistant message this provider call produced, when it published one.
    pub output: Option<AssistantOutput>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AssistantOutput {
    pub sequence: i64,
    pub capture_scope: Option<String>,
    pub turn_index: Option<i64>,
    pub attempt: Option<i64>,
    pub call_id: Option<String>,
    pub call_seq: Option<i64>,
    /// The message as the provider's wire renders it in any later request's
    /// history: one chat-completions message, or the Responses items it spans.
    pub wire: Vec<Value>,
    /// Reasoning the provider returned; chat-completions history never
    /// replays it, so `wire` omits it there.
    pub reasoning: Option<String>,
}

/// One reading of a retained trial: the stage requests it exports and how.
#[derive(Clone, Debug)]
pub struct TranscriptExport {
    pub stage_request_ids: Vec<String>,
    pub options: TranscriptOptions,
}

/// Reads each stage request's transcript from a finished trial's retained
/// home, as the held evaluator who created the trial.
pub async fn export_retained_transcript(
    edge: &edge::Edge,
    runs_dir: &Path,
    locator: &TrialLocator,
    evaluator: &dyn gents_store::identity::NodeIdentity,
    stage_request_ids: Vec<String>,
    options: TranscriptOptions,
) -> Result<TrialTranscript> {
    export_retained_transcripts(
        edge,
        runs_dir,
        locator,
        evaluator,
        vec![TranscriptExport {
            stage_request_ids,
            options,
        }],
    )
    .await?
    .pop()
    .context("the retained trial exported no transcript")
}

/// Reads every export of `exports`, in order, from one opening of a finished
/// trial's retained home.
pub async fn export_retained_transcripts(
    edge: &edge::Edge,
    runs_dir: &Path,
    locator: &TrialLocator,
    evaluator: &dyn gents_store::identity::NodeIdentity,
    exports: Vec<TranscriptExport>,
) -> Result<Vec<TrialTranscript>> {
    if let Some(hint) = locator.home_hint.as_deref() {
        let trial_dir = super::inspect::retained_trial_dir(runs_dir, hint)?;
        let pooled_path = trial_dir.join(super::inspect::POOLED_TRANSCRIPT_FILE);
        if pooled_path.exists() {
            return nuclei::task::spawn_blocking(move || -> Result<Vec<TrialTranscript>> {
                let bytes = std::fs::read(&pooled_path)
                    .context("reading persisted pooled trial transcript")?;
                if exports.is_empty() {
                    return Ok(Vec::new());
                }
                let transcript: TrialTranscript = serde_json::from_slice(&bytes)
                    .context("decoding persisted pooled trial transcript")?;
                Ok(exports
                    .iter()
                    .map(|export| pooled_transcript(&transcript, export))
                    .collect())
            })
            .await;
        }
    }
    let session_id = locator.session_id.clone();
    let persisted_scope = locator
        .home_hint
        .as_deref()
        .and_then(|hint| super::inspect::retained_trial_dir(runs_dir, hint).ok())
        .and_then(|dir| crate::runner::read_evidence_record(&dir))
        .and_then(|record| record.trial_scope);
    read_retained_home(
        edge,
        runs_dir,
        locator,
        evaluator,
        move |access, node_did| async move {
            let mut transcripts = Vec::with_capacity(exports.len());
            for export in exports {
                transcripts.push(
                    export_trial_transcript_with_access(
                        &access,
                        &node_did,
                        &session_id,
                        &export.stage_request_ids,
                        persisted_scope.as_ref(),
                        None,
                        export.options,
                    )
                    .await?,
                );
            }
            Ok(transcripts)
        },
    )
    .await
    .context("exporting retained trial transcripts")
}

fn pooled_transcript(transcript: &TrialTranscript, export: &TranscriptExport) -> TrialTranscript {
    let mut stages = transcript
        .stages
        .iter()
        .filter(|stage| {
            export.stage_request_ids.is_empty()
                || export.stage_request_ids.contains(&stage.request_id)
        })
        .cloned()
        .collect::<Vec<_>>();
    for stage in &mut stages {
        apply_transcript_options(stage, export.options);
    }
    TrialTranscript {
        usage: transcript.usage.clone(),
        stages,
    }
}

pub(super) async fn export_trial_transcript_with_access(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    stage_request_ids: &[String],
    persisted_scope: Option<&crate::runner::executor::TrialScopeRecord>,
    precomputed_usage: Option<TokenUsage>,
    options: TranscriptOptions,
) -> Result<TrialTranscript> {
    let mut forest = RequestForest::empty();
    let (backends, phase1_docs, session_requests) = futures::try_join!(
        trial_backends(access, node_did),
        forest.load_roots_and_descendants(access, stage_request_ids),
        session_requests_with_access(access, node_did, session_id),
    )?;

    let mut rows = TrialTranscriptRows::default();
    rows.load_more(access, &forest, &phase1_docs).await?;
    let mut capture_cache = CaptureReadCache::default();
    preload_doc_capture_trees(
        access,
        &rows,
        &phase1_docs,
        options.calls,
        &mut capture_cache,
    )
    .await;

    let mut stages = Vec::with_capacity(stage_request_ids.len());
    let mut exported_ids = rapidhash::RapidHashSet::default();
    {
        let mut builder = TranscriptBuilder {
            access,
            forest: &forest,
            rows: &rows,
            backends: &backends,
            capture_cache: &mut capture_cache,
            options,
            active_doc_ids: rapidhash::RapidHashSet::default(),
        };
        for request_id in stage_request_ids {
            let transcript = builder.build_root_request(request_id).await?;
            collect_exported_request_ids(&transcript, &mut exported_ids);
            stages.push(transcript);
        }
    }

    let follow_ups = stage_follow_up_requests(stage_request_ids, &session_requests, &exported_ids);
    let all_follow_up_ids = follow_ups
        .iter()
        .flatten()
        .map(|(request_id, _)| request_id.clone())
        .collect::<Vec<_>>();
    if !all_follow_up_ids.is_empty() {
        let phase2_docs = forest
            .load_roots_and_descendants(access, &all_follow_up_ids)
            .await?;
        rows.load_more(access, &forest, &phase2_docs).await?;
        preload_doc_capture_trees(
            access,
            &rows,
            &phase2_docs,
            options.calls,
            &mut capture_cache,
        )
        .await;
    }

    {
        let mut builder = TranscriptBuilder {
            access,
            forest: &forest,
            rows: &rows,
            backends: &backends,
            capture_cache: &mut capture_cache,
            options,
            active_doc_ids: rapidhash::RapidHashSet::default(),
        };
        for (stage, stage_follow_ups) in stages.iter_mut().zip(follow_ups) {
            for (request_id, lifecycle_state) in stage_follow_ups {
                if !exported_ids.insert(request_id.clone()) {
                    continue;
                }
                let fallback_state = (!lifecycle_state.is_empty()).then_some(lifecycle_state);
                match builder.build_root_request(&request_id).await {
                    Ok(exported) => {
                        collect_exported_request_ids(&exported, &mut exported_ids);
                        stage.child_requests.push(ChildRequest {
                            request_id,
                            session_id: exported
                                .session_id
                                .clone()
                                .or_else(|| Some(session_id.to_owned())),
                            lifecycle_state: exported.lifecycle_state.clone().or(fallback_state),
                            caused_by_tool_call_id: None,
                            same_session: Some(true),
                            transcript: Some(Box::new(exported)),
                            transcript_error: None,
                        });
                    }
                    Err(error) => {
                        stage.child_requests.push(ChildRequest {
                            request_id,
                            session_id: Some(session_id.to_owned()),
                            lifecycle_state: fallback_state,
                            caused_by_tool_call_id: None,
                            same_session: Some(true),
                            transcript: None,
                            transcript_error: Some(crate::export::redact_diagnostic(
                                format!("{error:#}"),
                                options.redaction,
                            )),
                        });
                    }
                }
            }
        }
    }

    let usage = match precomputed_usage {
        Some(usage) => usage,
        None => {
            let mut scope = super::executor::scope::TrialScope::from_record(
                node_did,
                session_id,
                persisted_scope,
            );
            scope
                .stage_request_ids
                .extend(stage_request_ids.iter().cloned());
            scope.stage_request_ids.extend(exported_ids.iter().cloned());
            for stage in &stages {
                if let Some(agent_did) = stage.agent_did.as_deref().filter(|did| !did.is_empty()) {
                    scope.agent_dids.insert(agent_did.to_owned());
                }
            }
            trial_token_usage(access, &scope).await?
        }
    };
    Ok(TrialTranscript { usage, stages })
}

fn apply_transcript_options(stage: &mut StageTranscript, options: TranscriptOptions) {
    if options.calls == TranscriptCalls::Final && stage.calls.len() > 1 {
        let inference_prefix = format!("{}.", CaptureScopeKind::Inference.as_str());
        let selected_index = stage
            .calls
            .iter()
            .rposition(|call| {
                call.capture_scope
                    .as_deref()
                    .is_some_and(|scope| scope.starts_with(&inference_prefix))
            })
            .unwrap_or(stage.calls.len() - 1);
        let chosen = stage.calls.swap_remove(selected_index);
        stage.calls.clear();
        stage.calls.push(chosen);
    }
    if options.redaction != ProjectionRedactionMode::Full {
        for call in &mut stage.calls {
            call.request = redact_body(call.request.take(), options.redaction);
            if let Some(output) = &mut call.output {
                redact_output(output, options.redaction);
            }
        }
        for output in &mut stage.outputs {
            redact_output(output, options.redaction);
        }
        if let Some(output) = &mut stage.final_output {
            redact_output(output, options.redaction);
        }
    }
    for child in &mut stage.child_requests {
        if let Some(error) = child.transcript_error.take() {
            child.transcript_error =
                Some(crate::export::redact_diagnostic(error, options.redaction));
        }
        if let Some(transcript) = child.transcript.as_deref_mut() {
            apply_transcript_options(transcript, options);
        }
    }
}

fn redact_output(output: &mut AssistantOutput, redaction: ProjectionRedactionMode) {
    for item in &mut output.wire {
        *item = redact_conversation(item.take(), redaction);
    }
    if let Some(reasoning) = output.reasoning.take() {
        output.reasoning = Some(
            match redact_conversation(Value::String(reasoning), redaction) {
                Value::String(text) => text,
                other => other.to_string(),
            },
        );
    }
}

fn collect_exported_request_ids(
    transcript: &StageTranscript,
    seen: &mut rapidhash::RapidHashSet<String>,
) {
    seen.insert(transcript.request_id.clone());
    for child in &transcript.child_requests {
        seen.insert(child.request_id.clone());
        if let Some(child_transcript) = child.transcript.as_deref() {
            collect_exported_request_ids(child_transcript, seen);
        }
    }
}

/// Public requests of the trial session that followed a stage's initial request
/// before the next stage began (such as `continue_until_done` follow-up prods)
/// and were not already exported as a stage or causal child request.
fn stage_follow_up_requests(
    stage_request_ids: &[String],
    session_requests: &[SessionRequest],
    already_exported: &rapidhash::RapidHashSet<String>,
) -> Vec<Vec<(String, String)>> {
    let mut per_stage = vec![Vec::new(); stage_request_ids.len()];
    let stage_positions: rapidhash::RapidHashMap<&str, usize> = stage_request_ids
        .iter()
        .enumerate()
        .map(|(index, request_id)| (request_id.as_str(), index))
        .collect();
    let mut current_stage = None;
    for request in session_requests {
        if let Some(&stage_index) = stage_positions.get(request.request_id.as_str()) {
            current_stage = Some(stage_index);
            continue;
        }
        if already_exported.contains(&request.request_id) {
            continue;
        }
        if let Some(stage_index) = current_stage {
            per_stage[stage_index]
                .push((request.request_id.clone(), request.lifecycle_state.clone()));
        }
    }
    per_stage
}

struct PreparedCapture<'a> {
    row: &'a TimelineRenderedRequestRow,
    event: TimelineRenderedRequestEvent,
    stubbing: Option<HistoryStubbing>,
}

fn prepare_captures(rows: &[TimelineRenderedRequestRow]) -> Vec<PreparedCapture<'_>> {
    let mut captures = rows
        .iter()
        .map(|row| {
            let event = rendered_request_event(row);
            let stubbing = history_stubbing(row);
            PreparedCapture {
                row,
                event,
                stubbing,
            }
        })
        .collect::<Vec<_>>();
    captures.sort_by_cached_key(|capture| {
        (
            capture.event.call_seq,
            rendered_request_tiebreak(&capture.event),
        )
    });
    captures
}

fn last_inference_prepared<'a>(
    captures: &'a [PreparedCapture<'a>],
) -> Option<&'a PreparedCapture<'a>> {
    captures.iter().rev().find(|capture| {
        capture.event.scope_kind.as_deref() == Some(CaptureScopeKind::Inference.as_str())
    })
}

async fn preload_doc_capture_trees(
    access: &ConfigAccess,
    rows: &TrialTranscriptRows,
    doc_ids: &[String],
    mode: TranscriptCalls,
    capture_cache: &mut CaptureReadCache,
) {
    let mut trees = Vec::new();
    for doc_id in doc_ids {
        let Some(captures_raw) = rows.rendered_requests_by_doc.get(doc_id) else {
            continue;
        };
        let captures = prepare_captures(captures_raw);
        let selected: Vec<&TimelineRenderedRequestRow> = match mode {
            TranscriptCalls::Final => last_inference_prepared(&captures)
                .into_iter()
                .map(|capture| capture.row)
                .collect(),
            TranscriptCalls::All => captures.iter().map(|capture| capture.row).collect(),
        };
        for row in selected {
            let Some(capture_doc_id) = row.doc_id.as_deref() else {
                continue;
            };
            let Some(version) = row.capture_version.and_then(|v| u32::try_from(v).ok()) else {
                continue;
            };
            let Some(stored) = rows.capture_bodies_by_doc.get(capture_doc_id) else {
                continue;
            };
            if let Ok(tree) =
                decode_capture_record(version, stored, CapturePayloadKind::RequestBody)
            {
                trees.push(tree);
            }
        }
    }
    if !trees.is_empty() {
        // Preloading is an optimization: ignore batch errors so per-request decode
        // isolates any single corrupted child capture into that child's `transcript_error`.
        let _ = preload_manifest_trees(access, &trees, capture_cache).await;
    }
}

struct TranscriptBuilder<'a> {
    access: &'a ConfigAccess,
    forest: &'a RequestForest,
    rows: &'a TrialTranscriptRows,
    backends: &'a [InferenceBackend],
    capture_cache: &'a mut CaptureReadCache,
    options: TranscriptOptions,
    active_doc_ids: rapidhash::RapidHashSet<String>,
}

impl<'a> TranscriptBuilder<'a> {
    async fn build_root_request(&mut self, request_id: &str) -> Result<StageTranscript> {
        let doc_id = match self.forest.root_doc_by_id.get(request_id) {
            Some(Ok(doc_id)) => doc_id.clone(),
            Some(Err(message)) => {
                return Err(anyhow::anyhow!("{message}"))
                    .with_context(|| format!("loading request {request_id}"));
            }
            None => {
                return Err(anyhow::anyhow!("request {request_id} not found"))
                    .with_context(|| format!("loading request {request_id}"));
            }
        };
        self.build_doc_request(&doc_id, request_id).await
    }

    /// One request's transcript, with every request it caused exported in turn.
    fn build_doc_request<'b>(
        &'b mut self,
        doc_id: &'b str,
        request_id: &'b str,
    ) -> BoxFuture<'b, Result<StageTranscript>> {
        async move {
            if let Some(&count) = self.forest.ambiguous_request_ids.get(request_id) {
                return Err(anyhow::anyhow!(
                    "request_id {request_id} is ambiguous across {count} AgentRequest documents"
                ))
                .with_context(|| format!("loading request {request_id}"));
            }
            if !self.active_doc_ids.insert(doc_id.to_owned()) {
                return Err(anyhow::anyhow!(
                    "cyclic causal request lineage at AgentRequest {doc_id} ({request_id})"
                ))
                .with_context(|| format!("loading request {request_id}"));
            }
            let result = self.build_doc_request_inner(doc_id, request_id).await;
            self.active_doc_ids.remove(doc_id);
            result
        }
        .boxed()
    }

    async fn build_doc_request_inner(
        &mut self,
        doc_id: &str,
        request_id: &str,
    ) -> Result<StageTranscript> {
        if let Some(error) = self.forest.parent_errors_by_doc.get(doc_id) {
            return Err(anyhow::anyhow!("{error}"))
                .with_context(|| format!("loading request {request_id}"));
        }
        if let Some(error) = self.rows.request_errors_by_doc.get(doc_id) {
            return Err(anyhow::anyhow!("{error}"))
                .with_context(|| format!("loading request {request_id}"));
        }
        let request = self
            .forest
            .request_by_doc_id
            .get(doc_id)
            .with_context(|| format!("request {request_id} not found"))
            .with_context(|| format!("loading request {request_id}"))?;
        let mut transcript = self
            .build_stage_transcript(request, doc_id)
            .await
            .with_context(|| format!("exporting request {request_id}"))?;
        let child_links = self
            .forest
            .children_by_parent_doc
            .get(doc_id)
            .cloned()
            .unwrap_or_default();
        for link in child_links {
            let child_request_id = link.request_id.clone();
            let mut child = ChildRequest {
                request_id: link.request_id,
                session_id: link.session_id,
                lifecycle_state: link.lifecycle_state,
                caused_by_tool_call_id: link.caused_by_tool_call_id,
                same_session: Some(link.same_session),
                transcript: None,
                transcript_error: None,
            };
            match link.doc_id.as_deref() {
                Some(child_doc_id) => {
                    match self
                        .build_doc_request(child_doc_id, &child_request_id)
                        .await
                    {
                        Ok(exported) => child.transcript = Some(Box::new(exported)),
                        Err(error) => {
                            child.transcript_error = Some(crate::export::redact_diagnostic(
                                format!("{error:#}"),
                                self.options.redaction,
                            ));
                        }
                    }
                }
                None => {
                    child.transcript_error = Some(crate::export::redact_diagnostic(
                        format!(
                            "loading request {child_request_id}: timeline root AgentRequest has no _docID"
                        ),
                        self.options.redaction,
                    ));
                }
            }
            transcript.child_requests.push(child);
        }
        Ok(transcript)
    }

    async fn build_stage_transcript(
        &mut self,
        request: &TimelineRequestRow,
        doc_id: &str,
    ) -> Result<StageTranscript> {
        let calls: Vec<&TimelineInferenceCallRow> = self
            .rows
            .inference_calls_by_doc
            .get(doc_id)
            .map(|items| items.iter().collect())
            .unwrap_or_default();
        let calls_by_id: RapidHashMap<&str, &TimelineInferenceCallRow> = calls
            .iter()
            .copied()
            .map(|call| (call.call_id.as_str(), call))
            .collect();
        let captures_raw = self
            .rows
            .rendered_requests_by_doc
            .get(doc_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let captures = prepare_captures(captures_raw);
        let is_kind = |event: &TimelineRenderedRequestEvent, kind: CaptureScopeKind| {
            event.scope_kind.as_deref() == Some(kind.as_str())
        };
        let final_capture = last_inference_prepared(&captures);
        let assistant_rows: &[TimelineMessageRow] =
            match self.rows.assistant_messages_by_doc.get(doc_id) {
                Some(Ok(messages)) => messages.as_slice(),
                Some(Err(error)) => anyhow::bail!("{error}"),
                None => &[],
            };
        let uses_responses_wire = captures.iter().any(|capture| {
            capture_source(capture.row).ok() == Some(RenderedRequestSource::OpenAiResponses)
        });
        let tool_call_provider_ids = if uses_responses_wire {
            collect_tool_call_provider_ids(assistant_rows)
        } else {
            BTreeMap::new()
        };
        let (outputs, outputs_by_coord) = stage_assistant_outputs(
            assistant_rows,
            doc_id,
            &captures,
            &calls,
            &calls_by_id,
            self.backends,
            self.options.redaction,
        )?;
        let selected: Vec<&PreparedCapture<'_>> = match self.options.calls {
            TranscriptCalls::Final => final_capture.into_iter().collect(),
            TranscriptCalls::All => captures.iter().collect(),
        };
        let mut exported = Vec::with_capacity(selected.len());
        for capture in selected {
            let output = capture_coordinate(&capture.event)
                .and_then(|coord| outputs_by_coord.get(&coord).copied())
                .map(|index| outputs[index].clone());
            exported.push(
                self.build_provider_call(capture, &calls_by_id, output)
                    .await?,
            );
        }
        let final_output = outputs.last().cloned();
        let compactions = self
            .rows
            .compactions_by_doc
            .get(doc_id)
            .map(|items| {
                items
                    .iter()
                    .map(|row| Reduction {
                        key: row.compaction_key.clone(),
                        messages_compacted: row.messages_compacted,
                        original_tokens: row.original_tokens,
                        compacted_tokens: row.compacted_tokens,
                        created_at: row.created_at.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let provider_context_reductions = self
            .rows
            .reductions_by_doc
            .get(doc_id)
            .map(|items| {
                items
                    .iter()
                    .map(|row| Reduction {
                        key: row.reduction_key.clone(),
                        messages_compacted: row.messages_compacted,
                        original_tokens: row.original_tokens,
                        compacted_tokens: row.compacted_tokens,
                        created_at: row.created_at.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let tool_rows = self
            .rows
            .tool_calls_by_doc
            .get(doc_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        Ok(StageTranscript {
            request_id: request.request_id.clone(),
            session_id: request.session_id.clone(),
            agent_did: request.agent_did.clone(),
            lifecycle_state: request
                .lifecycle_state
                .map(|state| state.as_str().to_owned()),
            inference_calls: calls.len(),
            model_turns: calls
                .iter()
                .filter(|call| call.call_kind == CallKind::Inference.as_str())
                .count(),
            usage: TokenUsage::sum(calls.iter().copied()),
            tool_calls: tool_call_counts(tool_rows),
            context: ContextReductions {
                final_call_reduced: final_capture
                    .is_some_and(|capture| !capture.event.reduction_keys.is_empty()),
                final_call_history_stubbing: final_capture
                    .and_then(|capture| capture.stubbing.clone()),
                compaction_calls: captures
                    .iter()
                    .filter(|capture| {
                        is_kind(&capture.event, CaptureScopeKind::Compaction)
                            || is_kind(&capture.event, CaptureScopeKind::CompactionFallback)
                    })
                    .count(),
                compactions,
                provider_context_reductions,
            },
            child_requests: Vec::new(),
            calls: exported,
            outputs,
            final_output,
            tool_call_provider_ids,
        })
    }

    async fn build_provider_call(
        &mut self,
        capture: &PreparedCapture<'_>,
        calls_by_id: &RapidHashMap<&str, &TimelineInferenceCallRow>,
        output: Option<AssistantOutput>,
    ) -> Result<ProviderCall> {
        let body = capture_body(
            self.access,
            capture.row,
            &self.rows.capture_bodies_by_doc,
            self.capture_cache,
        )
        .await?;
        let sampling = match capture_source(capture.row) {
            Ok(source) => {
                let mut sampling_input = serde_json::Map::new();
                for key in [
                    "temperature",
                    "top_p",
                    "max_tokens",
                    "max_output_tokens",
                    "reasoning",
                ] {
                    if let Some(value) = body.get(key) {
                        sampling_input.insert(key.to_owned(), value.clone());
                    }
                }
                RenderedRequestComponents::from_provider_body(Value::Object(sampling_input), source)
                    .sampling_json
            }
            Err(_) => Value::Null,
        };
        let call = capture
            .event
            .call_id
            .as_deref()
            .and_then(|call_id| calls_by_id.get(call_id).copied());
        Ok(ProviderCall {
            capture_scope: capture.event.capture_scope.clone(),
            turn_index: capture.event.turn_index,
            attempt: capture.event.attempt,
            call_id: capture.event.call_id.clone(),
            call_seq: capture.event.call_seq,
            call_state: call.map(|call| call.call_state.clone()),
            model_name: capture.event.model_name.clone(),
            source: capture.event.source.clone(),
            created_at: capture.event.created_at.clone(),
            reduction_keys: capture.event.reduction_keys.clone(),
            history_stubbing: capture.stubbing.clone(),
            usage: call.map(TokenUsage::of),
            sampling,
            request: redact_body(body, self.options.redaction),
            output,
        })
    }
}

/// The decoded body of one capture, reusing the trial's shared block cache.
async fn capture_body(
    access: &ConfigAccess,
    row: &TimelineRenderedRequestRow,
    capture_bodies: &RapidHashMap<String, String>,
    capture_cache: &mut CaptureReadCache,
) -> Result<Value> {
    let doc_id = row
        .doc_id
        .as_deref()
        .context("capture has no physical document ID")?;
    let version = row
        .capture_version
        .and_then(|version| u32::try_from(version).ok())
        .context("capture has no supported numeric capture_version")?;
    let stored = capture_bodies
        .get(doc_id)
        .with_context(|| format!("capture {doc_id} did not resolve uniquely"))?;
    decode_capture_json_from_cached(
        access,
        version,
        stored,
        CapturePayloadKind::RequestBody,
        capture_cache,
    )
    .await
    .map_err(CaptureReadError::into_anyhow)
    .with_context(|| format!("decoding capture {doc_id}"))
}

fn history_stubbing(row: &TimelineRenderedRequestRow) -> Option<HistoryStubbing> {
    match ProvenanceManifest::parse(row.provenance_json.as_deref()?) {
        Ok(ParsedProvenance::Manifest(manifest)) => manifest
            .assembly_trace
            .context_accounting
            .map(|accounting| accounting.history_stubbing),
        _ => None,
    }
}

fn capture_source(row: &TimelineRenderedRequestRow) -> Result<RenderedRequestSource> {
    let source = row.source.clone().context("capture records no source")?;
    serde_json::from_value(Value::String(source)).context("capture records an unknown source")
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct TurnCoordinate {
    capture_scope: String,
    turn_index: i64,
    attempt: i64,
}

fn capture_coordinate(event: &TimelineRenderedRequestEvent) -> Option<TurnCoordinate> {
    Some(TurnCoordinate {
        capture_scope: event.capture_scope.clone()?,
        turn_index: event.turn_index?,
        attempt: event.attempt?,
    })
}

fn message_turn_coordinate(message: &TimelineMessageRow, doc_id: &str) -> Option<TurnCoordinate> {
    let rest = message
        .header
        .message_key
        .strip_prefix("provider:")
        .or_else(|| message.header.message_key.strip_prefix("request-recovery:"))?;
    let encoded_source = rest.strip_prefix(doc_id)?.strip_prefix(':')?;
    let OutputSource::ProviderTurn {
        scope,
        turn_index,
        attempt,
    } = serde_json::from_str::<OutputSource>(encoded_source).ok()?
    else {
        return None;
    };
    Some(TurnCoordinate {
        capture_scope: scope.to_string(),
        turn_index: i64::from(turn_index),
        attempt: i64::from(attempt),
    })
}

fn collect_tool_call_provider_ids(messages: &[TimelineMessageRow]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for row in messages {
        if let gents_protocol::message::Message::Assistant { content, .. } = &row.message {
            for part in content.iter() {
                if let gents_protocol::message::AssistantContent::ToolCall(call) = part {
                    if let Some(provider_id) = call
                        .call_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|id| !id.is_empty() && *id != call.id)
                    {
                        map.insert(call.id.clone(), provider_id.to_owned());
                    }
                }
            }
        }
    }
    map
}

fn stage_assistant_outputs(
    messages: &[TimelineMessageRow],
    doc_id: &str,
    captures: &[PreparedCapture<'_>],
    calls: &[&TimelineInferenceCallRow],
    calls_by_id: &RapidHashMap<&str, &TimelineInferenceCallRow>,
    backends: &[InferenceBackend],
    redaction: ProjectionRedactionMode,
) -> Result<(Vec<AssistantOutput>, BTreeMap<TurnCoordinate, usize>)> {
    let mut captures_by_coord = BTreeMap::new();
    for capture in captures {
        if let Some(coord) = capture_coordinate(&capture.event) {
            captures_by_coord.insert(coord, (capture.row, &capture.event));
        }
    }
    let final_capture =
        last_inference_prepared(captures).map(|capture| (capture.row, &capture.event));
    let mut outputs = Vec::with_capacity(messages.len());
    let mut outputs_by_coord = BTreeMap::new();
    for message in messages {
        let coord = message_turn_coordinate(message, doc_id);
        let matched = coord
            .as_ref()
            .and_then(|coord| captures_by_coord.get(coord).copied());
        let Some((capture_row, _)) = matched.or(final_capture) else {
            continue;
        };
        let matched_event = matched.map(|(_, event)| event);
        let call_id = matched_event.and_then(|event| event.call_id.as_deref());
        let output = assistant_output(
            message,
            capture_row,
            matched_event,
            coord.as_ref(),
            wire_counter(calls, calls_by_id, backends, capture_row, call_id)?,
            redaction,
        )?;
        let index = outputs.len();
        outputs.push(output);
        if let Some(coord) = coord {
            outputs_by_coord.insert(coord, index);
        }
    }
    Ok((outputs, outputs_by_coord))
}

/// The counter the request's own loop projected its history with: the
/// backend its inference calls ran on, at the model the capture names.
fn wire_counter(
    calls: &[&TimelineInferenceCallRow],
    calls_by_id: &RapidHashMap<&str, &TimelineInferenceCallRow>,
    backends: &[InferenceBackend],
    capture: &TimelineRenderedRequestRow,
    call_id: Option<&str>,
) -> Result<ProviderInputCounter> {
    let backend_id = call_id
        .and_then(|id| {
            calls_by_id
                .get(id)
                .and_then(|call| call.backend_id.as_deref())
        })
        .or_else(|| {
            calls
                .iter()
                .rev()
                .filter(|call| call.call_kind == CallKind::Inference.as_str())
                .find_map(|call| call.backend_id.as_deref())
        })
        .context("the stage's inference calls name no backend")?;
    let backend = backends
        .iter()
        .find(|backend| backend.backend_id == backend_id)
        .with_context(|| format!("the trial's backend {backend_id} is not readable"))?;
    let fields = gents_inference::backends::registry::backend_fields(backend);
    Ok(ProviderInputCounter::new(
        fields.backend_provider_kind,
        fields.openai_wire_api,
        capture.model_name.clone().unwrap_or_default(),
    ))
}

fn assistant_output(
    message: &TimelineMessageRow,
    capture: &TimelineRenderedRequestRow,
    matched_event: Option<&TimelineRenderedRequestEvent>,
    coord: Option<&TurnCoordinate>,
    counter: ProviderInputCounter,
    redaction: ProjectionRedactionMode,
) -> Result<AssistantOutput> {
    let body = counter.project_message_body(std::slice::from_ref(&message.message))?;
    let wire = body
        .get(capture_source(capture)?.messages_field())
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(AssistantOutput {
        sequence: message.sequence,
        capture_scope: matched_event
            .and_then(|event| event.capture_scope.clone())
            .or_else(|| coord.map(|coord| coord.capture_scope.clone())),
        turn_index: matched_event
            .and_then(|event| event.turn_index)
            .or_else(|| coord.map(|coord| coord.turn_index)),
        attempt: matched_event
            .and_then(|event| event.attempt)
            .or_else(|| coord.map(|coord| coord.attempt)),
        call_id: matched_event.and_then(|event| event.call_id.clone()),
        call_seq: matched_event.and_then(|event| event.call_seq),
        wire: if redaction == ProjectionRedactionMode::Full {
            wire
        } else {
            wire.into_iter()
                .map(|item| redact_conversation(item, redaction))
                .collect()
        },
        reasoning: present_message(&message.message)
            .reasoning_markdown
            .map(|text| {
                if redaction == ProjectionRedactionMode::Full {
                    text
                } else {
                    match redact_conversation(Value::String(text), redaction) {
                        Value::String(text) => text,
                        other => other.to_string(),
                    }
                }
            }),
    })
}

fn redact_body(mut body: Value, redaction: ProjectionRedactionMode) -> Value {
    if redaction == ProjectionRedactionMode::Full {
        return body;
    }
    if let Some(object) = body.as_object_mut() {
        for field in CONVERSATION_FIELDS {
            if let Some(value) = object.get_mut(*field) {
                *value = redact_conversation(value.take(), redaction);
            }
        }
    }
    body
}

fn tool_call_counts(tools: &[ToolCallSummaryRow]) -> ToolCallCounts {
    let mut counts = ToolCallCounts::default();
    for call in tools {
        counts.total += 1;
        *counts.by_tool.entry(call.tool_name.clone()).or_default() += 1;
        *counts
            .by_state
            .entry(call.lifecycle_state.clone().unwrap_or_default())
            .or_default() += 1;
    }
    counts
}

async fn trial_backends(access: &ConfigAccess, node_did: &str) -> Result<Vec<InferenceBackend>> {
    access
        .transact_readonly("eval.transcript.backends", |txn| {
            Box::pin(
                async move { gents_documents::list_inference_backends_in_txn(txn, node_did).await },
            )
        })
        .await
}

pub(super) fn token_usage_for_rows(
    requests: &[super::executor::scope::RequestRow],
    calls: &[super::executor::usage::CallRow],
) -> TokenUsage {
    let title_audit_docs: rapidhash::RapidHashSet<&str> = requests
        .iter()
        .filter(|request| {
            use gents_protocol::request_admission::RequestPurpose;
            [RequestPurpose::TitleAudit, RequestPurpose::Recap]
                .iter()
                .any(|purpose| request.purpose.as_deref() == Some(purpose.as_str()))
        })
        .map(|request| request.doc_id.as_str())
        .collect();
    let charged = calls.iter().filter(|call| {
        call.request_doc_id
            .as_deref()
            .is_none_or(|doc_id| !title_audit_docs.contains(doc_id))
    });
    TokenUsage::sum_rows(charged)
}

async fn trial_token_usage(
    access: &ConfigAccess,
    scope: &super::executor::scope::TrialScope,
) -> Result<TokenUsage> {
    let (requests, calls) = super::executor::usage::trial_call_rows(access, scope).await?;
    Ok(token_usage_for_rows(&requests, &calls))
}

impl TokenUsage {
    fn of_call_row(call: &super::executor::usage::CallRow) -> Self {
        Self {
            input_tokens: call.prompt_tokens,
            output_tokens: call.completion_tokens,
            reasoning_output_tokens: call.reasoning_output_tokens,
            cached_input_tokens: call.cached_input_tokens,
            cache_creation_input_tokens: call.cache_creation_input_tokens,
        }
    }

    fn sum_rows<'a>(calls: impl IntoIterator<Item = &'a super::executor::usage::CallRow>) -> Self {
        Self::sum_usages(calls.into_iter().map(Self::of_call_row))
    }

    fn of(call: &TimelineInferenceCallRow) -> Self {
        let count = |value: Option<i64>| value.and_then(|value| u64::try_from(value).ok());
        Self {
            input_tokens: count(call.prompt_tokens),
            output_tokens: count(call.completion_tokens),
            reasoning_output_tokens: count(call.reasoning_output_tokens),
            cached_input_tokens: count(call.cached_input_tokens),
            cache_creation_input_tokens: count(call.cache_creation_input_tokens),
        }
    }

    fn sum<'a>(calls: impl IntoIterator<Item = &'a TimelineInferenceCallRow>) -> Self {
        Self::sum_usages(calls.into_iter().map(Self::of))
    }

    fn sum_usages(calls: impl IntoIterator<Item = Self>) -> Self {
        let add = |total: Option<u64>, count: Option<u64>| {
            total
                .zip(count)
                .map(|(total, count)| total.saturating_add(count))
        };
        calls.into_iter().fold(
            Self {
                input_tokens: Some(0),
                output_tokens: Some(0),
                reasoning_output_tokens: Some(0),
                cached_input_tokens: Some(0),
                cache_creation_input_tokens: Some(0),
            },
            |total, call| Self {
                input_tokens: add(total.input_tokens, call.input_tokens),
                output_tokens: add(total.output_tokens, call.output_tokens),
                reasoning_output_tokens: add(
                    total.reasoning_output_tokens,
                    call.reasoning_output_tokens,
                ),
                cached_input_tokens: add(total.cached_input_tokens, call.cached_input_tokens),
                cache_creation_input_tokens: add(
                    total.cache_creation_input_tokens,
                    call.cache_creation_input_tokens,
                ),
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_protocol::message::Message;
    use gents_protocol::output::{
        MessagePublication, MessageRole, OutputOutcome, TranscriptMessage,
    };
    use gents_protocol::rendered_request::{CaptureScope, CaptureScopeKind};

    fn assistant_row(doc_id: &str, message_key: String, sequence: i64) -> TimelineMessageRow {
        TimelineMessageRow {
            doc_id: Some(format!("msg-{sequence}")),
            session_id: "session-1".into(),
            request_doc_id: Some(doc_id.into()),
            sequence,
            timestamp: Some("2026-01-01T00:00:00Z".into()),
            node_did: Some("did:key:node".into()),
            header: TranscriptMessage {
                message_key,
                session_id: "session-1".into(),
                node_did: "did:key:node".into(),
                requester_did: None,
                request_doc_id: Some(doc_id.into()),
                publication: MessagePublication::RequestExecution {
                    execution_generation: "gen-1".into(),
                },
                outcome: OutputOutcome::Complete,
                sequence: u32::try_from(sequence).unwrap(),
                role: MessageRole::Assistant,
                native_id: None,
                native_request_id: None,
                blocks: Vec::new(),
                created_at: "2026-01-01T00:00:00Z".into(),
            },
            message: Message::assistant("ok"),
        }
    }

    #[test]
    fn message_turn_coordinate_decodes_provider_and_recovery_keys() {
        let doc_id = "bae-req-1";
        let source = OutputSource::ProviderTurn {
            scope: CaptureScope {
                kind: CaptureScopeKind::Inference,
                seq: 1,
            },
            turn_index: 2,
            attempt: 1,
        };
        let encoded = serde_json::to_string(&source).unwrap();
        let expected = TurnCoordinate {
            capture_scope: "inference.1".into(),
            turn_index: 2,
            attempt: 1,
        };

        let provider = assistant_row(doc_id, format!("provider:{doc_id}:{encoded}"), 3);
        assert_eq!(
            message_turn_coordinate(&provider, doc_id),
            Some(expected.clone())
        );

        let recovery = assistant_row(doc_id, format!("request-recovery:{doc_id}:{encoded}"), 4);
        assert_eq!(message_turn_coordinate(&recovery, doc_id), Some(expected));

        let other_request = assistant_row(doc_id, format!("provider:bae-other:{encoded}"), 5);
        assert_eq!(message_turn_coordinate(&other_request, doc_id), None);

        let authored = assistant_row(doc_id, format!("authored:{doc_id}:prompt"), 6);
        assert_eq!(message_turn_coordinate(&authored, doc_id), None);
    }

    #[test]
    fn stage_follow_up_requests_attach_unexported_session_requests_to_their_preceding_stage() {
        let session_req = |id: &str| SessionRequest {
            request_id: id.into(),
            lifecycle_state: "completed".into(),
        };
        let stage_ids = vec![
            "stage-0".into(),
            "stage-1-delegated-session".into(),
            "stage-2".into(),
        ];
        let session_requests = vec![
            session_req("before-stages"),
            session_req("stage-0"),
            session_req("stage-0-causal-child"),
            session_req("stage-0-prod-1"),
            session_req("stage-0-prod-2"),
            session_req("stage-2"),
            session_req("stage-2-prod-1"),
        ];
        let mut already_exported = rapidhash::RapidHashSet::default();
        for id in [
            "stage-0",
            "stage-0-causal-child",
            "stage-1-delegated-session",
            "stage-2",
        ] {
            already_exported.insert(id.to_string());
        }

        let follow_ups = stage_follow_up_requests(&stage_ids, &session_requests, &already_exported);
        assert_eq!(
            follow_ups,
            vec![
                vec![
                    ("stage-0-prod-1".into(), "completed".into()),
                    ("stage-0-prod-2".into(), "completed".into()),
                ],
                vec![],
                vec![("stage-2-prod-1".into(), "completed".into())],
            ]
        );
    }

    #[test]
    fn apply_transcript_options_final_keeps_last_inference_call_over_trailing_compaction() {
        let call = |scope: &str, id: &str| ProviderCall {
            capture_scope: Some(scope.into()),
            turn_index: Some(0),
            attempt: Some(0),
            call_id: Some(id.into()),
            call_seq: Some(0),
            call_state: Some("completed".into()),
            model_name: Some("m".into()),
            source: Some("openai_chat".into()),
            created_at: None,
            reduction_keys: Vec::new(),
            history_stubbing: None,
            usage: None,
            sampling: Value::Null,
            request: serde_json::json!({}),
            output: None,
        };
        let mut stage = StageTranscript {
            request_id: "req-1".into(),
            session_id: Some("s-1".into()),
            agent_did: None,
            lifecycle_state: Some("completed".into()),
            inference_calls: 3,
            model_turns: 2,
            usage: TokenUsage::sum(std::iter::empty()),
            tool_calls: ToolCallCounts::default(),
            context: ContextReductions::default(),
            child_requests: Vec::new(),
            calls: vec![
                call("inference.1", "c1"),
                call("inference.2", "c2"),
                call("compaction.1", "c3"),
            ],
            outputs: Vec::new(),
            final_output: None,
            tool_call_provider_ids: BTreeMap::new(),
        };
        apply_transcript_options(
            &mut stage,
            TranscriptOptions {
                calls: TranscriptCalls::Final,
                redaction: ProjectionRedactionMode::Full,
            },
        );
        assert_eq!(stage.calls.len(), 1);
        assert_eq!(stage.calls[0].call_id.as_deref(), Some("c2"));
    }

    #[test]
    fn token_usage_for_rows_excludes_title_audit_calls() {
        use super::super::executor::scope::RequestRow;
        use super::super::executor::usage::CallRow;
        let requests = vec![
            RequestRow {
                doc_id: "doc-normal".into(),
                purpose: Some("normal".into()),
                ..Default::default()
            },
            RequestRow {
                doc_id: "doc-title".into(),
                purpose: Some("title-audit".into()),
                ..Default::default()
            },
        ];
        let calls = vec![
            CallRow {
                request_doc_id: Some("doc-normal".into()),
                prompt_tokens: Some(100),
                completion_tokens: Some(20),
                reasoning_output_tokens: Some(5),
                cached_input_tokens: Some(50),
                cache_creation_input_tokens: Some(0),
                ..Default::default()
            },
            CallRow {
                request_doc_id: Some("doc-title".into()),
                prompt_tokens: Some(999),
                completion_tokens: Some(999),
                reasoning_output_tokens: Some(0),
                cached_input_tokens: Some(0),
                cache_creation_input_tokens: Some(0),
                ..Default::default()
            },
        ];
        let usage = token_usage_for_rows(&requests, &calls);
        assert_eq!(usage.input_tokens, Some(100));
        assert_eq!(usage.output_tokens, Some(20));
        assert_eq!(usage.reasoning_output_tokens, Some(5));
        assert_eq!(usage.cached_input_tokens, Some(50));
    }

    #[nuclei::test]
    async fn builder_isolates_child_errors_and_guards_against_cycles_and_ambiguity() {
        use super::super::transcript_fetch::ChildLink;
        let dir = tempfile::tempdir().unwrap();
        let store = crate::support::trial_store_at(dir.path()).await;
        let access = ConfigAccess::local(store.node.clone());
        let mut forest = RequestForest::empty();
        let req = |doc_id: &str, request_id: &str| TimelineRequestRow {
            doc_id: Some(doc_id.into()),
            request_id: request_id.into(),
            node_did: Some("did:key:node".into()),
            session_id: Some("session-1".into()),
            ..Default::default()
        };
        forest
            .root_doc_by_id
            .insert("root".into(), Ok("doc-root".into()));
        forest
            .request_by_doc_id
            .insert("doc-root".into(), req("doc-root", "root"));
        forest
            .request_by_doc_id
            .insert("doc-ok".into(), req("doc-ok", "child-ok"));
        forest
            .request_by_doc_id
            .insert("doc-bad".into(), req("doc-bad", "child-bad"));
        forest
            .request_by_doc_id
            .insert("doc-dup".into(), req("doc-dup", "child-dup"));
        forest.ambiguous_request_ids.insert("child-dup".into(), 2);
        forest.children_by_parent_doc.insert(
            "doc-root".into(),
            vec![
                ChildLink {
                    doc_id: Some("doc-ok".into()),
                    request_id: "child-ok".into(),
                    session_id: Some("session-1".into()),
                    lifecycle_state: Some("completed".into()),
                    caused_by_tool_call_id: None,
                    caused_by_tool_call_doc_id: None,
                    same_session: true,
                },
                ChildLink {
                    doc_id: Some("doc-bad".into()),
                    request_id: "child-bad".into(),
                    session_id: Some("session-1".into()),
                    lifecycle_state: Some("completed".into()),
                    caused_by_tool_call_id: None,
                    caused_by_tool_call_doc_id: None,
                    same_session: true,
                },
                ChildLink {
                    doc_id: Some("doc-dup".into()),
                    request_id: "child-dup".into(),
                    session_id: Some("session-1".into()),
                    lifecycle_state: Some("completed".into()),
                    caused_by_tool_call_id: None,
                    caused_by_tool_call_doc_id: None,
                    same_session: true,
                },
                ChildLink {
                    doc_id: Some("doc-root".into()),
                    request_id: "root".into(),
                    session_id: Some("session-1".into()),
                    lifecycle_state: Some("completed".into()),
                    caused_by_tool_call_id: None,
                    caused_by_tool_call_doc_id: None,
                    same_session: true,
                },
            ],
        );
        let mut rows = TrialTranscriptRows::default();
        rows.request_errors_by_doc.insert(
            "doc-bad".into(),
            "AgentToolCall t1 request_doc_id doc-bad belongs to child-bad, not other".into(),
        );
        let mut capture_cache = CaptureReadCache::default();
        let mut builder = TranscriptBuilder {
            access: &access,
            forest: &forest,
            rows: &rows,
            backends: &[],
            capture_cache: &mut capture_cache,
            options: TranscriptOptions {
                calls: TranscriptCalls::Final,
                redaction: ProjectionRedactionMode::Full,
            },
            active_doc_ids: rapidhash::RapidHashSet::default(),
        };
        let exported = builder.build_root_request("root").await.unwrap();
        assert_eq!(exported.child_requests.len(), 4);
        assert!(exported.child_requests[0].transcript.is_some());
        assert!(exported.child_requests[0].transcript_error.is_none());
        assert!(exported.child_requests[1].transcript.is_none());
        assert!(exported.child_requests[1]
            .transcript_error
            .as_deref()
            .is_some_and(|e| e.contains("belongs to child-bad")));
        assert!(exported.child_requests[2].transcript.is_none());
        assert!(exported.child_requests[2]
            .transcript_error
            .as_deref()
            .is_some_and(|e| e.contains("ambiguous across 2")));
        assert!(exported.child_requests[3].transcript.is_none());
        assert!(exported.child_requests[3]
            .transcript_error
            .as_deref()
            .is_some_and(|e| e.contains("cyclic causal request lineage")));
        store.node.shutdown().await.unwrap();
    }
}
