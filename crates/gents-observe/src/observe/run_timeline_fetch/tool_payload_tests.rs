use super::event_loaders::{resolve_tool_payloads, ToolLifecycleObservation};
use crate::observe::run_timeline::rows::{TimelineMessageRow, TimelineToolCallRow};
use gents_protocol::message::{AssistantContent, Message, ToolCall, ToolFunction};
use gents_protocol::output::{
    MessageBlock, MessagePublication, MessageRole, OutputOutcome, PayloadRef, TranscriptMessage,
};

fn admitted() -> (ToolLifecycleObservation, TimelineMessageRow) {
    let arguments = serde_json::json!({"command": "echo checked"});
    let header = TranscriptMessage {
        native_request_id: None,
        message_key: "accept".into(),
        session_id: "session".into(),
        node_did: "did:test:agent".into(),
        requester_did: None,
        request_doc_id: Some("request-physical".into()),
        publication: MessagePublication::RequestExecution {
            execution_generation: "generation".into(),
        },
        outcome: OutputOutcome::Complete,
        sequence: 3,
        role: MessageRole::Assistant,
        native_id: None,
        created_at: "2026-09-21T00:00:00Z".into(),
        blocks: vec![MessageBlock::ToolCall {
            tool_call_doc_id: "tool-physical".into(),
            id: "native-call".into(),
            call_id: None,
            name: "bash".into(),
            arguments: PayloadRef {
                close_doc_id: "close".into(),
                stream: 0,
            },
            signature: None,
            additional_params: None,
        }],
    };
    let native = Message::Assistant {
        request_id: None,
        id: None,
        content: vec![AssistantContent::ToolCall(ToolCall::new(
            "native-call".into(),
            ToolFunction::new("bash".into(), arguments),
        ))],
    };
    let row = TimelineToolCallRow {
        doc_id: Some("tool-physical".into()),
        request_id: Some("logical-request".into()),
        request_doc_id: Some("request-physical".into()),
        session_id: "session".into(),
        message_sequence: Some(3),
        tool_name: "bash".into(),
        tool_call_id: "native-call".into(),
        lifecycle_state: Some("running".into()),
        ..Default::default()
    };
    (
        ToolLifecycleObservation {
            row,
            spawned_by_tool_call_doc_id: None,
            plugin_parent_tool_call_doc_id: None,
        },
        TimelineMessageRow::from_canonical("header-physical".into(), header, native),
    )
}

#[test]
fn timeline_arguments_use_physical_binding_and_undelivered_output_stays_absent() {
    let (row, message) = admitted();
    let projected = resolve_tool_payloads(row, &[message]).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&projected.args).unwrap(),
        serde_json::json!({"command": "echo checked"})
    );
    assert_eq!(projected.request_id.as_deref(), Some("logical-request"));
    assert_eq!(projected.result, None);
}

#[test]
fn timeline_rejects_reused_native_id_on_a_different_physical_tool() {
    let (mut row, message) = admitted();
    row.row.doc_id = Some("other-tool-physical".into());
    assert!(resolve_tool_payloads(row, &[message]).is_err());
}

#[test]
fn timeline_rejects_multiple_acceptance_headers_instead_of_choosing_one() {
    let (row, message) = admitted();
    let mut twin = message.clone();
    twin.doc_id = Some("other-header-physical".into());
    assert!(resolve_tool_payloads(row, &[message, twin]).is_err());
}

