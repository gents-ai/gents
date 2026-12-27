use std::collections::BTreeMap;

use gents::eval::{OutcomeKind, ProviderReason, StageCompletion, TrialUsage, VerdictRecord};
use gents_documents::{EvalSplit, EvalTier};
use gents_loop::backend_provider::BackendProviderKind;
use gents_loop::openai_wire::OpenAiWireApi;
use gents_loop::provider_input::ProviderInputCounter;
use gents_observe::observe::adapter_projection::{redact_conversation, ProjectionRedactionMode};
use gents_protocol::message::{
    AssistantContent, Message, Text, ToolCall, ToolFunction, ToolResult, ToolResultContent,
    UserContent,
};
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
        tool_call_provider_ids: BTreeMap::new(),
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
            database_ms: None,
        },
        transcript_usage: Some(usage(1000, 250, Some(300), Some(80))),
        redaction: ProjectionRedactionMode::Full,
        stages,
        transcript_error: None,
    }
}

fn multistage_crew_record(secret_verdict_marker: &str) -> ExportRecord {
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
                same_session: Some(false),
                transcript: Some(Box::new(sub_transcript)),
                transcript_error: None,
            },
            ChildRequest {
                request_id: "req-prod-1".to_owned(),
                session_id: Some("sess-main".to_owned()),
                lifecycle_state: Some("completed".to_owned()),
                caused_by_tool_call_id: None,
                same_session: Some(true),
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

    base_record(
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
    )
}

#[test]
fn binary_reward_and_error_kind_follow_scoring_precedence() {
    let pass = base_record("c-pass", 0, SlotClass::Pass, Some(10_000), Vec::new());
    let pass_out = project_rollout(&pass, 0, Some("gpt-5"));
    assert_eq!(pass_out.reward, Some(1.0));
    assert_eq!(pass_out.error_kind, None);
    assert!(pass_out.evaluation_completed);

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

    let skipped_with_infra_verdict = base_record(
        "c-skip",
        0,
        SlotClass::NotEvidence,
        None,
        vec![ExportStage {
            completion: StageCompletion {
                stage_id: "s0".to_owned(),
                request_id: None,
                terminal_state: None,
                failure_kind: Some(OutcomeKind::SkippedPrerequisite),
                provider_reason: None,
            },
            verdicts: vec![export_verdict(
                "s0",
                "check",
                OutcomeKind::Infrastructure,
                None,
                json!({}),
                None,
            )],
            transcript: None,
        }],
    );
    assert_eq!(
        project_rollout(&skipped_with_infra_verdict, 0, None)
            .error_kind
            .as_deref(),
        Some("infrastructure")
    );

    let tool_fail_with_grader_unknown = base_record(
        "c-grader",
        0,
        SlotClass::Unknown,
        None,
        vec![ExportStage {
            completion: StageCompletion {
                stage_id: "s0".to_owned(),
                request_id: None,
                terminal_state: Some(RequestLifecycleState::Failed),
                failure_kind: Some(OutcomeKind::Tool),
                provider_reason: None,
            },
            verdicts: vec![export_verdict(
                "s0",
                "judge",
                OutcomeKind::Grader,
                None,
                json!({}),
                None,
            )],
            transcript: None,
        }],
    );
    assert_eq!(
        project_rollout(&tool_fail_with_grader_unknown, 0, None)
            .error_kind
            .as_deref(),
        Some("grader")
    );

    let abandoned = base_record("c-abn", 0, SlotClass::Abandoned, None, Vec::new());
    let abn_out = project_rollout(&abandoned, 4, Some("gpt-5"));
    assert_eq!(abn_out.reward, None);
    assert_eq!(abn_out.error_kind.as_deref(), Some("abandoned"));
    assert!(!abn_out.evaluation_completed);
}

#[test]
fn multistage_with_synthetic_prod_and_subagent_projects_activations_steps_and_trajectory() {
    let secret_verdict_marker = "VERDICT_SECRET_UNMET_REQUIREMENT_42";
    let record = multistage_crew_record(secret_verdict_marker);
    let rollout = project_rollout(&record, 2, Some("fallback-profile"));

    assert_eq!(rollout.task_id.taskset, "crew-suite@v3:validation");
    assert_eq!(rollout.task_id.task_id, "case-crew-1");
    assert_eq!(rollout.task_index, 2);
    assert_eq!(rollout.rollout_index, 0);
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

    assert_eq!(rollout.ng_activations.len(), 3);
    assert_eq!(rollout.ng_activations[0].activation_id, "act-0");
    assert_eq!(rollout.ng_activations[1].activation_id, "act-1");
    assert_eq!(rollout.ng_activations[2].activation_id, "act-2");

    let act0_resp = &rollout.ng_activations[0].response;
    assert_eq!(act0_resp["object"], json!("response"));
    assert_eq!(act0_resp["id"], json!("resp-act-0"));
    let act0_usage = &act0_resp["usage"];
    assert_eq!(act0_usage["input_tokens"], json!(450));
    assert_eq!(act0_usage["output_tokens"], json!(90));
    assert_eq!(act0_usage["total_tokens"], json!(540));
    assert_eq!(
        act0_usage["input_tokens_details"]["cached_tokens"],
        json!(130)
    );
    assert_eq!(
        act0_usage["output_tokens_details"]["reasoning_tokens"],
        json!(30)
    );

    let act0_out = act0_resp["output"].as_array().unwrap();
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
    assert_eq!(rollout.response, rollout.ng_activations[2].response);

    let trajectory = rollout.ng_trajectory.as_ref().expect("subagent trajectory");
    assert_eq!(trajectory.task_id, "case-crew-1");
    assert_eq!(trajectory.rollout_id, "trial-case-crew-1-0");
    assert_eq!(trajectory.invocations.len(), 1);
    let inv = &trajectory.invocations[0];
    assert_eq!(inv.invocation_id, "req-clerk-1");
    assert_eq!(inv.parent_invocation_id, "main");
    assert_eq!(inv.spawned_by_tool_call_id.as_deref(), Some("tc-1"));
    assert_eq!(inv.harness_session_id.as_deref(), Some("sess-clerk-1"));
    assert_eq!(inv.agent_instance.as_deref(), Some("did:key:agent"));
    assert_eq!(inv.status, "completed");
    assert_eq!(inv.conversation.len(), 4);
    assert_eq!(inv.model_calls.len(), 1);
    assert_eq!(inv.model_calls[0].model_call_id, "sub-call-1");
    let ref_name = inv.model_calls[0].model_ref.name.to_lowercase();
    for banned in ["judge", "grader", "scorer", "evaluator", "genrm"] {
        assert!(!ref_name.contains(banned), "model_ref contained {banned}");
    }

    let capture = rollout
        .ng_model_call_capture
        .as_ref()
        .expect("captured subagent model calls");
    assert_eq!(capture.calls.len(), 1);
    assert_eq!(capture.calls[0].model_call_id, "sub-call-1");
    assert_eq!(capture.calls[0].model, "gpt-5-mini");
    assert_eq!(capture.calls[0].tokens_in, Some(120));
    assert_eq!(capture.calls[0].tokens_out, Some(30));
    assert_eq!(capture.calls[0].cached_tokens, Some(40));
    assert_eq!(capture.calls[0].tokens_reasoning, Some(10));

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
        &serde_json::to_value(&rollout.ng_model_call_capture).unwrap(),
    ] {
        assert!(
            !trace_section.to_string().contains(secret_verdict_marker),
            "verdict text leaked into trace section"
        );
    }
}

