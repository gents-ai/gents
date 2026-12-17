use gents::eval::{OutcomeKind, ProviderReason, StageCompletion, TrialUsage};
use gents_documents::{EvalSplit, EvalTier};
use gents_observe::observe::adapter_projection::ProjectionRedactionMode;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use serde_json::{json, Value};

use super::*;
use crate::export::{ExportRecord, ExportStage, ExportVerdict};
use crate::report::{SlotClass, SlotScore, SlotVerdict};
use crate::runner::embedded::{
    AssistantOutput, ChildRequest, ContextReductions, ProviderCall, StageTranscript, TokenUsage,
    ToolCallCounts,
};

fn usage(input: u64, output: u64, cached: Option<u64>, reasoning: Option<u64>) -> TokenUsage {
    TokenUsage {
        input_tokens: Some(input),
        output_tokens: Some(output),
        reasoning_output_tokens: reasoning,
        cached_input_tokens: cached,
        cache_creation_input_tokens: Some(0),
    }
}

fn provider_call(
    call_id: &str,
    model: &str,
    source: &str,
    request: Value,
    output: Option<AssistantOutput>,
    call_usage: TokenUsage,
) -> ProviderCall {
    ProviderCall {
        capture_scope: Some("inference.1".to_owned()),
        turn_index: Some(0),
        attempt: Some(0),
        call_id: Some(call_id.to_owned()),
        call_seq: Some(0),
        call_state: Some("completed".to_owned()),
        model_name: Some(model.to_owned()),
        source: Some(source.to_owned()),
        created_at: Some("2026-01-01T00:00:00Z".to_owned()),
        reduction_keys: Vec::new(),
        history_stubbing: None,
        usage: Some(call_usage),
        sampling: Value::Null,
        request,
        output,
    }
}

fn assistant_output(sequence: i64, wire: Vec<Value>, reasoning: Option<&str>) -> AssistantOutput {
    AssistantOutput {
        sequence,
        capture_scope: Some("inference.1".to_owned()),
        turn_index: Some(sequence),
        attempt: Some(0),
        call_id: Some(format!("call-{sequence}")),
        call_seq: Some(sequence),
        wire,
        reasoning: reasoning.map(str::to_owned),
    }
}

fn stage_transcript(
    request_id: &str,
    session_id: &str,
    calls: Vec<ProviderCall>,
    outputs: Vec<AssistantOutput>,
    stage_usage: TokenUsage,
    child_requests: Vec<ChildRequest>,
) -> StageTranscript {
    let final_output = outputs.last().cloned();
    StageTranscript {
        request_id: request_id.to_owned(),
        session_id: Some(session_id.to_owned()),
        agent_did: Some("did:key:agent".to_owned()),
        lifecycle_state: Some("completed".to_owned()),
        inference_calls: calls.len(),
        model_turns: calls.len(),
        usage: stage_usage,
        tool_calls: ToolCallCounts::default(),
        context: ContextReductions::default(),
        child_requests,
        calls,
        outputs,
        final_output,
    }
}

fn export_verdict(
    stage_id: &str,
    check: &str,
    kind: OutcomeKind,
    score_bp: Option<u32>,
    raw: Value,
    feedback: Option<&str>,
) -> ExportVerdict {
    ExportVerdict {
        summary: SlotVerdict {
            verdict_id: format!("v-{stage_id}-{check}"),
            stage_id: stage_id.to_owned(),
            check: check.to_owned(),
            tier: EvalTier::Acceptance,
            kind,
            provider_reason: None,
            score_bp,
            weight: 1,
            reason_code: raw
                .get("reason_code")
                .and_then(Value::as_str)
                .map(str::to_owned),
            detail: raw.get("detail").and_then(Value::as_str).map(str::to_owned),
        },
        raw,
        feedback: feedback.map(str::to_owned),
    }
}

fn base_record(
    case_id: &str,
    trial_index: u32,
    class: SlotClass,
    score_bp: Option<u32>,
    stages: Vec<ExportStage>,
) -> ExportRecord {
    ExportRecord {
        run_id: "run-1".to_owned(),
        definition_id: "crew-suite".to_owned(),
        comparability_version: 3,
        split: EvalSplit::Validation,
        cell_id: "candidate".to_owned(),
        case_id: case_id.to_owned(),
        trial_index,
        trial_id: format!("trial-{case_id}-{trial_index}"),
        attempt: 1,
        class,
        score_bp,
        counted: match score_bp {
            Some(bp) => SlotScore::Scored(bp),
            None => SlotScore::NotEvidence,
        },
        usage: TrialUsage {
            input_tokens: Some(1000),
            output_tokens: Some(250),
        },
        transcript_usage: Some(usage(1000, 250, Some(300), Some(80))),
        redaction: ProjectionRedactionMode::Full,
        stages,
        transcript_error: None,
    }
}

