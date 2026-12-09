use super::*;
use anyhow::{Context, Result};
use serde_json::json;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::observe::adapter_projection::{
    adapter_projection_eval_jsonl_record_schema, adapter_projection_eval_jsonl_records,
    adapter_projection_json_schema, adapter_projection_jsonl_record_schema,
    adapter_projection_jsonl_records, validate_adapter_projection_contract,
    AdapterProjectionEnvelope,
};

use crate::observe::run_timeline::{
    build::build_run_timeline,
    rows::{
        RunTimelineRows, TimelineInferenceCallRow, TimelineMessageRow, TimelineRenderedRequestRef,
        TimelineRenderedRequestRow, TimelineRequestRow, TimelineToolCallRow,
    },
};
use gents_protocol::message::Message;
use gents_protocol::request_lifecycle::RequestLifecycleState;

const BODY_SENTINEL: &str = "SENTINEL_RENDERED_BODY_9f3a";

fn message_row(
    session_id: &str,
    request_doc_id: Option<&str>,
    sequence: i64,
    message: Message,
    timestamp: &str,
) -> TimelineMessageRow {
    let role = match &message {
        Message::System { .. } => gents_protocol::output::MessageRole::System,
        Message::User { .. } => gents_protocol::output::MessageRole::User,
        Message::Assistant { .. } => gents_protocol::output::MessageRole::Assistant,
    };
    let header = gents_protocol::output::TranscriptMessage {
        native_request_id: None,
        message_key: format!("{session_id}:{sequence}"),
        session_id: session_id.to_string(),
        node_did: "did:test:projection".to_string(),
        requester_did: None,
        request_doc_id: request_doc_id.map(ToOwned::to_owned),
        publication: gents_protocol::output::MessagePublication::RequestExecution {
            execution_generation: "test".to_string(),
        },
        outcome: gents_protocol::output::OutputOutcome::Complete,
        sequence: sequence as u32,
        role,
        native_id: None,
        blocks: Vec::new(),
        created_at: timestamp.to_string(),
    };
    TimelineMessageRow {
        doc_id: Some(format!("message:{session_id}:{sequence}")),
        session_id: session_id.to_string(),
        request_doc_id: header.request_doc_id.clone(),
        sequence,
        timestamp: Some(timestamp.to_string()),
        node_did: Some(header.node_did.clone()),
        header,
        message,
    }
}

fn timeline_with_captures() -> crate::observe::run_timeline::events::RunTimeline {
    let provenance = serde_json::json!({
        "manifest_version": 3,
        "status": "captured_only",
        "status_reason": "fixture",
        "capture_seam": "transport_body",
        "capture_scope": "inference.1",
        "admission": { "call_id": "call-1", "call_seq": 1 },
        "assembly_trace": {
            "trace_version": 4,
            "build_path": "budgeted",
            "effective_message_count": 1,
            "effective_messages": [
                { "role": "user", "content": [{ "type": "text", "text": BODY_SENTINEL }] }
            ],
            "assistant_message_ids": [],
            "threaded_tool_results": [],
            "reduction_keys": [],
            "context_accounting": null
        }
    })
    .to_string();

    let capture = |capture_key: &str, attempt: i64, created_at: &str, provenance: String| {
        TimelineRenderedRequestRow {
            capture_key: capture_key.to_string(),
            request_doc_id: Some("doc-req-1".to_string()),
            request_id: Some("req-1".to_string()),
            session_id: Some("session-1".to_string()),
            capture_scope: Some("inference.1".to_string()),
            turn_index: Some(0),
            attempt: Some(attempt),
            capture_version: Some(1),
            model_name: Some("test-model".to_string()),
            source: Some("openai_chat_completions".to_string()),
            prompt_hash: Some("aa".to_string()),
            tools_hash: Some("bb".to_string()),
            provenance_json: Some(provenance),
            created_at: Some(created_at.to_string()),
            ..Default::default()
        }
    };

    build_run_timeline(RunTimelineRows {
        request: TimelineRequestRow {
            doc_id: Some("doc-req-1".to_string()),
            request_id: "req-1".to_string(),
            node_did: Some("did:test:amy".to_string()),
            agent_did: Some("amy".to_string()),
            session_id: Some("session-1".to_string()),
            content: Some("hello".to_string()),
            lifecycle_state: Some(RequestLifecycleState::Completed),
            created_at: Some("2026-08-07T12:00:00Z".to_string()),
            ..Default::default()
        },
        inference_calls: vec![TimelineInferenceCallRow {
            call_id: "call-1".to_string(),
            request_id: "req-1".to_string(),
            request_doc_id: Some("doc-req-1".to_string()),
            call_seq: 1,
            attempt: 1,
            call_state: "completed".to_string(),
            call_kind: "inference".to_string(),
            queued_at: Some("2026-08-07T12:00:01Z".to_string()),
            ..Default::default()
        }],
        rendered_requests: vec![
            capture("rendered:v1:one", 0, "2026-08-07T12:00:02Z", provenance),
            capture(
                "rendered:v1:two",
                1,
                "2026-08-07T12:00:03Z",
                format!(
                    r#"{{"manifest_version":99,"body":{body:?}}}"#,
                    body = BODY_SENTINEL
                ),
            ),
        ],
        ..Default::default()
    })
}

/// Captured bodies must never appear in any serialized output, in any
/// redaction mode — the exclusion cannot be a caller responsibility.
#[test]
fn rendered_captures_surface_as_metadata_and_bodies_never_leak() {
    let timeline = timeline_with_captures();
    for kind in [
        AdapterProjectionKind::AtifTrajectory,
        AdapterProjectionKind::OpenAiCodexRunTrace,
        AdapterProjectionKind::LangGraphStateHistory,
        AdapterProjectionKind::MultiAgentTask,
    ] {
        for mode in [
            ProjectionRedactionMode::Full,
            ProjectionRedactionMode::TrainingSafe,
            ProjectionRedactionMode::Public,
        ] {
            let envelope = build_adapter_projection(
                kind,
                &timeline,
                &ProjectionContext {
                    actor_did: None,
                    redaction_mode: mode,
                },
            );
            let serialized = serde_json::to_string(&envelope).unwrap();
            assert!(
                !serialized.contains(BODY_SENTINEL),
                "{kind:?}/{mode:?} leaked a captured body"
            );
            assert_eq!(
                envelope.rendered_captures.len(),
                2,
                "{kind:?}/{mode:?} lost capture metadata"
            );
            assert_eq!(
                envelope.rendered_captures[0].call_seq,
                Some(1),
                "{kind:?}/{mode:?} lost the admission join"
            );
            assert_eq!(
                envelope.rendered_captures[1].provenance_status,
                "unsupported_manifest"
            );
            assert_adapter_projection_matches_json_schema(&envelope);
        }
    }
}