#[test]
fn redacted_export_strips_verdict_secrets_and_preserves_anthropic_tool_pairing() {
    let secret_feedback = "SECRET_ASSISTANT_EXCERPT_999";
    let secret_raw = "SECRET_UNMET_VALUE_888";
    let secret_detail = "SECRET_DETAIL_EXCERPT_777";
    let secret_error = "SECRET_HOME_ERROR_666";

    let verdict_record = VerdictRecord {
        verdict_id: "v-1".to_owned(),
        run_id: "run-1".to_owned(),
        trial_id: "trial-1".to_owned(),
        stage_id: "s0".to_owned(),
        check: "final_message_matches".to_owned(),
        check_version: "1".to_owned(),
        tier: EvalTier::Acceptance,
        kind: OutcomeKind::ModelAcceptance,
        provider_reason: None,
        score_bp: Some(0),
        weight: 1,
        regrade_of: None,
        raw: json!({
            "reason_code": "mismatch",
            "detail": secret_detail,
            "unmet": [secret_raw],
        }),
        feedback: Some(format!("assistant said {secret_feedback}")),
    };
    let slot_verdict = SlotVerdict {
        verdict_id: "v-1".to_owned(),
        stage_id: "s0".to_owned(),
        check: "final_message_matches".to_owned(),
        tier: EvalTier::Acceptance,
        kind: OutcomeKind::ModelAcceptance,
        provider_reason: None,
        score_bp: Some(0),
        weight: 1,
        reason_code: Some("mismatch".to_owned()),
        detail: Some(secret_detail.to_owned()),
    };

    for mode in [
        ProjectionRedactionMode::Public,
        ProjectionRedactionMode::TrainingSafe,
    ] {
        let redacted_verdict =
            ExportVerdict::from_slot_and_record(slot_verdict.clone(), Some(&verdict_record), mode);
        assert!(redacted_verdict.raw.is_null());
        assert!(redacted_verdict.feedback.is_none());
        assert!(redacted_verdict.summary.detail.is_none());
        assert_eq!(
            redacted_verdict.summary.reason_code.as_deref(),
            Some("mismatch")
        );

        let redacted_anth_request = redact_conversation(
            json!({
                "model": "claude-sonnet-4-6",
                "messages": [
                    {"role": "user", "content": "Secret user request"},
                    {"role": "assistant", "content": [
                        {"type": "tool_use", "id": "toolu_99", "name": "read_file", "input": {"path": "secret.txt"}}
                    ]},
                    {"role": "user", "content": [
                        {"type": "tool_result", "tool_use_id": "toolu_99", "content": "secret file contents"}
                    ]}
                ]
            }),
            mode,
        );
        let redacted_resp_call = redact_conversation(
            json!({
                "type": "function_call",
                "id": "fc_7",
                "call_id": "call_7",
                "name": "read_file",
                "status": "completed",
                "arguments": "{\"path\":\"secret.txt\"}"
            }),
            mode,
        );
        let call = provider_call(
            "anth-redacted",
            "claude-sonnet-4-6",
            "claude_cli_subscription",
            redacted_anth_request,
            Some(assistant_output(1, vec![redacted_resp_call], None)),
            usage(100, 20, Some(0), Some(0)),
        );
        let transcript = stage_transcript(
            "req-r",
            "sess-r",
            vec![call],
            Vec::new(),
            usage(100, 20, Some(0), Some(0)),
            Vec::new(),
        );
        let mut record = base_record(
            "case-redacted",
            0,
            SlotClass::Fail,
            Some(0),
            vec![ExportStage {
                completion: StageCompletion {
                    stage_id: "s0".to_owned(),
                    request_id: Some("req-r".to_owned()),
                    terminal_state: Some(RequestLifecycleState::Completed),
                    failure_kind: None,
                    provider_reason: None,
                },
                verdicts: vec![redacted_verdict],
                transcript: Some(transcript),
            }],
        );
        record.redaction = mode;
        record.transcript_error = Some(redact_diagnostic(secret_error.to_owned(), mode));

        let rollout = project_rollout(&record, 0, None);
        let serialized = serde_json::to_string(&rollout).unwrap();
        for sentinel in [
            secret_feedback,
            secret_raw,
            secret_detail,
            secret_error,
            "Secret user request",
            "secret.txt",
            "secret file contents",
        ] {
            assert!(
                !serialized.contains(sentinel),
                "sentinel {sentinel} leaked under {mode:?}: {serialized}"
            );
        }

        let out = rollout.ng_activations[0].response["output"]
            .as_array()
            .unwrap();
        let fc = out
            .iter()
            .find(|item| item["type"] == "function_call" && item["call_id"] == "toolu_99")
            .expect("anthropic tool_use preserved");
        let fco = out
            .iter()
            .find(|item| item["type"] == "function_call_output" && item["call_id"] == "toolu_99")
            .expect("anthropic tool_result tool_use_id preserved");
        assert_eq!(fc["call_id"], fco["call_id"]);

        let resp_fc = out
            .iter()
            .find(|item| item["type"] == "function_call" && item["call_id"] == "call_7")
            .expect("responses function_call preserved");
        assert_eq!(resp_fc["status"], json!("completed"));
    }
}

