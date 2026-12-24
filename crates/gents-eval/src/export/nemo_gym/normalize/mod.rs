mod anthropic;
mod chat;
mod responses;

use gents_protocol::rendered_request::{CaptureScope, CaptureScopeKind, RenderedRequestSource};
use rapidhash::{RapidHashMap, RapidHashSet};
use serde_json::{json, Value};

use self::anthropic::{
    has_anthropic_content_blocks, normalize_anthropic_message, normalize_anthropic_request,
};
use self::chat::{normalize_chat_message, normalize_chat_request};
use self::responses::{
    collect_responses_tool_ids, normalize_responses_item, normalize_responses_request,
};
use crate::runner::embedded::{AssistantOutput, ProviderCall, StageTranscript};

#[derive(Clone, Debug, PartialEq)]
pub(super) enum NormalizedItem {
    Instruction {
        role: String,
        content: Value,
    },
    User {
        content: Value,
    },
    Reasoning {
        text: String,
    },
    AssistantMessage {
        content: Value,
    },
    FunctionCall {
        call_id: String,
        name: String,
        arguments: String,
        status: String,
    },
    FunctionCallOutput {
        call_id: String,
        output: String,
    },
}

impl NormalizedItem {
    pub(super) fn is_sent(&self) -> bool {
        matches!(self, Self::Instruction { .. } | Self::User { .. })
    }

    pub(super) fn is_user(&self) -> bool {
        matches!(self, Self::User { .. })
    }

    pub(super) fn is_assistant_side(&self) -> bool {
        matches!(
            self,
            Self::Reasoning { .. } | Self::AssistantMessage { .. } | Self::FunctionCall { .. }
        )
    }

    pub(super) fn is_reasoning(&self) -> bool {
        matches!(self, Self::Reasoning { .. })
    }

    pub(super) fn to_input_value(&self) -> Value {
        match self {
            Self::Instruction { role, content } => json!({
                "type": "message",
                "role": role,
                "content": content,
            }),
            Self::User { content } => json!({
                "type": "message",
                "role": "user",
                "content": content,
            }),
            other => other.to_output_value(None),
        }
    }

    pub(super) fn to_output_value(&self, id: Option<String>) -> Value {
        let mut obj = match self {
            Self::Instruction { role, content } => json!({
                "type": "message",
                "role": role,
                "content": content,
            }),
            Self::User { content } => json!({
                "type": "message",
                "role": "user",
                "content": content,
            }),
            Self::Reasoning { text } => json!({
                "type": "reasoning",
                "summary": [{
                    "type": "summary_text",
                    "text": text,
                }],
            }),
            Self::AssistantMessage { content } => json!({
                "type": "message",
                "role": "assistant",
                "status": "completed",
                "content": assistant_output_content(content),
            }),
            Self::FunctionCall {
                call_id,
                name,
                arguments,
                status,
            } => json!({
                "type": "function_call",
                "call_id": call_id,
                "name": name,
                "arguments": arguments,
                "status": status,
            }),
            Self::FunctionCallOutput { call_id, output } => json!({
                "type": "function_call_output",
                "call_id": call_id,
                "output": output,
            }),
        };
        if let (Some(id), Some(map)) = (id, obj.as_object_mut()) {
            map.insert("id".to_owned(), Value::String(id));
        }
        obj
    }
}

pub(super) fn inference_calls(stage: &StageTranscript) -> Vec<&ProviderCall> {
    stage
        .calls
        .iter()
        .filter(|call| is_inference_scope(call.capture_scope.as_deref()))
        .collect()
}

fn is_inference_scope(scope: Option<&str>) -> bool {
    scope
        .and_then(|label| label.parse::<CaptureScope>().ok())
        .is_some_and(|parsed| parsed.kind == CaptureScopeKind::Inference)
}

pub(super) fn first_call_model(stage: &StageTranscript) -> Option<String> {
    for call in inference_calls(stage) {
        if let Some(model) = call
            .model_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            return Some(model.to_owned());
        }
        if let Some(model) = call
            .request
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            return Some(model.to_owned());
        }
    }
    None
}

pub(super) fn wire_tool_call_provider_ids(stage: &StageTranscript) -> RapidHashMap<String, String> {
    let mut map: RapidHashMap<String, String> = stage
        .tool_call_provider_ids
        .iter()
        .map(|(native_id, provider_id)| (native_id.clone(), provider_id.clone()))
        .collect();
    for call in inference_calls(stage) {
        if let Some(items) = call.request.get("input").and_then(Value::as_array) {
            for item in items {
                collect_responses_tool_ids(item, &mut map);
            }
        }
        if let Some(output) = call.output.as_ref() {
            for item in &output.wire {
                collect_responses_tool_ids(item, &mut map);
            }
        }
    }
    for output in &stage.outputs {
        for item in &output.wire {
            collect_responses_tool_ids(item, &mut map);
        }
    }
    map
}

