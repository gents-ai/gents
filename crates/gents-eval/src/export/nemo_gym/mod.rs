mod normalize;
#[cfg(test)]
mod tests;
mod verdict;

use std::io::Write;
use std::path::{Component, Path, PathBuf};

use gents::eval::OutcomeKind;
use gents_documents::EvalSplit;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use rapidhash::RapidHashSet;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;

use self::normalize::{
    extract_continuation_activation, extract_initial_activation, extract_subagent_conversation,
    first_call_model, inference_calls,
};
use self::verdict::{
    binary_reward, build_test_results, error_kind, evaluation_completed, format_test_output,
};
use crate::export::{ExportRecord, ExportStage};
use crate::runner::embedded::{ChildRequest, StageTranscript, TokenUsage};

const SUBAGENT_MODEL_REF: &str = "subagent_model";
const DEFAULT_MODEL_FALLBACK: &str = "unknown";

#[derive(Debug, Error)]
pub enum NemoGymExportError {
    #[error("cell id {cell_id:?} is not a safe directory name")]
    UnsafeCellId { cell_id: String },
    #[error("creating directory {}: {source}", path.display())]
    CreateDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("writing {}: {source}", path.display())]
    WriteFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("serializing {}: {source}", path.display())]
    Serialize {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NemoGymMetadata {
    pub model: String,
    pub dataset: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskIdRef {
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NemoGymModelCall {
    pub model_call_id: String,
    pub model: String,
    pub model_ref: NameRef,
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
pub struct NemoGymInvocation {
    pub invocation_id: String,
    pub parent_invocation_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spawned_by_tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_did: Option<String>,
    pub conversation: Vec<Value>,
    pub model_calls: Vec<NemoGymModelCall>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NemoGymTrajectory {
    pub invocations: Vec<NemoGymInvocation>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NemoGymRollout {
    pub _ng_task_id: TaskIdRef,
    pub _ng_task_index: usize,
    pub _ng_rollout_index: u32,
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

pub fn project_rollout(
    record: &ExportRecord,
    case_ordinal: usize,
    fallback_model: Option<&str>,
) -> NemoGymRollout {
    let main_session_id = record
        .stages
        .iter()
        .find_map(|stage| stage.transcript.as_ref()?.session_id.as_deref());
    let rollout_model = first_record_model(record)
        .or_else(|| {
            fallback_model
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| DEFAULT_MODEL_FALLBACK.to_owned());

    let mut sources: Vec<MainActivationSource<'_>> = Vec::new();
    let mut invocations: Vec<NemoGymInvocation> = Vec::new();
    let mut claimed_spawns: RapidHashSet<String> = RapidHashSet::default();
    for stage in &record.stages {
        collect_stage_activations(
            stage,
            main_session_id,
            &rollout_model,
            &mut sources,
            &mut invocations,
            &mut claimed_spawns,
        );
    }

    let (responses_create_params, ng_activations, ng_steps, final_response) =
        build_activations(record, &sources, &rollout_model);
    let ng_trajectory = (!invocations.is_empty()).then_some(NemoGymTrajectory { invocations });

    NemoGymRollout {
        _ng_task_id: TaskIdRef {
            task_id: record.case_id.clone(),
        },
        _ng_task_index: case_ordinal,
        _ng_rollout_index: record.trial_index,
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
        evaluation_completed: evaluation_completed(record.class),
        test_output: format_test_output(record),
        test_results: build_test_results(record),
    }
}

pub fn build_metadata(
    definition_id: &str,
    comparability_version: i64,
    split: EvalSplit,
    cell_id: &str,
    rollouts: &[NemoGymRollout],
    fallback_model: Option<&str>,
) -> NemoGymMetadata {
    let model = rollouts
        .iter()
        .find_map(|rollout| {
            rollout
                .response
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty() && *name != DEFAULT_MODEL_FALLBACK)
                .map(str::to_owned)
        })
        .or_else(|| {
            fallback_model
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| DEFAULT_MODEL_FALLBACK.to_owned());
    let dataset = format!(
        "{definition_id}@v{comparability_version}:{}:{cell_id}",
        split_slug(split)
    );
    NemoGymMetadata { model, dataset }
}

pub fn write_nemo_gym_export(
    output_dir: &Path,
    single_cell_layout: bool,
    cells: &[NemoGymCellExport],
) -> Result<Vec<PathBuf>, NemoGymExportError> {
    let mut written = Vec::with_capacity(cells.len());
    for cell in cells {
        let dir = if single_cell_layout {
            output_dir.to_path_buf()
        } else {
            validate_cell_dir_name(&cell.cell_id)?;
            output_dir.join(&cell.cell_id)
        };
        write_nemo_gym_dir(&dir, &cell.metadata, &cell.rollouts)?;
        written.push(dir);
    }
    Ok(written)
}

pub fn write_nemo_gym_dir(
    output_dir: &Path,
    metadata: &NemoGymMetadata,
    rollouts: &[NemoGymRollout],
) -> Result<(), NemoGymExportError> {
    std::fs::create_dir_all(output_dir).map_err(|source| NemoGymExportError::CreateDir {
        path: output_dir.to_path_buf(),
        source,
    })?;
    let meta_path = output_dir.join("eval_metadata.json");
    let mut meta_bytes =
        serde_json::to_vec_pretty(metadata).map_err(|source| NemoGymExportError::Serialize {
            path: meta_path.clone(),
            source,
        })?;
    meta_bytes.push(b'\n');
    std::fs::write(&meta_path, meta_bytes).map_err(|source| NemoGymExportError::WriteFile {
        path: meta_path,
        source,
    })?;

    let rollouts_path = output_dir.join("rollouts.jsonl");
    let file =
        std::fs::File::create(&rollouts_path).map_err(|source| NemoGymExportError::WriteFile {
            path: rollouts_path.clone(),
            source,
        })?;
    let mut writer = std::io::BufWriter::new(file);
    for rollout in rollouts {
        serde_json::to_writer(&mut writer, rollout).map_err(|source| {
            NemoGymExportError::Serialize {
                path: rollouts_path.clone(),
                source,
            }
        })?;
        writer
            .write_all(b"\n")
            .map_err(|source| NemoGymExportError::WriteFile {
                path: rollouts_path.clone(),
                source,
            })?;
    }
    writer
        .flush()
        .map_err(|source| NemoGymExportError::WriteFile {
            path: rollouts_path,
            source,
        })?;
    Ok(())
}

fn validate_cell_dir_name(cell_id: &str) -> Result<(), NemoGymExportError> {
    let mut components = Path::new(cell_id).components();
    let valid = matches!(components.next(), Some(Component::Normal(_)))
        && components.next().is_none()
        && !cell_id.is_empty();
    if valid {
        Ok(())
    } else {
        Err(NemoGymExportError::UnsafeCellId {
            cell_id: cell_id.to_owned(),
        })
    }
}

fn split_slug(split: EvalSplit) -> &'static str {
    match split {
        EvalSplit::Train => "train",
        EvalSplit::Validation => "validation",
        EvalSplit::HeldOut => "held_out",
    }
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
    main_session_id: Option<&str>,
    fallback_model: &str,
    sources: &mut Vec<MainActivationSource<'a>>,
    invocations: &mut Vec<NemoGymInvocation>,
    claimed_spawns: &mut RapidHashSet<String>,
) {
    let Some(transcript) = stage.transcript.as_ref() else {
        return;
    };
    sources.push(MainActivationSource {
        transcript,
        synthetic: false,
        terminal_state: stage.completion.terminal_state,
        failure_kind: stage.completion.failure_kind,
    });
    for child in &transcript.child_requests {
        collect_child_request(
            child,
            main_session_id,
            "main",
            fallback_model,
            sources,
            invocations,
            claimed_spawns,
        );
    }
}

fn collect_child_request<'a>(
    child: &'a ChildRequest,
    main_session_id: Option<&str>,
    parent_invocation_id: &str,
    fallback_model: &str,
    sources: &mut Vec<MainActivationSource<'a>>,
    invocations: &mut Vec<NemoGymInvocation>,
    claimed_spawns: &mut RapidHashSet<String>,
) {
    let Some(transcript) = child.transcript.as_deref() else {
        return;
    };
    let is_delegated = child.caused_by_tool_call_id.is_some()
        || is_distinct_session(
            child
                .session_id
                .as_deref()
                .or(transcript.session_id.as_deref()),
            main_session_id,
        );
    if !is_delegated && parent_invocation_id == "main" {
        sources.push(MainActivationSource {
            transcript,
            synthetic: true,
            terminal_state: None,
            failure_kind: None,
        });
        for nested in &transcript.child_requests {
            collect_child_request(
                nested,
                main_session_id,
                "main",
                fallback_model,
                sources,
                invocations,
                claimed_spawns,
            );
        }
        return;
    }

    let invocation_id = child.request_id.clone();
    let spawned_by_tool_call_id = child
        .caused_by_tool_call_id
        .as_ref()
        .filter(|call_id| !call_id.is_empty() && claimed_spawns.insert((*call_id).clone()))
        .cloned();
    let conv_items = extract_subagent_conversation(transcript);
    let conversation = conv_items
        .iter()
        .enumerate()
        .map(|(idx, item)| item.to_output_value(Some(format!("{invocation_id}:item:{idx}"))))
        .collect();
    let model_calls = build_subagent_model_calls(transcript, fallback_model);
    invocations.push(NemoGymInvocation {
        invocation_id: invocation_id.clone(),
        parent_invocation_id: parent_invocation_id.to_owned(),
        spawned_by_tool_call_id,
        session_id: child
            .session_id
            .clone()
            .or_else(|| transcript.session_id.clone()),
        agent_did: transcript.agent_did.clone(),
        conversation,
        model_calls,
    });
    for nested in &transcript.child_requests {
        collect_child_request(
            nested,
            main_session_id,
            &invocation_id,
            fallback_model,
            sources,
            invocations,
            claimed_spawns,
        );
    }
}

fn is_distinct_session(child_session: Option<&str>, main_session: Option<&str>) -> bool {
    match (child_session, main_session) {
        (Some(child), Some(main)) => child != main,
        _ => false,
    }
}

fn build_subagent_model_calls(
    transcript: &StageTranscript,
    fallback_model: &str,
) -> Vec<NemoGymModelCall> {
    let calls = inference_calls(transcript);
    calls
        .into_iter()
        .enumerate()
        .map(|(idx, call)| {
            let model_call_id = call
                .call_id
                .clone()
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| format!("{}:call:{idx}", transcript.request_id));
            let model = call
                .model_name
                .clone()
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| fallback_model.to_owned());
            NemoGymModelCall {
                model_call_id,
                model,
                model_ref: NameRef {
                    name: SUBAGENT_MODEL_REF.to_owned(),
                },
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
            }
        })
        .collect()
}

fn build_activations(
    record: &ExportRecord,
    sources: &[MainActivationSource<'_>],
    rollout_model: &str,
) -> (Value, Vec<NemoGymActivation>, Vec<NemoGymStep>, Value) {
    if sources.is_empty() {
        let params = json!({
            "model": rollout_model,
            "input": [],
        });
        let response = json!({
            "model": rollout_model,
            "status": "failed",
            "output": [],
        });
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
        let usage = activation_usage(record, source.transcript, sources.len() == 1);
        let response = build_response_object(&model, status, usage, output_values);
        activations.push(NemoGymActivation {
            activation_id,
            response,
        });
    }

    let final_response = activations
        .last()
        .map(|activation| activation.response.clone())
        .unwrap_or_else(|| {
            json!({
                "model": rollout_model,
                "status": "failed",
                "output": [],
            })
        });
    (root_params, activations, steps, final_response)
}

fn activation_status(source: &MainActivationSource<'_>, has_output: bool) -> &'static str {
    if source.failure_kind == Some(OutcomeKind::Deadline) {
        return "incomplete";
    }
    if let Some(state) = source.terminal_state {
        return match state {
            RequestLifecycleState::Completed => "completed",
            RequestLifecycleState::Interrupted => "cancelled",
            RequestLifecycleState::Failed
            | RequestLifecycleState::Dead
            | RequestLifecycleState::Superseded => "failed",
            _ => {
                if has_output {
                    "completed"
                } else {
                    "incomplete"
                }
            }
        };
    }
    match source.transcript.lifecycle_state.as_deref() {
        Some("completed") => "completed",
        Some("cancelled" | "interrupted") => "cancelled",
        Some("failed" | "dead" | "superseded") => "failed",
        Some("incomplete") => "incomplete",
        _ => {
            if has_output {
                "completed"
            } else {
                "failed"
            }
        }
    }
}

fn activation_usage(
    record: &ExportRecord,
    transcript: &StageTranscript,
    single_activation: bool,
) -> Option<Value> {
    if let Some(usage) = token_usage_to_value(&transcript.usage) {
        return Some(usage);
    }
    if single_activation {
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
    if let Some(cached) = usage.cached_input_tokens {
        obj.insert(
            "input_tokens_details".to_owned(),
            json!({ "cached_tokens": cached }),
        );
    }
    if let Some(reasoning) = usage.reasoning_output_tokens {
        obj.insert(
            "output_tokens_details".to_owned(),
            json!({ "reasoning_tokens": reasoning }),
        );
    }
    Some(Value::Object(obj))
}

fn build_response_object(
    model: &str,
    status: &str,
    usage: Option<Value>,
    output: Vec<Value>,
) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("model".to_owned(), Value::String(model.to_owned()));
    obj.insert("status".to_owned(), Value::String(status.to_owned()));
    if let Some(usage) = usage {
        obj.insert("usage".to_owned(), usage);
    }
    obj.insert("output".to_owned(), Value::Array(output));
    Value::Object(obj)
}
