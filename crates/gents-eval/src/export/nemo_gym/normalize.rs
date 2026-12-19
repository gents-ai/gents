use gents_protocol::rendered_request::CaptureScopeKind;
use serde_json::{json, Value};

use crate::runner::embedded::{AssistantOutput, ProviderCall, StageTranscript};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WireDialect {
    OpenAiResponses,
    OpenAiChat,
    Anthropic,
}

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
    let prefix = format!("{}.", CaptureScopeKind::Inference.as_str());
    let filtered: Vec<&ProviderCall> = stage
        .calls
        .iter()
        .filter(|call| {
            call.capture_scope
                .as_deref()
                .is_none_or(|scope| scope.starts_with(&prefix))
        })
        .collect();
    if filtered.is_empty() {
        stage.calls.iter().collect()
    } else {
        filtered
    }
}

pub(super) fn first_call_model(stage: &StageTranscript) -> Option<String> {
    let calls = inference_calls(stage);
    for call in calls {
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

pub(super) fn extract_initial_activation(
    stage: &StageTranscript,
) -> (Vec<Value>, Vec<Value>, Vec<NormalizedItem>) {
    let calls = inference_calls(stage);
    let Some(last_call) = calls.last().copied() else {
        let output = items_from_outputs(&stage.outputs, None);
        return (Vec::new(), Vec::new(), output);
    };
    let first_call = calls.first().copied().unwrap_or(last_call);
    let tools = normalize_tools(&first_call.request);
    let first_items = normalize_request_items(&first_call.request, first_call.source.as_deref());
    let last_items = if std::ptr::eq(first_call, last_call) {
        first_items.clone()
    } else {
        normalize_request_items(&last_call.request, last_call.source.as_deref())
    };
    let initial_end = first_items
        .iter()
        .position(|item| !item.is_sent())
        .unwrap_or(first_items.len());
    let initial_input = first_items[..initial_end]
        .iter()
        .map(NormalizedItem::to_input_value)
        .collect();
    let last_prefix_end = last_items
        .iter()
        .position(|item| !item.is_sent())
        .unwrap_or(last_items.len());
    let mut output_items = last_items[last_prefix_end..].to_vec();
    append_final_output(stage, last_call, &mut output_items);
    let output_items = attach_missing_reasoning(output_items, &stage.outputs);
    (initial_input, tools, output_items)
}

pub(super) fn extract_continuation_activation(
    stage: &StageTranscript,
) -> (Vec<Value>, Vec<NormalizedItem>) {
    let calls = inference_calls(stage);
    let Some(last_call) = calls.last().copied() else {
        let output = items_from_outputs(&stage.outputs, None);
        return (Vec::new(), output);
    };
    let first_call = calls.first().copied().unwrap_or(last_call);
    let last_items = normalize_request_items(&last_call.request, last_call.source.as_deref());
    let (step_input_items, output_start) = if calls.len() > 1 {
        let first_items =
            normalize_request_items(&first_call.request, first_call.source.as_deref());
        let trailing_users = trailing_user_slice(&first_items);
        let start = if last_items.len() >= first_items.len() {
            first_items.len()
        } else {
            find_turn_split_by_outputs(&last_items, stage.outputs.len())
        };
        (trailing_users, start)
    } else {
        let split = find_turn_split_by_outputs(&last_items, stage.outputs.len());
        let step_users = trailing_user_slice(&last_items[..split]);
        (step_users, split)
    };
    let step_input = step_input_items
        .iter()
        .map(NormalizedItem::to_input_value)
        .collect();
    let mut output_items = last_items[output_start..].to_vec();
    append_final_output(stage, last_call, &mut output_items);
    let output_items = attach_missing_reasoning(output_items, &stage.outputs);
    (step_input, output_items)
}

pub(super) fn extract_subagent_conversation(stage: &StageTranscript) -> Vec<NormalizedItem> {
    let calls = inference_calls(stage);
    let Some(last_call) = calls.last().copied() else {
        return items_from_outputs(&stage.outputs, None);
    };
    let mut items = normalize_request_items(&last_call.request, last_call.source.as_deref());
    let leading_sent = items
        .iter()
        .position(|item| !item.is_sent())
        .unwrap_or(items.len());
    let head = items[..leading_sent].to_vec();
    let mut tail = items.split_off(leading_sent);
    append_final_output(stage, last_call, &mut tail);
    let tail = attach_missing_reasoning(tail, &stage.outputs);
    let mut full = head;
    full.extend(tail);
    full
}

fn trailing_user_slice(items: &[NormalizedItem]) -> Vec<NormalizedItem> {
    let Some(last_user) = items.iter().rposition(NormalizedItem::is_user) else {
        return Vec::new();
    };
    let mut start = last_user;
    while start > 0 && items[start - 1].is_user() {
        start -= 1;
    }
    items[start..=last_user].to_vec()
}

/// Locate the index in `last_items` where the current activation's assistant
/// turns start, given `output_turns` total assistant turns (the final turn
/// lives in `final_output` outside `last_items`).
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

fn append_final_output(
    stage: &StageTranscript,
    last_call: &ProviderCall,
    output_items: &mut Vec<NormalizedItem>,
) {
    let final_output = last_call.output.as_ref().or(stage.final_output.as_ref());
    let Some(final_output) = final_output else {
        return;
    };
    let source = last_call.source.as_deref();
    let normalized = normalize_wire_items(&final_output.wire, source);
    let has_reasoning = normalized.iter().any(NormalizedItem::is_reasoning);
    if !has_reasoning {
        if let Some(text) = final_output
            .reasoning
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            output_items.push(NormalizedItem::Reasoning {
                text: text.to_owned(),
            });
        }
    }
    output_items.extend(normalized);
}

fn items_from_outputs(outputs: &[AssistantOutput], source: Option<&str>) -> Vec<NormalizedItem> {
    let mut items = Vec::new();
    for output in outputs {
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
    }
    items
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

fn detect_dialect(body: &Value, source: Option<&str>) -> WireDialect {
    match source {
        Some("openai_responses") => return WireDialect::OpenAiResponses,
        Some("claude_cli_subscription") => return WireDialect::Anthropic,
        Some("openai_chat_completions") => return WireDialect::OpenAiChat,
        _ => {}
    }
    if body.get("input").is_some() {
        return WireDialect::OpenAiResponses;
    }
    if body.get("system").is_some() {
        return WireDialect::Anthropic;
    }
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        let has_anthropic_block = messages.iter().any(|msg| {
            msg.get("content")
                .and_then(Value::as_array)
                .is_some_and(|blocks| {
                    blocks.iter().any(|block| {
                        matches!(
                            block.get("type").and_then(Value::as_str),
                            Some("tool_use" | "tool_result" | "thinking")
                        )
                    })
                })
        });
        if has_anthropic_block {
            return WireDialect::Anthropic;
        }
    }
    WireDialect::OpenAiChat
}

fn normalize_request_items(body: &Value, source: Option<&str>) -> Vec<NormalizedItem> {
    match detect_dialect(body, source) {
        WireDialect::OpenAiResponses => normalize_responses_request(body),
        WireDialect::OpenAiChat => normalize_chat_request(body),
        WireDialect::Anthropic => normalize_anthropic_request(body),
    }
}

fn normalize_wire_items(wire: &[Value], source: Option<&str>) -> Vec<NormalizedItem> {
    let mut out = Vec::new();
    for item in wire {
        let item_type = item.get("type").and_then(Value::as_str);
        if matches!(
            item_type,
            Some("message" | "reasoning" | "function_call" | "function_call_output")
        ) || source == Some("openai_responses")
        {
            normalize_responses_item(item, &mut out);
        } else if source == Some("claude_cli_subscription") || has_anthropic_content_blocks(item) {
            normalize_anthropic_message(item, &mut out);
        } else {
            normalize_chat_message(item, &mut out);
        }
    }
    out
}

fn has_anthropic_content_blocks(item: &Value) -> bool {
    item.get("content")
        .and_then(Value::as_array)
        .is_some_and(|blocks| {
            blocks.iter().any(|block| {
                matches!(
                    block.get("type").and_then(Value::as_str),
                    Some("tool_use" | "tool_result" | "thinking")
                )
            })
        })
}

fn normalize_responses_request(body: &Value) -> Vec<NormalizedItem> {
    let mut out = Vec::new();
    if let Some(instructions) = body
        .get("instructions")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
    {
        out.push(NormalizedItem::Instruction {
            role: "system".to_owned(),
            content: Value::String(instructions.to_owned()),
        });
    }
    match body.get("input") {
        Some(Value::String(text)) if !text.is_empty() => {
            out.push(NormalizedItem::User {
                content: Value::String(text.clone()),
            });
        }
        Some(Value::Array(items)) => {
            for item in items {
                normalize_responses_item(item, &mut out);
            }
        }
        _ => {}
    }
    out
}

fn normalize_responses_item(item: &Value, out: &mut Vec<NormalizedItem>) {
    let Some(obj) = item.as_object() else {
        if let Some(text) = item.as_str() {
            out.push(NormalizedItem::User {
                content: Value::String(text.to_owned()),
            });
        }
        return;
    };
    match obj.get("type").and_then(Value::as_str) {
        Some("reasoning") => {
            let text = extract_reasoning_text(obj);
            if !text.is_empty() {
                out.push(NormalizedItem::Reasoning { text });
            }
        }
        Some("function_call") => {
            let call_id = obj
                .get("call_id")
                .or_else(|| obj.get("id"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let name = obj
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let arguments = stringify_arguments(obj.get("arguments"));
            let status = obj
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("completed")
                .to_owned();
            out.push(NormalizedItem::FunctionCall {
                call_id,
                name,
                arguments,
                status,
            });
        }
        Some("function_call_output") => {
            let call_id = obj
                .get("call_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let output = stringify_content(obj.get("output"));
            out.push(NormalizedItem::FunctionCallOutput { call_id, output });
        }
        _ => {
            let role = obj.get("role").and_then(Value::as_str).unwrap_or("user");
            let content = obj
                .get("content")
                .cloned()
                .unwrap_or(Value::String(String::new()));
            push_role_message(role, content, out);
        }
    }
}

fn normalize_chat_request(body: &Value) -> Vec<NormalizedItem> {
    let mut out = Vec::new();
    let Some(messages) = body.get("messages").and_then(Value::as_array) else {
        return out;
    };
    for msg in messages {
        normalize_chat_message(msg, &mut out);
    }
    out
}

fn normalize_chat_message(msg: &Value, out: &mut Vec<NormalizedItem>) {
    let Some(obj) = msg.as_object() else {
        return;
    };
    let role = obj.get("role").and_then(Value::as_str).unwrap_or("user");
    match role {
        "system" | "developer" => {
            let content = normalize_input_content(obj.get("content"));
            out.push(NormalizedItem::Instruction {
                role: role.to_owned(),
                content,
            });
        }
        "user" => {
            let content = normalize_input_content(obj.get("content"));
            out.push(NormalizedItem::User { content });
        }
        "assistant" => {
            if let Some(reasoning) = obj
                .get("reasoning_content")
                .or_else(|| obj.get("reasoning"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
            {
                out.push(NormalizedItem::Reasoning {
                    text: reasoning.to_owned(),
                });
            }
            let content = obj.get("content");
            if let Some(non_empty) = non_empty_content(content) {
                out.push(NormalizedItem::AssistantMessage { content: non_empty });
            }
            if let Some(tool_calls) = obj.get("tool_calls").and_then(Value::as_array) {
                for call in tool_calls {
                    push_chat_tool_call(call, out);
                }
            }
        }
        "tool" => {
            let call_id = obj
                .get("tool_call_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let output = stringify_content(obj.get("content"));
            out.push(NormalizedItem::FunctionCallOutput { call_id, output });
        }
        other => {
            let content = normalize_input_content(obj.get("content"));
            push_role_message(other, content, out);
        }
    }
}

fn push_chat_tool_call(call: &Value, out: &mut Vec<NormalizedItem>) {
    let Some(obj) = call.as_object() else {
        return;
    };
    let func = obj.get("function").and_then(Value::as_object);
    let call_id = obj
        .get("id")
        .or_else(|| obj.get("call_id"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let name = func
        .and_then(|f| f.get("name"))
        .or_else(|| obj.get("name"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let arguments = stringify_arguments(
        func.and_then(|f| f.get("arguments"))
            .or_else(|| obj.get("arguments")),
    );
    out.push(NormalizedItem::FunctionCall {
        call_id,
        name,
        arguments,
        status: "completed".to_owned(),
    });
}

fn normalize_anthropic_request(body: &Value) -> Vec<NormalizedItem> {
    let mut out = Vec::new();
    if let Some(system) = body.get("system") {
        let text = stringify_content(Some(system));
        if !text.is_empty() {
            out.push(NormalizedItem::Instruction {
                role: "system".to_owned(),
                content: Value::String(text),
            });
        }
    }
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        for msg in messages {
            normalize_anthropic_message(msg, &mut out);
        }
    }
    out
}

fn normalize_anthropic_message(msg: &Value, out: &mut Vec<NormalizedItem>) {
    let Some(obj) = msg.as_object() else {
        return;
    };
    let role = obj.get("role").and_then(Value::as_str).unwrap_or("user");
    let Some(content) = obj.get("content") else {
        return;
    };
    match content {
        Value::String(text) => push_role_message(role, Value::String(text.clone()), out),
        Value::Array(blocks) => normalize_anthropic_blocks(role, blocks, out),
        other => push_role_message(role, Value::String(stringify_content(Some(other))), out),
    }
}

fn normalize_anthropic_blocks(role: &str, blocks: &[Value], out: &mut Vec<NormalizedItem>) {
    let mut text_parts: Vec<String> = Vec::new();
    let flush_text = |text_parts: &mut Vec<String>, out: &mut Vec<NormalizedItem>| {
        if !text_parts.is_empty() {
            let joined = text_parts.join("\n");
            text_parts.clear();
            push_role_message(role, Value::String(joined), out);
        }
    };
    for block in blocks {
        let Some(obj) = block.as_object() else {
            continue;
        };
        match obj.get("type").and_then(Value::as_str) {
            Some("thinking") => {
                flush_text(&mut text_parts, out);
                if let Some(text) = obj
                    .get("thinking")
                    .or_else(|| obj.get("text"))
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                {
                    out.push(NormalizedItem::Reasoning {
                        text: text.to_owned(),
                    });
                }
            }
            Some("tool_use") => {
                flush_text(&mut text_parts, out);
                let call_id = obj
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let name = obj
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let arguments = stringify_arguments(obj.get("input"));
                out.push(NormalizedItem::FunctionCall {
                    call_id,
                    name,
                    arguments,
                    status: "completed".to_owned(),
                });
            }
            Some("tool_result") => {
                flush_text(&mut text_parts, out);
                let call_id = obj
                    .get("tool_use_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let output = stringify_content(obj.get("content"));
                out.push(NormalizedItem::FunctionCallOutput { call_id, output });
            }
            Some("text") => {
                if let Some(text) = obj
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                {
                    text_parts.push(text.to_owned());
                }
            }
            _ => {}
        }
    }
    flush_text(&mut text_parts, out);
}

fn push_role_message(role: &str, content: Value, out: &mut Vec<NormalizedItem>) {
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

fn extract_reasoning_text(obj: &serde_json::Map<String, Value>) -> String {
    let mut parts = Vec::new();
    if let Some(summary) = obj.get("summary").and_then(Value::as_array) {
        for block in summary {
            if let Some(text) = block.get("text").and_then(Value::as_str) {
                if !text.is_empty() {
                    parts.push(text.to_owned());
                }
            }
        }
    }
    if parts.is_empty() {
        if let Some(text) = obj.get("text").and_then(Value::as_str) {
            if !text.is_empty() {
                parts.push(text.to_owned());
            }
        } else if let Some(content) = obj.get("content") {
            let text = stringify_content(Some(content));
            if !text.is_empty() {
                parts.push(text);
            }
        }
    }
    parts.join("\n")
}

fn normalize_input_content(value: Option<&Value>) -> Value {
    match value {
        None | Some(Value::Null) => Value::String(String::new()),
        Some(Value::String(text)) => Value::String(text.clone()),
        Some(Value::Array(blocks)) => {
            let has_non_text = blocks.iter().any(|block| {
                block.get("image_url").is_some()
                    || matches!(
                        block.get("type").and_then(Value::as_str),
                        Some("image_url" | "input_image")
                    )
            });
            if has_non_text {
                Value::Array(blocks.clone())
            } else {
                Value::String(stringify_content(Some(&Value::Array(blocks.clone()))))
            }
        }
        Some(other) => Value::String(other.to_string()),
    }
}

fn non_empty_content(value: Option<&Value>) -> Option<Value> {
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

fn stringify_arguments(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

fn stringify_content(value: Option<&Value>) -> String {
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
