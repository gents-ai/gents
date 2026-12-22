mod normalize;
#[cfg(test)]
mod tests;
mod verdict;
mod writer;

use gents::eval::OutcomeKind;
use gents_documents::EvalSplit;
use gents_observe::observe::adapter_projection::ProjectionRedactionMode;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use rapidhash::{RapidHashMap, RapidHashSet};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use self::normalize::{
    extract_continuation_activation, extract_initial_activation, extract_subagent_conversation,
    first_call_model, inference_calls, wire_tool_call_provider_ids, NormalizedItem,
};
use self::verdict::{
    binary_reward, build_test_results, error_kind, evaluation_completed, format_test_output,
};
pub use self::writer::{
    write_nemo_gym_export, CellWriteSummary, NemoGymExportError, NemoGymExportWriter,
};
use crate::authoring::write::split_name;
use crate::export::{redact_diagnostic, ExportRecord, ExportStage};
use crate::runner::embedded::{ChildRequest, StageTranscript, TokenUsage};

const SUBAGENT_MODEL_REF: &str = "subagent_model";
pub(super) const DEFAULT_MODEL_FALLBACK: &str = "unknown";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NemoGymMetadata {
    pub model: String,
    pub dataset: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskIdRef {
    pub taskset: String,
    pub task_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NameRef {
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NemoGymActivation {
    pub activation_id: String,
    pub response: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NemoGymStep {
    pub activation_id: String,
    pub continue_episode: bool,
    pub synthetic: bool,
    pub responses_create_params: Value,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NemoGymModelCallRef {
    pub model_call_id: String,
    pub model_ref: NameRef,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NemoGymCapturedModelCall {
    pub model_call_id: String,
    pub call_index: usize,
    pub model: String,
    pub model_ref: NameRef,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens_in: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens_out: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens_reasoning: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NemoGymModelCallCapture {
    pub calls: Vec<NemoGymCapturedModelCall>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NemoGymObservationGap {
    pub code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invocation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NemoGymInvocation {
    pub invocation_id: String,
    pub parent_invocation_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spawned_by_tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness_session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_instance: Option<String>,
    pub status: String,
    pub conversation: Vec<Value>,
    pub model_calls: Vec<NemoGymModelCallRef>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NemoGymTrajectory {
    pub task_id: String,
    pub rollout_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invocations: Vec<NemoGymInvocation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gaps: Vec<NemoGymObservationGap>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NemoGymRollout {
    #[serde(rename = "_ng_task_id")]
    pub task_id: TaskIdRef,
    #[serde(rename = "_ng_task_index")]
    pub task_index: usize,
    #[serde(rename = "_ng_rollout_index")]
    pub rollout_index: u32,
    pub reward: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<String>,
    pub agent_ref: NameRef,
    pub responses_create_params: Value,
    pub response: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ng_activations: Vec<NemoGymActivation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ng_steps: Vec<NemoGymStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ng_trajectory: Option<NemoGymTrajectory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ng_model_call_capture: Option<NemoGymModelCallCapture>,
    pub evaluation_completed: bool,
    pub test_output: String,
    pub test_results: Value,
}

#[derive(Clone, Debug)]
pub struct NemoGymCellExport {
    pub cell_id: String,
    pub metadata: NemoGymMetadata,
    pub rollouts: Vec<NemoGymRollout>,
}

struct MainActivationSource<'a> {
    transcript: &'a StageTranscript,
    synthetic: bool,
    terminal_state: Option<RequestLifecycleState>,
    failure_kind: Option<OutcomeKind>,
}

struct TrajectoryAccumulator {
    invocations: Vec<NemoGymInvocation>,
    captured_calls: Vec<NemoGymCapturedModelCall>,
    used_call_ids: RapidHashSet<String>,
    gaps: Vec<NemoGymObservationGap>,
    redaction: ProjectionRedactionMode,
}

impl TrajectoryAccumulator {
    fn new(redaction: ProjectionRedactionMode) -> Self {
        Self {
            invocations: Vec::new(),
            captured_calls: Vec::new(),
            used_call_ids: RapidHashSet::default(),
            gaps: Vec::new(),
            redaction,
        }
    }

    fn record_gap(&mut self, code: &str, invocation_id: Option<String>, detail: Option<String>) {
        let detail = detail.map(|text| redact_diagnostic(text, self.redaction));
        self.gaps.push(NemoGymObservationGap {
            code: code.to_owned(),
            invocation_id,
            detail,
        });
    }

    fn allocate_call_id(
        &mut self,
        candidate: Option<&str>,
        fallback_prefix: &str,
        idx: usize,
    ) -> String {
        let base = candidate
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{fallback_prefix}:call:{idx}"));
        if self.used_call_ids.insert(base.clone()) {
            return base;
        }
        let mut suffix = 1usize;
        loop {
            let unique = format!("{base}#{suffix}");
            if self.used_call_ids.insert(unique.clone()) {
                return unique;
            }
            suffix += 1;
        }
    }
}

pub fn project_rollout_with_model(
    record: &ExportRecord,
    case_ordinal: usize,
    fallback_model: Option<&str>,
) -> (NemoGymRollout, Option<String>) {
    let observed_model = first_record_model(record);
    let rollout_model = observed_model
        .clone()
        .or_else(|| {
            fallback_model
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| DEFAULT_MODEL_FALLBACK.to_owned());

    let mut sources: Vec<MainActivationSource<'_>> = Vec::new();
    let mut acc = TrajectoryAccumulator::new(record.redaction);

    if let Some(error) = record.transcript_error.as_ref() {
        acc.record_gap("transcript_unavailable", None, Some(error.clone()));
    }

    for stage in &record.stages {
        collect_stage_activations(stage, &rollout_model, &mut sources, &mut acc);
    }

    let has_subagents = !acc.invocations.is_empty();
    let (responses_create_params, ng_activations, ng_steps, final_response) =
        build_activations(record, &sources, &rollout_model, has_subagents);
    let ng_trajectory =
        (!acc.invocations.is_empty() || !acc.gaps.is_empty()).then_some(NemoGymTrajectory {
            task_id: record.case_id.clone(),
            rollout_id: record.trial_id.clone(),
            invocations: acc.invocations,
            gaps: acc.gaps,
        });
    let ng_model_call_capture =
        (!acc.captured_calls.is_empty()).then_some(NemoGymModelCallCapture {
            calls: acc.captured_calls,
        });
    let taskset = format!(
        "{}@v{}:{}",
        record.definition_id,
        record.comparability_version,
        split_name(record.split)
    );

    let rollout = NemoGymRollout {
        task_id: TaskIdRef {
            taskset,
            task_id: record.case_id.clone(),
        },
        task_index: case_ordinal,
        rollout_index: record.trial_index,
        reward: binary_reward(record.class),
        error_kind: error_kind(record),
        agent_ref: NameRef {
            name: record.cell_id.clone(),
        },
        responses_create_params,
        response: final_response,
        ng_activations,
        ng_steps,
        ng_trajectory,
        ng_model_call_capture,
        evaluation_completed: evaluation_completed(record.class),
        test_output: format_test_output(record),
        test_results: build_test_results(record),
    };
    (rollout, observed_model)
}

pub fn project_rollout(
    record: &ExportRecord,
    case_ordinal: usize,
    fallback_model: Option<&str>,
) -> NemoGymRollout {
    project_rollout_with_model(record, case_ordinal, fallback_model).0
}

pub fn build_metadata(
    definition_id: &str,
    comparability_version: i64,
    split: EvalSplit,
    cell_id: &str,
    rollouts: &[NemoGymRollout],
    fallback_model: Option<&str>,
) -> NemoGymMetadata {
    let observed = rollouts
        .iter()
        .find_map(observed_rollout_model)
        .or_else(|| {
            rollouts.iter().find_map(|rollout| {
                rollout
                    .response
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty() && *name != DEFAULT_MODEL_FALLBACK)
                    .map(str::to_owned)
            })
        });
    build_metadata_from_model(
        definition_id,
        comparability_version,
        split,
        cell_id,
        observed.as_deref(),
        fallback_model,
    )
}

pub fn build_metadata_from_model(
    definition_id: &str,
    comparability_version: i64,
    split: EvalSplit,
    cell_id: &str,
    observed_model: Option<&str>,
    fallback_model: Option<&str>,
) -> NemoGymMetadata {
    let model = observed_model
        .map(str::trim)
        .filter(|name| !name.is_empty() && *name != DEFAULT_MODEL_FALLBACK)
        .or_else(|| {
            fallback_model
                .map(str::trim)
                .filter(|name| !name.is_empty())
        })
        .unwrap_or(DEFAULT_MODEL_FALLBACK)
        .to_owned();
    let dataset = format!(
        "{definition_id}@v{comparability_version}:{}:{cell_id}",
        split_name(split)
    );
    NemoGymMetadata { model, dataset }
}

pub(super) fn observed_rollout_model(rollout: &NemoGymRollout) -> Option<String> {
    if rollout.ng_activations.is_empty() {
        return None;
    }
    rollout.ng_activations.iter().find_map(|activation| {
        activation
            .response
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty() && *name != DEFAULT_MODEL_FALLBACK)
            .map(str::to_owned)
    })
}

fn first_record_model(record: &ExportRecord) -> Option<String> {
    for stage in &record.stages {
        if let Some(transcript) = stage.transcript.as_ref() {
            if let Some(model) = first_call_model(transcript) {
                return Some(model);
            }
        }
    }
    None
}

fn collect_stage_activations<'a>(
    stage: &'a ExportStage,
    fallback_model: &str,
    sources: &mut Vec<MainActivationSource<'a>>,
    acc: &mut TrajectoryAccumulator,
) {
    let Some(transcript) = stage.transcript.as_ref() else {
        if stage.completion.request_id.is_some() {
            acc.record_gap(
                "stage_transcript_unavailable",
                None,
                Some(format!("stage {}", stage.completion.stage_id)),
            );
        }
        return;
    };
    sources.push(MainActivationSource {
        transcript,
        synthetic: false,
        terminal_state: stage.completion.terminal_state,
        failure_kind: stage.completion.failure_kind,
    });
    let parent_tool_ids = wire_tool_call_provider_ids(transcript);
    let mut same_session_children: Vec<(&'a ChildRequest, usize)> = Vec::new();
    let mut delegated_children: Vec<&'a ChildRequest> = Vec::new();

    for (order_idx, child) in transcript.child_requests.iter().enumerate() {
        if is_same_session_child(child, transcript.session_id.as_deref()) {
            same_session_children.push((child, order_idx));
        } else {
            delegated_children.push(child);
        }
    }

    same_session_children.sort_by(|(left, left_idx), (right, right_idx)| {
        child_sort_key(left)
            .cmp(&child_sort_key(right))
            .then_with(|| left_idx.cmp(right_idx))
    });

    for (child, _) in same_session_children {
        collect_main_continuation(child, fallback_model, sources, acc);
    }
    for child in delegated_children {
        collect_delegated_child(child, "main", &parent_tool_ids, fallback_model, acc);
    }
}

fn collect_main_continuation<'a>(
    child: &'a ChildRequest,
    fallback_model: &str,
    sources: &mut Vec<MainActivationSource<'a>>,
    acc: &mut TrajectoryAccumulator,
) {
    let Some(transcript) = child.transcript.as_deref() else {
        if let Some(error) = child.transcript_error.as_ref() {
            acc.record_gap(
                "child_transcript_unavailable",
                Some(child.request_id.clone()),
                Some(error.clone()),
            );
        }
        return;
    };
    sources.push(MainActivationSource {
        transcript,
        synthetic: true,
        terminal_state: None,
        failure_kind: None,
    });
    let parent_tool_ids = wire_tool_call_provider_ids(transcript);
    let mut same_session_children: Vec<(&'a ChildRequest, usize)> = Vec::new();
    let mut delegated_children: Vec<&'a ChildRequest> = Vec::new();
    for (order_idx, nested) in transcript.child_requests.iter().enumerate() {
        if is_same_session_child(nested, transcript.session_id.as_deref()) {
            same_session_children.push((nested, order_idx));
        } else {
            delegated_children.push(nested);
        }
    }
    same_session_children.sort_by(|(left, left_idx), (right, right_idx)| {
        child_sort_key(left)
            .cmp(&child_sort_key(right))
            .then_with(|| left_idx.cmp(right_idx))
    });
    for (nested, _) in same_session_children {
        collect_main_continuation(nested, fallback_model, sources, acc);
    }
    for nested in delegated_children {
        collect_delegated_child(nested, "main", &parent_tool_ids, fallback_model, acc);
    }
}

fn collect_delegated_child(
    child: &ChildRequest,
    parent_invocation_id: &str,
    parent_tool_ids: &RapidHashMap<String, String>,
    fallback_model: &str,
    acc: &mut TrajectoryAccumulator,
) {
    let Some(transcript) = child.transcript.as_deref() else {
        if let Some(error) = child.transcript_error.as_ref() {
            acc.record_gap(
                "child_transcript_unavailable",
                Some(child.request_id.clone()),
                Some(error.clone()),
            );
        }
        return;
    };

    let invocation_id = child.request_id.clone();
    let spawned_by_tool_call_id = child
        .caused_by_tool_call_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(|native_id| {
            parent_tool_ids
                .get(native_id)
                .cloned()
                .unwrap_or_else(|| native_id.to_owned())
        });

    let mut builder = SubagentInvocationBuilder {
        conv_items: extract_subagent_conversation(transcript),
        model_calls: collect_subagent_model_calls(transcript, fallback_model, acc),
        own_tool_ids: wire_tool_call_provider_ids(transcript),
        nested_delegations: Vec::new(),
        final_lifecycle_state: transcript.lifecycle_state.as_deref(),
    };
    builder.fold_continuations(transcript, fallback_model, acc);

    let conversation: Vec<Value> = builder
        .conv_items
        .iter()
        .enumerate()
        .map(|(idx, item)| item.to_output_value(Some(format!("{invocation_id}:item:{idx}"))))
        .collect();
    let status = invocation_status(builder.final_lifecycle_state, !conversation.is_empty());

    acc.invocations.push(NemoGymInvocation {
        invocation_id: invocation_id.clone(),
        parent_invocation_id: parent_invocation_id.to_owned(),
        spawned_by_tool_call_id,
        harness_session_id: child
            .session_id
            .clone()
            .or_else(|| transcript.session_id.clone())
            .filter(|id| !id.is_empty()),
        agent_instance: transcript
            .agent_did
            .clone()
            .filter(|did| !did.trim().is_empty()),
        status: status.to_owned(),
        conversation,
        model_calls: builder.model_calls,
    });

    for (nested, nested_parent_tool_ids) in builder.nested_delegations {
        collect_delegated_child(
            nested,
            &invocation_id,
            &nested_parent_tool_ids,
            fallback_model,
            acc,
        );
    }
}

struct SubagentInvocationBuilder<'a> {
    conv_items: Vec<NormalizedItem>,
    model_calls: Vec<NemoGymModelCallRef>,
    own_tool_ids: RapidHashMap<String, String>,
    nested_delegations: Vec<(&'a ChildRequest, RapidHashMap<String, String>)>,
    final_lifecycle_state: Option<&'a str>,
}

impl<'a> SubagentInvocationBuilder<'a> {
    fn fold_continuations(
        &mut self,
        transcript: &'a StageTranscript,
        fallback_model: &str,
        acc: &mut TrajectoryAccumulator,
    ) {
        let mut same_session: Vec<(&'a ChildRequest, usize)> = Vec::new();
        for (order_idx, nested) in transcript.child_requests.iter().enumerate() {
            if is_same_session_child(nested, transcript.session_id.as_deref()) {
                same_session.push((nested, order_idx));
            } else {
                self.nested_delegations
                    .push((nested, self.own_tool_ids.clone()));
            }
        }
        same_session.sort_by(|(left, left_idx), (right, right_idx)| {
            child_sort_key(left)
                .cmp(&child_sort_key(right))
                .then_with(|| left_idx.cmp(right_idx))
        });
        for (cont, _) in same_session {
            let Some(cont_transcript) = cont.transcript.as_deref() else {
                if let Some(error) = cont.transcript_error.as_ref() {
                    acc.record_gap(
                        "child_transcript_unavailable",
                        Some(cont.request_id.clone()),
                        Some(error.clone()),
                    );
                }
                continue;
            };
            let (step_input, outputs) = extract_continuation_activation(cont_transcript);
            for item in step_input {
                if let Some(content) = item.get("content").cloned() {
                    self.conv_items.push(NormalizedItem::User { content });
                }
            }
            self.conv_items.extend(outputs);
            self.model_calls.extend(collect_subagent_model_calls(
                cont_transcript,
                fallback_model,
                acc,
            ));
            self.own_tool_ids
                .extend(wire_tool_call_provider_ids(cont_transcript));
            if cont_transcript.lifecycle_state.is_some() {
                self.final_lifecycle_state = cont_transcript.lifecycle_state.as_deref();
            }
            self.fold_continuations(cont_transcript, fallback_model, acc);
        }
    }
}

fn is_same_session_child(child: &ChildRequest, parent_session_id: Option<&str>) -> bool {
    if let Some(same) = child.same_session {
        return same;
    }
    let child_session = child
        .session_id
        .as_deref()
        .or_else(|| child.transcript.as_deref()?.session_id.as_deref());
    child.caused_by_tool_call_id.is_none() && !is_distinct_session(child_session, parent_session_id)
}

fn is_distinct_session(child_session: Option<&str>, parent_session: Option<&str>) -> bool {
    match (child_session, parent_session) {
        (Some(child), Some(parent)) => child != parent,
        _ => false,
    }
}

fn child_sort_key(child: &ChildRequest) -> (bool, Option<&str>, bool, Option<i64>) {
    let Some(transcript) = child.transcript.as_deref() else {
        return (true, None, true, None);
    };
    let calls = inference_calls(transcript);
    let first = calls.first().copied().or_else(|| transcript.calls.first());
    match first {
        Some(call) => (
            call.created_at.is_none(),
            call.created_at.as_deref(),
            call.call_seq.is_none(),
            call.call_seq,
        ),
        None => (true, None, true, None),
    }
}

fn collect_subagent_model_calls(
    transcript: &StageTranscript,
    fallback_model: &str,
    acc: &mut TrajectoryAccumulator,
) -> Vec<NemoGymModelCallRef> {
    let calls = inference_calls(transcript);
    let mut refs = Vec::with_capacity(calls.len());
    for (idx, call) in calls.into_iter().enumerate() {
        let model_call_id =
            acc.allocate_call_id(call.call_id.as_deref(), &transcript.request_id, idx);
        let model = call
            .model_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .or_else(|| {
                call.request
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
            })
            .unwrap_or(fallback_model)
            .to_owned();
        let model_ref = NameRef {
            name: SUBAGENT_MODEL_REF.to_owned(),
        };
        let call_index = acc.captured_calls.len();
        acc.captured_calls.push(NemoGymCapturedModelCall {
            model_call_id: model_call_id.clone(),
            call_index,
            model,
            model_ref: model_ref.clone(),
            response_status: call.call_state.clone(),
            tokens_in: call.usage.as_ref().and_then(|usage| usage.input_tokens),
            tokens_out: call.usage.as_ref().and_then(|usage| usage.output_tokens),
            cached_tokens: call
                .usage
                .as_ref()
                .and_then(|usage| usage.cached_input_tokens),
            tokens_reasoning: call
                .usage
                .as_ref()
                .and_then(|usage| usage.reasoning_output_tokens),
        });
        refs.push(NemoGymModelCallRef {
            model_call_id,
            model_ref,
        });
    }
    refs
}

fn build_activations(
    record: &ExportRecord,
    sources: &[MainActivationSource<'_>],
    rollout_model: &str,
    has_subagents: bool,
) -> (Value, Vec<NemoGymActivation>, Vec<NemoGymStep>, Value) {
    if sources.is_empty() {
        let params = json!({
            "model": rollout_model,
            "input": [],
        });
        let status = empty_trace_status(record);
        let response = build_response_object("resp-empty", rollout_model, status, None, Vec::new());
        return (params, Vec::new(), Vec::new(), response);
    }

    let mut activations = Vec::with_capacity(sources.len());
    let mut steps = Vec::with_capacity(sources.len().saturating_sub(1));
    let mut root_params = Value::Null;

    for (index, source) in sources.iter().enumerate() {
        let activation_id = format!("act-{index}");
        let model = first_call_model(source.transcript).unwrap_or_else(|| rollout_model.to_owned());
        let output_items = if index == 0 {
            let (initial_input, tools, outputs) = extract_initial_activation(source.transcript);
            let mut params = serde_json::Map::new();
            params.insert("model".to_owned(), Value::String(model.clone()));
            params.insert("input".to_owned(), Value::Array(initial_input));
            if !tools.is_empty() {
                params.insert("tools".to_owned(), Value::Array(tools));
            }
            root_params = Value::Object(params);
            outputs
        } else {
            let (step_input, outputs) = extract_continuation_activation(source.transcript);
            // AutoFA's `_interactive_events` keys each `ng_steps` entry by the
            // PRECEDING activation's `activation_id`.
            let preceding_id = format!("act-{}", index - 1);
            steps.push(NemoGymStep {
                activation_id: preceding_id,
                continue_episode: true,
                synthetic: source.synthetic,
                responses_create_params: json!({
                    "input": step_input,
                }),
            });
            outputs
        };

        let output_values: Vec<Value> = output_items
            .iter()
            .enumerate()
            .map(|(item_idx, item)| {
                item.to_output_value(Some(format!("{activation_id}:out:{item_idx}")))
            })
            .collect();
        let status = activation_status(source, !output_values.is_empty());
        let usage = activation_usage(
            record,
            source.transcript,
            sources.len() == 1 && !has_subagents,
        );
        let response_id = format!("resp-{activation_id}");
        let response = build_response_object(&response_id, &model, status, usage, output_values);
        activations.push(NemoGymActivation {
            activation_id,
            response,
        });
    }

    let final_response = activations
        .last()
        .map(|activation| activation.response.clone())
        .unwrap_or_else(|| {
            build_response_object(
                "resp-empty",
                rollout_model,
                empty_trace_status(record),
                None,
                Vec::new(),
            )
        });
    (root_params, activations, steps, final_response)
}

fn empty_trace_status(record: &ExportRecord) -> &'static str {
    if record.has_unavailable_transcript() {
        return "incomplete";
    }
    if record
        .stages
        .iter()
        .any(|stage| stage.completion.failure_kind == Some(OutcomeKind::Deadline))
    {
        return "incomplete";
    }
    if evaluation_completed(record.class) {
        "completed"
    } else {
        "failed"
    }
}

fn parse_lifecycle_state(raw: Option<&str>) -> Option<RequestLifecycleState> {
    let value = raw?;
    serde_json::from_value(Value::String(value.to_owned())).ok()
}

fn activation_status(source: &MainActivationSource<'_>, has_output: bool) -> &'static str {
    if source.failure_kind == Some(OutcomeKind::Deadline) {
        return "incomplete";
    }
    let state = source
        .terminal_state
        .or_else(|| parse_lifecycle_state(source.transcript.lifecycle_state.as_deref()));
    match state {
        Some(RequestLifecycleState::Completed) => "completed",
        Some(RequestLifecycleState::Interrupted | RequestLifecycleState::Superseded) => "cancelled",
        Some(RequestLifecycleState::Failed | RequestLifecycleState::Dead) => "failed",
        Some(_) => "incomplete",
        None => {
            if has_output {
                "completed"
            } else {
                "incomplete"
            }
        }
    }
}

fn invocation_status(raw_lifecycle: Option<&str>, has_conversation: bool) -> &'static str {
    match parse_lifecycle_state(raw_lifecycle) {
        Some(RequestLifecycleState::Completed) => "completed",
        Some(RequestLifecycleState::Failed | RequestLifecycleState::Dead) => "failed",
        Some(RequestLifecycleState::Interrupted | RequestLifecycleState::Superseded) => {
            "incomplete"
        }
        Some(_) => "incomplete",
        None => {
            if has_conversation {
                "completed"
            } else {
                "unknown"
            }
        }
    }
}

fn activation_usage(
    record: &ExportRecord,
    transcript: &StageTranscript,
    may_fallback_to_trial_usage: bool,
) -> Option<Value> {
    if let Some(usage) = token_usage_to_value(&transcript.usage) {
        return Some(usage);
    }
    if may_fallback_to_trial_usage {
        if let Some(usage) = record
            .transcript_usage
            .as_ref()
            .and_then(token_usage_to_value)
        {
            return Some(usage);
        }
        if let (Some(input), Some(output)) = (record.usage.input_tokens, record.usage.output_tokens)
        {
            return Some(json!({
                "input_tokens": input,
                "output_tokens": output,
                "total_tokens": input.saturating_add(output),
                "input_tokens_details": { "cached_tokens": 0 },
                "output_tokens_details": { "reasoning_tokens": 0 },
            }));
        }
    }
    None
}

fn token_usage_to_value(usage: &TokenUsage) -> Option<Value> {
    let (Some(input_tokens), Some(output_tokens)) = (usage.input_tokens, usage.output_tokens)
    else {
        return None;
    };
    let mut obj = serde_json::Map::new();
    obj.insert("input_tokens".to_owned(), json!(input_tokens));
    obj.insert("output_tokens".to_owned(), json!(output_tokens));
    obj.insert(
        "total_tokens".to_owned(),
        json!(input_tokens.saturating_add(output_tokens)),
    );
    obj.insert(
        "input_tokens_details".to_owned(),
        json!({ "cached_tokens": usage.cached_input_tokens.unwrap_or(0) }),
    );
    obj.insert(
        "output_tokens_details".to_owned(),
        json!({ "reasoning_tokens": usage.reasoning_output_tokens.unwrap_or(0) }),
    );
    Some(Value::Object(obj))
}

fn build_response_object(
    id: &str,
    model: &str,
    status: &str,
    usage: Option<Value>,
    output: Vec<Value>,
) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("id".to_owned(), Value::String(id.to_owned()));
    obj.insert("object".to_owned(), Value::String("response".to_owned()));
    obj.insert("model".to_owned(), Value::String(model.to_owned()));
    obj.insert("status".to_owned(), Value::String(status.to_owned()));
    if let Some(usage) = usage {
        obj.insert("usage".to_owned(), usage);
    }
    obj.insert("output".to_owned(), Value::Array(output));
    Value::Object(obj)
}
