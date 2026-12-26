use gents_loop::tool::Tool;
use gents_store::config_client::ConfigAccess;
use gents_store::identity::{KeyIdentity, NodeIdentity};
use gents_tools::native::session_history::discovery::*;
use gents_tools::native::session_history::SessionHistoryTool;
use serde_json::{json, Value};
use std::sync::Arc;

async fn seed(
    node: &Arc<defra_node::Node>,
    agent: &str,
    requester: Option<&str>,
    id: &str,
    title: &str,
    closed: bool,
) {
    ConfigAccess::write_local(node, "test.sessions.discovery", &gents_store::test_support::filed_rows(node, &format!(r#"mutation {{create_AgentSession(input: {{node_did: {},requester_did: {},session_id: {},agent_did: "engineer",created_at: "2025-01-01T00:00:00Z",closed_at: {},title: {{text: {},source: "user"}},tags: ["release"]}}) {{_docID}}}}"#,quoted(agent),requester.map(quoted).unwrap_or_else(||"null".into()),quoted(id),if closed {quoted("2025-01-02T00:00:00Z")}else{"null".into()},quoted(title))).await).await.unwrap();
}

async fn call(tool: &SessionHistoryTool, params: Value) -> Value {
    serde_json::from_str(
        &Tool::call(
            tool,
            serde_json::from_value(params).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap(),
    )
    .unwrap()
}

async fn call_error(tool: &SessionHistoryTool, params: Value) -> String {
    Tool::call(
        tool,
        serde_json::from_value(params).unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap_err()
    .to_string()
}

/// Completes `lifecycle` with a 9 000-line output behind a bounded view
/// and returns the full output.
async fn complete_with_large_output(
    lifecycle: &mut gents_toolcalls::call::lifecycle::ToolCallLifecycle,
) -> String {
    use gents_protocol::output::{PayloadPresentation, PresentationPart};

    let raw: String = (0..9_000)
        .map(|line| format!("{line:05} aé€😀\n"))
        .collect();
    let bounded = "[Showing first 10 of many bytes]";
    lifecycle
        .complete_raw_with_presentation(
            &raw,
            bounded,
            PayloadPresentation::Composed {
                parts: vec![PresentationPart::Literal {
                    text: bounded.to_owned(),
                }],
            },
        )
        .await
        .unwrap();
    raw
}

#[nuclei::test]
async fn output_pages_a_background_calls_stored_output_past_its_receipt() {
    use gents_toolcalls::call::lifecycle::admission_fixture::{
        published_admission, PublishedAdmissionOptions,
    };

    let fixture = published_admission(PublishedAdmissionOptions {
        name: "sessions-output-background".into(),
        real_identity: true,
        composition: gents_session::test_support::no_lifecycle_plugins(),
        ..Default::default()
    })
    .await
    .unwrap();
    let mut lifecycle = fixture.tool;
    lifecycle
        .background_with_receipt("{\"status\":\"running\",\"handle\":\"h\"}")
        .await
        .unwrap();
    let session = lifecycle.session_id().to_owned();
    let tool = SessionHistoryTool::new(
        fixture.node.clone(),
        fixture.node_did.clone(),
        lifecycle.actor().clone(),
    );
    // While the call runs, its only delivery is the receipt: not output.
    let error = call_error(
        &tool,
        json!({"argv":["output"],"options":{"session_id":session,"call_id":"spawn-provider-call"}}),
    )
    .await;
    assert!(error.contains("no delivered output yet"), "{error}");
    let raw = complete_with_large_output(&mut lifecycle).await;

    let mut params =
        json!({"argv":["output"],"options":{"session_id":session,"call_id":"spawn-provider-call"}});
    let mut recovered = String::new();
    loop {
        let text = Tool::call(
            &tool,
            serde_json::from_value(params.clone()).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap();
        let page: Value = serde_json::from_str(&text).unwrap();
        recovered.push_str(page["text"].as_str().unwrap());
        assert_eq!(page["tool_call_doc_id"], lifecycle.doc_id().unwrap());
        if page["complete"] == true {
            break;
        }
        params = page["next_call"].clone();
    }
    assert_eq!(recovered, raw);
    fixture.node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn output_pages_the_full_stored_tool_output_behind_a_bounded_view() {
    use gents_toolcalls::call::lifecycle::admission_fixture::{
        published_admission, PublishedAdmissionOptions,
    };

    let fixture = published_admission(PublishedAdmissionOptions {
        name: "sessions-output".into(),
        real_identity: true,
        composition: gents_session::test_support::no_lifecycle_plugins(),
        ..Default::default()
    })
    .await
    .unwrap();
    let mut lifecycle = fixture.tool;
    let raw = complete_with_large_output(&mut lifecycle).await;
    assert!(raw.len() > 2 * 50 * 1024);
    let session = lifecycle.session_id().to_owned();
    let tool = SessionHistoryTool::new(
        fixture.node.clone(),
        fixture.node_did.clone(),
        lifecycle.actor().clone(),
    );

    for key in ["spawn-provider-call", "spawn-native-tool"] {
        let mut params = json!({"argv":["output"],"options":{"session_id":session,"call_id":key}});
        let mut recovered = String::new();
        let mut pages = 0;
        loop {
            let text = Tool::call(
                &tool,
                serde_json::from_value(params.clone()).unwrap(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap();
            assert!(
                text.starts_with("{\"text\":"),
                "answer first: {}",
                &text[..80]
            );
            let page: Value = serde_json::from_str(&text).unwrap();
            let chunk = page["text"].as_str().unwrap();
            assert!(chunk.len() <= OUTPUT_PAGE_BYTES);
            recovered.push_str(chunk);
            pages += 1;
            assert_eq!(page["tool_call_doc_id"], lifecycle.doc_id().unwrap());
            if page["complete"] == true {
                assert!(page.get("next_call").is_none());
                break;
            }
            params = page["next_call"].clone();
        }
        assert_eq!(recovered, raw);
        assert!(pages > 3);
    }

    let first = call(
        &tool,
        json!({"argv":["output"],"options":{"session_id":session,"call_id":"spawn-provider-call"}}),
    )
    .await;
    let mut stale = first["next_call"].clone();
    stale["options"]["expected_hash"] = json!("sha256:other-version");
    let error = call_error(&tool, stale).await;
    assert!(error.contains("output changed"), "{error}");
    assert!(error.contains("next call: sessions"), "{error}");
    let mut unguarded = first["next_call"].clone();
    unguarded["options"]
        .as_object_mut()
        .unwrap()
        .remove("expected_hash");
    let error = call_error(&tool, unguarded).await;
    assert!(error.contains("requires expected_hash"), "{error}");

    let error = call_error(
        &tool,
        json!({"argv":["output"],"options":{"session_id":session,"call_id":"no-such-call"}}),
    )
    .await;
    assert!(
        error.contains("no tool call with call_id no-such-call"),
        "{error}"
    );
    let next: Value =
        serde_json::from_str(error.split_once("next call: sessions ").unwrap().1).unwrap();
    assert_eq!(next, json!({"argv":["transcript", session]}));
    let transcript = call(&tool, next).await;
    let listed = transcript["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["tool_calls"].as_array())
        .flatten()
        .cloned()
        .collect::<Vec<_>>();
    assert!(
        listed.contains(&json!({"call_id":"spawn-provider-call","tool":gents_protocol::tool_names::PROCESS_TOOL_NAME})),
        "the named next call yields the call_id output needs: {transcript}"
    );

    let error = call_error(
        &tool,
        json!({"argv":["output"],"options":{"call_id":"spawn-provider-call"}}),
    )
    .await;
    assert!(error.contains("outside a session"), "{error}");

    let foreign = KeyIdentity::load_or_create(fixture.path.join("foreign.key"), None).unwrap();
    seed(
        &fixture.node,
        foreign.did(),
        None,
        "foreign-output",
        "Other",
        false,
    )
    .await;
    let error = call_error(
        &tool,
        json!({"argv":["output"],"options":{"session_id":"foreign-output","call_id":"spawn-provider-call"}}),
    )
    .await;
    // The runtime signed the foreign session and grants the calling Agent no
    // read, so ACP hides it before any tool-call lookup.
    assert!(
        error.contains("unavailable or ambiguous under ACP"),
        "{error}"
    );

    let help = call(&tool, json!({"argv":["help","output"]})).await;
    assert!(help["help"].as_str().unwrap().contains("next_call"));
    fixture.node.shutdown().await.expect("shut down test node");
    std::fs::remove_dir_all(fixture.path).unwrap();
}

#[nuclei::test]
async fn transcript_inlines_failed_tool_error_previews_and_stubs_large_successes() {
    use gents_loop::tool_call_lifecycle::FailureClass;
    use gents_protocol::tool_call::AwaitMode;
    use gents_session::session::tool_presentation::INLINE_ERROR_PREVIEW_MAX_BYTES;
    use gents_toolcalls::call::lifecycle::admission_fixture::{
        publish_accepted_on_claimed_request, started, AcceptedFixtureCall,
    };

    let (message, _, _) = started(
        "sessions-transcript-error-previews",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = message.admission.node.clone();
    let node_did = message.admission.node_did.clone();
    let caller_access = message.admission.tool.access().unwrap();
    let signer = caller_access.managed_agent_signer().unwrap();
    caller_access
        .transact_write("test.transcript.worker_session", |txn| {
            let node_did = node_did.clone();
            let agent_did = signer.did().to_owned();
            Box::pin(async move {
                gents_session::session::ensure_session_in_txn(
                    txn,
                    gents_session::session::NewAgentSession {
                        session_id: "transcript-error-worker",
                        node_did: &node_did,
                        agent_did: &agent_did,
                        requester_did: Some(&agent_did),
                        title: None,
                        provenance: None,
                        created_at: "2026-11-04T00:00:00Z",
                    },
                )
                .await
            })
        })
        .await
        .unwrap();
    let mut opening = gents_protocol::request_admission::AgentRequestCreate::base(
        gents_protocol::request_admission::RequestPurpose::Normal,
        "transcript-error-worker-request",
        gents_protocol::request_admission::RequestScope::new(
            &node_did,
            signer.did(),
            signer.did(),
            "transcript-error-worker",
        ),
        "run rules check",
        "interactive",
        "2026-11-04T00:00:00Z",
        gents_protocol::request_admission::AgentRequestAdmissionRecord::local_self(signer.did()),
    );
    gents_session::request::admission::sign_agent_request_create(&signer, &mut opening)
        .await
        .unwrap();
    let created = caller_access
        .write(
            "test.transcript.worker_request",
            &gents_store::test_support::filed_rows_as(
                &caller_access,
                &opening.graphql_mutation().unwrap(),
            )
            .await,
        )
        .await
        .unwrap();
    let request_doc = gents_store::graphql::created_doc_id(&created, "AgentRequest").unwrap();
    let worker_request = gents_session::request::binding::load_agent_request_by_doc_id_with_access(
        &caller_access,
        &request_doc,
    )
    .await
    .unwrap()
    .unwrap();
    let mut worker = gents_session::request::lifecycle::RequestLifecycle::new_with_node_did(
        node.clone(),
        worker_request,
        60,
    );
    worker.bind_managed_agent(&signer).unwrap();
    assert_eq!(
        worker.claim().await.unwrap(),
        gents_session::request::lifecycle::ClaimOutcome::Claimed
    );

    let mut ok_call = publish_accepted_on_claimed_request(
        node.clone(),
        &mut worker,
        &node_did,
        AcceptedFixtureCall {
            turn: 0,
            tool_name: "read",
            tool_call_id: "call-large-ok",
            arguments: json!({"path": "rules.json"}),
            await_mode: AwaitMode::Foreground,
            start_running: true,
        },
    )
    .await
    .unwrap();
    let large_ok = format!("FILE_HEADER\n{}", "ok-payload-line\n".repeat(160));
    assert!(large_ok.len() > 2000);
    ok_call.complete(&large_ok).await.unwrap();

    let mut plugin_fail = publish_accepted_on_claimed_request(
        node.clone(),
        &mut worker,
        &node_did,
        AcceptedFixtureCall {
            turn: 1,
            tool_name: "ember_isles_rules",
            tool_call_id: "call-plugin-fail",
            arguments: json!({"action": "apply_turn"}),
            await_mode: AwaitMode::Foreground,
            start_running: true,
        },
    )
    .await
    .unwrap();
    let large_error = format!(
        "plugin data writes were refused: missing EmberRule collection\n  at rule_engine.wasm:84\n{}",
        "stack-frame-detail ".repeat(90)
    );
    assert!(large_error.len() > 1500);
    plugin_fail
        .fail(&large_error, FailureClass::ToolReturnedError)
        .await
        .unwrap();

    let mut denied_call = publish_accepted_on_claimed_request(
        node.clone(),
        &mut worker,
        &node_did,
        AcceptedFixtureCall {
            turn: 2,
            tool_name: "bash",
            tool_call_id: "call-denied",
            arguments: json!({"command": "git commit -m nope"}),
            await_mode: AwaitMode::Foreground,
            start_running: true,
        },
    )
    .await
    .unwrap();
    denied_call
        .fail(
            r#"{"ok":false,"message":"git commit is blocked in read_only mode","failure_class":"policyDenied"}"#,
            FailureClass::PolicyDenied,
        )
        .await
        .unwrap();
    let denied_doc = gents_store::graphql::escape_graphql_string(denied_call.doc_id().unwrap());
    message
        .admission
        .tool
        .access()
        .unwrap()
        .write(
            "test.transcript.denial_reason",
            &format!(
                r#"mutation {{ update_AgentToolCall(filter: {{ _docID: {{ _eq: "{denied_doc}" }} }}, input: {{ denial_reason: "readOnlySubcommandNotAllowlisted" }}) {{ _docID }} }}"#
            ),
        )
        .await
        .unwrap();

    let session = "transcript-error-worker".to_owned();
    let tool = SessionHistoryTool::new(
        node.clone(),
        node_did.clone(),
        message.admission.tool.actor().clone(),
    );

    let mut messages = Vec::new();
    let mut cursor = None;
    loop {
        let mut options = json!({"limit": 6});
        if let Some(c) = cursor {
            options["cursor"] = json!(c);
        }
        let page = call(
            &tool,
            json!({"argv": ["transcript", session], "options": options}),
        )
        .await;
        messages.extend(page["messages"].as_array().unwrap().clone());
        cursor = page["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }

    // 1. Assistant tool_calls: failed calls inline failure_class, denial_reason,
    //    single-line error_preview, and full_output recovery pointer; large success stays compact.
    let assistant_calls: Vec<&Value> = messages
        .iter()
        .filter_map(|msg| msg["tool_calls"].as_array())
        .flatten()
        .collect();
    let ok_assistant = assistant_calls
        .iter()
        .find(|entry| entry["call_id"] == "fixture-provider-call-0")
        .expect("successful call listed in assistant tool_calls");
    assert_eq!(
        *ok_assistant,
        &json!({
            "call_id": "fixture-provider-call-0",
            "tool": "read",
        })
    );

    let failed_assistant = assistant_calls
        .iter()
        .find(|entry| entry["call_id"] == "fixture-provider-call-1")
        .expect("failed plugin call listed in assistant tool_calls");
    assert_eq!(failed_assistant["tool"], "ember_isles_rules");
    assert_eq!(failed_assistant["status"], "failed");
    assert_eq!(failed_assistant["failure_class"], "toolReturnedError");
    let preview = failed_assistant["error_preview"].as_str().unwrap();
    assert!(
        preview.contains("plugin data writes were refused: missing EmberRule collection"),
        "{failed_assistant}"
    );
    assert!(
        !preview.contains('\n'),
        "preview must be single-line: {preview}"
    );
    assert!(
        preview.len() <= INLINE_ERROR_PREVIEW_MAX_BYTES,
        "preview exceeded bound: {}",
        preview.len()
    );
    assert_eq!(failed_assistant["error_preview_truncated"], true);
    assert_eq!(
        failed_assistant["full_output"],
        json!({"argv": ["output"], "options": {"session_id": session, "call_id": "fixture-provider-call-1"}})
    );

    let denied_assistant = assistant_calls
        .iter()
        .find(|entry| entry["call_id"] == "fixture-provider-call-2")
        .expect("denied call listed in assistant tool_calls");
    assert_eq!(denied_assistant["status"], "failed");
    assert_eq!(denied_assistant["failure_class"], "policyDenied");
    assert_eq!(
        denied_assistant["denial_reason"],
        "readOnlySubcommandNotAllowlisted"
    );
    assert_eq!(
        denied_assistant["error_preview"],
        "git commit is blocked in read_only mode"
    );

    // 2. TOOL result messages: large successful output is compactly stubbed;
    //    failed and denied results never hide behind opaque stubs.
    let tool_messages: Vec<&Value> = messages
        .iter()
        .filter(|msg| msg["role"] == "TOOL")
        .collect();
    let ok_msg = tool_messages
        .iter()
        .find(|msg| {
            msg["tool_results"].as_array().is_some_and(|items| {
                items
                    .iter()
                    .any(|item| item["call_id"] == "fixture-provider-call-0")
            })
        })
        .expect("successful tool result message");
    let ok_text = ok_msg["text"].as_str().unwrap();
    assert!(
        ok_text.contains("full output: sessions") && !ok_text.contains("FILE_HEADER"),
        "large successful output should remain compactly stubbed: {ok_text}"
    );

    let failed_msg = tool_messages
        .iter()
        .find(|msg| {
            msg["tool_results"].as_array().is_some_and(|items| {
                items
                    .iter()
                    .any(|item| item["call_id"] == "fixture-provider-call-1")
            })
        })
        .expect("failed plugin tool result message");
    let failed_text = failed_msg["text"].as_str().unwrap();
    assert!(
        failed_text.contains("failure_class: toolReturnedError"),
        "{failed_text}"
    );
    assert!(
        failed_text
            .contains("error: plugin data writes were refused: missing EmberRule collection"),
        "{failed_text}"
    );
    assert!(
        failed_text.contains("full output: sessions"),
        "{failed_text}"
    );
    assert!(!failed_text.contains('\n'), "{failed_text}");

    let denied_msg = tool_messages
        .iter()
        .find(|msg| {
            msg["tool_results"].as_array().is_some_and(|items| {
                items
                    .iter()
                    .any(|item| item["call_id"] == "fixture-provider-call-2")
            })
        })
        .expect("denied tool result message");
    let denied_text = denied_msg["text"].as_str().unwrap();
    assert!(
        denied_text.contains("failure_class: policyDenied"),
        "{denied_text}"
    );
    assert!(
        denied_text.contains("denial_reason: readOnlySubcommandNotAllowlisted"),
        "{denied_text}"
    );
    assert!(
        denied_text.contains("error: git commit is blocked in read_only mode"),
        "{denied_text}"
    );

    // 3. Recovery pointer fetches the full >1.5 KB error output cleanly in 1 hop.
    let recovered = call(&tool, failed_assistant["full_output"].clone()).await;
    assert_eq!(recovered["text"], large_error);
    assert_eq!(recovered["complete"], true);

    drop(worker);
    node.shutdown().await.expect("shut down test node");
    std::fs::remove_dir_all(&message.admission.path).unwrap();
}