#[test]
fn openai_responses_subagent_spawn_resolves_native_item_id_to_provider_call_id() {
    let sub_call = provider_call(
        "sub-resp-1",
        "gpt-5.4-mini",
        "openai_responses",
        json!({
            "model": "gpt-5.4-mini",
            "input": [{"type": "message", "role": "user", "content": "Audit permissions."}]
        }),
        Some(assistant_output(
            0,
            vec![json!({
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "Permissions look good."}]
            })],
            None,
        )),
        usage(100, 20, Some(0), Some(0)),
    );
    let sub_cont_call = provider_call(
        "sub-resp-2",
        "gpt-5.4-mini",
        "openai_responses",
        json!({
            "model": "gpt-5.4-mini",
            "input": [
                {"type": "message", "role": "user", "content": "Audit permissions."},
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Permissions look good."}]},
                {"type": "message", "role": "user", "content": "Confirm audit."}
            ]
        }),
        Some(assistant_output(
            1,
            vec![json!({
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "Audit confirmed."}]
            })],
            None,
        )),
        usage(120, 15, Some(50), Some(0)),
    );
    let sub_cont_transcript = stage_transcript(
        "req-sub-cont",
        "sess-sub",
        vec![sub_cont_call],
        Vec::new(),
        usage(120, 15, Some(50), Some(0)),
        Vec::new(),
    );
    let sub_transcript = stage_transcript(
        "req-sub",
        "sess-sub",
        vec![sub_call],
        Vec::new(),
        usage(100, 20, Some(0), Some(0)),
        vec![ChildRequest {
            request_id: "req-sub-cont".to_owned(),
            session_id: Some("sess-sub".to_owned()),
            lifecycle_state: Some("completed".to_owned()),
            caused_by_tool_call_id: None,
            same_session: Some(true),
            transcript: Some(Box::new(sub_cont_transcript)),
            transcript_error: None,
        }],
    );

    let bg_wake_call = provider_call(
        "bg-wake-1",
        "gpt-5.4",
        "openai_responses",
        json!({
            "model": "gpt-5.4",
            "input": [
                {"type": "message", "role": "user", "content": "Start task."},
                {"type": "function_call", "call_id": "call_bg", "name": "bg_tool", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "call_bg", "output": "background done"}
            ]
        }),
        Some(assistant_output(
            2,
            vec![json!({
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "Acknowledged background job."}]
            })],
            None,
        )),
        usage(220, 30, Some(100), Some(0)),
    );
    let bg_wake_transcript = stage_transcript(
        "req-bg-wake",
        "sess-main",
        vec![bg_wake_call],
        Vec::new(),
        usage(220, 30, Some(100), Some(0)),
        Vec::new(),
    );

    let main_call = provider_call(
        "main-resp-1",
        "gpt-5.4",
        "openai_responses",
        json!({
            "model": "gpt-5.4",
            "input": [
                {"type": "message", "role": "user", "content": "Delegate the audit."},
                {"type": "function_call", "call_id": "call_456", "name": "delegate", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "call_456", "output": "Audit confirmed."}
            ]
        }),
        Some(assistant_output(
            1,
            vec![json!({
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "Done."}]
            })],
            None,
        )),
        usage(300, 40, Some(100), Some(0)),
    );
    let mut main_transcript = stage_transcript(
        "req-main",
        "sess-main",
        vec![main_call],
        Vec::new(),
        usage(300, 40, Some(100), Some(0)),
        vec![
            ChildRequest {
                request_id: "req-sub".to_owned(),
                session_id: Some("sess-sub".to_owned()),
                lifecycle_state: Some("completed".to_owned()),
                caused_by_tool_call_id: Some("fc_123".to_owned()),
                same_session: Some(false),
                transcript: Some(Box::new(sub_transcript)),
                transcript_error: None,
            },
            ChildRequest {
                request_id: "req-bg-wake".to_owned(),
                session_id: Some("sess-main".to_owned()),
                lifecycle_state: Some("completed".to_owned()),
                caused_by_tool_call_id: Some("fc_bg".to_owned()),
                same_session: Some(true),
                transcript: Some(Box::new(bg_wake_transcript)),
                transcript_error: None,
            },
        ],
    );
    main_transcript
        .tool_call_provider_ids
        .insert("fc_123".to_owned(), "call_456".to_owned());

    let record = base_record(
        "case-resp-spawn",
        0,
        SlotClass::Pass,
        Some(10_000),
        vec![ExportStage {
            completion: StageCompletion {
                stage_id: "s0".to_owned(),
                request_id: Some("req-main".to_owned()),
                terminal_state: Some(RequestLifecycleState::Completed),
                failure_kind: None,
                provider_reason: None,
            },
            verdicts: Vec::new(),
            transcript: Some(main_transcript),
        }],
    );

    let rollout = project_rollout(&record, 0, None);
    assert_eq!(rollout.ng_activations.len(), 2);
    assert_eq!(rollout.ng_steps.len(), 1);
    assert!(rollout.ng_steps[0].synthetic);

    let trajectory = rollout.ng_trajectory.as_ref().expect("trajectory");
    assert_eq!(trajectory.invocations.len(), 1);
    let inv = &trajectory.invocations[0];
    assert_eq!(inv.invocation_id, "req-sub");
    assert_eq!(inv.spawned_by_tool_call_id.as_deref(), Some("call_456"));
    assert_eq!(inv.model_calls.len(), 2);
    let capture = rollout.ng_model_call_capture.as_ref().expect("capture");
    assert_eq!(capture.calls.len(), 2);
}