pub(super) fn extract_initial_activation(
    stage: &StageTranscript,
) -> (Vec<Value>, Vec<Value>, Vec<NormalizedItem>) {
    let calls = inference_calls(stage);
    let Some(&first_call) = calls.first() else {
        let output = items_from_outputs(&stage.outputs, None);
        return (Vec::new(), Vec::new(), output);
    };
    let tools = normalize_tools(&first_call.request);
    let call_items = normalize_calls(&calls);

    if calls.len() > 1 {
        let initial_input = call_items[0]
            .iter()
            .map(NormalizedItem::to_input_value)
            .collect();
        let output_items = reconstruct_multi_call_outputs(&calls, &call_items, stage);
        return (initial_input, tools, output_items);
    }

    let items = &call_items[0];
    let split = single_call_initial_split(items, stage.outputs.len());
    let initial_input = items[..split]
        .iter()
        .map(NormalizedItem::to_input_value)
        .collect();
    let mut output_items = items[split..].to_vec();
    append_matched_final_output(stage, first_call, 1, items, &mut output_items);
    let output_items = attach_missing_reasoning(output_items, &stage.outputs);
    (initial_input, tools, output_items)
}

pub(super) fn extract_continuation_activation(
    stage: &StageTranscript,
) -> (Vec<Value>, Vec<NormalizedItem>) {
    let calls = inference_calls(stage);
    let Some(&first_call) = calls.first() else {
        let output = items_from_outputs(&stage.outputs, None);
        return (Vec::new(), output);
    };
    let call_items = normalize_calls(&calls);

    if calls.len() > 1 {
        let step_input = trailing_user_slice(&call_items[0])
            .iter()
            .map(NormalizedItem::to_input_value)
            .collect();
        let output_items = reconstruct_multi_call_outputs(&calls, &call_items, stage);
        return (step_input, output_items);
    }

    let items = &call_items[0];
    let split = single_call_continuation_split(items, stage.outputs.len());
    let step_input = trailing_user_slice(&items[..split])
        .iter()
        .map(NormalizedItem::to_input_value)
        .collect();
    let mut output_items = items[split..].to_vec();
    append_matched_final_output(stage, first_call, 1, items, &mut output_items);
    let output_items = attach_missing_reasoning(output_items, &stage.outputs);
    (step_input, output_items)
}

pub(super) fn extract_subagent_conversation(stage: &StageTranscript) -> Vec<NormalizedItem> {
    let calls = inference_calls(stage);
    let Some(&first_call) = calls.first() else {
        return items_from_outputs(&stage.outputs, None);
    };
    let call_items = normalize_calls(&calls);

    if calls.len() > 1 {
        let mut full = call_items[0].clone();
        full.extend(reconstruct_multi_call_outputs(&calls, &call_items, stage));
        return full;
    }

    let items = &call_items[0];
    let split = single_call_initial_split(items, stage.outputs.len());
    let mut head = items[..split].to_vec();
    let mut tail = items[split..].to_vec();
    append_matched_final_output(stage, first_call, 1, items, &mut tail);
    let tail = attach_missing_reasoning(tail, &stage.outputs);
    head.extend(tail);
    head
}

fn normalize_calls(calls: &[&ProviderCall]) -> Vec<Vec<NormalizedItem>> {
    calls
        .iter()
        .map(|call| normalize_request_items(&call.request, call.source.as_deref()))
        .collect()
}

