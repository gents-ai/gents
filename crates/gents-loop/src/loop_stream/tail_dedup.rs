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
    obs.is_read && !obs.has_attachments && !obs.is_stubbed && obs.body.len() >= MIN_DEDUP_BYTES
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
            .filter(|id| !id.is_empty())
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
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    use gents_protocol::message::{DocumentSourceKind, Image, ToolCall, ToolFunction};

    use crate::loop_stream::build_request;
    use crate::test_support::doubles::ReadEchoTool;
    use crate::test_support::fixed_tool::FixedTool;
    use crate::test_support::owned_loop::test_loop_config;

    fn assistant_call(
        id: &str,
        call_id: Option<&str>,
        name: &str,
        args: serde_json::Value,
    ) -> Message {
        Message::Assistant {
            request_id: None,
            id: None,
            content: vec![AssistantContent::ToolCall(ToolCall {
                id: id.to_owned(),
                call_id: call_id.map(str::to_owned),
                function: ToolFunction {
                    name: name.to_owned(),
                    arguments: args,
                },
                signature: None,
                additional_params: None,
                raw_arguments: None,
            })],
        }
    }

    fn user_result(id: &str, call_id: Option<&str>, body: &str) -> Message {
        Message::User {
            content: vec![UserContent::ToolResult(ToolResult {
                id: id.to_owned(),
                call_id: call_id.map(str::to_owned),
                content: vec![ToolResultContent::text(body)],
            })],
        }
    }

    fn result_texts(messages: &[Message]) -> Vec<String> {
        messages
            .iter()
            .filter_map(|msg| match msg {
                Message::User { content } => Some(content),
                _ => None,
            })
            .flatten()
            .filter_map(|part| match part {
                UserContent::ToolResult(result) => Some(tool_result_text(&result.content)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn production_tail_dedup_follows_the_lean_model() {
        use gents_lean_vocab::families::contracts_prompt_assembly_tail_dedup::{
            replay, TailDedupInput, TailDedupObservationWire, TailDedupOutput,
        };
        let tools: Vec<Box<dyn ToolDyn>> = vec![
            Box::new(FixedTool::new("read", "ok").with_footprint(ToolFootprint::Read)),
            Box::new(FixedTool::new("edit", "ok").with_footprint(ToolFootprint::Barrier)),
            Box::new(FixedTool::new("bash", "ok").with_footprint(ToolFootprint::Barrier)),
        ];
        let to_messages = |items: &[TailDedupObservationWire]| -> Vec<Message> {
            let mut msgs = Vec::with_capacity(items.len() * 2);
            for obs in items {
                let parsed_args = serde_json::from_str::<serde_json::Value>(&obs.args)
                    .unwrap_or_else(|_| serde_json::Value::String(obs.args.clone()));
                msgs.push(assistant_call(
                    &obs.call_id,
                    Some(&obs.call_id),
                    &obs.tool,
                    parsed_args,
                ));
                let mut content = vec![ToolResultContent::text(&obs.body)];
                if obs.has_attachments {
                    content.push(ToolResultContent::Image(Image {
                        data: DocumentSourceKind::Base64("AAAA".to_owned()),
                        media_type: None,
                        detail: None,
                        additional_params: None,
                    }));
                }
                let result = ToolResult {
                    id: obs.call_id.clone(),
                    call_id: Some(obs.call_id.clone()),
                    content,
                };
                assert_eq!(
                    crate::compaction::history::is_stub_shaped(&result),
                    obs.is_stubbed,
                    "stub premise mismatch on {}",
                    obs.call_id
                );
                msgs.push(Message::User {
                    content: vec![UserContent::ToolResult(result)],
                });
            }
            msgs
        };
        replay(|case: &TailDedupInput| {
            let mut prefix_msgs = to_messages(&case.history);
            let mut combined_msgs = prefix_msgs.clone();
            combined_msgs.extend(to_messages(&case.append_suffix));
            dedup_projected_messages(
                ProviderInputProfile::OpenAiResponsesNormalized,
                &tools,
                &ToolCallEnvelope::default(),
                &mut prefix_msgs,
            );
            dedup_projected_messages(
                ProviderInputProfile::OpenAiResponsesNormalized,
                &tools,
                &ToolCallEnvelope::default(),
                &mut combined_msgs,
            );
            let prefix_rendered = result_texts(&prefix_msgs);
            let combined_rendered = result_texts(&combined_msgs);
            let prefix_preserved =
                combined_rendered.get(..prefix_rendered.len()) == Some(prefix_rendered.as_slice());
            TailDedupOutput {
                prefix_rendered,
                combined_rendered,
                prefix_preserved,
            }
        });
    }

    #[nuclei::test]
    async fn projected_dedup_preserves_prefix_across_turns_resumes_and_compaction() {
        let tools: Vec<Box<dyn ToolDyn>> = vec![
            Box::new(ReadEchoTool(Arc::new(AtomicUsize::new(0)))),
            Box::new(FixedTool::new("edit", "ok")),
        ];
        let body = "line of source code\n".repeat(20);
        assert!(body.len() >= MIN_DEDUP_BYTES);
        let args = serde_json::json!({"path": "src/lib.rs"});
        let mut config = test_loop_config();
        config.provider_input_counter = Arc::new(crate::provider_input::ProviderInputCounter::new(
            crate::backend_provider::BackendProviderKind::ClaudeCliSubscription,
            crate::openai_wire::OpenAiWireApi::ChatCompletions,
            "test-model",
        ));

        let turn1 = vec![
            assistant_call("fc_1", Some("call_1"), "echo", args.clone()),
            user_result("fc_1", Some("call_1"), &body),
        ];
        let turn2 = vec![
            assistant_call("fc_2", Some("call_2"), "echo", args.clone()),
            user_result("fc_2", Some("call_2"), &body),
        ];

        let req_turn1 = build_request(Message::user("start"), &[], &turn1, &tools, &config)
            .await
            .unwrap();
        let mut both_turns = turn1.clone();
        both_turns.extend(turn2.clone());
        let req_turn2 = build_request(Message::user("start"), &[], &both_turns, &tools, &config)
            .await
            .unwrap();
        let req_followup = build_request(
            Message::user("follow-up"),
            &both_turns,
            &[],
            &tools,
            &config,
        )
        .await
        .unwrap();

        let turn1_results = result_texts(&req_turn1.chat_history);
        let turn2_results = result_texts(&req_turn2.chat_history);
        let followup_results = result_texts(&req_followup.chat_history);

        assert_eq!(turn1_results, vec![body.clone()]);
        assert_eq!(turn2_results[0], turn1_results[0]);
        assert_eq!(turn2_results[1], receipt("echo", "fc_1", body.len()));
        assert_eq!(
            followup_results, turn2_results,
            "follow-up request from canonical storage must project the exact same prefix"
        );

        let req_after_compaction = build_request(
            Message::user("after compaction"),
            &turn2,
            &[],
            &tools,
            &config,
        )
        .await
        .unwrap();
        assert_eq!(
            result_texts(&req_after_compaction.chat_history),
            vec![body.clone()],
            "dropping Turn 1 via compaction must re-expand Turn 2 in full"
        );

        let mut with_write = turn1.clone();
        with_write.push(assistant_call(
            "fc_w",
            Some("call_w"),
            "edit",
            serde_json::json!({"path": "src/lib.rs"}),
        ));
        with_write.push(user_result("fc_w", Some("call_w"), "ok"));
        with_write.extend(turn2.clone());
        let req_after_write = build_request(
            Message::user("after write"),
            &with_write,
            &[],
            &tools,
            &config,
        )
        .await
        .unwrap();
        assert_eq!(
            result_texts(&req_after_write.chat_history),
            vec![body.clone(), "ok".to_owned(), body.clone()],
            "write barrier must reset dedup epoch"
        );

        let mut responses_msgs = both_turns.clone();
        dedup_projected_messages(
            ProviderInputProfile::OpenAiResponsesNormalized,
            &tools,
            &ToolCallEnvelope::default(),
            &mut responses_msgs,
        );
        assert_eq!(
            result_texts(&responses_msgs),
            vec![body.clone(), receipt("echo", "call_1", body.len())],
            "Responses profiles must anchor on call_id rather than item id"
        );

        let omitted_body = format!("{body}\n{TOOL_RESULT_IMAGE_OMITTED}");
        let mut omitted_msgs = vec![
            assistant_call("fc_1", Some("call_1"), "echo", args.clone()),
            user_result("fc_1", Some("call_1"), &omitted_body),
            assistant_call("fc_2", Some("call_2"), "echo", args),
            user_result("fc_2", Some("call_2"), &omitted_body),
        ];
        dedup_projected_messages(
            ProviderInputProfile::OpenAiResponsesNormalized,
            &tools,
            &ToolCallEnvelope::default(),
            &mut omitted_msgs,
        );
        assert_eq!(
            result_texts(&omitted_msgs),
            vec![omitted_body.clone(), omitted_body],
            "results with omitted image markers must never dedup"
        );
    }
}