#[test]
fn failed_final_call_does_not_duplicate_earlier_assistant_turn() {
    let turn0_out = assistant_output(
        0,
        vec![json!({
            "role": "assistant",
            "tool_calls": [{"id": "tc-1", "type": "function", "function": {"name": "search", "arguments": "{}"}}]
        })],
        Some("Search first"),
    );
    let call0 = provider_call(
        "call-0",
        "gpt-5",
        "openai_chat_completions",
        json!({
            "model": "gpt-5",
            "messages": [
                {"role": "system", "content": "System"},
                {"role": "user", "content": "Find docs"}
            ]
        }),
        Some(turn0_out.clone()),
        usage(100, 20, Some(0), Some(0)),
    );
    let mut call1 = provider_call(
        "call-1",
        "gpt-5",
        "openai_chat_completions",
        json!({
            "model": "gpt-5",
            "messages": [
                {"role": "system", "content": "System"},
                {"role": "user", "content": "Find docs"},
                {"role": "assistant", "tool_calls": [{"id": "tc-1", "type": "function", "function": {"name": "search", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "tc-1", "content": "search result"}
            ]
        }),
        None,
        usage(0, 0, Some(0), Some(0)),
    );
    call1.turn_index = Some(1);
    call1.call_state = Some("failed".to_owned());

    let transcript = stage_transcript(
        "req-fail-last",
        "sess-1",
        vec![call0, call1],
        vec![turn0_out],
        usage(100, 20, Some(0), Some(0)),
        Vec::new(),
    );
    let record = base_record(
        "case-fail-last",
        0,
        SlotClass::Fail,
        Some(0),
        vec![ExportStage {
            completion: StageCompletion {
                stage_id: "s0".to_owned(),
                request_id: Some("req-fail-last".to_owned()),
                terminal_state: Some(RequestLifecycleState::Failed),
                failure_kind: Some(OutcomeKind::Provider),
                provider_reason: Some(ProviderReason::Rejected),
            },
            verdicts: Vec::new(),
            transcript: Some(transcript),
        }],
    );

    let rollout = project_rollout(&record, 0, None);
    let out = rollout.ng_activations[0].response["output"]
        .as_array()
        .unwrap();
    let fc_count = out
        .iter()
        .filter(|item| item["type"] == "function_call")
        .count();
    let fco_count = out
        .iter()
        .filter(|item| item["type"] == "function_call_output")
        .count();
    assert_eq!(fc_count, 1, "tool call must not be duplicated: {out:?}");
    assert_eq!(fco_count, 1, "tool result must appear once: {out:?}");
}

#[test]
fn compaction_and_history_stubbing_preserve_earlier_turns_and_unstubbed_outputs() {
    let out0 = assistant_output(
        0,
        vec![json!({
            "role": "assistant",
            "tool_calls": [{"id": "tc-early", "type": "function", "function": {"name": "read_big", "arguments": "{}"}}]
        })],
        Some("Read large file"),
    );
    let out1 = assistant_output(
        1,
        vec![json!({
            "role": "assistant",
            "tool_calls": [{"id": "tc-late", "type": "function", "function": {"name": "verify", "arguments": "{}"}}]
        })],
        Some("Verify result"),
    );
    let out2 = assistant_output(
        2,
        vec![json!({"role": "assistant", "content": "All checks passed."})],
        Some("Summarize"),
    );

    let call0 = provider_call(
        "c0",
        "gpt-5",
        "openai_chat_completions",
        json!({
            "model": "gpt-5",
            "messages": [
                {"role": "system", "content": "System"},
                {"role": "user", "content": "Run full workflow"}
            ]
        }),
        Some(out0.clone()),
        usage(100, 20, Some(0), Some(0)),
    );
    let call1 = provider_call(
        "c1",
        "gpt-5",
        "openai_chat_completions",
        json!({
            "model": "gpt-5",
            "messages": [
                {"role": "system", "content": "System"},
                {"role": "user", "content": "Run full workflow"},
                {"role": "assistant", "tool_calls": [{"id": "tc-early", "type": "function", "function": {"name": "read_big", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "tc-early", "content": "FULL_UNSTUBBED_EARLY_OUTPUT"}
            ]
        }),
        Some(out1.clone()),
        usage(300, 25, Some(50), Some(0)),
    );
    let mut call2 = provider_call(
        "c2",
        "gpt-5",
        "openai_chat_completions",
        json!({
            "model": "gpt-5",
            "messages": [
                {"role": "system", "content": "System"},
                {"role": "user", "content": "[compacted summary]"},
                {"role": "assistant", "tool_calls": [{"id": "tc-late", "type": "function", "function": {"name": "verify", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "tc-late", "content": "LATE_OUTPUT"}
            ]
        }),
        Some(out2.clone()),
        usage(200, 30, Some(50), Some(0)),
    );
    call2.reduction_keys.push("comp-1".to_owned());

    let transcript = stage_transcript(
        "req-compact",
        "sess-compact",
        vec![call0, call1, call2],
        vec![out0, out1, out2],
        usage(600, 75, Some(100), Some(0)),
        Vec::new(),
    );
    let record = base_record(
        "case-compact",
        0,
        SlotClass::Pass,
        Some(10_000),
        vec![ExportStage {
            completion: StageCompletion {
                stage_id: "s0".to_owned(),
                request_id: Some("req-compact".to_owned()),
                terminal_state: Some(RequestLifecycleState::Completed),
                failure_kind: None,
                provider_reason: None,
            },
            verdicts: Vec::new(),
            transcript: Some(transcript),
        }],
    );

    let rollout = project_rollout(&record, 0, None);
    let out = rollout.ng_activations[0].response["output"]
        .as_array()
        .unwrap();
    let types: Vec<&str> = out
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
            "function_call",
            "function_call_output",
            "reasoning",
            "message"
        ]
    );
    assert_eq!(out[1]["call_id"], json!("tc-early"));
    assert_eq!(out[2]["output"], json!("FULL_UNSTUBBED_EARLY_OUTPUT"));
    assert_eq!(out[4]["call_id"], json!("tc-late"));
    assert_eq!(out[5]["output"], json!("LATE_OUTPUT"));
}

#[test]
fn seeded_history_stays_in_input_and_non_user_continuation_does_not_repeat_prompt() {
    let s0_call = provider_call(
        "seeded-0",
        "gpt-5",
        "openai_chat_completions",
        json!({
            "model": "gpt-5",
            "messages": [
                {"role": "system", "content": "System"},
                {"role": "user", "content": "Seeded turn 1"},
                {"role": "assistant", "content": "Seeded reply 1"},
                {"role": "user", "content": "Actual stage prompt"}
            ]
        }),
        Some(assistant_output(
            0,
            vec![json!({"role": "assistant", "content": "Actual stage reply"})],
            None,
        )),
        usage(200, 20, Some(0), Some(0)),
    );
    let s1_call = provider_call(
        "wake-1",
        "gpt-5",
        "openai_chat_completions",
        json!({
            "model": "gpt-5",
            "messages": [
                {"role": "system", "content": "System"},
                {"role": "user", "content": "Actual stage prompt"},
                {"role": "assistant", "tool_calls": [{"id": "bg-1", "type": "function", "function": {"name": "wait", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "bg-1", "content": "wake payload"}
            ]
        }),
        Some(assistant_output(
            1,
            vec![json!({"role": "assistant", "content": "Handled wake"})],
            None,
        )),
        usage(250, 20, Some(0), Some(0)),
    );
    let s0_transcript = stage_transcript(
        "req-seeded",
        "sess-seeded",
        vec![s0_call],
        Vec::new(),
        usage(200, 20, Some(0), Some(0)),
        vec![ChildRequest {
            request_id: "req-wake".to_owned(),
            session_id: Some("sess-seeded".to_owned()),
            lifecycle_state: Some("completed".to_owned()),
            caused_by_tool_call_id: None,
            same_session: Some(true),
            transcript: Some(Box::new(stage_transcript(
                "req-wake",
                "sess-seeded",
                vec![s1_call],
                Vec::new(),
                usage(250, 20, Some(0), Some(0)),
                Vec::new(),
            ))),
            transcript_error: None,
        }],
    );

    let record = base_record(
        "case-seeded",
        0,
        SlotClass::Pass,
        Some(10_000),
        vec![ExportStage {
            completion: StageCompletion {
                stage_id: "s0".to_owned(),
                request_id: Some("req-seeded".to_owned()),
                terminal_state: Some(RequestLifecycleState::Completed),
                failure_kind: None,
                provider_reason: None,
            },
            verdicts: Vec::new(),
            transcript: Some(s0_transcript),
        }],
    );
    let rollout = project_rollout(&record, 0, None);
    assert_eq!(
        rollout.responses_create_params["input"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    let act0_out = rollout.ng_activations[0].response["output"]
        .as_array()
        .unwrap();
    assert_eq!(act0_out.len(), 1);
    assert_eq!(act0_out[0]["role"], json!("assistant"));

    assert_eq!(rollout.ng_steps.len(), 1);
    assert_eq!(
        rollout.ng_steps[0].responses_create_params["input"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}

#[test]
fn non_inference_captures_are_excluded_from_activations() {
    let mut compaction_call = provider_call(
        "comp-call-1",
        "gpt-5-mini",
        "openai_chat_completions",
        json!({
            "model": "gpt-5-mini",
            "messages": [
                {"role": "system", "content": "COMPACTION_SUMMARIZER_PROMPT"},
                {"role": "user", "content": "Summarize history"}
            ]
        }),
        Some(assistant_output(
            0,
            vec![json!({"role": "assistant", "content": "Summary text"})],
            None,
        )),
        usage(50, 10, Some(0), Some(0)),
    );
    compaction_call.capture_scope = Some("compaction.1".to_owned());

    let transcript = stage_transcript(
        "req-comp-only",
        "sess-1",
        vec![compaction_call],
        Vec::new(),
        usage(50, 10, Some(0), Some(0)),
        Vec::new(),
    );
    let record = base_record(
        "case-comp-only",
        0,
        SlotClass::Fail,
        Some(0),
        vec![ExportStage {
            completion: StageCompletion {
                stage_id: "s0".to_owned(),
                request_id: Some("req-comp-only".to_owned()),
                terminal_state: Some(RequestLifecycleState::Failed),
                failure_kind: Some(OutcomeKind::Provider),
                provider_reason: Some(ProviderReason::Unavailable),
            },
            verdicts: Vec::new(),
            transcript: Some(transcript),
        }],
    );

    let rollout = project_rollout(&record, 0, Some("fallback-profile"));
    let serialized = serde_json::to_string(&rollout).unwrap();
    assert!(!serialized.contains("COMPACTION_SUMMARIZER_PROMPT"));
    assert!(rollout.responses_create_params["input"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn metadata_prefers_observed_model_regardless_of_trial_order() {
    let missing = base_record("case-missing", 0, SlotClass::NotEvidence, None, Vec::new());
    let observed_call = provider_call(
        "obs-1",
        "gpt-5.4",
        "openai_responses",
        json!({
            "model": "gpt-5.4",
            "input": [{"type": "message", "role": "user", "content": "Hi"}]
        }),
        Some(assistant_output(
            0,
            vec![json!({
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "Hello"}]
            })],
            None,
        )),
        usage(20, 5, Some(0), Some(0)),
    );
    let observed = base_record(
        "case-obs",
        0,
        SlotClass::Pass,
        Some(10_000),
        vec![ExportStage {
            completion: StageCompletion {
                stage_id: "s0".to_owned(),
                request_id: Some("req-obs".to_owned()),
                terminal_state: Some(RequestLifecycleState::Completed),
                failure_kind: None,
                provider_reason: None,
            },
            verdicts: Vec::new(),
            transcript: Some(stage_transcript(
                "req-obs",
                "sess-obs",
                vec![observed_call],
                Vec::new(),
                usage(20, 5, Some(0), Some(0)),
                Vec::new(),
            )),
        }],
    );

    let r_missing = project_rollout(&missing, 0, Some("local"));
    let r_observed = project_rollout(&observed, 1, Some("local"));

    let meta_missing_first = build_metadata(
        "crew-suite",
        3,
        EvalSplit::Validation,
        "candidate",
        &[r_missing.clone(), r_observed.clone()],
        Some("local"),
    );
    let meta_observed_first = build_metadata(
        "crew-suite",
        3,
        EvalSplit::Validation,
        "candidate",
        &[r_observed, r_missing],
        Some("local"),
    );
    assert_eq!(meta_missing_first.model, "gpt-5.4");
    assert_eq!(meta_observed_first.model, "gpt-5.4");
}

#[test]
fn writer_validates_upfront_refuses_non_empty_and_detects_case_collisions() {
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

    let reuse_err =
        write_nemo_gym_export(&single_dir, true, std::slice::from_ref(&cell)).unwrap_err();
    assert!(matches!(
        reuse_err,
        NemoGymExportError::NonEmptyOutputDir { .. }
    ));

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
        rollouts: vec![r1.clone()],
    };
    let written = write_nemo_gym_export(&multi_dir, false, &[cell.clone(), cell2]).unwrap();
    assert_eq!(written.len(), 2);
    assert!(multi_dir.join("baseline/eval_metadata.json").is_file());
    assert!(multi_dir.join("candidate/rollouts.jsonl").is_file());

    let bad_dir = dir.path().join("bad-order");
    let bad = NemoGymCellExport {
        cell_id: "../escape".to_owned(),
        metadata: meta1.clone(),
        rollouts: Vec::new(),
    };
    let err = write_nemo_gym_export(&bad_dir, false, &[cell.clone(), bad]).unwrap_err();
    assert!(matches!(err, NemoGymExportError::UnsafeCellId { .. }));
    assert!(!bad_dir.exists());

    let collide_dir = dir.path().join("collide");
    let upper = NemoGymCellExport {
        cell_id: "Baseline".to_owned(),
        metadata: meta1,
        rollouts: vec![r1],
    };
    let err = write_nemo_gym_export(&collide_dir, false, &[cell, upper]).unwrap_err();
    assert!(matches!(err, NemoGymExportError::CollidingCellIds { .. }));
    assert!(!collide_dir.exists());
}

#[test]
fn real_provider_input_counter_bodies_normalize_across_all_three_dialects() {
    let history = vec![
        Message::User {
            content: vec![UserContent::Text(Text {
                text: "Read notes.txt".to_owned(),
            })],
        },
        Message::Assistant {
            id: Some("msg_1".to_owned()),
            request_id: None,
            content: vec![AssistantContent::ToolCall(
                ToolCall::new(
                    "fc_real_1".to_owned(),
                    ToolFunction {
                        name: "read_file".to_owned(),
                        arguments: json!({"path": "notes.txt"}),
                    },
                )
                .with_call_id("call_real_1".to_owned()),
            )],
        },
        Message::User {
            content: vec![UserContent::ToolResult(ToolResult {
                id: "fc_real_1".to_owned(),
                call_id: Some("call_real_1".to_owned()),
                content: vec![ToolResultContent::Text(Text {
                    text: "hello from file".to_owned(),
                })],
            })],
        },
    ];
    let final_msg = Message::Assistant {
        id: Some("msg_2".to_owned()),
        request_id: None,
        content: vec![AssistantContent::Text(Text {
            text: "It says hello from file.".to_owned(),
        })],
    };

    let dialects = [
        (
            BackendProviderKind::OpenAiCompatible,
            OpenAiWireApi::Responses,
            "gpt-5.4",
            "openai_responses",
            "input",
            "call_real_1",
        ),
        (
            BackendProviderKind::OpenAiCompatible,
            OpenAiWireApi::ChatCompletions,
            "gpt-5",
            "openai_chat_completions",
            "messages",
            "fc_real_1",
        ),
        (
            BackendProviderKind::AnthropicApiKey,
            OpenAiWireApi::ChatCompletions,
            "claude-sonnet-4-6",
            "claude_cli_subscription",
            "messages",
            "fc_real_1",
        ),
    ];

    for (provider, wire_api, model, source, field, expected_call_id) in dialects {
        let counter = ProviderInputCounter::new(provider, wire_api, model);
        let req_body = counter.project_message_body(&history).unwrap();
        let final_body = counter
            .project_message_body(std::slice::from_ref(&final_msg))
            .unwrap();
        let final_wire = final_body[field].as_array().unwrap().clone();

        let call = provider_call(
            "real-call",
            model,
            source,
            req_body,
            Some(assistant_output(1, final_wire, Some("Report contents"))),
            usage(200, 30, Some(50), Some(10)),
        );
        let transcript = stage_transcript(
            "req-real",
            "sess-real",
            vec![call],
            vec![
                assistant_output(0, Vec::new(), Some("Read file first")),
                assistant_output(1, Vec::new(), Some("Report contents")),
            ],
            usage(200, 30, Some(50), Some(10)),
            Vec::new(),
        );
        let record = base_record(
            "case-real",
            0,
            SlotClass::Pass,
            Some(10_000),
            vec![ExportStage {
                completion: StageCompletion {
                    stage_id: "s0".to_owned(),
                    request_id: Some("req-real".to_owned()),
                    terminal_state: Some(RequestLifecycleState::Completed),
                    failure_kind: None,
                    provider_reason: None,
                },
                verdicts: Vec::new(),
                transcript: Some(transcript),
            }],
        );
        let rollout = project_rollout(&record, 0, None);
        let out = rollout.ng_activations[0].response["output"]
            .as_array()
            .unwrap();
        let fc = out
            .iter()
            .find(|item| item["type"] == "function_call")
            .unwrap_or_else(|| panic!("missing function_call for {source}: {out:?}"));
        let fco = out
            .iter()
            .find(|item| item["type"] == "function_call_output")
            .unwrap_or_else(|| panic!("missing function_call_output for {source}: {out:?}"));
        let msg = out
            .iter()
            .find(|item| item["type"] == "message" && item["role"] == "assistant")
            .unwrap_or_else(|| panic!("missing assistant message for {source}: {out:?}"));
        assert_eq!(fc["call_id"], json!(expected_call_id), "dialect {source}");
        assert_eq!(fco["call_id"], json!(expected_call_id), "dialect {source}");
        assert_eq!(fco["output"], json!("hello from file"), "dialect {source}");
        assert_eq!(
            msg["content"][0]["text"],
            json!("It says hello from file."),
            "dialect {source}"
        );
    }
}

#[test]
fn multimodal_chat_and_anthropic_blocks_normalize_to_responses_parts() {
    let chat_call = provider_call(
        "mm-chat",
        "gpt-5",
        "openai_chat_completions",
        json!({
            "model": "gpt-5",
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": "Inspect image"},
                    {"type": "image_url", "image_url": {"url": "https://example.com/a.png", "detail": "high"}}
                ]
            }]
        }),
        Some(assistant_output(
            0,
            vec![json!({"role": "assistant", "content": "Looks good"})],
            None,
        )),
        usage(100, 10, Some(0), Some(0)),
    );
    let chat_record = base_record(
        "case-mm-chat",
        0,
        SlotClass::Pass,
        Some(10_000),
        vec![ExportStage {
            completion: StageCompletion {
                stage_id: "s0".to_owned(),
                request_id: Some("req-mm-chat".to_owned()),
                terminal_state: Some(RequestLifecycleState::Completed),
                failure_kind: None,
                provider_reason: None,
            },
            verdicts: Vec::new(),
            transcript: Some(stage_transcript(
                "req-mm-chat",
                "sess-1",
                vec![chat_call],
                Vec::new(),
                usage(100, 10, Some(0), Some(0)),
                Vec::new(),
            )),
        }],
    );
    let chat_rollout = project_rollout(&chat_record, 0, None);
    let chat_content = &chat_rollout.responses_create_params["input"][0]["content"];
    assert_eq!(chat_content[0]["type"], json!("input_text"));
    assert_eq!(chat_content[1]["type"], json!("input_image"));
    assert_eq!(
        chat_content[1]["image_url"],
        json!("https://example.com/a.png")
    );

    let anth_call = provider_call(
        "mm-anth",
        "claude-sonnet-4-6",
        "claude_cli_subscription",
        json!({
            "model": "claude-sonnet-4-6",
            "messages": [
                {
                    "role": "user",
                    "content": [
                        {"type": "text", "text": "Check PDF and image"},
                        {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}},
                        {"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": "BBBB"}}
                    ]
                },
                {
                    "role": "assistant",
                    "content": [
                        {"type": "redacted_thinking", "data": "opaque"},
                        {"type": "tool_use", "id": "toolu_err", "name": "run", "input": {}}
                    ]
                },
                {
                    "role": "user",
                    "content": [
                        {"type": "tool_result", "tool_use_id": "toolu_err", "is_error": true, "content": "permission denied"}
                    ]
                }
            ]
        }),
        Some(assistant_output(
            1,
            vec![
                json!({"role": "assistant", "content": [{"type": "text", "text": "Failed due to permissions."}]}),
            ],
            None,
        )),
        usage(150, 20, Some(0), Some(0)),
    );
    let anth_record = base_record(
        "case-mm-anth",
        0,
        SlotClass::Fail,
        Some(0),
        vec![ExportStage {
            completion: StageCompletion {
                stage_id: "s0".to_owned(),
                request_id: Some("req-mm-anth".to_owned()),
                terminal_state: Some(RequestLifecycleState::Completed),
                failure_kind: None,
                provider_reason: None,
            },
            verdicts: Vec::new(),
            transcript: Some(stage_transcript(
                "req-mm-anth",
                "sess-2",
                vec![anth_call],
                Vec::new(),
                usage(150, 20, Some(0), Some(0)),
                Vec::new(),
            )),
        }],
    );
    let anth_rollout = project_rollout(&anth_record, 0, None);
    let anth_input = &anth_rollout.responses_create_params["input"][0]["content"];
    assert_eq!(anth_input[0]["type"], json!("input_text"));
    assert_eq!(anth_input[1]["type"], json!("input_image"));
    assert_eq!(
        anth_input[1]["image_url"],
        json!("data:image/png;base64,AAAA")
    );
    assert_eq!(anth_input[2]["text"], json!("[document:application/pdf]"));

    let anth_out = anth_rollout.ng_activations[0].response["output"]
        .as_array()
        .unwrap();
    assert_eq!(anth_out[0]["type"], json!("reasoning"));
    assert_eq!(
        anth_out[0]["summary"][0]["text"],
        json!("[redacted_thinking]")
    );
    assert_eq!(anth_out[2]["type"], json!("function_call_output"));
    assert_eq!(
        anth_out[2]["output"],
        json!("[tool_error] permission denied")
    );
}

#[test]
fn streaming_writer_enforces_single_cell_symlink_toctou_and_drop_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let pass = base_record("case-1", 0, SlotClass::Pass, Some(10_000), Vec::new());
    let rollout = project_rollout(&pass, 0, Some("gpt-5"));

    let multi_in_single = dir.path().join("single-multi");
    let err = NemoGymExportWriter::create(
        &multi_in_single,
        true,
        "crew-suite",
        3,
        EvalSplit::Validation,
        &[("baseline", Some("local")), ("candidate", Some("local"))],
    )
    .err()
    .expect("multiple cells in single layout must fail");
    assert!(matches!(
        err,
        NemoGymExportError::MultipleCellsInSingleLayout { count: 2 }
    ));

    #[cfg(unix)]
    {
        let target = dir.path().join("real-target");
        std::fs::create_dir_all(&target).unwrap();
        let link = dir.path().join("link-out");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let trailing = std::path::PathBuf::from(format!("{}/", link.display()));
        let err = NemoGymExportWriter::create(
            &trailing,
            true,
            "crew-suite",
            3,
            EvalSplit::Validation,
            &[("baseline", Some("local"))],
        )
        .err()
        .expect("trailing-slash symlink must be refused");
        assert!(matches!(err, NemoGymExportError::SymlinkOutputPath { .. }));
    }

    let toctou_dir = dir.path().join("toctou");
    std::fs::create_dir_all(&toctou_dir).unwrap();
    let mut writer = NemoGymExportWriter::create(
        &toctou_dir,
        true,
        "crew-suite",
        3,
        EvalSplit::Validation,
        &[("baseline", Some("fallback-prof"))],
    )
    .unwrap();
    writer
        .write_rollout("baseline", &rollout, Some("unknown"))
        .unwrap();
    let sentinel = toctou_dir.join("appeared-concurrently.txt");
    std::fs::write(&sentinel, b"keep-me").unwrap();
    let err = writer
        .finish()
        .expect_err("non-empty directory at publish must fail");
    assert!(matches!(err, NemoGymExportError::NonEmptyOutputDir { .. }));
    assert_eq!(std::fs::read(&sentinel).unwrap(), b"keep-me");
    assert!(!toctou_dir.join("rollouts.jsonl").exists());

    let drop_parent = dir.path().join("drop-parent");
    std::fs::create_dir_all(&drop_parent).unwrap();
    let drop_target = drop_parent.join("aborted");
    {
        let mut aborted = NemoGymExportWriter::create(
            &drop_target,
            true,
            "crew-suite",
            3,
            EvalSplit::Validation,
            &[("baseline", Some("fallback-prof"))],
        )
        .unwrap();
        aborted
            .write_rollout("baseline", &rollout, Some("gpt-5.4"))
            .unwrap();
    }
    assert!(!drop_target.exists());
    assert_eq!(std::fs::read_dir(&drop_parent).unwrap().count(), 0);

    let ok_dir = dir.path().join("ok-stream");
    std::fs::create_dir_all(&ok_dir).unwrap();
    let mut ok_writer = NemoGymExportWriter::create(
        &ok_dir,
        true,
        "crew-suite",
        3,
        EvalSplit::Validation,
        &[("baseline", Some("fallback-prof"))],
    )
    .unwrap();
    ok_writer
        .write_rollout("baseline", &rollout, Some("unknown"))
        .unwrap();
    ok_writer
        .write_rollout("baseline", &rollout, Some("gpt-5.4"))
        .unwrap();
    let summaries = ok_writer.finish().unwrap();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].metadata.model, "gpt-5.4");
    assert!(ok_dir.join("eval_metadata.json").is_file());
    assert!(ok_dir.join("rollouts.jsonl").is_file());
}

#[test]
fn child_sort_key_orders_timestamped_continuations_before_missing_timestamps() {
    let mut call_timed = provider_call(
        "c-timed",
        "gpt-5",
        "openai_chat_completions",
        json!({"model": "gpt-5", "messages": [{"role": "user", "content": "First"}]}),
        Some(assistant_output(
            0,
            vec![json!({"role": "assistant", "content": "Timed reply"})],
            None,
        )),
        usage(50, 10, Some(0), Some(0)),
    );
    call_timed.created_at = Some("2026-01-01T00:00:01Z".to_owned());

    let mut call_untimed = provider_call(
        "c-untimed",
        "gpt-5",
        "openai_chat_completions",
        json!({"model": "gpt-5", "messages": [{"role": "user", "content": "Second"}]}),
        Some(assistant_output(
            1,
            vec![json!({"role": "assistant", "content": "Untimed reply"})],
            None,
        )),
        usage(50, 10, Some(0), Some(0)),
    );
    call_untimed.created_at = None;
    call_untimed.call_seq = None;

    let root_call = provider_call(
        "c-root",
        "gpt-5",
        "openai_chat_completions",
        json!({"model": "gpt-5", "messages": [{"role": "user", "content": "Root"}]}),
        Some(assistant_output(
            0,
            vec![json!({"role": "assistant", "content": "Root reply"})],
            None,
        )),
        usage(50, 10, Some(0), Some(0)),
    );
    let root_transcript = stage_transcript(
        "req-root",
        "sess-order",
        vec![root_call],
        Vec::new(),
        usage(50, 10, Some(0), Some(0)),
        vec![
            ChildRequest {
                request_id: "req-untimed".to_owned(),
                session_id: Some("sess-order".to_owned()),
                lifecycle_state: Some("completed".to_owned()),
                caused_by_tool_call_id: None,
                same_session: Some(true),
                transcript: Some(Box::new(stage_transcript(
                    "req-untimed",
                    "sess-order",
                    vec![call_untimed],
                    Vec::new(),
                    usage(50, 10, Some(0), Some(0)),
                    Vec::new(),
                ))),
                transcript_error: None,
            },
            ChildRequest {
                request_id: "req-timed".to_owned(),
                session_id: Some("sess-order".to_owned()),
                lifecycle_state: Some("completed".to_owned()),
                caused_by_tool_call_id: None,
                same_session: Some(true),
                transcript: Some(Box::new(stage_transcript(
                    "req-timed",
                    "sess-order",
                    vec![call_timed],
                    Vec::new(),
                    usage(50, 10, Some(0), Some(0)),
                    Vec::new(),
                ))),
                transcript_error: None,
            },
        ],
    );
    let record = base_record(
        "case-order",
        0,
        SlotClass::Pass,
        Some(10_000),
        vec![ExportStage {
            completion: StageCompletion {
                stage_id: "s0".to_owned(),
                request_id: Some("req-root".to_owned()),
                terminal_state: Some(RequestLifecycleState::Completed),
                failure_kind: None,
                provider_reason: None,
            },
            verdicts: Vec::new(),
            transcript: Some(root_transcript),
        }],
    );
    let rollout = project_rollout(&record, 0, None);
    assert_eq!(rollout.ng_steps.len(), 2);
    assert_eq!(
        rollout.ng_steps[0].responses_create_params["input"][0]["content"],
        json!("First")
    );
    assert_eq!(
        rollout.ng_steps[1].responses_create_params["input"][0]["content"],
        json!("Second")
    );
}