fn reconstruct_multi_call_outputs(
    calls: &[&ProviderCall],
    call_items: &[Vec<NormalizedItem>],
    stage: &StageTranscript,
) -> Vec<NormalizedItem> {
    let mut output_items = Vec::new();
    let last_idx = calls.len().saturating_sub(1);

    for idx in 0..calls.len() {
        let call = calls[idx];
        let matched_output = if idx == last_idx {
            resolve_call_output(call, stage, calls.len(), &call_items[idx])
        } else {
            call.output.as_ref()
        };
        let mut emitted_call_ids: Vec<String> = Vec::new();
        if let Some(output) = matched_output {
            let normalized = normalize_assistant_output(output, call.source.as_deref());
            for item in &normalized {
                if let NormalizedItem::FunctionCall { call_id, .. } = item {
                    if !call_id.is_empty() {
                        emitted_call_ids.push(call_id.clone());
                    }
                }
            }
            output_items.extend(normalized);
        }

        if idx + 1 >= calls.len() {
            continue;
        }
        let prev_items = &call_items[idx];
        let next_items = &call_items[idx + 1];
        if next_items.starts_with(prev_items) {
            let mut suffix = &next_items[prev_items.len()..];
            if matched_output.is_some() {
                let assistant_prefix = suffix
                    .iter()
                    .position(|item| !item.is_assistant_side())
                    .unwrap_or(suffix.len());
                suffix = &suffix[assistant_prefix..];
            }
            output_items.extend_from_slice(suffix);
        } else {
            append_non_prefix_turn_results(next_items, &emitted_call_ids, &mut output_items);
        }
    }
    output_items
}

fn append_non_prefix_turn_results(
    next_items: &[NormalizedItem],
    emitted_call_ids: &[String],
    out: &mut Vec<NormalizedItem>,
) {
    let wanted: RapidHashSet<&str> = emitted_call_ids.iter().map(String::as_str).collect();
    let mut matched_by_id: RapidHashMap<&str, &NormalizedItem> = RapidHashMap::default();
    let mut last_matched_pos = None;
    for (pos, item) in next_items.iter().enumerate() {
        if let NormalizedItem::FunctionCallOutput { call_id, .. } = item {
            if wanted.contains(call_id.as_str()) {
                matched_by_id.insert(call_id.as_str(), item);
                last_matched_pos = Some(pos);
            }
        }
    }
    for call_id in emitted_call_ids {
        if let Some(item) = matched_by_id.remove(call_id.as_str()) {
            out.push(item.clone());
        }
    }
    let tail_start = last_matched_pos.map_or(0, |pos| pos + 1);
    if tail_start < next_items.len() {
        let trailing = trailing_user_slice(&next_items[tail_start..]);
        out.extend(trailing);
    }
}

fn single_call_initial_split(items: &[NormalizedItem], output_turns: usize) -> usize {
    if items.is_empty() || items.last().is_some_and(NormalizedItem::is_sent) {
        return items.len();
    }
    if output_turns > 1 {
        return find_turn_split_by_outputs(items, output_turns);
    }
    items.iter().rposition(NormalizedItem::is_user).map_or_else(
        || {
            items
                .iter()
                .position(|item| !item.is_sent())
                .unwrap_or(items.len())
        },
        |pos| pos + 1,
    )
}

fn single_call_continuation_split(items: &[NormalizedItem], output_turns: usize) -> usize {
    if items.is_empty() || items.last().is_some_and(NormalizedItem::is_sent) || output_turns <= 1 {
        return items.len();
    }
    find_turn_split_by_outputs(items, output_turns)
}

fn trailing_user_slice(items: &[NormalizedItem]) -> Vec<NormalizedItem> {
    let mut start = items.len();
    while start > 0 && items[start - 1].is_user() {
        start -= 1;
    }
    items[start..].to_vec()
}

fn find_turn_split_by_outputs(last_items: &[NormalizedItem], output_turns: usize) -> usize {
    let prior_turns_in_request = output_turns.saturating_sub(1);
    if prior_turns_in_request == 0 {
        return last_items.len();
    }
    let mut remaining = prior_turns_in_request;
    let mut idx = last_items.len();
    while idx > 0 && remaining > 0 {
        while idx > 0 && !last_items[idx - 1].is_assistant_side() {
            idx -= 1;
        }
        if idx == 0 {
            break;
        }
        while idx > 0 && last_items[idx - 1].is_assistant_side() {
            idx -= 1;
        }
        remaining -= 1;
    }
    idx
}

fn is_failed_call_state(state: Option<&str>) -> bool {
    matches!(
        state,
        Some("failed" | "error" | "cancelled" | "rejected" | "aborted")
    )
}