#[test]
fn binary_reward_maps_slot_class_and_never_uses_continuous_score_bp() {
    let pass = base_record("c-pass", 0, SlotClass::Pass, Some(10_000), Vec::new());
    let pass_out = project_rollout(&pass, 0, Some("gpt-5"));
    assert_eq!(pass_out.reward, Some(1.0));
    assert_eq!(pass_out.error_kind, None);
    assert!(pass_out.evaluation_completed);

    // Partial score 7500bp on a Fail slot must still map to binary 0.0, never 0.75.
    let partial_fail = base_record("c-fail", 0, SlotClass::Fail, Some(7_500), Vec::new());
    let fail_out = project_rollout(&partial_fail, 1, Some("gpt-5"));
    assert_eq!(fail_out.reward, Some(0.0));
    assert_eq!(fail_out.error_kind, None);
    assert!(fail_out.evaluation_completed);
    assert_eq!(fail_out.test_results["score_bp"], json!(7_500));

    let infra_stage = ExportStage {
        completion: StageCompletion {
            stage_id: "s0".to_owned(),
            request_id: None,
            terminal_state: Some(RequestLifecycleState::Failed),
            failure_kind: Some(OutcomeKind::Provider),
            provider_reason: Some(ProviderReason::Unavailable),
        },
        verdicts: Vec::new(),
        transcript: None,
    };
    let not_evidence = base_record(
        "c-infra",
        2,
        SlotClass::NotEvidence,
        None,
        vec![infra_stage],
    );
    let ne_out = project_rollout(&not_evidence, 2, Some("gpt-5"));
    assert_eq!(ne_out.reward, None);
    assert_eq!(ne_out.error_kind.as_deref(), Some("provider:unavailable"));
    assert!(!ne_out.evaluation_completed);

    let unknown = base_record("c-unk", 0, SlotClass::Unknown, None, Vec::new());
    let unk_out = project_rollout(&unknown, 3, Some("gpt-5"));
    assert_eq!(unk_out.reward, None);
    assert_eq!(unk_out.error_kind.as_deref(), Some("unknown"));
    assert!(!unk_out.evaluation_completed);

    let abandoned = base_record("c-abn", 0, SlotClass::Abandoned, None, Vec::new());
    let abn_out = project_rollout(&abandoned, 4, Some("gpt-5"));
    assert_eq!(abn_out.reward, None);
    assert_eq!(abn_out.error_kind.as_deref(), Some("abandoned"));
    assert!(!abn_out.evaluation_completed);
}