#[test]
fn indexed_tool_payload_resolution_handles_spawned_and_multiple_calls() {
    use super::event_loaders::{resolve_tool_payloads_indexed, MessageIndex};
    use gents_protocol::message::{ToolResult, ToolResultContent, UserContent};

    let (mut call_a, msg_a) = admitted();
    call_a.row.doc_id = Some("tool-a".into());
    call_a.row.tool_call_id = "native-a".into();

    let mut msg_a = msg_a;
    if let Message::Assistant { content, .. } = &mut msg_a.message {
        if let AssistantContent::ToolCall(tc) = &mut content[0] {
            tc.id = "native-a".into();
        }
    }
    if let MessageBlock::ToolCall {
        tool_call_doc_id,
        id,
        ..
    } = &mut msg_a.header.blocks[0]
    {
        *tool_call_doc_id = "tool-a".into();
        *id = "native-a".into();
    }

    let delivery_a = TimelineMessageRow::from_canonical(
        "delivery-a".into(),
        TranscriptMessage {
            native_request_id: None,
            message_key: "deliv-a".into(),
            session_id: "session".into(),
            node_did: "did:test:agent".into(),
            requester_did: None,
            request_doc_id: Some("request-physical".into()),
            publication: MessagePublication::ToolDelivery {
                tool_call_doc_id: "tool-a".into(),
            },
            outcome: OutputOutcome::Complete,
            sequence: 4,
            role: MessageRole::User,
            native_id: None,
            created_at: "2026-09-21T00:00:01Z".into(),
            blocks: vec![MessageBlock::ToolResult {
                tool_call_doc_id: "tool-a".into(),
                id: "native-a".into(),
                call_id: None,
                parts: Vec::new(),
            }],
        },
        Message::User {
            content: vec![UserContent::ToolResult(ToolResult {
                id: "native-a".into(),
                call_id: None,
                content: vec![ToolResultContent::text("ok-a")],
            })],
        },
    );

    let spawn_parent_msg = TimelineMessageRow::from_canonical(
        "spawn-parent-msg".into(),
        TranscriptMessage {
            native_request_id: None,
            message_key: "spawn-parent".into(),
            session_id: "session".into(),
            node_did: "did:test:agent".into(),
            requester_did: None,
            request_doc_id: Some("request-physical".into()),
            publication: MessagePublication::RequestExecution {
                execution_generation: "generation".into(),
            },
            outcome: OutputOutcome::Complete,
            sequence: 5,
            role: MessageRole::Assistant,
            native_id: None,
            created_at: "2026-09-21T00:00:02Z".into(),
            blocks: vec![MessageBlock::ToolCall {
                tool_call_doc_id: "spawn-parent-doc".into(),
                id: "spawn-native".into(),
                call_id: Some("call-spawn".into()),
                name: gents_protocol::tool_names::PROCESS_TOOL_NAME.into(),
                arguments: PayloadRef {
                    close_doc_id: "close-spawn".into(),
                    stream: 0,
                },
                signature: None,
                additional_params: None,
            }],
        },
        Message::Assistant {
            request_id: None,
            id: None,
            content: vec![AssistantContent::ToolCall(ToolCall {
                raw_arguments: None,
                id: "spawn-native".into(),
                call_id: Some("call-spawn".into()),
                function: ToolFunction::new(
                    gents_protocol::tool_names::PROCESS_TOOL_NAME.into(),
                    serde_json::json!({"argv": ["spawn", "grep"], "options": {"arguments": {"pattern": "foo"}}}),
                ),
                signature: None,
                additional_params: None,
            })],
        },
    );
    let spawned_obs = ToolLifecycleObservation {
        row: TimelineToolCallRow {
            doc_id: Some("spawned-child-doc".into()),
            request_id: Some("logical-request".into()),
            request_doc_id: Some("request-physical".into()),
            session_id: "session".into(),
            message_sequence: Some(5),
            tool_name: "grep".into(),
            tool_call_id: "spawned-child-call".into(),
            lifecycle_state: Some("completed".into()),
            ..Default::default()
        },
        spawned_by_tool_call_doc_id: Some("spawn-parent-doc".into()),
        plugin_parent_tool_call_doc_id: None,
    };
    let spawned_delivery = TimelineMessageRow::from_canonical(
        "spawned-deliv".into(),
        TranscriptMessage {
            native_request_id: None,
            message_key: "spawned-deliv".into(),
            session_id: "session".into(),
            node_did: "did:test:agent".into(),
            requester_did: None,
            request_doc_id: Some("request-physical".into()),
            publication: MessagePublication::ToolDelivery {
                tool_call_doc_id: "spawned-child-doc".into(),
            },
            outcome: OutputOutcome::Complete,
            sequence: 6,
            role: MessageRole::User,
            native_id: None,
            created_at: "2026-09-21T00:00:03Z".into(),
            blocks: Vec::new(),
        },
        Message::User {
            content: vec![UserContent::text("spawned output")],
        },
    );

    let messages = vec![msg_a, delivery_a, spawn_parent_msg, spawned_delivery];
    let index = MessageIndex::new(&messages);
    let resolved_a = resolve_tool_payloads_indexed(call_a, &index).unwrap();
    assert_eq!(resolved_a.result.as_deref(), Some("ok-a"));
    let resolved_spawned = resolve_tool_payloads_indexed(spawned_obs, &index).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&resolved_spawned.args).unwrap(),
        serde_json::json!({"pattern": "foo"})
    );
    assert_eq!(resolved_spawned.result.as_deref(), Some("spawned output"));
}