#[test]
fn open_extension_surfaces_carry_capture_metadata() {
    let timeline = timeline_with_captures();
    let context = ProjectionContext::default();

    let atif = build_adapter_projection(AdapterProjectionKind::AtifTrajectory, &timeline, &context);
    let AdapterProjection::AtifTrajectory(trajectory) = &atif.output else {
        panic!("expected ATIF output");
    };
    let captures = trajectory
        .extra
        .as_ref()
        .and_then(|extra| extra.get("rendered_captures"))
        .and_then(Value::as_array)
        .expect("ATIF trajectory extra.rendered_captures");
    assert_eq!(captures.len(), 2);
    assert_eq!(captures[0]["capture_key"], "rendered:v1:one");

    let langgraph = build_adapter_projection(
        AdapterProjectionKind::LangGraphStateHistory,
        &timeline,
        &context,
    );
    let AdapterProjection::LangGraphStateHistory(projection) = &langgraph.output else {
        panic!("expected LangGraph output");
    };
    let captures = projection
        .values
        .get("rendered_captures")
        .and_then(Value::as_array)
        .expect("LangGraph values.rendered_captures");
    assert_eq!(captures.len(), 2);
    assert_eq!(captures[1]["provenance_status"], "unsupported_manifest");
}

fn workspace_root() -> std::path::PathBuf {
    std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("runtime CARGO_MANIFEST_DIR"),
    )
    .parent()
    .and_then(std::path::Path::parent)
    .map(std::path::Path::to_path_buf)
    .expect("workspace root")
}

fn read_adapter_projection_fixture(fixture_name: &str) -> (AdapterProjectionEnvelope, Value) {
    let path = workspace_root().join(format!(
        "crates/gents/tests/fixtures/adapter_projections/envelopes/{fixture_name}.envelope.json"
    ));
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("reading {}: {error}", path.display()));
    let value = serde_json::from_str::<Value>(&raw)
        .unwrap_or_else(|error| panic!("parsing {} as JSON: {error}", path.display()));
    let envelope = serde_json::from_value::<AdapterProjectionEnvelope>(value.clone())
        .unwrap_or_else(|error| panic!("deserializing {}: {error}", path.display()));
    (envelope, value)
}

fn assert_json_schema_valid(schema: &Value, instance: &Value, label: &str) {
    let validator = jsonschema::validator_for(schema)
        .unwrap_or_else(|error| panic!("{label} schema failed to compile: {error}"));
    let errors = validator
        .iter_errors(instance)
        .map(|error| format!("{}: {error}", error.instance_path()))
        .collect::<Vec<_>>();
    assert!(
        errors.is_empty(),
        "{label} failed JSON Schema validation:\n{}",
        errors.join("\n")
    );
}