#[test]
fn multistage_with_synthetic_prod_and_subagent_projects_activations_steps_and_trajectory() {
    let tools = json!([{
        "type": "function",
        "function": {
            "name": "delegate_clerk",
            "description": "Ask a clerk agent",
            "parameters": { "type": "object", "properties": { "task": { "type": "string" } } }
        }
    }]);

    let sub_call = provider_call(
        "sub-call-1",
        "gpt-5-mini",
        "openai_chat_completions",
        json!({
            "model": "gpt-5-mini",
            "messages": [
                {"role": "system", "content": "You are a clerk."},
                {"role": "user", "content": "Check workspace status."}
            ]
        }),
        Some(assistant_output(
            0,
            vec![json!({"role": "assistant", "content": "Workspace is clean."})],
            Some("Check files quickly"),
        )),
        usage(120, 30, Some(40), Some(10)),
    );
    let sub_transcript = stage_transcript(
        "req-clerk-1",
        "sess-clerk-1",
        vec![sub_call],
        vec![assistant_output(
            0,
            vec![json!({"role": "assistant", "content": "Workspace is clean."})],
            Some("Check files quickly"),
        )],
        usage(120, 30, Some(40), Some(10)),
        Vec::new(),
    );

    let prod_output = assistant_output(
        2,
        vec![json!({"role": "assistant", "content": "Completed remaining work."})],
        Some("Wrap up after prod"),
    );
    let prod_call = provider_call(
        "prod-call-1",
        "gpt-5",
        "openai_chat_completions",
        json!({
            "model": "gpt-5",
            "messages": [
                {"role": "system", "content": "You are the engineer."},
                {"role": "user", "content": "Build the crew."},
                {"role": "assistant", "tool_calls": [{"id": "tc-1", "type": "function", "function": {"name": "delegate_clerk", "arguments": "{\"task\":\"check\"}"}}]},
                {"role": "tool", "tool_call_id": "tc-1", "content": "Workspace is clean."},
                {"role": "assistant", "content": "Drafted crew."},
                {"role": "user", "content": "Continue until all requirements are done."}
            ]
        }),
        Some(prod_output.clone()),
        usage(300, 60, Some(100), Some(20)),
    );
    let prod_transcript = stage_transcript(
        "req-prod-1",
        "sess-main",
        vec![prod_call],
        vec![prod_output],
        usage(300, 60, Some(100), Some(20)),
        Vec::new(),
    );

    let s0_out0 = assistant_output(
        0,
        vec![
            json!({"role": "assistant", "tool_calls": [{"id": "tc-1", "type": "function", "function": {"name": "delegate_clerk", "arguments": "{\"task\":\"check\"}"}}]}),
        ],
        Some("Delegate check to clerk"),
    );
    let s0_out1 = assistant_output(
        1,
        vec![json!({"role": "assistant", "content": "Drafted crew."})],
        Some("Summarize clerk response"),
    );
    let s0_call0 = provider_call(
        "s0-call-0",
        "gpt-5",
        "openai_chat_completions",
        json!({
            "model": "gpt-5",
            "tools": tools,
            "messages": [
                {"role": "system", "content": "You are the engineer."},
                {"role": "user", "content": "Build the crew."}
            ]
        }),
        Some(s0_out0.clone()),
        usage(200, 40, Some(50), Some(15)),
    );
    let s0_call1 = provider_call(
        "s0-call-1",
        "gpt-5",
        "openai_chat_completions",
        json!({
            "model": "gpt-5",
            "tools": tools,
            "messages": [
                {"role": "system", "content": "You are the engineer."},
                {"role": "user", "content": "Build the crew."},
                {"role": "assistant", "tool_calls": [{"id": "tc-1", "type": "function", "function": {"name": "delegate_clerk", "arguments": "{\"task\":\"check\"}"}}]},
                {"role": "tool", "tool_call_id": "tc-1", "content": "Workspace is clean."}
            ]
        }),
        Some(s0_out1.clone()),
        usage(250, 50, Some(80), Some(15)),
    );
    let s0_transcript = stage_transcript(
        "req-s0",
        "sess-main",
        vec![s0_call0, s0_call1],
        vec![s0_out0, s0_out1],
        usage(450, 90, Some(130), Some(30)),
        vec![
            ChildRequest {
                request_id: "req-clerk-1".to_owned(),
                session_id: Some("sess-clerk-1".to_owned()),
                lifecycle_state: Some("completed".to_owned()),
                caused_by_tool_call_id: Some("tc-1".to_owned()),
                transcript: Some(Box::new(sub_transcript)),
                transcript_error: None,
            },
            ChildRequest {
                request_id: "req-prod-1".to_owned(),
                session_id: Some("sess-main".to_owned()),
                lifecycle_state: Some("completed".to_owned()),
                caused_by_tool_call_id: None,
                transcript: Some(Box::new(prod_transcript)),
                transcript_error: None,
            },
        ],
    );

    let s1_output = assistant_output(
        3,
        vec![json!({"role": "assistant", "content": "Verified everything."})],
        Some("Double check final state"),
    );
    let s1_call = provider_call(
        "s1-call-0",
        "gpt-5",
        "openai_chat_completions",
        json!({
            "model": "gpt-5",
            "messages": [
                {"role": "system", "content": "You are the engineer."},
                {"role": "user", "content": "Build the crew."},
                {"role": "assistant", "content": "Completed remaining work."},
                {"role": "user", "content": "Now confirm the deployment."}
            ]
        }),
        Some(s1_output.clone()),
        usage(350, 70, Some(150), Some(25)),
    );
    let s1_transcript = stage_transcript(
        "req-s1",
        "sess-main",
        vec![s1_call],
        vec![s1_output],
        usage(350, 70, Some(150), Some(25)),
        Vec::new(),
    );

    let secret_verdict_marker = "VERDICT_SECRET_UNMET_REQUIREMENT_42";
    let record = base_record(
        "case-crew-1",
        0,
        SlotClass::Fail,
        Some(6_000),
        vec![
            ExportStage {
                completion: StageCompletion {
                    stage_id: "build".to_owned(),
                    request_id: Some("req-s0".to_owned()),
                    terminal_state: Some(RequestLifecycleState::Completed),
                    failure_kind: None,
                    provider_reason: None,
                },
                verdicts: vec![export_verdict(
                    "build",
                    "crew_spec_match",
                    OutcomeKind::ModelAcceptance,
                    Some(6_000),
                    json!({
                        "reason_code": "unmet",
                        "detail": "3 of 5 requirements met",
                        "unmet": [secret_verdict_marker, "missing policy grant"],
                        "categories": {"least_privilege": {"satisfied": 1, "total": 2}},
                        "activity": {"tool_calls": 1, "prods": 1}
                    }),
                    Some("Grant least privilege to clerk"),
                )],
                transcript: Some(s0_transcript),
            },
            ExportStage {
                completion: StageCompletion {
                    stage_id: "confirm".to_owned(),
                    request_id: Some("req-s1".to_owned()),
                    terminal_state: Some(RequestLifecycleState::Completed),
                    failure_kind: None,
                    provider_reason: None,
                },
                verdicts: vec![export_verdict(
                    "confirm",
                    "final_message_matches",
                    OutcomeKind::Passed,
                    Some(10_000),
                    json!({"reason_code": "met"}),
                    None,
                )],
                transcript: Some(s1_transcript),
            },
        ],
    );

    let rollout = project_rollout(&record, 2, Some("fallback-profile"));

    assert_eq!(rollout._ng_task_id.task_id, "case-crew-1");
    assert_eq!(rollout._ng_task_index, 2);
    assert_eq!(rollout._ng_rollout_index, 0);
    assert_eq!(rollout.reward, Some(0.0));
    assert_eq!(rollout.agent_ref.name, "candidate");
    assert_eq!(rollout.responses_create_params["model"], json!("gpt-5"));
    assert_eq!(
        rollout.responses_create_params["input"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        rollout.responses_create_params["tools"][0]["name"],
        json!("delegate_clerk")
    );

    // 3 activations: stage 0, follow-up prod, stage 1.
    assert_eq!(rollout.ng_activations.len(), 3);
    assert_eq!(rollout.ng_activations[0].activation_id, "act-0");
    assert_eq!(rollout.ng_activations[1].activation_id, "act-1");
    assert_eq!(rollout.ng_activations[2].activation_id, "act-2");

    // Token usage details on activation 0.
    let act0_usage = &rollout.ng_activations[0].response["usage"];
    assert_eq!(act0_usage["input_tokens"], json!(450));
    assert_eq!(act0_usage["output_tokens"], json!(90));
    assert_eq!(
        act0_usage["input_tokens_details"]["cached_tokens"],
        json!(130)
    );
    assert_eq!(
        act0_usage["output_tokens_details"]["reasoning_tokens"],
        json!(30)
    );

    // Activation 0 output: reasoning -> function_call -> function_call_output -> reasoning -> message.
    let act0_out = rollout.ng_activations[0].response["output"]
        .as_array()
        .unwrap();
    let types: Vec<&str> = act0_out
        .iter()
        .map(|item| item["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        vec![
            "reasoning",
            "function_call",
            "function_call_output",
            "reasoning",
            "message"
        ]
    );
    assert_eq!(act0_out[1]["call_id"], json!("tc-1"));
    assert_eq!(act0_out[2]["call_id"], json!("tc-1"));

    // Steps are keyed by preceding activation_id: act-0 -> synthetic prod, act-1 -> stage 1 user prompt.
    assert_eq!(rollout.ng_steps.len(), 2);
    assert_eq!(rollout.ng_steps[0].activation_id, "act-0");
    assert!(rollout.ng_steps[0].continue_episode);
    assert!(rollout.ng_steps[0].synthetic);
    assert_eq!(
        rollout.ng_steps[0].responses_create_params["input"][0]["content"],
        json!("Continue until all requirements are done.")
    );
    assert_eq!(rollout.ng_steps[1].activation_id, "act-1");
    assert!(rollout.ng_steps[1].continue_episode);
    assert!(!rollout.ng_steps[1].synthetic);
    assert_eq!(
        rollout.ng_steps[1].responses_create_params["input"][0]["content"],
        json!("Now confirm the deployment.")
    );

    // Root response is a copy of the final activation's response.
    assert_eq!(rollout.response, rollout.ng_activations[2].response);

    // Sub-agent trajectory.
    let trajectory = rollout.ng_trajectory.as_ref().expect("subagent trajectory");
    assert_eq!(trajectory.invocations.len(), 1);
    let inv = &trajectory.invocations[0];
    assert_eq!(inv.invocation_id, "req-clerk-1");
    assert_eq!(inv.parent_invocation_id, "main");
    assert_eq!(inv.spawned_by_tool_call_id.as_deref(), Some("tc-1"));
    assert_eq!(inv.conversation.len(), 4);
    assert_eq!(inv.model_calls.len(), 1);
    let ref_name = inv.model_calls[0].model_ref.name.to_lowercase();
    for banned in ["judge", "grader", "scorer", "evaluator", "genrm"] {
        assert!(!ref_name.contains(banned), "model_ref contained {banned}");
    }

    // Verifier isolation: verdict text present in test_output & test_results, absent from trace.
    assert!(rollout.evaluation_completed);
    assert!(rollout.test_output.contains(secret_verdict_marker));
    assert!(rollout.test_output.contains("missing policy grant"));
    assert!(rollout
        .test_output
        .contains("Grant least privilege to clerk"));
    assert_eq!(
        rollout.test_results["stages"][0]["verdicts"][0]["raw"]["categories"]["least_privilege"]
            ["total"],
        json!(2)
    );
    assert_eq!(
        rollout.test_results["stages"][0]["verdicts"][0]["feedback"],
        json!("Grant least privilege to clerk")
    );
    for trace_section in [
        &rollout.responses_create_params,
        &rollout.response,
        &serde_json::to_value(&rollout.ng_activations).unwrap(),
        &serde_json::to_value(&rollout.ng_steps).unwrap(),
        &serde_json::to_value(&rollout.ng_trajectory).unwrap(),
    ] {
        assert!(
            !trace_section.to_string().contains(secret_verdict_marker),
            "verdict text leaked into trace section"
        );
    }
}

#[test]
fn anthropic_wire_format_normalizes_thinking_tool_use_and_tool_result() {
    let call = provider_call(
        "anth-1",
        "claude-sonnet-4-6",
        "claude_cli_subscription",
        json!({
            "model": "claude-sonnet-4-6",
            "system": [{"type": "text", "text": "Be concise."}],
            "tools": [{
                "name": "read_file",
                "description": "Read a file",
                "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}}
            }],
            "messages": [
                {"role": "user", "content": "Read notes.txt"},
                {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "Inspect notes first"},
                    {"type": "tool_use", "id": "toolu_1", "name": "read_file", "input": {"path": "notes.txt"}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_1", "content": "hello world"}
                ]}
            ]
        }),
        Some(assistant_output(
            1,
            vec![
                json!({"role": "assistant", "content": [{"type": "text", "text": "It says hello world."}]}),
            ],
            None,
        )),
        usage(500, 100, Some(200), Some(50)),
    );
    let transcript = stage_transcript(
        "req-anth",
        "sess-anth",
        vec![call],
        vec![assistant_output(
            1,
            vec![
                json!({"role": "assistant", "content": [{"type": "text", "text": "It says hello world."}]}),
            ],
            None,
        )],
        usage(500, 100, Some(200), Some(50)),
        Vec::new(),
    );
    let record = base_record(
        "case-anth",
        0,
        SlotClass::Pass,
        Some(10_000),
        vec![ExportStage {
            completion: StageCompletion {
                stage_id: "s0".to_owned(),
                request_id: Some("req-anth".to_owned()),
                terminal_state: Some(RequestLifecycleState::Completed),
                failure_kind: None,
                provider_reason: None,
            },
            verdicts: Vec::new(),
            transcript: Some(transcript),
        }],
    );

    let rollout = project_rollout(&record, 0, None);
    assert_eq!(
        rollout.responses_create_params["tools"][0]["parameters"]["type"],
        json!("object")
    );
    let out = rollout.ng_activations[0].response["output"]
        .as_array()
        .unwrap();
    let types: Vec<&str> = out.iter().map(|i| i["type"].as_str().unwrap()).collect();
    assert_eq!(
        types,
        vec![
            "reasoning",
            "function_call",
            "function_call_output",
            "message"
        ]
    );
    assert_eq!(out[1]["call_id"], json!("toolu_1"));
    assert_eq!(out[2]["call_id"], json!("toolu_1"));
    assert_eq!(out[2]["output"], json!("hello world"));
}