fn resolve_call_output<'a>(
    call: &'a ProviderCall,
    stage: &'a StageTranscript,
    calls_len: usize,
    request_items: &[NormalizedItem],
) -> Option<&'a AssistantOutput> {
    if let Some(output) = call.output.as_ref() {
        return Some(output);
    }
    if is_failed_call_state(call.call_state.as_deref()) {
        return None;
    }
    let candidate = stage.final_output.as_ref()?;
    if let (Some(call_id), Some(out_call_id)) =
        (call.call_id.as_deref(), candidate.call_id.as_deref())
    {
        return (call_id == out_call_id).then_some(candidate);
    }
    if let (Some(c_scope), Some(c_turn), Some(o_scope), Some(o_turn)) = (
        call.capture_scope.as_deref(),
        call.turn_index,
        candidate.capture_scope.as_deref(),
        candidate.turn_index,
    ) {
        let attempt_matches = match (call.attempt, candidate.attempt) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        };
        return (c_scope == o_scope && c_turn == o_turn && attempt_matches).then_some(candidate);
    }
    let has_assistant_in_request = request_items.iter().any(NormalizedItem::is_assistant_side);
    (calls_len == 1 && !has_assistant_in_request && stage.outputs.len() <= 1).then_some(candidate)
}

fn append_matched_final_output(
    stage: &StageTranscript,
    last_call: &ProviderCall,
    calls_len: usize,
    request_items: &[NormalizedItem],
    output_items: &mut Vec<NormalizedItem>,
) {
    if let Some(output) = resolve_call_output(last_call, stage, calls_len, request_items) {
        output_items.extend(normalize_assistant_output(
            output,
            last_call.source.as_deref(),
        ));
    }
}

fn normalize_assistant_output(
    output: &AssistantOutput,
    source: Option<&str>,
) -> Vec<NormalizedItem> {
    let mut items = Vec::new();
    let normalized = normalize_wire_items(&output.wire, source);
    let has_reasoning = normalized.iter().any(NormalizedItem::is_reasoning);
    if !has_reasoning {
        if let Some(text) = output
            .reasoning
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            items.push(NormalizedItem::Reasoning {
                text: text.to_owned(),
            });
        }
    }
    items.extend(normalized);
    items
}

fn items_from_outputs(outputs: &[AssistantOutput], source: Option<&str>) -> Vec<NormalizedItem> {
    outputs
        .iter()
        .flat_map(|output| normalize_assistant_output(output, source))
        .collect()
}

fn attach_missing_reasoning(
    items: Vec<NormalizedItem>,
    outputs: &[AssistantOutput],
) -> Vec<NormalizedItem> {
    if outputs.is_empty() {
        return items;
    }
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut idx = 0;
    while idx < items.len() {
        if items[idx].is_assistant_side() {
            let start = idx;
            while idx < items.len() && items[idx].is_assistant_side() {
                idx += 1;
            }
            runs.push((start, idx));
        } else {
            idx += 1;
        }
    }
    let run_count = runs.len();
    let offset = outputs.len().saturating_sub(run_count);
    let mut result = Vec::with_capacity(items.len() + run_count);
    let mut cursor = 0;
    for (run_idx, (start, end)) in runs.into_iter().enumerate() {
        result.extend(items[cursor..start].iter().cloned());
        let run = &items[start..end];
        let has_reasoning = run.iter().any(NormalizedItem::is_reasoning);
        if !has_reasoning {
            if let Some(text) = outputs
                .get(offset + run_idx)
                .and_then(|output| output.reasoning.as_deref())
                .map(str::trim)
                .filter(|text| !text.is_empty())
            {
                result.push(NormalizedItem::Reasoning {
                    text: text.to_owned(),
                });
            }
        }
        result.extend(run.iter().cloned());
        cursor = end;
    }
    result.extend(items[cursor..].iter().cloned());
    result
}

pub(super) fn normalize_tools(body: &Value) -> Vec<Value> {
    let Some(tools) = body.get("tools").and_then(Value::as_array) else {
        return Vec::new();
    };
    tools.iter().map(normalize_tool_definition).collect()
}

fn normalize_tool_definition(tool: &Value) -> Value {
    let Some(obj) = tool.as_object() else {
        return tool.clone();
    };
    if let Some(func) = obj.get("function").and_then(Value::as_object) {
        let mut out = serde_json::Map::new();
        out.insert("type".to_owned(), Value::String("function".to_owned()));
        if let Some(name) = func.get("name") {
            out.insert("name".to_owned(), name.clone());
        }
        if let Some(desc) = func.get("description") {
            out.insert("description".to_owned(), desc.clone());
        }
        if let Some(params) = func.get("parameters") {
            out.insert("parameters".to_owned(), params.clone());
        }
        if let Some(strict) = func.get("strict") {
            out.insert("strict".to_owned(), strict.clone());
        }
        return Value::Object(out);
    }
    if obj.contains_key("input_schema") && obj.get("name").is_some() {
        let mut out = serde_json::Map::new();
        out.insert("type".to_owned(), Value::String("function".to_owned()));
        if let Some(name) = obj.get("name") {
            out.insert("name".to_owned(), name.clone());
        }
        if let Some(desc) = obj.get("description") {
            out.insert("description".to_owned(), desc.clone());
        }
        if let Some(schema) = obj.get("input_schema") {
            out.insert("parameters".to_owned(), schema.clone());
        }
        return Value::Object(out);
    }
    tool.clone()
}

