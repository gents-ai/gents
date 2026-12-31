use gents_protocol::message::{
    AssistantContent, Message, ToolResult, ToolResultContent, UserContent,
};
use rapidhash::{HashMapExt, RapidHashMap};

use crate::claude_messages_body::ReplayWire;
use crate::provider_input::ProviderInputProfile;
use crate::tool::{ToolCallEnvelope, ToolDyn, ToolFootprint};

use super::tool_dispatch::value_to_json_string;
use super::turn_threading::{
    tool_result_text, TOOL_RESULT_IMAGE_NOT_REPLAYED, TOOL_RESULT_IMAGE_OMITTED,
};

const MIN_DEDUP_BYTES: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Observation {
    call_id: String,
    tool: String,
    args: String,
    body: String,
    is_read: bool,
    has_attachments: bool,
    is_stubbed: bool,
}

fn receipt(tool: &str, earlier_call_id: &str, original_bytes: usize) -> String {
    format!(
        "[unchanged from earlier {tool} call {earlier_call_id}; original_bytes={original_bytes}; reuse that output or re-run {tool} if needed]"
    )
}

fn eligible(obs: &Observation) -> bool {
    obs.is_read
        && !obs.has_attachments
        && !obs.is_stubbed
        && !obs.tool.contains('{')
        && obs.body.len() >= MIN_DEDUP_BYTES
}

fn dedup_observations(history: &[Observation]) -> Vec<String> {
    let mut epoch: usize = 0;
    let mut seen: RapidHashMap<(usize, &str, &str, &str), &str> = RapidHashMap::new();
    let mut out = Vec::with_capacity(history.len());

    for obs in history {
        if !obs.is_read {
            epoch += 1;
            out.push(obs.body.clone());
            continue;
        }
        if !eligible(obs) {
            out.push(obs.body.clone());
            continue;
        }
        let key = (
            epoch,
            obs.tool.as_str(),
            obs.args.as_str(),
            obs.body.as_str(),
        );
        if let Some(&earlier_call_id) = seen.get(&key) {
            let stub = receipt(&obs.tool, earlier_call_id, obs.body.len());
            if stub.len() < obs.body.len() {
                out.push(stub);
            } else {
                out.push(obs.body.clone());
            }
        } else {
            if crate::receipt_ids::valid_receipt_id(&obs.call_id) {
                seen.insert(key, obs.call_id.as_str());
            }
            out.push(obs.body.clone());
        }
    }
    out
}

fn is_read_footprint(
    tools: &[Box<dyn ToolDyn>],
    name: &str,
    args: &str,
    tool_context: &ToolCallEnvelope,
) -> bool {
    tools
        .iter()
        .find(|tool| tool.name() == name)
        .is_some_and(|tool| tool.footprint(args, tool_context) == ToolFootprint::Read)
}

fn wire_anchor_id(profile: ProviderInputProfile, result: &ToolResult) -> String {
    if profile.replay_wire() == Some(ReplayWire::Responses) {
        result
            .call_id
            .as_deref()
            .unwrap_or(result.id.as_str())
            .to_owned()
    } else {
        result.id.clone()
    }
}

fn has_attachments(result: &ToolResult) -> bool {
    result.content.iter().any(|item| match item {
        ToolResultContent::Image(_) => true,
        ToolResultContent::Text(text) => {
            text.text.contains(TOOL_RESULT_IMAGE_OMITTED)
                || text.text.contains(TOOL_RESULT_IMAGE_NOT_REPLAYED)
        }
    })
}

pub(super) fn dedup_projected_messages(
    profile: ProviderInputProfile,
    tools: &[Box<dyn ToolDyn>],
    tool_context: &ToolCallEnvelope,
    messages: &mut [Message],
) {
    let mut calls: RapidHashMap<String, (String, String)> = RapidHashMap::new();
    let mut observations = Vec::new();
    let mut slots: Vec<(usize, usize)> = Vec::new();

    for (msg_idx, message) in messages.iter().enumerate() {
        match message {
            Message::Assistant { content, .. } => {
                if content
                    .iter()
                    .any(|part| matches!(part, AssistantContent::ToolCall(_)))
                {
                    calls.clear();
                    for part in content {
                        if let AssistantContent::ToolCall(tc) = part {
                            let args = value_to_json_string(&tc.function.arguments);
                            let entry = (tc.function.name.clone(), args);
                            if let Some(call_id) = tc.call_id.as_deref().filter(|id| !id.is_empty())
                            {
                                calls
                                    .entry(call_id.to_owned())
                                    .or_insert_with(|| entry.clone());
                            }
                            calls.entry(tc.id.clone()).or_insert(entry);
                        }
                    }
                }
            }
            Message::User { content } => {
                for (part_idx, part) in content.iter().enumerate() {
                    if let UserContent::ToolResult(result) = part {
                        let lookup = result
                            .call_id
                            .as_deref()
                            .filter(|id| !id.is_empty())
                            .and_then(|id| calls.get(id))
                            .or_else(|| calls.get(&result.id));
                        let (tool, args, is_read) = match lookup {
                            Some((tool, args)) => (
                                tool.clone(),
                                args.clone(),
                                is_read_footprint(tools, tool, args, tool_context),
                            ),
                            None => (String::new(), String::new(), false),
                        };
                        observations.push(Observation {
                            call_id: wire_anchor_id(profile, result),
                            tool,
                            args,
                            body: tool_result_text(&result.content),
                            is_read,
                            has_attachments: has_attachments(result),
                            is_stubbed: crate::compaction::history::is_stub_shaped(result),
                        });
                        slots.push((msg_idx, part_idx));
                    }
                }
            }
            Message::System { .. } => {}
        }
    }

    if observations.len() < 2 {
        return;
    }

    let rewritten = dedup_observations(&observations);
    for ((msg_idx, part_idx), (obs, next_body)) in
        slots.into_iter().zip(observations.iter().zip(rewritten))
    {
        if next_body != obs.body {
            tracing::debug!(
                tool = %obs.tool,
                call_id = %obs.call_id,
                original_bytes = obs.body.len(),
                stub_bytes = next_body.len(),
                "forward tail dedup projected duplicate read-only tool result"
            );
            if let Message::User { content } = &mut messages[msg_idx] {
                if let Some(UserContent::ToolResult(result)) = content.get_mut(part_idx) {
                    result.content = vec![ToolResultContent::text(next_body)];
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "tail_dedup_tests.rs"]
mod tests;