#[test]
fn write_nemo_gym_export_handles_single_and_multi_cell_layouts() {
    let dir = tempfile::tempdir().unwrap();
    let pass = base_record("case-1", 0, SlotClass::Pass, Some(10_000), Vec::new());
    let r1 = project_rollout(&pass, 0, Some("gpt-5"));
    let meta1 = build_metadata(
        "crew-suite",
        3,
        EvalSplit::Validation,
        "baseline",
        std::slice::from_ref(&r1),
        Some("profile-a"),
    );
    assert_eq!(meta1.model, "gpt-5");
    assert_eq!(meta1.dataset, "crew-suite@v3:validation:baseline");

    let single_dir = dir.path().join("single");
    let cell = NemoGymCellExport {
        cell_id: "baseline".to_owned(),
        metadata: meta1.clone(),
        rollouts: vec![r1.clone()],
    };
    let written = write_nemo_gym_export(&single_dir, true, std::slice::from_ref(&cell)).unwrap();
    assert_eq!(written, vec![single_dir.clone()]);
    assert!(single_dir.join("eval_metadata.json").is_file());
    assert!(single_dir.join("rollouts.jsonl").is_file());

    let multi_dir = dir.path().join("multi");
    let cell2 = NemoGymCellExport {
        cell_id: "candidate".to_owned(),
        metadata: build_metadata(
            "crew-suite",
            3,
            EvalSplit::Validation,
            "candidate",
            &[],
            Some("profile-b"),
        ),
        rollouts: vec![r1],
    };
    let written = write_nemo_gym_export(&multi_dir, false, &[cell, cell2]).unwrap();
    assert_eq!(written.len(), 2);
    assert!(multi_dir.join("baseline/eval_metadata.json").is_file());
    assert!(multi_dir.join("baseline/rollouts.jsonl").is_file());
    assert!(multi_dir.join("candidate/eval_metadata.json").is_file());
    assert!(multi_dir.join("candidate/rollouts.jsonl").is_file());

    let bad = NemoGymCellExport {
        cell_id: "../escape".to_owned(),
        metadata: meta1,
        rollouts: Vec::new(),
    };
    let err = write_nemo_gym_export(&multi_dir, false, &[bad]).unwrap_err();
    assert!(matches!(err, NemoGymExportError::UnsafeCellId { .. }));
}

