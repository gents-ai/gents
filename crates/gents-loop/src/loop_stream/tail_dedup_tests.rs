use super::*;
use std::sync::atomic::AtomicUsize;
use std::sync::Arc;

use gents_protocol::message::{DocumentSourceKind, Image, ToolCall, ToolFunction};

use crate::backend_provider::BackendProviderKind;
use crate::loop_stream::{build_request, run_loop_to_text};
use crate::openai_wire::OpenAiWireApi;
use crate::provider::completion::StreamEnd;
use crate::provider::streaming::{RawStreamingChoice, RawStreamingToolCall};
use crate::provider_input::ProviderInputCounter;
use crate::test_support::doubles::ReadEchoTool;
use crate::test_support::fixed_tool::FixedTool;
use crate::test_support::owned_loop::test_loop_config;
use crate::test_support::scripted_provider::ScriptedProvider;

fn assistant_call(id: &str, call_id: Option<&str>, name: &str, args: serde_json::Value) -> Message {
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
        Box::new(FixedTool::new("read{raw}", "ok").with_footprint(ToolFootprint::Read)),
        Box::new(FixedTool::new("edit", "ok").with_footprint(ToolFootprint::Barrier)),
        Box::new(FixedTool::new("bash", "ok").with_footprint(ToolFootprint::Barrier)),
    ];
    let to_messages = |items: &[TailDedupObservationWire]| -> Vec<Message> {
        let mut msgs = Vec::with_capacity(items.len() * 2);
        for obs in items {
            assert_eq!(
                is_read_footprint(&tools, &obs.tool, &obs.args, &ToolCallEnvelope::default()),
                obs.is_read,
                "read footprint premise mismatch on {}",
                obs.native_id
            );
            let parsed_args = serde_json::from_str::<serde_json::Value>(&obs.args)
                .unwrap_or_else(|_| serde_json::Value::String(obs.args.clone()));
            msgs.push(assistant_call(
                &obs.native_id,
                obs.call_id.as_deref(),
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
                id: obs.native_id.clone(),
                call_id: obs.call_id.clone(),
                content,
            };
            assert_eq!(
                crate::compaction::history::is_stub_shaped(&result),
                obs.is_stubbed,
                "stub premise mismatch on {}",
                obs.native_id
            );
            msgs.push(Message::User {
                content: vec![UserContent::ToolResult(result)],
            });
        }
        msgs
    };
    replay(|case: &TailDedupInput| {
        let profile = if case.responses {
            ProviderInputProfile::OpenAiResponsesNormalized
        } else {
            ProviderInputProfile::ClaudeMessages
        };
        let mut prefix_msgs = to_messages(&case.history);
        let mut combined_msgs = prefix_msgs.clone();
        combined_msgs.extend(to_messages(&case.append_suffix));
        dedup_projected_messages(
            profile,
            &tools,
            &ToolCallEnvelope::default(),
            &mut prefix_msgs,
        );
        dedup_projected_messages(
            profile,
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

fn strip_claude_cache_control(messages: &[serde_json::Value]) -> Vec<serde_json::Value> {
    messages
        .iter()
        .cloned()
        .map(|mut msg| {
            if let Some(blocks) = msg
                .get_mut("content")
                .and_then(serde_json::Value::as_array_mut)
            {
                for block in blocks {
                    if let Some(obj) = block.as_object_mut() {
                        obj.remove("cache_control");
                    }
                }
            }
            msg
        })
        .collect()
}

fn scripted_duplicate_read_turns(args: serde_json::Value) -> ScriptedProvider {
    ScriptedProvider::turns(vec![
        vec![
            RawStreamingChoice::ToolCall(
                RawStreamingToolCall::new("fc_1".into(), "read".into(), args.clone())
                    .with_call_id("call_1".into()),
            ),
            RawStreamingChoice::FinalResponse(StreamEnd::default()),
        ],
        vec![
            RawStreamingChoice::ToolCall(
                RawStreamingToolCall::new("fc_2".into(), "read".into(), args)
                    .with_call_id("call_2".into()),
            ),
            RawStreamingChoice::FinalResponse(StreamEnd::default()),
        ],
        vec![
            RawStreamingChoice::Message("done".into()),
            RawStreamingChoice::FinalResponse(StreamEnd::default()),
        ],
    ])
}

#[nuclei::test]
async fn captured_wire_multi_turn_dedup_preserves_byte_identical_prefix() {
    const BODY: &str = concat!(
        "fn demo_0() { let x = 0; }\n",
        "fn demo_1() { let x = 1; }\n",
        "fn demo_2() { let x = 2; }\n",
        "fn demo_3() { let x = 3; }\n",
        "fn demo_4() { let x = 4; }\n",
        "fn demo_5() { let x = 5; }\n",
        "fn demo_6() { let x = 6; }\n",
        "fn demo_7() { let x = 7; }\n",
        "fn demo_8() { let x = 8; }\n",
        "fn demo_9() { let x = 9; }\n",
    );
    assert!(BODY.len() >= MIN_DEDUP_BYTES);
    let wrapped_anchor = serde_json::json!({ "text": BODY }).to_string();
    let args = serde_json::json!({"path": "src/lib.rs"});

    for (provider, wire, is_claude) in [
        (
            BackendProviderKind::ClaudeCliSubscription,
            OpenAiWireApi::ChatCompletions,
            true,
        ),
        (
            BackendProviderKind::OpenAiCompatible,
            OpenAiWireApi::Responses,
            false,
        ),
    ] {
        let counter = Arc::new(ProviderInputCounter::new(provider, wire, "test-model"));
        let mut config = test_loop_config();
        config.provider_input_counter = counter.clone();
        let tools: Arc<Vec<Box<dyn ToolDyn>>> = Arc::new(vec![Box::new(
            FixedTool::new("read", BODY).with_footprint(ToolFootprint::Read),
        )]);
        let model = scripted_duplicate_read_turns(args.clone());

        let answer = run_loop_to_text(
            model.clone(),
            Message::user("start"),
            Vec::new(),
            tools,
            config,
        )
        .await
        .unwrap();
        assert_eq!(answer, "done");

        let requests = model.requests();
        assert_eq!(requests.len(), 3);
        let wire_turn1 = counter.project_body(&requests[1]).unwrap();
        let wire_turn2 = counter.project_body(&requests[2]).unwrap();
        assert_eq!(
            serde_json::to_vec(&wire_turn2["tools"]).unwrap(),
            serde_json::to_vec(&wire_turn1["tools"]).unwrap(),
        );

        if is_claude {
            let expected_receipt = receipt("read", "fc_1", BODY.len());
            assert_eq!(
                serde_json::to_vec(&wire_turn2["system"]).unwrap(),
                serde_json::to_vec(&wire_turn1["system"]).unwrap(),
            );
            let msgs1 = wire_turn1["messages"].as_array().unwrap();
            let msgs2 = wire_turn2["messages"].as_array().unwrap();
            assert!(msgs2.len() > msgs1.len());
            assert_eq!(msgs1[0]["role"], "user");
            assert_eq!(msgs1[0]["content"][0]["text"], "start");
            assert_eq!(
                serde_json::to_vec(&strip_claude_cache_control(&msgs2[..msgs1.len()])).unwrap(),
                serde_json::to_vec(&strip_claude_cache_control(msgs1)).unwrap(),
                "Claude Messages wire prefix must remain byte-for-byte identical"
            );
            assert_eq!(
                msgs1.last().unwrap()["content"][0]["content"],
                wrapped_anchor
            );
            let tail_result = &msgs2.last().unwrap()["content"][0];
            assert_eq!(tail_result["type"], "tool_result");
            assert_eq!(tail_result["tool_use_id"], "fc_2");
            assert_eq!(tail_result["content"], expected_receipt);
        } else {
            let expected_receipt = receipt("read", "call_1", BODY.len());
            let input1 = wire_turn1["input"].as_array().unwrap();
            let input2 = wire_turn2["input"].as_array().unwrap();
            assert!(input2.len() > input1.len());
            assert_eq!(input1[0]["role"], "system");
            assert_eq!(input1[1]["role"], "user");
            assert_eq!(input1[1]["content"][0]["text"], "start");
            assert_eq!(
                serde_json::to_vec(&input2[..input1.len()]).unwrap(),
                serde_json::to_vec(input1).unwrap(),
                "OpenAI Responses wire prefix must remain byte-for-byte identical"
            );
            assert_eq!(input1.last().unwrap()["output"], wrapped_anchor);
            let tail_result = input2.last().unwrap();
            assert_eq!(tail_result["type"], "function_call_output");
            assert_eq!(tail_result["call_id"], "call_2");
            assert_eq!(tail_result["output"], expected_receipt);
        }
    }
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
    config.provider_input_counter = Arc::new(ProviderInputCounter::new(
        BackendProviderKind::ClaudeCliSubscription,
        OpenAiWireApi::ChatCompletions,
        "test-model",
    ));

    let start = Message::user("start");
    let turn1 = vec![
        assistant_call("fc_1", Some("call_1"), "echo", args.clone()),
        user_result("fc_1", Some("call_1"), &body),
    ];
    let turn2 = vec![
        assistant_call("fc_2", Some("call_2"), "echo", args.clone()),
        user_result("fc_2", Some("call_2"), &body),
    ];

    let req_turn1 = build_request(
        turn1[1].clone(),
        &[],
        &[start.clone(), turn1[0].clone()],
        &tools,
        &config,
    )
    .await
    .unwrap();
    let mut prior_turn2 = vec![start.clone()];
    prior_turn2.extend(turn1.clone());
    prior_turn2.push(turn2[0].clone());
    let req_turn2 = build_request(turn2[1].clone(), &[], &prior_turn2, &tools, &config)
        .await
        .unwrap();
    let mut stored_history = vec![start.clone()];
    stored_history.extend(turn1.clone());
    stored_history.extend(turn2.clone());
    let req_followup = build_request(
        Message::user("follow-up"),
        &stored_history,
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

    let mut with_write = vec![start];
    with_write.extend(turn1.clone());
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
