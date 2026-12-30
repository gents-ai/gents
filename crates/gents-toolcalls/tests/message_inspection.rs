use gents_documents::AgentToolConfig;
use gents_protocol::message::{AssistantContent, Message};
use gents_session::session::message::inspection::*;
use gents_store::graphql::escape_graphql_string;
use serde_json::json;

use gents_plugin_exec::test_support::doubles::ReadWorkerGoal;

#[nuclei::test]
async fn trigger_worker_inspection_reads_canonical_output_status_and_goal() {
    use gents_protocol::tool_call::AwaitMode;
    use gents_store::identity::NodeIdentity;
    use gents_toolcalls::call::lifecycle::admission_fixture::{
        publish_accepted_on_claimed_request, AcceptedFixtureCall,
    };
    let (message, caller, _) = gents_toolcalls::call::lifecycle::admission_fixture::started(
        "agent-session-inspection",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = message.admission.node.clone();
    let identity = gents_store::identity::KeyIdentity::load_existing(
        message.admission.path.join("node.key"),
        None,
    )
    .unwrap();
    let caller_access = message.admission.tool.access().unwrap();
    let signer = caller_access.managed_agent_signer().unwrap();
    caller_access
        .transact_write("test.inspection.worker_session", |txn| {
            Box::pin(gents_session::session::ensure_session_in_txn(
                txn,
                gents_session::session::NewAgentSession {
                    session_id: "read-worker",
                    node_did: identity.did(),
                    agent_did: signer.did(),
                    requester_did: Some(signer.did()),
                    title: None,
                    provenance: None,
                    created_at: "2026-11-04T00:00:00Z",
                },
            ))
        })
        .await
        .unwrap();
    let mut opening = gents_protocol::request_admission::AgentRequestCreate::base(
        gents_protocol::request_admission::RequestPurpose::Normal,
        "read-worker-request",
        gents_protocol::request_admission::RequestScope::new(
            identity.did(),
            signer.did(),
            signer.did(),
            "read-worker",
        ),
        "spawn",
        "interactive",
        "2026-11-04T00:00:00Z",
        gents_protocol::request_admission::AgentRequestAdmissionRecord::local_self(signer.did()),
    );
    opening.caused_by_trigger_id = Some("shard-assignment".into());
    opening.caused_by_trigger_kind = Some("schedule".into());
    opening.caused_by_correlation = Some("R3a".into());
    gents_session::request::admission::sign_agent_request_create(&signer, &mut opening)
        .await
        .unwrap();
    let created = caller_access
        .write(
            "test.inspection.worker_request",
            &gents_store::test_support::filed_rows_as(
                &caller_access,
                &opening.graphql_mutation().unwrap(),
            )
            .await,
        )
        .await
        .unwrap();
    let request_doc = gents_store::graphql::created_doc_id(&created, "AgentRequest").unwrap();
    let escaped = escape_graphql_string(&request_doc);
    let row = caller_access
        .execute(&format!(
            r#"{{AgentRequest(filter: {{_docID: {{_eq: "{escaped}"}}}}) {{{}}}}}"#,
            gents_protocol::row::AGENT_REQUEST_FIELDS
        ))
        .await
        .unwrap();
    let row: gents_protocol::row::AgentRequestRow =
        serde_json::from_value(row["data"]["AgentRequest"][0].clone()).unwrap();
    let mut worker = gents_session::request::lifecycle::RequestLifecycle::new_with_node_did(
        node.clone(),
        row.try_into().unwrap(),
        60,
    );
    worker.bind_managed_agent(&signer).unwrap();
    assert_eq!(
        worker.claim().await.unwrap(),
        gents_session::request::lifecycle::ClaimOutcome::Claimed
    );
    let mut tool = publish_accepted_on_claimed_request(
        node.clone(),
        &mut worker,
        identity.did(),
        AcceptedFixtureCall {
            turn: 0,
            tool_name: "bash",
            tool_call_id: "worker-check",
            arguments: json!({"command": "private tool arguments"}),
            await_mode: AwaitMode::Foreground,
            start_running: true,
        },
    )
    .await
    .unwrap();
    let tools = AgentToolConfig {
        enabled: true,
        targets: Vec::new(),
    };
    let mut queued = gents_protocol::request_admission::AgentRequestCreate::base(
        gents_protocol::request_admission::RequestPurpose::Normal,
        "read-worker-steering",
        gents_protocol::request_admission::RequestScope::new(
            identity.did(),
            signer.did(),
            signer.did(),
            "read-worker",
        ),
        "continue after verification",
        "interactive",
        chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        gents_protocol::request_admission::AgentRequestAdmissionRecord::local_self(signer.did()),
    );
    queued.input.queue = Some(gents_protocol::request_input::RequestQueue {
        delivery: gents_protocol::request_input::QueueDelivery::Steer,
        position: None,
        source: gents_protocol::request_input::QueueSource::Steering,
        policy: gents_protocol::request_input::QueuePolicy::Append,
        key: None,
        queued_after_request_id: Some(worker.request().request_id.clone()),
        interrupted_request_id: None,
        background_completion_wake_version: None,
    });
    gents_session::request::admission::sign_agent_request_create(&signer, &mut queued)
        .await
        .unwrap();
    caller_access
        .write(
            "test.inspection.steering",
            &gents_store::test_support::filed_rows_as(
                &caller_access,
                &queued.graphql_mutation().unwrap(),
            )
            .await,
        )
        .await
        .unwrap();
    let mut args = AgentSessionReadArgs {
        session_id: Some("read-worker".to_owned()),
        view: ReadView::Status,
        ..Default::default()
    };
    let status = agent_session_read(&node, &ReadWorkerGoal, &caller, &tools, &args)
        .await
        .unwrap();
    assert_eq!(status["request"]["request_id"], worker.request().request_id);
    assert_eq!(status["request"]["lifecycle_state"], "processing");
    // Trigger-started sessions have no outstanding background call in the
    // caller's session, so agent read must NOT promise automatic reply delivery.
    assert!(
        status.get("next").is_none(),
        "trigger-started session must not promise automatic delivery to caller: {status}"
    );
    assert_eq!(status["request"]["causal_hop"], 0);
    // Status read adds only the read-start timestamp; the session's
    // Goal is exposed as-is.
    assert_eq!(
        status["goal"],
        json!({"goal_id": "read-worker-goal", "status": "active", "objective": "verify shard R3a", "objective_truncated": false, "tokens_used": 0, "token_budget": 1000, "active_time_seconds": 0})
    );
    assert!(status["observation_started_at"].is_string());
    chrono::DateTime::parse_from_rfc3339(status["observation_started_at"].as_str().unwrap())
        .unwrap();
    assert_eq!(status["tools_in_flight"]["items"][0]["name"], "bash");
    assert_eq!(status["tools_in_flight"]["items"][0]["status"], "running");
    assert!(
        status["tools_in_flight"]["items"][0]["elapsed_seconds"]
            .as_i64()
            .unwrap()
            >= 0
    );
    assert_eq!(
        status["queued_steering"]["items"][0]["request_id"],
        "read-worker-steering"
    );
    assert_eq!(
        status["queued_steering"]["items"][0]["queued_after_request_id"],
        worker.request().request_id
    );
    assert!(!status.to_string().contains("private tool arguments"));
    tool.complete(&"界".repeat(1000)).await.unwrap();
    let writer = gents_session::request::streaming::DefraStreamWriter::new_for_lifecycle(
        node.clone(),
        &worker,
        std::time::Duration::ZERO,
    )
    .unwrap();
    writer
        .start_provider_attempt(
            &worker.request().doc_id,
            1,
            0,
            "inference.2".parse().unwrap(),
        )
        .await;
    let report = Message::Assistant {
        request_id: None,
        id: None,
        content: vec![
            AssistantContent::Reasoning(gents_protocol::message::Reasoning {
                id: Some("private provider id".to_owned()),
                content: vec![gents_protocol::message::ReasoningContent::Encrypted(
                    "private encrypted reasoning".to_owned(),
                )],
            }),
            AssistantContent::Text(gents_protocol::message::Text {
                text: "shard R3a verified".to_owned(),
            }),
        ],
    };
    let published = writer
        .publish_native_turn(&worker, 1, 0, &report)
        .await
        .unwrap();
    worker
        .terminalize_owned(
            gents_session::request::lifecycle::RequestTerminalOutcome::Completed,
            gents_protocol::output::TerminalOutput::Message {
                message_doc_id: published.message_doc_id,
            },
            None,
        )
        .await
        .unwrap();
    args.view = ReadView::Last;
    let last = agent_session_read(&node, &ReadWorkerGoal, &caller, &tools, &args)
        .await
        .unwrap();
    assert_eq!(last["messages"]["items"][0]["text"], "shard R3a verified");
    assert_eq!(last["request"]["request_id"], "read-worker-steering");
    assert_eq!(last["request"]["lifecycle_state"], "pending");
    assert!(
        last.get("next").is_none(),
        "unlinked pending steering request must not promise automatic delivery: {last}"
    );
    assert!(last["request"]["created_at"].is_string());
    // The last view carries messages only; it does not add status fields.
    assert!(last.get("observation_started_at").is_none());
    assert!(!last.to_string().contains("private encrypted reasoning"));
    assert!(!last.to_string().contains("private provider id"));
    args.view = ReadView::Recent;
    args.limit = Some(1);
    let mut messages = Vec::new();
    loop {
        let page = agent_session_read(&node, &ReadWorkerGoal, &caller, &tools, &args)
            .await
            .unwrap();
        assert!(!page.to_string().contains("private tool arguments"));
        assert!(!page.to_string().contains("private encrypted reasoning"));
        messages.extend(page["messages"]["items"].as_array().unwrap().clone());
        args.cursor = page["messages"]["next_cursor"]
            .as_str()
            .map(ToOwned::to_owned);
        if args.cursor.is_none() {
            break;
        }
    }
    assert!(messages.iter().any(|row| row["tools"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tool| tool["name"] == "bash" && tool["status"] == "completed")));
    assert!(messages
        .iter()
        .any(|row| row["tools"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(
                |tool| tool["result_preview"] == "界".repeat(TOOL_PREVIEW_CHARS)
                    && tool["preview_truncated"] == true
            )));
    let result_message = messages
        .iter()
        .find(|row| row["role"] == "TOOL")
        .expect("canonical tool result remains inspectable");
    assert_eq!(
        result_message["text"], "",
        "full tool output must not appear in the message body"
    );
    let scope = gents_protocol::session::session_scope_filter(
        identity.did(),
        "read-worker",
        Some(signer.did()),
    );
    let observation = gents_protocol::session::SessionObservation {
        recap: None,
        reply_preview: None,
        last_activity_at: chrono::Utc::now().to_rfc3339(),
        preview: None,
        latest_request: Some(gents_protocol::session::SessionRequestObservation {
            request_doc_id: "unobserved-request-document".to_owned(),
            request_id: "unobserved-request".to_owned(),
            lifecycle_state: gents_protocol::request_lifecycle::RequestLifecycleState::Processing,
        }),
    };
    caller_access.transact_write("test.inspection.index_only", |txn| {
            let scope = scope.clone();
            let observation = observation.clone();
            Box::pin(async move { txn.execute_with_variables(&format!("mutation($input: AgentSessionMutationInputArg!) {{update_AgentSession(filter: {{{scope}}}, input: $input) {{_docID}}}}"), &json!({"input": {"observation": observation}})).await })
        }).await.unwrap();
    args.view = ReadView::Status;
    let unavailable = agent_session_read(&node, &ReadWorkerGoal, &caller, &tools, &args)
        .await
        .unwrap();
    assert_eq!(unavailable["request"]["request_id"], "unobserved-request");
    assert_eq!(unavailable["request"]["available"], false);
    assert!(unavailable["observation_started_at"].is_string());
    args.session_id = Some(caller.session_id.clone());
    assert!(
        agent_session_read(&node, &ReadWorkerGoal, &caller, &tools, &args)
            .await
            .is_err()
    );
    let foreign_identity = gents_store::identity::KeyIdentity::load_or_create(
        message.admission.path.join("other-principal.key"),
        None,
    )
    .unwrap();
    let foreign = gents_protocol::row::AgentRequest {
        node_did: foreign_identity.did().to_owned(),
        ..caller.clone()
    };
    args.session_id = Some("read-worker".to_owned());
    let error = agent_session_read(&node, &ReadWorkerGoal, &foreign, &tools, &args)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("not messageable"), "{error:#}");
    drop(worker);
    node.shutdown().await.expect("shut down test node");
    std::fs::remove_dir_all(&message.admission.path).unwrap();
}

#[nuclei::test]
async fn agent_session_read_surfaces_failed_tool_error_previews_in_one_hop() {
    use gents_loop::tool_call_lifecycle::FailureClass;
    use gents_protocol::tool_call::AwaitMode;
    use gents_session::session::tool_presentation::INLINE_ERROR_PREVIEW_MAX_BYTES;
    use gents_store::identity::NodeIdentity;
    use gents_toolcalls::call::lifecycle::admission_fixture::{
        publish_accepted_on_claimed_request, AcceptedFixtureCall,
    };

    let (message, caller, _) = gents_toolcalls::call::lifecycle::admission_fixture::started(
        "agent-session-inspection-errors",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = message.admission.node.clone();
    let identity = gents_store::identity::KeyIdentity::load_existing(
        message.admission.path.join("node.key"),
        None,
    )
    .unwrap();
    let caller_access = message.admission.tool.access().unwrap();
    let signer = caller_access.managed_agent_signer().unwrap();
    caller_access
        .transact_write("test.inspection.error_worker_session", |txn| {
            Box::pin(gents_session::session::ensure_session_in_txn(
                txn,
                gents_session::session::NewAgentSession {
                    session_id: "error-worker",
                    node_did: identity.did(),
                    agent_did: signer.did(),
                    requester_did: Some(signer.did()),
                    title: None,
                    provenance: None,
                    created_at: "2026-11-04T00:00:00Z",
                },
            ))
        })
        .await
        .unwrap();
    let mut opening = gents_protocol::request_admission::AgentRequestCreate::base(
        gents_protocol::request_admission::RequestPurpose::Normal,
        "error-worker-request",
        gents_protocol::request_admission::RequestScope::new(
            identity.did(),
            signer.did(),
            signer.did(),
            "error-worker",
        ),
        "run rules plugin",
        "interactive",
        "2026-11-04T00:00:00Z",
        gents_protocol::request_admission::AgentRequestAdmissionRecord::local_self(signer.did()),
    );
    opening.caused_by_trigger_id = Some("shard-assignment".into());
    opening.caused_by_trigger_kind = Some("schedule".into());
    opening.caused_by_correlation = Some("R3a".into());
    gents_session::request::admission::sign_agent_request_create(&signer, &mut opening)
        .await
        .unwrap();
    let created = caller_access
        .write(
            "test.inspection.error_worker_request",
            &gents_store::test_support::filed_rows_as(
                &caller_access,
                &opening.graphql_mutation().unwrap(),
            )
            .await,
        )
        .await
        .unwrap();
    let request_doc = gents_store::graphql::created_doc_id(&created, "AgentRequest").unwrap();
    let escaped = escape_graphql_string(&request_doc);
    let row = caller_access
        .execute(&format!(
            r#"{{AgentRequest(filter: {{_docID: {{_eq: "{escaped}"}}}}) {{{}}}}}"#,
            gents_protocol::row::AGENT_REQUEST_FIELDS
        ))
        .await
        .unwrap();
    let row: gents_protocol::row::AgentRequestRow =
        serde_json::from_value(row["data"]["AgentRequest"][0].clone()).unwrap();
    let mut worker = gents_session::request::lifecycle::RequestLifecycle::new_with_node_did(
        node.clone(),
        row.try_into().unwrap(),
        60,
    );
    worker.bind_managed_agent(&signer).unwrap();
    assert_eq!(
        worker.claim().await.unwrap(),
        gents_session::request::lifecycle::ClaimOutcome::Claimed
    );

    let mut ok_tool = publish_accepted_on_claimed_request(
        node.clone(),
        &mut worker,
        identity.did(),
        AcceptedFixtureCall {
            turn: 0,
            tool_name: "read",
            tool_call_id: "worker-ok",
            arguments: json!({"path": "rules.json"}),
            await_mode: AwaitMode::Foreground,
            start_running: true,
        },
    )
    .await
    .unwrap();
    ok_tool.complete(&"S".repeat(1500)).await.unwrap();

    let mut failed_tool = publish_accepted_on_claimed_request(
        node.clone(),
        &mut worker,
        identity.did(),
        AcceptedFixtureCall {
            turn: 1,
            tool_name: "ember_isles_rules",
            tool_call_id: "worker-plugin-fail",
            arguments: json!({"turn": 7}),
            await_mode: AwaitMode::Foreground,
            start_running: true,
        },
    )
    .await
    .unwrap();
    let large_error = format!(
        "ember_isles_rules failed: invalid state transition from dawn to dusk\n{}",
        "trace-detail ".repeat(130)
    );
    assert!(large_error.len() > 1500);
    failed_tool
        .fail(&large_error, FailureClass::ToolReturnedError)
        .await
        .unwrap();

    let mut denied_tool = publish_accepted_on_claimed_request(
        node.clone(),
        &mut worker,
        identity.did(),
        AcceptedFixtureCall {
            turn: 2,
            tool_name: "bash",
            tool_call_id: "worker-denied",
            arguments: json!({"command": "rm -rf /tmp/state"}),
            await_mode: AwaitMode::Foreground,
            start_running: true,
        },
    )
    .await
    .unwrap();
    denied_tool
        .fail("denied by command policy", FailureClass::PolicyDenied)
        .await
        .unwrap();
    let denied_doc = escape_graphql_string(denied_tool.doc_id().unwrap());
    caller_access
        .write(
            "test.inspection.denial_reason",
            &format!(
                r#"mutation {{ update_AgentToolCall(filter: {{ _docID: {{ _eq: "{denied_doc}" }} }}, input: {{ denial_reason: "commandNotAllowlisted" }}) {{ _docID }} }}"#
            ),
        )
        .await
        .unwrap();

    let tools = AgentToolConfig {
        enabled: true,
        targets: Vec::new(),
    };

    // 1. view=last on the latest assistant message (which made the denied call)
    //    immediately surfaces failure_class, denial_reason, error_preview, and full_output.
    let last = agent_session_read(
        &node,
        &ReadWorkerGoal,
        &caller,
        &tools,
        &AgentSessionReadArgs {
            session_id: Some("error-worker".to_owned()),
            view: ReadView::Last,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let last_tool = &last["messages"]["items"][0]["tools"]["items"][0];
    assert_eq!(last_tool["name"], "bash");
    assert_eq!(last_tool["status"], "failed");
    assert_eq!(last_tool["failure_class"], "policyDenied");
    assert_eq!(last_tool["denial_reason"], "commandNotAllowlisted");
    assert_eq!(last_tool["error_preview"], "denied by command policy");
    assert_eq!(
        last_tool["full_output"],
        json!({"argv": ["output"], "options": {"session_id": "error-worker", "call_id": "fixture-provider-call-2"}})
    );

    // 2. view=recent surfaces the failed plugin call's failure_class + bounded single-line
    //    error_preview + recovery pointer, while keeping the large successful call bounded.
    let recent = agent_session_read(
        &node,
        &ReadWorkerGoal,
        &caller,
        &tools,
        &AgentSessionReadArgs {
            session_id: Some("error-worker".to_owned()),
            view: ReadView::Recent,
            limit: Some(6),
            cursor: None,
            request_id: None,
        },
    )
    .await
    .unwrap();
    let items = recent["messages"]["items"].as_array().unwrap();
    let plugin_summaries: Vec<&serde_json::Value> = items
        .iter()
        .filter_map(|msg| msg["tools"]["items"].as_array())
        .flatten()
        .filter(|tool| tool["name"] == "ember_isles_rules")
        .collect();
    assert_eq!(
        plugin_summaries.len(),
        2,
        "both assistant ToolCall and TOOL result entries should be present"
    );
    for summary in plugin_summaries {
        assert_eq!(summary["status"], "failed");
        assert_eq!(summary["failure_class"], "toolReturnedError");
        let preview = summary["error_preview"].as_str().unwrap();
        assert!(
            preview
                .contains("ember_isles_rules failed: invalid state transition from dawn to dusk"),
            "{summary}"
        );
        assert!(!preview.contains('\n'), "{preview}");
        assert!(preview.len() <= INLINE_ERROR_PREVIEW_MAX_BYTES);
        assert_eq!(summary["error_preview_truncated"], true);
        assert_eq!(
            summary["full_output"],
            json!({"argv": ["output"], "options": {"session_id": "error-worker", "call_id": "fixture-provider-call-1"}})
        );
    }

    let ok_result = items
        .iter()
        .filter(|msg| msg["role"] == "TOOL")
        .filter_map(|msg| msg["tools"]["items"].as_array())
        .flatten()
        .find(|tool| tool["name"] == "read")
        .expect("successful read summary");
    assert_eq!(ok_result["status"], "completed");
    assert_eq!(ok_result["result_preview"], "S".repeat(TOOL_PREVIEW_CHARS));
    assert_eq!(ok_result["preview_truncated"], true);
    assert!(ok_result.get("failure_class").is_none());
    assert!(ok_result.get("error_preview").is_none());

    drop(worker);
    node.shutdown().await.expect("shut down test node");
    std::fs::remove_dir_all(&message.admission.path).unwrap();
}

#[nuclei::test]
async fn agent_session_read_with_request_id_returns_targeted_request_after_newer_request_completes()
{
    use gents_store::identity::NodeIdentity;

    let (message, caller, _) = gents_toolcalls::call::lifecycle::admission_fixture::started(
        "agent-session-read-request-id",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = message.admission.node.clone();
    let identity = gents_store::identity::KeyIdentity::load_existing(
        message.admission.path.join("node.key"),
        None,
    )
    .unwrap();
    let caller_access = message.admission.tool.access().unwrap();
    let signer = caller_access.managed_agent_signer().unwrap();
    caller_access
        .transact_write("test.inspection.request_id_session", |txn| {
            Box::pin(gents_session::session::ensure_session_in_txn(
                txn,
                gents_session::session::NewAgentSession {
                    session_id: "multi-req-worker",
                    node_did: identity.did(),
                    agent_did: signer.did(),
                    requester_did: Some(signer.did()),
                    title: None,
                    provenance: None,
                    created_at: "2026-11-04T00:00:00Z",
                },
            ))
        })
        .await
        .unwrap();

    for (req_id, created_at, reply_text) in [
        ("req-first", "2026-11-04T00:00:01Z", "first reply"),
        ("req-second", "2026-11-04T00:00:05Z", "second reply"),
    ] {
        let mut create = gents_protocol::request_admission::AgentRequestCreate::base(
            gents_protocol::request_admission::RequestPurpose::Normal,
            req_id,
            gents_protocol::request_admission::RequestScope::new(
                identity.did(),
                signer.did(),
                signer.did(),
                "multi-req-worker",
            ),
            "work",
            "interactive",
            created_at,
            gents_protocol::request_admission::AgentRequestAdmissionRecord::local_self(
                signer.did(),
            ),
        );
        gents_session::request::admission::sign_agent_request_create(&signer, &mut create)
            .await
            .unwrap();
        let created = caller_access
            .write(
                "test.inspection.req",
                &gents_store::test_support::filed_rows_as(
                    &caller_access,
                    &create.graphql_mutation().unwrap(),
                )
                .await,
            )
            .await
            .unwrap();
        let doc_id = gents_store::graphql::created_doc_id(&created, "AgentRequest").unwrap();
        let escaped = escape_graphql_string(&doc_id);
        let row = caller_access
            .execute(&format!(
                r#"{{AgentRequest(filter: {{_docID: {{_eq: "{escaped}"}}}}) {{{}}}}}"#,
                gents_protocol::row::AGENT_REQUEST_FIELDS
            ))
            .await
            .unwrap();
        let row: gents_protocol::row::AgentRequestRow =
            serde_json::from_value(row["data"]["AgentRequest"][0].clone()).unwrap();
        let mut lifecycle = gents_session::request::lifecycle::RequestLifecycle::new_with_node_did(
            node.clone(),
            row.try_into().unwrap(),
            60,
        );
        lifecycle.bind_managed_agent(&signer).unwrap();
        assert_eq!(
            lifecycle.claim().await.unwrap(),
            gents_session::request::lifecycle::ClaimOutcome::Claimed
        );
        let writer = gents_session::request::streaming::DefraStreamWriter::new_for_lifecycle(
            node.clone(),
            &lifecycle,
            std::time::Duration::ZERO,
        )
        .unwrap();
        lifecycle.begin_owned_execution(&writer).await.unwrap();
        writer
            .start_provider_attempt(
                &lifecycle.request().doc_id,
                0,
                0,
                "inference.1".parse().unwrap(),
            )
            .await;
        let reply = Message::Assistant {
            request_id: None,
            id: None,
            content: vec![AssistantContent::Text(gents_protocol::message::Text {
                text: reply_text.to_owned(),
            })],
        };
        let published = writer
            .publish_native_turn(&lifecycle, 0, 0, &reply)
            .await
            .unwrap();
        lifecycle
            .terminalize_owned(
                gents_session::request::lifecycle::RequestTerminalOutcome::Completed,
                gents_protocol::output::TerminalOutput::Message {
                    message_doc_id: published.message_doc_id,
                },
                None,
            )
            .await
            .unwrap();
    }

    let tools = AgentToolConfig {
        enabled: true,
        targets: Vec::new(),
    };

    let latest = agent_session_read(
        &node,
        &ReadWorkerGoal,
        &caller,
        &tools,
        &AgentSessionReadArgs {
            session_id: Some("multi-req-worker".to_owned()),
            view: ReadView::Last,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(latest["request"]["request_id"], "req-second");
    assert_eq!(latest["messages"]["items"][0]["text"], "second reply");

    let first = agent_session_read(
        &node,
        &ReadWorkerGoal,
        &caller,
        &tools,
        &AgentSessionReadArgs {
            session_id: Some("multi-req-worker".to_owned()),
            view: ReadView::Last,
            request_id: Some("req-first".to_owned()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(first["request"]["request_id"], "req-first");
    assert_eq!(first["request"]["lifecycle_state"], "completed");
    assert!(first["request"]["terminalized_at"].is_string());
    assert_eq!(first["messages"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(first["messages"]["items"][0]["text"], "first reply");

    let missing = agent_session_read(
        &node,
        &ReadWorkerGoal,
        &caller,
        &tools,
        &AgentSessionReadArgs {
            session_id: Some("multi-req-worker".to_owned()),
            view: ReadView::Last,
            request_id: Some("req-unknown".to_owned()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(missing["request"].is_null());
    assert_eq!(missing["messages"]["items"], json!([]));

    node.shutdown().await.expect("shut down test node");
    std::fs::remove_dir_all(&message.admission.path).unwrap();
}

#[nuclei::test]
async fn caller_spawned_background_read_includes_do_not_poll_next_hint() {
    let (mut message, caller, caused) =
        gents_toolcalls::call::lifecycle::admission_fixture::started(
            "agent-read-next-hint",
            gents_session::test_support::no_lifecycle_plugins(),
        )
        .await;
    let node = message.admission.node.clone();
    let tools = AgentToolConfig {
        enabled: true,
        targets: Vec::new(),
    };
    let read_running = agent_session_read(
        &node,
        &ReadWorkerGoal,
        &caller,
        &tools,
        &AgentSessionReadArgs {
            session_id: Some(caused.session_id.clone()),
            view: ReadView::Last,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(read_running["request"]["request_id"], caused.request_id);
    assert_eq!(read_running["request"]["lifecycle_state"], "pending");
    assert_eq!(
        read_running["next"],
        "end your turn — the reply is delivered automatically as a message when finished; do not sleep-poll",
        "{read_running}"
    );

    // Once the caller's background tool call is no longer running, omit `next`.
    message.admission.tool.complete("done").await.unwrap();
    let read_after_settled = agent_session_read(
        &node,
        &ReadWorkerGoal,
        &caller,
        &tools,
        &AgentSessionReadArgs {
            session_id: Some(caused.session_id.clone()),
            view: ReadView::Last,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(
        read_after_settled.get("next").is_none(),
        "settled background call must omit next hint: {read_after_settled}"
    );

    node.shutdown().await.expect("shut down test node");
    std::fs::remove_dir_all(&message.admission.path).unwrap();
}