#[test]
fn openai_responses_wire_and_final_call_mode_split_multiturn_stage_cleanly() {
    let s0_call = provider_call(
        "resp-s0-final",
        "gpt-5.4",
        "openai_responses",
        json!({
            "model": "gpt-5.4",
            "instructions": "Follow the spec.",
            "tools": [{
                "type": "function",
                "name": "list_files",
                "description": "List files",
                "parameters": {"type": "object", "properties": {}}
            }],
            "input": [
                {"type": "message", "role": "user", "content": "Inspect the repo."},
                {"id": "rs_1", "type": "reasoning", "summary": [{"type": "summary_text", "text": "List files first"}]},
                {"id": "fc_1", "type": "function_call", "call_id": "call_ls", "name": "list_files", "arguments": "{}", "status": "completed"},
                {"id": "fco_1", "type": "function_call_output", "call_id": "call_ls", "output": "README.md\nsrc/"}
            ]
        }),
        Some(assistant_output(
            1,
            vec![json!({
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "Found README.md and src/."}]
            })],
            Some("Summarize directory listing"),
        )),
        usage(800, 120, Some(500), Some(45)),
    );
    let s0_transcript = stage_transcript(
        "req-resp-s0",
        "sess-resp",
        vec![s0_call],
        vec![
            assistant_output(0, Vec::new(), Some("List files first")),
            assistant_output(
                1,
                vec![json!({
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": "Found README.md and src/."}]
                })],
                Some("Summarize directory listing"),
            ),
        ],
        usage(800, 120, Some(500), Some(45)),
        Vec::new(),
    );

    let s1_call = provider_call(
        "resp-s1-final",
        "gpt-5.4",
        "openai_responses",
        json!({
            "model": "gpt-5.4",
            "instructions": "Follow the spec.",
            "input": [
                {"type": "message", "role": "user", "content": "Inspect the repo."},
                {"type": "function_call", "call_id": "call_ls", "name": "list_files", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "call_ls", "output": "README.md\nsrc/"},
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Found README.md and src/."}]},
                {"type": "message", "role": "user", "content": "Confirm src exists."},
                {"type": "function_call", "call_id": "call_stat", "name": "list_files", "arguments": "{\"path\":\"src\"}"},
                {"type": "function_call_output", "call_id": "call_stat", "output": "main.rs"}
            ]
        }),
        Some(assistant_output(
            3,
            vec![json!({
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "Confirmed src/main.rs exists."}]
            })],
            None,
        )),
        usage(950, 80, Some(700), Some(20)),
    );
    let s1_transcript = stage_transcript(
        "req-resp-s1",
        "sess-resp",
        vec![s1_call],
        vec![
            assistant_output(2, Vec::new(), Some("Check inside src")),
            assistant_output(
                3,
                vec![json!({
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": "Confirmed src/main.rs exists."}]
                })],
                None,
            ),
        ],
        usage(950, 80, Some(700), Some(20)),
        Vec::new(),
    );

    let record = base_record(
        "case-resp",
        1,
        SlotClass::Pass,
        Some(10_000),
        vec![
            ExportStage {
                completion: StageCompletion {
                    stage_id: "inspect".to_owned(),
                    request_id: Some("req-resp-s0".to_owned()),
                    terminal_state: Some(RequestLifecycleState::Completed),
                    failure_kind: None,
                    provider_reason: None,
                },
                verdicts: vec![export_verdict(
                    "inspect",
                    "tool_calls_expected",
                    OutcomeKind::Passed,
                    Some(10_000),
                    json!({"reason_code": "met"}),
                    None,
                )],
                transcript: Some(s0_transcript),
            },
            ExportStage {
                completion: StageCompletion {
                    stage_id: "confirm".to_owned(),
                    request_id: Some("req-resp-s1".to_owned()),
                    terminal_state: Some(RequestLifecycleState::Completed),
                    failure_kind: None,
                    provider_reason: None,
                },
                verdicts: vec![export_verdict(
                    "confirm",
                    "final_message_matches",
                    OutcomeKind::Passed,
                    Some(10_000),
                    json!({"reason_code": "met"}),
                    None,
                )],
                transcript: Some(s1_transcript),
            },
        ],
    );

    let rollout = project_rollout(&record, 0, None);
    assert_eq!(rollout.ng_activations.len(), 2);
    assert_eq!(rollout.ng_steps.len(), 1);
    assert_eq!(rollout.ng_steps[0].activation_id, "act-0");
    assert!(!rollout.ng_steps[0].synthetic);
    assert_eq!(
        rollout.ng_steps[0].responses_create_params["input"][0]["content"],
        json!("Confirm src exists.")
    );
    let act1_types: Vec<&str> = rollout.ng_activations[1].response["output"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        act1_types,
        vec![
            "reasoning",
            "function_call",
            "function_call_output",
            "message"
        ]
    );
    // All output item IDs across activations are unique.
    let mut ids = rapidhash::RapidHashSet::default();
    for act in &rollout.ng_activations {
        for item in act.response["output"].as_array().unwrap() {
            let id = item["id"].as_str().unwrap();
            assert!(ids.insert(id.to_owned()), "duplicate item id {id}");
        }
    }
}