fn assert_adapter_projection_matches_json_schema(envelope: &AdapterProjectionEnvelope) {
    let kind = envelope.output.kind();
    let envelope_value = serde_json::to_value(envelope).unwrap();
    assert_json_schema_valid(
        &adapter_projection_json_schema(kind),
        &envelope_value,
        kind.id(),
    );

    let jsonl_record_schema = adapter_projection_jsonl_record_schema(kind);
    for record in adapter_projection_jsonl_records(envelope) {
        let record_value = serde_json::to_value(&record).unwrap();
        assert_json_schema_valid(
            &jsonl_record_schema,
            &record_value,
            &format!("{} JSONL record {}", kind.id(), record.record_id),
        );
    }

    let eval_jsonl_record_schema = adapter_projection_eval_jsonl_record_schema(kind);
    for record in adapter_projection_eval_jsonl_records(envelope) {
        let record_value = serde_json::to_value(&record).unwrap();
        assert_json_schema_valid(
            &eval_jsonl_record_schema,
            &record_value,
            &format!("{} eval JSONL record {}", kind.id(), record.record_id),
        );
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ProjectionParticipant {
    node_did: Option<String>,
    agent_did: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ProjectionDelegation {
    parent_request_id: String,
    child_request_id: String,
    parent_tool_call_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ProjectionToolCall {
    tool_call_id: String,
    tool_name: String,
    status: String,
}

fn delegated_coherence_timeline() -> RunTimeline {
    build_run_timeline(RunTimelineRows {
        request: TimelineRequestRow {
            doc_id: Some("doc-req-root".to_string()),
            request_id: "req-root".to_string(),
            node_did: Some("did:test:coordinator".to_string()),
            agent_did: Some("coordinator".to_string()),
            session_id: Some("session-root".to_string()),
            content: Some("root private objective".to_string()),
            lifecycle_state: Some(RequestLifecycleState::Completed),
            created_at: Some("2026-06-05T00:00:00Z".to_string()),
            ..TimelineRequestRow::default()
        },
        requests: vec![TimelineRequestRow {
            doc_id: Some("doc-req-review".to_string()),
            request_id: "req-review".to_string(),
            node_did: Some("did:test:reviewer".to_string()),
            agent_did: Some("reviewer".to_string()),
            session_id: Some("session-review".to_string()),
            lifecycle_state: Some(RequestLifecycleState::Completed),
            caused_by_parent_request_id: Some("req-root".to_string()),
            caused_by_parent_request_doc_id: Some("doc-req-root".to_string()),
            caused_by_parent_tool_call_id: Some("call-delegate".to_string()),
            caused_by_parent_tool_call_doc_id: Some("doc-call-delegate".to_string()),
            created_at: Some("2026-06-05T00:00:03Z".to_string()),
            ..TimelineRequestRow::default()
        }],
        messages: vec![
            message_row(
                "session-root",
                Some("doc-req-root"),
                1,
                Message::assistant("root private assistant note"),
                "2026-06-05T00:00:01Z",
            ),
            message_row(
                "session-review",
                Some("doc-req-review"),
                1,
                Message::assistant("child private assistant note"),
                "2026-06-05T00:00:03.100Z",
            ),
            message_row(
                "session-review",
                Some("doc-req-review"),
                2,
                Message::Assistant {
                    request_id: None,
                    id: None,
                    content: vec![
                        gents_protocol::message::AssistantContent::Reasoning(
                            gents_protocol::message::Reasoning::new("child private reasoning"),
                        ),
                        gents_protocol::message::AssistantContent::text("child private final"),
                    ],
                },
                "2026-06-05T00:00:04Z",
            ),
            message_row(
                "session-root",
                Some("doc-req-root"),
                2,
                Message::Assistant {
                    request_id: None,
                    id: None,
                    content: vec![
                        gents_protocol::message::AssistantContent::Reasoning(
                            gents_protocol::message::Reasoning::new("root private reasoning"),
                        ),
                        gents_protocol::message::AssistantContent::text("root private final"),
                    ],
                },
                "2026-06-05T00:00:05Z",
            ),
        ],
        tool_calls: vec![
            TimelineToolCallRow {
                doc_id: Some("doc-call-delegate".to_string()),
                request_id: Some("req-root".to_string()),
                request_doc_id: Some("doc-req-root".to_string()),
                session_id: "session-root".to_string(),
                message_sequence: Some(1),
                tool_name: "delegate".to_string(),
                tool_call_id: "call-delegate".to_string(),
                args: r#"{"prompt":"delegate private args"}"#.to_string(),
                result: Some(r#"{"summary":"delegate private result"}"#.to_string()),
                status: "completed".to_string(),
                child_request_id: Some("req-review".to_string()),
                started_at: Some("2026-06-05T00:00:02Z".to_string()),
                completed_at: Some("2026-06-05T00:00:03Z".to_string()),
                ..TimelineToolCallRow::default()
            },
            TimelineToolCallRow {
                request_id: Some("req-review".to_string()),
                session_id: "session-review".to_string(),
                message_sequence: Some(1),
                tool_name: "bash".to_string(),
                tool_call_id: "call-review-check".to_string(),
                args: r#"{"cmd":"child private args"}"#.to_string(),
                result: Some("child private result".to_string()),
                status: "denied".to_string(),
                denial_reason: Some("child private denial reason".to_string()),
                selected_service_id: Some("native-shell".to_string()),
                selected_tool_name: Some("bash".to_string()),
                started_at: Some("2026-06-05T00:00:03.200Z".to_string()),
                completed_at: Some("2026-06-05T00:00:03.300Z".to_string()),
                ..TimelineToolCallRow::default()
            },
        ],
        ..RunTimelineRows::default()
    })
}

fn build_all_adapter_projections(
    timeline: &RunTimeline,
    redaction_mode: ProjectionRedactionMode,
) -> Vec<AdapterProjectionEnvelope> {
    let context = ProjectionContext {
        actor_did: Some("did:test:projection-reader".to_string()),
        redaction_mode,
    };
    [
        AdapterProjectionKind::OpenAiCodexRunTrace,
        AdapterProjectionKind::LangGraphStateHistory,
        AdapterProjectionKind::MultiAgentTask,
    ]
    .into_iter()
    .map(|kind| build_adapter_projection(kind, timeline, &context))
    .collect()
}

fn projection_participants(
    envelope: &AdapterProjectionEnvelope,
) -> BTreeSet<ProjectionParticipant> {
    match &envelope.output {
        AdapterProjection::AtifTrajectory(projection) => participant(
            projection
                .agent
                .extra
                .as_ref()
                .and_then(|extra| extra.get("node_did"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            projection
                .agent
                .extra
                .as_ref()
                .and_then(|extra| extra.get("agent_did"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
        )
        .into_iter()
        .collect(),
        AdapterProjection::OpenAiCodexRunTrace(projection) => projection
            .items
            .iter()
            .filter_map(|item| match item {
                OpenAiCodexTraceItem::Request {
                    node_did,
                    agent_did,
                    ..
                } => participant(node_did.clone(), agent_did.clone()),
                _ => None,
            })
            .collect(),
        AdapterProjection::LangGraphStateHistory(projection) => projection
            .nodes
            .iter()
            .filter(|node| node.kind == "request")
            .filter_map(|node| participant(node.node_did.clone(), node.agent_did.clone()))
            .collect(),
        AdapterProjection::MultiAgentTask(projection) => projection
            .participants
            .iter()
            .filter_map(|participant| {
                self::participant(participant.node_did.clone(), participant.agent_did.clone())
            })
            .collect(),
    }
}

fn participant(
    node_did: Option<String>,
    agent_did: Option<String>,
) -> Option<ProjectionParticipant> {
    if node_did.is_none() && agent_did.is_none() {
        return None;
    }
    Some(ProjectionParticipant {
        node_did,
        agent_did,
    })
}

#[test]
fn canonical_assistant_message_drives_final_output_across_adapters() {
    let timeline = build_run_timeline(RunTimelineRows {
        request: TimelineRequestRow {
            doc_id: Some("doc-root".to_string()),
            request_id: "req-root".to_string(),
            session_id: Some("session-root".to_string()),
            content: Some("question".to_string()),
            created_at: Some("2026-06-05T00:00:00Z".to_string()),
            ..Default::default()
        },
        requests: vec![TimelineRequestRow {
            doc_id: Some("doc-root".to_string()),
            request_id: "req-root".to_string(),
            session_id: Some("session-root".to_string()),
            ..Default::default()
        }],
        messages: vec![message_row(
            "session-root",
            Some("doc-root"),
            2,
            Message::assistant("final durable answer"),
            "2026-06-05T00:00:02Z",
        )],
        ..Default::default()
    });

    let context = ProjectionContext::default();
    let atif = build_adapter_projection(AdapterProjectionKind::AtifTrajectory, &timeline, &context);
    let AdapterProjection::AtifTrajectory(atif) = atif.output else {
        panic!("ATIF projection");
    };
    assert!(atif
        .steps
        .iter()
        .any(|step| step.message == "final durable answer"));
    assert!(!atif.steps.iter().any(|step| step.message.trim().is_empty()));

    let codex = build_adapter_projection(
        AdapterProjectionKind::OpenAiCodexRunTrace,
        &timeline,
        &context,
    );
    let AdapterProjection::OpenAiCodexRunTrace(codex) = codex.output else {
        panic!("Codex projection");
    };
    assert!(codex.items.iter().any(|item| {
        matches!(item, OpenAiCodexTraceItem::Message { content, .. } if content == "final durable answer")
    }));

    let langgraph = build_adapter_projection(
        AdapterProjectionKind::LangGraphStateHistory,
        &timeline,
        &context,
    );
    assert_eq!(
        langgraph.provenance.source_version_status,
        ProjectionSourceVersionStatus::CurrentStateCapturedOnly
    );
    let AdapterProjection::LangGraphStateHistory(langgraph) = langgraph.output else {
        panic!("LangGraph projection");
    };
    assert_eq!(
        langgraph.values.get("final_output"),
        Some(&json!("final durable answer"))
    );
}

#[test]
fn provenance_without_source_version_status_is_rejected() {
    let error = serde_json::from_value::<ProjectionProvenance>(json!({
        "runtime": "gents",
        "source_projection_id": "run_timeline",
        "source_projection_version": "v1",
    }))
    .expect_err("provenance without source_version_status must fail closed");
    assert!(error.to_string().contains("source_version_status"));
}

#[test]
fn canonical_message_output_has_no_synthetic_response_item() {
    let timeline = build_run_timeline(RunTimelineRows {
        request: TimelineRequestRow {
            doc_id: Some("doc-root".to_string()),
            request_id: "req-root".to_string(),
            session_id: Some("session-root".to_string()),
            content: Some("question".to_string()),
            created_at: Some("2026-06-05T00:00:00Z".to_string()),
            ..Default::default()
        },
        messages: vec![message_row(
            "session-root",
            Some("doc-root"),
            1,
            Message::assistant("older assistant output"),
            "2026-06-05T00:00:01Z",
        )],
        ..Default::default()
    });

    let codex = build_adapter_projection(
        AdapterProjectionKind::OpenAiCodexRunTrace,
        &timeline,
        &ProjectionContext::default(),
    );
    let AdapterProjection::OpenAiCodexRunTrace(codex) = codex.output else {
        panic!("Codex projection");
    };
    assert!(codex.items.iter().any(|item| {
        matches!(item, OpenAiCodexTraceItem::Message { content, .. } if content == "older assistant output")
    }));

    let langgraph = build_adapter_projection(
        AdapterProjectionKind::LangGraphStateHistory,
        &timeline,
        &ProjectionContext::default(),
    );
    let AdapterProjection::LangGraphStateHistory(langgraph) = langgraph.output else {
        panic!("LangGraph projection");
    };
    assert_eq!(
        langgraph.values.get("final_output"),
        Some(&json!("older assistant output"))
    );
}

#[test]
fn public_projection_masks_rendered_request_capture_locator() {
    let timeline = build_run_timeline(RunTimelineRows {
        request: TimelineRequestRow {
            doc_id: Some("doc-root".to_string()),
            request_id: "req-root".to_string(),
            session_id: Some("session-root".to_string()),
            ..Default::default()
        },
        rendered_request_refs: vec![TimelineRenderedRequestRef {
            doc_id: "private-rendered-request-doc".to_string(),
            request_doc_id: "doc-root".to_string(),
            request_commit_cid: "bafy-request-commit".to_string(),
        }],
        ..Default::default()
    });

    let full = build_adapter_projection(
        AdapterProjectionKind::OpenAiCodexRunTrace,
        &timeline,
        &ProjectionContext::default(),
    );
    assert_eq!(
        full.provenance.rendered_request_refs[0].capture_doc_id,
        "private-rendered-request-doc"
    );

    let public = build_adapter_projection(
        AdapterProjectionKind::OpenAiCodexRunTrace,
        &timeline,
        &ProjectionContext {
            actor_did: None,
            redaction_mode: ProjectionRedactionMode::Public,
        },
    );
    validate_adapter_projection_contract(&public).unwrap();
    let reference = &public.provenance.rendered_request_refs[0];
    assert_eq!(reference.capture_doc_id, "[redacted]");
    assert_eq!(reference.request_doc_id, "doc-root");
    assert_eq!(reference.request_commit_cid, "bafy-request-commit");
    assert!(!serde_json::to_string(&public)
        .unwrap()
        .contains("private-rendered-request-doc"));
}

#[test]
fn compaction_is_visible_without_fabricating_external_messages() {
    let timeline = build_run_timeline(RunTimelineRows {
        request: TimelineRequestRow {
            doc_id: Some("doc-root".to_string()),
            request_id: "req-root".to_string(),
            session_id: Some("session-root".to_string()),
            created_at: Some("2026-06-05T00:00:00Z".to_string()),
            ..Default::default()
        },
        requests: vec![TimelineRequestRow {
            doc_id: Some("doc-root".to_string()),
            request_id: "req-root".to_string(),
            session_id: Some("session-root".to_string()),
            ..Default::default()
        }],
        compactions: vec![crate::observe::run_timeline::rows::TimelineCompactionRow {
            compaction_key: "session-root:1".to_string(),
            request_id: Some("req-root".to_string()),
            request_doc_id: Some("doc-root".to_string()),
            session_id: "session-root".to_string(),
            sequence: 1,
            summary: "compact checkpoint".to_string(),
            messages_compacted: 6,
            original_tokens: 700,
            compacted_tokens: 100,
            created_at: Some("2026-06-05T00:00:01Z".to_string()),
            ..Default::default()
        }],
        ..Default::default()
    });
    let context = ProjectionContext::default();

    let langgraph = build_adapter_projection(
        AdapterProjectionKind::LangGraphStateHistory,
        &timeline,
        &context,
    );
    let AdapterProjection::LangGraphStateHistory(langgraph) = langgraph.output else {
        panic!("LangGraph projection");
    };
    assert!(langgraph.nodes.iter().any(|node| {
        node.id == "compaction:session-root:1"
            && node.kind == "compaction"
            && node.content.as_deref() == Some("compact checkpoint")
    }));

    let atif = build_adapter_projection(AdapterProjectionKind::AtifTrajectory, &timeline, &context);
    let AdapterProjection::AtifTrajectory(atif) = atif.output else {
        panic!("ATIF projection");
    };
    assert_eq!(
        atif.final_metrics
            .and_then(|metrics| metrics.extra)
            .and_then(|extra| extra.get("compaction_count").cloned()),
        Some(json!(1))
    );
}

fn projection_delegations(envelope: &AdapterProjectionEnvelope) -> BTreeSet<ProjectionDelegation> {
    match &envelope.output {
        AdapterProjection::AtifTrajectory(projection) => projection
            .steps
            .iter()
            .flat_map(|step| {
                step.tool_calls
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .map(move |tool| (step, tool))
            })
            .filter_map(|(step, tool)| {
                let extra = tool.extra.as_ref()?;
                Some(ProjectionDelegation {
                    parent_request_id: step
                        .extra
                        .as_ref()
                        .and_then(|extra| extra.get("request_id"))
                        .and_then(Value::as_str)?
                        .to_string(),
                    child_request_id: extra.get("child_request_id")?.as_str()?.to_string(),
                    parent_tool_call_id: Some(tool.tool_call_id.clone()),
                })
            })
            .collect(),
        AdapterProjection::OpenAiCodexRunTrace(projection) => projection
            .items
            .iter()
            .filter_map(|item| match item {
                OpenAiCodexTraceItem::ToolCall {
                    id,
                    request_id,
                    child_run_id,
                    ..
                } => Some(ProjectionDelegation {
                    parent_request_id: request_id.clone()?,
                    child_request_id: child_run_id.clone()?,
                    parent_tool_call_id: Some(id.clone()),
                }),
                _ => None,
            })
            .collect(),
        AdapterProjection::LangGraphStateHistory(projection) => projection
            .tasks
            .iter()
            .filter_map(|task| {
                Some(ProjectionDelegation {
                    parent_request_id: task.request_id.clone()?,
                    child_request_id: task.child_request_id.clone()?,
                    parent_tool_call_id: Some(task.id.clone()),
                })
            })
            .collect(),
        AdapterProjection::MultiAgentTask(projection) => projection
            .delegations
            .iter()
            .map(|delegation| ProjectionDelegation {
                parent_request_id: delegation.parent_request_id.clone(),
                child_request_id: delegation.child_request_id.clone(),
                parent_tool_call_id: delegation.parent_tool_call_id.clone(),
            })
            .collect(),
    }
}

fn projection_tool_calls(envelope: &AdapterProjectionEnvelope) -> BTreeSet<ProjectionToolCall> {
    match &envelope.output {
        AdapterProjection::AtifTrajectory(projection) => projection
            .steps
            .iter()
            .flat_map(|step| step.tool_calls.as_deref().unwrap_or_default())
            .map(|tool| ProjectionToolCall {
                tool_call_id: tool.tool_call_id.clone(),
                tool_name: tool.function_name.clone(),
                status: tool
                    .extra
                    .as_ref()
                    .and_then(|extra| extra.get("status"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            })
            .collect(),
        AdapterProjection::OpenAiCodexRunTrace(projection) => projection
            .items
            .iter()
            .filter_map(|item| match item {
                OpenAiCodexTraceItem::ToolCall {
                    id, name, status, ..
                } => Some(ProjectionToolCall {
                    tool_call_id: id.clone(),
                    tool_name: name.clone(),
                    status: status.clone(),
                }),
                _ => None,
            })
            .collect(),
        AdapterProjection::LangGraphStateHistory(projection) => projection
            .tasks
            .iter()
            .map(|task| ProjectionToolCall {
                tool_call_id: task.id.clone(),
                tool_name: task.name.clone(),
                status: task.status.clone(),
            })
            .collect(),
        AdapterProjection::MultiAgentTask(projection) => projection
            .tool_events
            .iter()
            .map(|event| ProjectionToolCall {
                tool_call_id: event.id.clone(),
                tool_name: event.tool_name.clone(),
                status: event.status.clone(),
            })
            .collect(),
    }
}

fn projection_terminal_status(envelope: &AdapterProjectionEnvelope) -> Option<String> {
    match &envelope.output {
        AdapterProjection::AtifTrajectory(projection) => projection
            .final_metrics
            .as_ref()
            .and_then(|metrics| metrics.extra.as_ref())
            .and_then(|extra| extra.get("lifecycle_state"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        AdapterProjection::OpenAiCodexRunTrace(projection) => projection.status.clone(),
        AdapterProjection::LangGraphStateHistory(projection) => projection
            .values
            .get("status")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        AdapterProjection::MultiAgentTask(projection) => projection.status.clone(),
    }
}

#[test]
fn adapter_projections_are_coherent_for_delegated_timeline() {
    let timeline = delegated_coherence_timeline();
    let full = build_all_adapter_projections(&timeline, ProjectionRedactionMode::Full);
    let expected_participants = BTreeSet::from([
        ProjectionParticipant {
            node_did: Some("did:test:coordinator".to_string()),
            agent_did: Some("coordinator".to_string()),
        },
        ProjectionParticipant {
            node_did: Some("did:test:reviewer".to_string()),
            agent_did: Some("reviewer".to_string()),
        },
    ]);
    let expected_delegations = BTreeSet::from([ProjectionDelegation {
        parent_request_id: "req-root".to_string(),
        child_request_id: "req-review".to_string(),
        parent_tool_call_id: Some("call-delegate".to_string()),
    }]);
    let expected_tool_calls = BTreeSet::from([
        ProjectionToolCall {
            tool_call_id: "call-delegate".to_string(),
            tool_name: "delegate".to_string(),
            status: "completed".to_string(),
        },
        ProjectionToolCall {
            tool_call_id: "call-review-check".to_string(),
            tool_name: "bash".to_string(),
            status: "denied".to_string(),
        },
    ]);

    for envelope in &full {
        validate_adapter_projection_contract(envelope).unwrap();
        assert_adapter_projection_matches_json_schema(envelope);
        assert_eq!(
            projection_participants(envelope),
            expected_participants,
            "{} participant identities drifted from the shared timeline",
            envelope.projection_id
        );
        assert_eq!(
            projection_delegations(envelope),
            expected_delegations,
            "{} delegation shape drifted from the shared timeline",
            envelope.projection_id
        );
        assert_eq!(
            projection_tool_calls(envelope),
            expected_tool_calls,
            "{} tool calls drifted from the shared timeline",
            envelope.projection_id
        );
        assert_eq!(
            projection_terminal_status(envelope).as_deref(),
            Some("completed"),
            "{} terminal status drifted from the shared timeline",
            envelope.projection_id
        );
    }

    let sensitive_literals = [
        "root private objective",
        "root private assistant note",
        "delegate private args",
        "delegate private result",
        "child private assistant note",
        "child private args",
        "child private result",
        "child private denial reason",
        "child private final",
        "child private reasoning",
        "root private final",
        "root private reasoning",
    ];
    let full_serialized = serde_json::to_string(&full).unwrap();
    for literal in sensitive_literals {
        assert!(
            full_serialized.contains(literal),
            "full projections should retain sensitive literal {literal:?}"
        );
    }

    for (mode, marker) in [
        (
            ProjectionRedactionMode::TrainingSafe,
            "[training_safe_redacted]",
        ),
        (ProjectionRedactionMode::Public, "[redacted]"),
    ] {
        let redacted = build_all_adapter_projections(&timeline, mode);
        for envelope in &redacted {
            validate_adapter_projection_contract(envelope).unwrap();
            assert_adapter_projection_matches_json_schema(envelope);
            assert_eq!(
                projection_participants(envelope),
                expected_participants,
                "{} participant identities changed under {mode:?} redaction",
                envelope.projection_id
            );
            assert_eq!(
                projection_delegations(envelope),
                expected_delegations,
                "{} delegation shape changed under {mode:?} redaction",
                envelope.projection_id
            );
            assert_eq!(
                projection_tool_calls(envelope),
                expected_tool_calls,
                "{} tool calls changed under {mode:?} redaction",
                envelope.projection_id
            );
            assert_eq!(
                projection_terminal_status(envelope).as_deref(),
                Some("completed"),
                "{} terminal status changed under {mode:?} redaction",
                envelope.projection_id
            );
        }

        let serialized = serde_json::to_string(&redacted).unwrap();
        assert!(
            serialized.contains(marker),
            "{mode:?} projections should carry redaction markers"
        );
        for literal in sensitive_literals {
            assert!(
                !serialized.contains(literal),
                "{mode:?} projections leaked sensitive literal {literal:?}"
            );
        }
    }
}

#[test]
fn atif_projection_emits_a_schema_valid_native_harbor_document() {
    let timeline = delegated_coherence_timeline();
    let envelope = build_adapter_projection(
        AdapterProjectionKind::AtifTrajectory,
        &timeline,
        &ProjectionContext::default(),
    );

    validate_adapter_projection_contract(&envelope).unwrap();
    assert_adapter_projection_matches_json_schema(&envelope);

    let native = adapter_projection_native_json(&envelope);
    assert_eq!(
        native.get("schema_version").and_then(Value::as_str),
        Some(ATIF_SCHEMA_VERSION)
    );
    assert!(native.get("projection_id").is_none());
    assert_json_schema_valid(
        &adapter_projection_native_json_schema(AdapterProjectionKind::AtifTrajectory),
        &native,
        "ATIF native JSON",
    );
}

#[test]
fn builds_three_adapter_shapes_from_one_timeline_with_redaction() {
    let timeline = build_run_timeline(RunTimelineRows {
        request: TimelineRequestRow {
            doc_id: Some("doc-req-1".to_string()),
            request_id: "req-1".to_string(),
            node_did: Some("did:test:root".to_string()),
            agent_did: Some("root".to_string()),
            session_id: Some("session-1".to_string()),
            content: Some("sensitive prompt".to_string()),
            lifecycle_state: Some(RequestLifecycleState::Completed),
            created_at: Some("2026-06-05T00:00:00Z".to_string()),
            ..TimelineRequestRow::default()
        },
        requests: vec![TimelineRequestRow {
            doc_id: Some("doc-child-1".to_string()),
            request_id: "child-1".to_string(),
            node_did: Some("did:test:child".to_string()),
            agent_did: Some("child".to_string()),
            session_id: Some("session-1".to_string()),
            lifecycle_state: Some(RequestLifecycleState::Completed),
            caused_by_parent_request_id: Some("req-1".to_string()),
            caused_by_parent_request_doc_id: Some("doc-req-1".to_string()),
            caused_by_parent_tool_call_id: Some("call-child".to_string()),
            caused_by_parent_tool_call_doc_id: Some("doc-call-child".to_string()),
            created_at: Some("2026-06-05T00:00:03Z".to_string()),
            ..TimelineRequestRow::default()
        }],
        messages: vec![message_row(
            "session-1",
            Some("doc-req-1"),
            1,
            Message::assistant("sensitive assistant text"),
            "2026-06-05T00:00:01Z",
        )],
        tool_calls: vec![TimelineToolCallRow {
            doc_id: Some("doc-call-child".to_string()),
            request_id: Some("req-1".to_string()),
            request_doc_id: Some("doc-req-1".to_string()),
            session_id: "session-1".to_string(),
            message_sequence: Some(1),
            tool_name: "delegate".to_string(),
            tool_call_id: "call-child".to_string(),
            args: "{\"prompt\":\"secret\"}".to_string(),
            result: Some("{\"ok\":true}".to_string()),
            status: "completed".to_string(),
            child_request_id: Some("child-1".to_string()),
            started_at: Some("2026-06-05T00:00:02Z".to_string()),
            completed_at: Some("2026-06-05T00:00:03Z".to_string()),
            ..TimelineToolCallRow::default()
        }],
        ..RunTimelineRows::default()
    });
    let context = ProjectionContext {
        actor_did: Some("did:test:viewer".to_string()),
        redaction_mode: ProjectionRedactionMode::Public,
    };

    let codex = build_adapter_projection(
        AdapterProjectionKind::OpenAiCodexRunTrace,
        &timeline,
        &context,
    );
    let langgraph = build_adapter_projection(
        AdapterProjectionKind::LangGraphStateHistory,
        &timeline,
        &context,
    );
    let multi =
        build_adapter_projection(AdapterProjectionKind::MultiAgentTask, &timeline, &context);

    for kind in [
        AdapterProjectionKind::OpenAiCodexRunTrace,
        AdapterProjectionKind::LangGraphStateHistory,
        AdapterProjectionKind::MultiAgentTask,
    ] {
        let envelope_schema = adapter_projection_json_schema(kind);
        assert_eq!(
            envelope_schema
                .pointer("/properties/projection_id/const")
                .and_then(Value::as_str),
            Some(kind.id())
        );
        assert_eq!(
            envelope_schema
                .pointer("/properties/output/properties/adapter/const")
                .and_then(Value::as_str),
            Some(kind.id())
        );

        let jsonl_schema = adapter_projection_jsonl_record_schema(kind);
        assert_eq!(
            jsonl_schema
                .pointer("/properties/projection_id/const")
                .and_then(Value::as_str),
            Some(kind.id())
        );
        assert!(jsonl_schema.pointer("/properties/record_kind").is_some());
    }

    assert_eq!(codex.projection_id, "openai_codex_run_trace");
    assert_eq!(langgraph.projection_id, "langgraph_state_history");
    assert_eq!(multi.projection_id, "multi_agent_task");
    validate_adapter_projection_contract(&codex).unwrap();
    validate_adapter_projection_contract(&langgraph).unwrap();
    validate_adapter_projection_contract(&multi).unwrap();
    assert_adapter_projection_matches_json_schema(&codex);
    assert_adapter_projection_matches_json_schema(&langgraph);
    assert_adapter_projection_matches_json_schema(&multi);

    let codex_records = adapter_projection_jsonl_records(&codex);
    assert!(!codex_records.is_empty());
    assert_eq!(codex_records[0].projection_id, "openai_codex_run_trace");
    assert_eq!(codex_records[0].source_request_id, "req-1");
    assert_eq!(codex_records[0].record_kind, "openai_codex_trace_item");

    let mut invalid = multi.clone();
    invalid.projection_id.clear();
    let error = validate_adapter_projection_contract(&invalid).unwrap_err();
    assert!(error
        .violations
        .iter()
        .any(|violation| violation == "projection_id is required"));

    assert!(!serde_json::to_string(&codex)
        .unwrap()
        .contains("sensitive prompt"));
    assert!(serde_json::to_string(&langgraph)
        .unwrap()
        .contains("child_request"));
    assert!(serde_json::to_string(&multi)
        .unwrap()
        .contains("\"role\":\"delegate\""));
}

#[test]
fn external_contract_fixtures_validate_without_runtime_dependencies() {
    let cases: &[(AdapterProjectionKind, &str, &[&str])] = &[
        (
            AdapterProjectionKind::AtifTrajectory,
            "atif_trajectory",
            &["atif_agent", "atif_step", "atif_final_metrics"],
        ),
        (
            AdapterProjectionKind::OpenAiCodexRunTrace,
            "openai_codex_run_trace",
            &["openai_codex_trace_item"],
        ),
        (
            AdapterProjectionKind::LangGraphStateHistory,
            "langgraph_state_history",
            &[
                "langgraph_values",
                "langgraph_node",
                "langgraph_edge",
                "langgraph_task",
            ],
        ),
        (
            AdapterProjectionKind::MultiAgentTask,
            "multi_agent_task",
            &[
                "multi_agent_participant",
                "multi_agent_message",
                "multi_agent_delegation",
                "multi_agent_tool_event",
            ],
        ),
    ];

    for (kind, fixture_name, expected_record_kinds) in cases {
        let (envelope, fixture_value) = read_adapter_projection_fixture(fixture_name);
        assert_eq!(envelope.projection_id, kind.id());
        assert_eq!(envelope.output.kind(), *kind);
        validate_adapter_projection_contract(&envelope)
            .unwrap_or_else(|error| panic!("{fixture_name} failed contract: {error}"));
        assert_json_schema_valid(
            &adapter_projection_json_schema(*kind),
            &fixture_value,
            fixture_name,
        );

        let round_trip = serde_json::to_value(&envelope).unwrap();
        assert_eq!(
            round_trip, fixture_value,
            "{fixture_name} fixture drifted from adapter DTO serialization"
        );

        let allowed_record_kinds = adapter_projection_jsonl_record_schema(*kind)
            .pointer("/properties/record_kind/enum")
            .and_then(Value::as_array)
            .expect("JSONL record kind enum")
            .iter()
            .map(|value| value.as_str().expect("string record kind").to_string())
            .collect::<std::collections::BTreeSet<_>>();
        let records = adapter_projection_jsonl_records(&envelope);
        assert!(
            !records.is_empty(),
            "{fixture_name} fixture should produce JSONL records"
        );

        let mut observed_record_kinds = std::collections::BTreeSet::new();
        for (index, record) in records.iter().enumerate() {
            assert_eq!(record.projection_id, kind.id());
            assert_eq!(record.projection_version, ADAPTER_PROJECTION_VERSION);
            assert_eq!(record.source_request_id, envelope.source_request_id);
            assert_eq!(record.record_index, index);
            assert!(
                record.value.is_object(),
                "{fixture_name} JSONL value must be an object: {record:#?}"
            );
            assert!(
                allowed_record_kinds.contains(&record.record_kind),
                "{fixture_name} produced unsupported JSONL record kind {}",
                record.record_kind
            );
            assert_json_schema_valid(
                &adapter_projection_jsonl_record_schema(*kind),
                &serde_json::to_value(record).unwrap(),
                &format!("{fixture_name} JSONL record {}", record.record_id),
            );
            observed_record_kinds.insert(record.record_kind.clone());
        }
        for expected in *expected_record_kinds {
            assert!(
                observed_record_kinds.contains(*expected),
                "{fixture_name} missing expected JSONL record kind {expected}"
            );
        }

        let eval_records = adapter_projection_eval_jsonl_records(&envelope);
        assert!(
            !eval_records.is_empty(),
            "{fixture_name} fixture should produce eval JSONL records"
        );
        for (index, record) in eval_records.iter().enumerate() {
            assert_eq!(record.projection_id, kind.id());
            assert_eq!(record.record_index, index);
            assert_json_schema_valid(
                &adapter_projection_eval_jsonl_record_schema(*kind),
                &serde_json::to_value(record).unwrap(),
                &format!("{fixture_name} eval JSONL record {}", record.record_id),
            );
        }
    }
}

#[nuclei::test]
async fn an_agent_new_row_links_the_request_it_caused() {
    use gents_toolcalls::call::lifecycle::admission_fixture::{
        published_session_message, PublishedAdmissionOptions,
    };
    let message = published_session_message(PublishedAdmissionOptions {
        name: "timeline-caused-request".to_owned(),
        real_identity: true,
        await_mode: gents_protocol::tool_call::AwaitMode::Background,
        composition: gents_automation::lifecycle_hooks::composition(),
        ..Default::default()
    })
    .await
    .unwrap();
    let node = message.admission.node.clone();
    let access = &message.admission.client;
    let caller_request_id =
        gents_session::request::binding::load_agent_request_by_doc_id_with_access(
            access,
            message.admission.tool.request_doc_id().unwrap(),
        )
        .await
        .unwrap()
        .unwrap()
        .request_id;
    let child = access.execute(&format!(
        r#"{{ AgentRequest(filter: {{_docID: {{_eq: "{}"}}}}, limit: 2) {{_docID node_did requester_did agent_did session_doc_id}} }}"#,
        gents_store::graphql::escape_graphql_string(&message.caused_request_doc_id),
    )).await.unwrap();
    let [child] = child["data"]["AgentRequest"].as_array().unwrap().as_slice() else {
        panic!("the User owning the Node and Agent must observe the caused request: {child}");
    };
    let agent = message
        .admission
        .tool
        .access()
        .unwrap()
        .actor_did()
        .unwrap();
    assert_eq!(child["node_did"], message.admission.node_did);
    assert_eq!(child["requester_did"], agent);
    assert_eq!(child["agent_did"], agent);
    let session_doc = child["session_doc_id"]
        .as_str()
        .expect("caused request session");
    let session = access.execute(&format!(
        r#"{{ AgentSession(filter: {{_docID: {{_eq: "{}"}}}}, limit: 2) {{_docID node_did requester_did agent_did}} }}"#,
        gents_store::graphql::escape_graphql_string(session_doc),
    )).await.unwrap();
    let [session] = session["data"]["AgentSession"]
        .as_array()
        .unwrap()
        .as_slice()
    else {
        panic!("the User owning the Node and Agent must observe the caused session: {session}");
    };
    assert_eq!(session["_docID"], session_doc);
    assert_eq!(session["node_did"], message.admission.node_did);
    assert_eq!(session["requester_did"], agent);
    assert_eq!(session["agent_did"], agent);
    let tool_call_id = message.admission.tool.tool_call_id().to_owned();
    let rows =
        crate::observe::run_timeline_fetch::load_run_timeline_rows(access, &caller_request_id)
            .await
            .unwrap();
    let row = rows
        .tool_calls
        .iter()
        .find(|row| row.tool_call_id == tool_call_id)
        .expect("agent_new row in the timeline");
    assert_eq!(
        row.child_request_id.as_deref(),
        Some(message.caused_request_id.as_str())
    );

    let timeline = crate::observe::run_timeline::build::build_run_timeline(rows);
    let envelope = build_adapter_projection(
        AdapterProjectionKind::AtifTrajectory,
        &timeline,
        &ProjectionContext::default(),
    );
    assert!(
        projection_delegations(&envelope).contains(&ProjectionDelegation {
            parent_request_id: caller_request_id,
            child_request_id: message.caused_request_id.clone(),
            parent_tool_call_id: Some(tool_call_id),
        })
    );
    node.shutdown().await.expect("node shutdown");
    std::fs::remove_dir_all(&message.admission.path).unwrap();
}

const FIXTURE_ROOT_ENV: &str = "GENTS_ADAPTER_INTEROP_FIXTURES";

#[test]
#[ignore = "external interop: set GENTS_ADAPTER_INTEROP_FIXTURES and pass --ignored"]
fn external_adapter_projection_fixtures_validate_against_contracts() -> Result<()> {
    let root = std::env::var_os(FIXTURE_ROOT_ENV)
        .map(PathBuf::from)
        .map(resolve_fixture_root)
        .context(
            "set GENTS_ADAPTER_INTEROP_FIXTURES to an adapter fixture path and pass --ignored to run external adapter fixture validation",
        )?;
    let files = collect_json_files(&root)?;
    anyhow::ensure!(
        !files.is_empty(),
        "{FIXTURE_ROOT_ENV}={} did not contain JSON fixture files",
        root.display()
    );

    for path in files {
        validate_external_fixture_file(&path)?;
    }
    Ok(())
}

fn resolve_fixture_root(root: PathBuf) -> PathBuf {
    if root.exists() || root.is_absolute() {
        return root;
    }
    std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("runtime CARGO_MANIFEST_DIR"),
    )
    .join("../..")
    .join(root)
}

fn validate_external_fixture_file(path: &Path) -> Result<()> {
    let raw =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let value = serde_json::from_str::<Value>(&raw)
        .with_context(|| format!("parsing {} as JSON", path.display()))?;
    let envelope_value = value
        .get("envelope")
        .cloned()
        .unwrap_or_else(|| value.clone());
    let envelope = serde_json::from_value::<AdapterProjectionEnvelope>(envelope_value.clone())
        .with_context(|| {
            format!(
                "deserializing adapter projection envelope in {}",
                path.display()
            )
        })?;
    validate_adapter_projection_contract(&envelope).with_context(|| {
        format!(
            "validating adapter projection contract in {}",
            path.display()
        )
    })?;

    let kind = envelope.output.kind();
    assert_fixture_json_schema_valid(
        &adapter_projection_json_schema(kind),
        &envelope_value,
        &format!("{} envelope {}", kind.id(), path.display()),
    )?;

    let jsonl_schema = adapter_projection_jsonl_record_schema(kind);
    let jsonl_records = adapter_projection_jsonl_records(&envelope);
    anyhow::ensure!(
        !jsonl_records.is_empty(),
        "{} produced no adapter JSONL records",
        path.display()
    );
    for record in &jsonl_records {
        assert_fixture_json_schema_valid(
            &jsonl_schema,
            &serde_json::to_value(record)?,
            &format!("{} JSONL record {}", path.display(), record.record_id),
        )?;
    }

    let eval_schema = adapter_projection_eval_jsonl_record_schema(kind);
    let eval_records = adapter_projection_eval_jsonl_records(&envelope);
    anyhow::ensure!(
        !eval_records.is_empty(),
        "{} produced no eval JSONL records",
        path.display()
    );
    for record in &eval_records {
        assert_fixture_json_schema_valid(
            &eval_schema,
            &serde_json::to_value(record)?,
            &format!("{} eval JSONL record {}", path.display(), record.record_id),
        )?;
    }

    Ok(())
}

fn assert_fixture_json_schema_valid(schema: &Value, instance: &Value, label: &str) -> Result<()> {
    let validator =
        jsonschema::validator_for(schema).with_context(|| format!("compiling {label} schema"))?;
    let errors = validator
        .iter_errors(instance)
        .map(|error| format!("{}: {error}", error.instance_path()))
        .collect::<Vec<_>>();
    anyhow::ensure!(
        errors.is_empty(),
        "{label} failed JSON Schema validation:\n{}",
        errors.join("\n")
    );
    Ok(())
}

fn collect_json_files(root: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    collect_json_files_into(root, &mut files)?;
    files.sort();
    Ok(files)
}

#[test]
fn a_redacted_conversation_keeps_its_structure_and_none_of_a_tool_calls_arguments() {
    let message = json!({
        "role": "assistant",
        "content": [
            {"type": "text", "text": "private answer"},
            {
                "type": "tool_use",
                "id": "call-1",
                "name": "lookup",
                "input": {"name": "private person", "id": "private key", "nested": [{"type": "private kind"}]}
            }
        ]
    });
    let redacted = redact_conversation(message, ProjectionRedactionMode::TrainingSafe);
    assert_eq!(
        redacted,
        json!({
            "role": "assistant",
            "content": [
                {"type": "text", "text": "[training_safe_redacted]"},
                {
                    "type": "tool_use",
                    "id": "call-1",
                    "name": "lookup",
                    "input": {
                        "name": "[training_safe_redacted]",
                        "id": "[training_safe_redacted]",
                        "nested": [{"type": "[training_safe_redacted]"}]
                    }
                }
            ]
        })
    );
}

fn collect_json_files_into(path: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    if path.is_file() {
        if path.extension().and_then(|ext| ext.to_str()) == Some("json")
            && !is_gents_export_file(path)
        {
            files.push(path.to_path_buf());
        }
        return Ok(());
    }
    anyhow::ensure!(
        path.is_dir(),
        "adapter interop fixture path is neither file nor directory: {}",
        path.display()
    );
    for entry in std::fs::read_dir(path).with_context(|| format!("reading {}", path.display()))? {
        let entry = entry?;
        if entry.file_name() == "gents-exports" {
            continue;
        }
        collect_json_files_into(&entry.path(), files)?;
    }
    Ok(())
}

fn is_gents_export_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.contains(".gents."))
}