fn parse_source(source: Option<&str>) -> Option<RenderedRequestSource> {
    let raw = source?;
    serde_json::from_value(Value::String(raw.to_owned())).ok()
}

fn detect_dialect(body: &Value, source: Option<&str>) -> RenderedRequestSource {
    if let Some(parsed) = parse_source(source) {
        return parsed;
    }
    if body.get("input").is_some() {
        return RenderedRequestSource::OpenAiResponses;
    }
    if body.get("system").is_some() {
        return RenderedRequestSource::ClaudeCliSubscription;
    }
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        if messages.iter().any(has_anthropic_content_blocks) {
            return RenderedRequestSource::ClaudeCliSubscription;
        }
    }
    RenderedRequestSource::OpenAiChatCompletions
}

fn normalize_request_items(body: &Value, source: Option<&str>) -> Vec<NormalizedItem> {
    match detect_dialect(body, source) {
        RenderedRequestSource::OpenAiResponses => normalize_responses_request(body),
        RenderedRequestSource::OpenAiChatCompletions => normalize_chat_request(body),
        RenderedRequestSource::ClaudeCliSubscription => normalize_anthropic_request(body),
        RenderedRequestSource::GoogleInteractions => Vec::new(),
    }
}

fn normalize_wire_items(wire: &[Value], source: Option<&str>) -> Vec<NormalizedItem> {
    let parsed_source = parse_source(source);
    let mut out = Vec::new();
    for item in wire {
        let item_type = item.get("type").and_then(Value::as_str);
        if matches!(
            item_type,
            Some("message" | "reasoning" | "function_call" | "function_call_output")
        ) || parsed_source == Some(RenderedRequestSource::OpenAiResponses)
        {
            normalize_responses_item(item, &mut out);
        } else if parsed_source == Some(RenderedRequestSource::ClaudeCliSubscription)
            || has_anthropic_content_blocks(item)
        {
            normalize_anthropic_message(item, &mut out);
        } else {
            normalize_chat_message(item, &mut out);
        }
    }
    out
}

pub(super) fn push_role_message(role: &str, content: Value, out: &mut Vec<NormalizedItem>) {
    match role {
        "system" | "developer" => out.push(NormalizedItem::Instruction {
            role: role.to_owned(),
            content,
        }),
        "assistant" => {
            if let Some(non_empty) = non_empty_content(Some(&content)) {
                out.push(NormalizedItem::AssistantMessage { content: non_empty });
            }
        }
        _ => out.push(NormalizedItem::User { content }),
    }
}

pub(super) fn non_empty_content(value: Option<&Value>) -> Option<Value> {
    match value {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) if text.is_empty() => None,
        Some(Value::String(text)) => Some(Value::String(text.clone())),
        Some(Value::Array(blocks)) if blocks.is_empty() => None,
        Some(Value::Array(blocks)) => {
            let has_content = blocks.iter().any(|block| {
                block
                    .get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|text| !text.is_empty())
                    || block
                        .get("refusal")
                        .and_then(Value::as_str)
                        .is_some_and(|text| !text.is_empty())
                    || block.get("image_url").is_some()
            });
            has_content.then(|| Value::Array(blocks.clone()))
        }
        Some(other) => Some(Value::String(other.to_string())),
    }
}

fn assistant_output_content(content: &Value) -> Value {
    match content {
        Value::String(text) => json!([{
            "type": "output_text",
            "text": text,
        }]),
        Value::Array(blocks) => {
            let normalized: Vec<Value> = blocks
                .iter()
                .map(|block| {
                    if let Some(text) = block.get("text").and_then(Value::as_str) {
                        json!({
                            "type": "output_text",
                            "text": text,
                        })
                    } else {
                        block.clone()
                    }
                })
                .collect();
            Value::Array(normalized)
        }
        other => json!([{
            "type": "output_text",
            "text": other.to_string(),
        }]),
    }
}

pub(super) fn stringify_arguments(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

pub(super) fn stringify_content(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|block| match block {
                Value::String(text) => Some(text.clone()),
                Value::Object(map) => map
                    .get("text")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| Some(Value::Object(map.clone()).to_string())),
                other => Some(other.to_string()),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Some(other) => other.to_string(),
    }
}