#[test]
fn full_mixed_fixture_writes_valid_nemo_gym_directory() {
    let tempdir = tempfile::tempdir().unwrap();
    let dir = tempdir.path().join("export");

    // 1. Multi-stage OpenAI Chat + synthetic prod + delegated sub-agent (Fail with partial 6000bp).
    let tools = json!([{
        "type": "function",
        "function": {
            "name": "delegate_clerk",
            "description": "Ask a clerk agent",
            "parameters": { "type": "object", "properties": { "task": { "type": "string" } } }
        }
    }]);
    let sub_out = assistant_output(
        0,
        vec![json!({"role": "assistant", "content": "Workspace is clean."})],
        Some("Check files quickly"),
    );
    let sub_call = provider_call(
        "sub-call-1",
        "gpt-5-mini",
        "openai_chat_completions",
        json!({
            "model": "gpt-5-mini",
            "messages": [
                {"role": "system", "content": "You are a clerk."},
                {"role": "user", "content": "Check workspace status."}
            ]
        }),
        Some(sub_out.clone()),
        usage(120, 30, Some(40), Some(10)),
    );
    let sub_transcript = stage_transcript(
        "req-clerk-1",
        "sess-clerk-1",
        vec![sub_call],
        vec![sub_out],
        usage(120, 30, Some(40), Some(10)),
        Vec::new(),
    );
    let prod_out = assistant_output(
        2,
        vec![json!({"role": "assistant", "content": "Completed remaining work."})],
        Some("Wrap up after prod"),
    );
    let prod_call = provider_call(
        "prod-call-1",
        "gpt-5",
        "openai_chat_completions",
        json!({
            "model": "gpt-5",
            "messages": [
                {"role": "system", "content": "You are the engineer."},
                {"role": "user", "content": "Build the crew."},
                {"role": "assistant", "tool_calls": [{"id": "tc-1", "type": "function", "function": {"name": "delegate_clerk", "arguments": "{\"task\":\"check\"}"}}]},
                {"role": "tool", "tool_call_id": "tc-1", "content": "Workspace is clean."},
                {"role": "assistant", "content": "Drafted crew."},
                {"role": "user", "content": "Continue until all requirements are done."}
            ]
        }),
        Some(prod_out.clone()),
        usage(300, 60, Some(100), Some(20)),
    );
    let prod_transcript = stage_transcript(
        "req-prod-1",
        "sess-main",
        vec![prod_call],
        vec![prod_out],
        usage(300, 60, Some(100), Some(20)),
        Vec::new(),
    );
    let s0_out0 = assistant_output(
        0,
        vec![
            json!({"role": "assistant", "tool_calls": [{"id": "tc-1", "type": "function", "function": {"name": "delegate_clerk", "arguments": "{\"task\":\"check\"}"}}]}),
        ],
        Some("Delegate check to clerk"),
    );
    let s0_out1 = assistant_output(
        1,
        vec![json!({"role": "assistant", "content": "Drafted crew."})],
        Some("Summarize clerk response"),
    );
    let s0_call0 = provider_call(
        "s0-call-0",
        "gpt-5",
        "openai_chat_completions",
        json!({
            "model": "gpt-5",
            "tools": tools,
            "messages": [
                {"role": "system", "content": "You are the engineer."},
                {"role": "user", "content": "Build the crew."}
            ]
        }),
        Some(s0_out0.clone()),
        usage(200, 40, Some(50), Some(15)),
    );
    let s0_call1 = provider_call(
        "s0-call-1",
        "gpt-5",
        "openai_chat_completions",
        json!({
            "model": "gpt-5",
            "tools": tools,
            "messages": [
                {"role": "system", "content": "You are the engineer."},
                {"role": "user", "content": "Build the crew."},
                {"role": "assistant", "tool_calls": [{"id": "tc-1", "type": "function", "function": {"name": "delegate_clerk", "arguments": "{\"task\":\"check\"}"}}]},
                {"role": "tool", "tool_call_id": "tc-1", "content": "Workspace is clean."}
            ]
        }),
        Some(s0_out1.clone()),
        usage(250, 50, Some(80), Some(15)),
    );
    let s0_transcript = stage_transcript(
        "req-s0",
        "sess-main",
        vec![s0_call0, s0_call1],
        vec![s0_out0, s0_out1],
        usage(450, 90, Some(130), Some(30)),
        vec![
            ChildRequest {
                request_id: "req-clerk-1".to_owned(),
                session_id: Some("sess-clerk-1".to_owned()),
                lifecycle_state: Some("completed".to_owned()),
                caused_by_tool_call_id: Some("tc-1".to_owned()),
                transcript: Some(Box::new(sub_transcript)),
                transcript_error: None,
            },
            ChildRequest {
                request_id: "req-prod-1".to_owned(),
                session_id: Some("sess-main".to_owned()),
                lifecycle_state: Some("completed".to_owned()),
                caused_by_tool_call_id: None,
                transcript: Some(Box::new(prod_transcript)),
                transcript_error: None,
            },
        ],
    );
    let s1_out = assistant_output(
        3,
        vec![json!({"role": "assistant", "content": "Verified everything."})],
        Some("Double check final state"),
    );
    let s1_call = provider_call(
        "s1-call-0",
        "gpt-5",
        "openai_chat_completions",
        json!({
            "model": "gpt-5",
            "messages": [
                {"role": "system", "content": "You are the engineer."},
                {"role": "user", "content": "Build the crew."},
                {"role": "assistant", "content": "Completed remaining work."},
                {"role": "user", "content": "Now confirm the deployment."}
            ]
        }),
        Some(s1_out.clone()),
        usage(350, 70, Some(150), Some(25)),
    );
    let s1_transcript = stage_transcript(
        "req-s1",
        "sess-main",
        vec![s1_call],
        vec![s1_out],
        usage(350, 70, Some(150), Some(25)),
        Vec::new(),
    );
    let fail_rec = base_record(
        "case-crew-fail",
        0,
        SlotClass::Fail,
        Some(6_000),
        vec![
            ExportStage {
                completion: StageCompletion {
                    stage_id: "build".to_owned(),
                    request_id: Some("req-s0".to_owned()),
                    terminal_state: Some(RequestLifecycleState::Completed),
                    failure_kind: None,
                    provider_reason: None,
                },
                verdicts: vec![export_verdict(
                    "build",
                    "crew_spec_match",
                    OutcomeKind::ModelAcceptance,
                    Some(6_000),
                    json!({
                        "reason_code": "unmet",
                        "detail": "3 of 5 requirements met",
                        "unmet": ["missing policy grant", "missing schedule trigger"],
                        "categories": {"least_privilege": {"satisfied": 1, "total": 2}},
                        "activity": {"tool_calls": 1, "prods": 1}
                    }),
                    Some("Grant least privilege to clerk"),
                )],
                transcript: Some(s0_transcript),
            },
            ExportStage {
                completion: StageCompletion {
                    stage_id: "confirm".to_owned(),
                    request_id: Some("req-s1".to_owned()),
                    terminal_state: Some(RequestLifecycleState::Completed),
                    failure_kind: None,
                    provider_reason: None,
                },
                verdicts: vec![export_verdict(
                    "confirm",
                    "final_message_matches",
                    OutcomeKind::Passed,
                    Some(10_000),
                    json!({"reason_code": "met"}),
                    None,
                )],
                transcript: Some(s1_transcript),
            },
        ],
    );

    // 2. Passing OpenAI Responses trial.
    let pass_call = provider_call(
        "pass-call-0",
        "gpt-5",
        "openai_responses",
        json!({
            "model": "gpt-5",
            "instructions": "Be helpful.",
            "tools": [{"type": "function", "name": "read", "description": "Read file", "parameters": {"type": "object", "properties": {}}}],
            "input": [
                {"type": "message", "role": "user", "content": "Read hello.txt"},
                {"type": "function_call", "call_id": "call_r1", "name": "read", "arguments": "{\"path\":\"hello.txt\"}"},
                {"type": "function_call_output", "call_id": "call_r1", "output": "hi"}
            ]
        }),
        Some(assistant_output(
            1,
            vec![
                json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "The file says hi."}]}),
            ],
            Some("Report file contents"),
        )),
        usage(400, 50, Some(200), Some(15)),
    );
    let pass_transcript = stage_transcript(
        "req-pass",
        "sess-pass",
        vec![pass_call],
        vec![
            assistant_output(0, Vec::new(), Some("Read hello.txt first")),
            assistant_output(
                1,
                vec![
                    json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "The file says hi."}]}),
                ],
                Some("Report file contents"),
            ),
        ],
        usage(400, 50, Some(200), Some(15)),
        Vec::new(),
    );
    let pass_rec = base_record(
        "case-pass",
        0,
        SlotClass::Pass,
        Some(10_000),
        vec![ExportStage {
            completion: StageCompletion {
                stage_id: "s0".to_owned(),
                request_id: Some("req-pass".to_owned()),
                terminal_state: Some(RequestLifecycleState::Completed),
                failure_kind: None,
                provider_reason: None,
            },
            verdicts: vec![export_verdict(
                "s0",
                "final_message_matches",
                OutcomeKind::Passed,
                Some(10_000),
                json!({"reason_code": "met"}),
                None,
            )],
            transcript: Some(pass_transcript),
        }],
    );

    // 3. NotEvidence infra failure trial.
    let infra_rec = base_record(
        "case-infra",
        0,
        SlotClass::NotEvidence,
        None,
        vec![ExportStage {
            completion: StageCompletion {
                stage_id: "s0".to_owned(),
                request_id: None,
                terminal_state: Some(RequestLifecycleState::Failed),
                failure_kind: Some(OutcomeKind::Provider),
                provider_reason: Some(ProviderReason::Unavailable),
            },
            verdicts: Vec::new(),
            transcript: None,
        }],
    );

    let rollouts = vec![
        project_rollout(&fail_rec, 0, Some("gpt-5")),
        project_rollout(&pass_rec, 1, Some("gpt-5")),
        project_rollout(&infra_rec, 2, Some("gpt-5")),
    ];
    let metadata = build_metadata(
        "crew-suite",
        3,
        EvalSplit::Validation,
        "candidate",
        &rollouts,
        Some("profile-gpt5"),
    );
    write_nemo_gym_dir(&dir, &metadata, &rollouts).unwrap();
    assert!(dir.join("eval_metadata.json").is_file());
    assert!(dir.join("rollouts.jsonl").is_file());
}
