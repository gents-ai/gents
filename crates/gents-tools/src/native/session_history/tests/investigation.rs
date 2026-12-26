use super::*;

#[nuclei::test]
async fn sessions_get_reports_timeline_tools_usage_and_compactions() {
    let db = seeded_node().await;
    let node = db.node.clone();
    let tool = SessionHistoryTool::new(
        node,
        "did:key:z6Mkmuzzq2Ea9TgVB5EnaeY655fERuo15hrBtsL2oT3arco7",
        identity::Did::new(
            ("did:key:z6Mkmuzzq2Ea9TgVB5EnaeY655fERuo15hrBtsL2oT3arco7").to_string(),
        )
        .unwrap(),
    );

    let parsed = load_session_investigation(
        &gents_store::config_client::ConfigAccess::local_as(
            tool.node.clone(),
            db.node_identity.did().parse().unwrap(),
        ),
        &tool.node_did,
        "session-a",
    )
    .await
    .unwrap();

    assert_eq!(parsed.session_id, "session-a");
    assert_eq!(parsed.requests.len(), 2);
    assert_eq!(parsed.tool_calls.total, 1);
    assert_eq!(parsed.tool_calls.by_tool.get("read"), Some(&1));
    assert_eq!(parsed.token_usage.model_calls, 1);
    assert_eq!(parsed.token_usage.input_tokens, Some(100));
    assert_eq!(parsed.token_usage.cached_input_tokens, Some(40));
    assert_eq!(parsed.token_usage.fresh_input_tokens, Some(60));
    assert_eq!(parsed.token_usage.output_tokens, Some(20));
    assert!(!parsed.token_usage.incomplete);
    assert_eq!(parsed.compactions.len(), 1);
    assert_eq!(parsed.compactions[0].scope, "session_prefix");
    assert_eq!(
        parsed.compaction_strategy,
        gents_inference::compaction::CompactionStrategy::StripThenSummarize
    );
    assert_eq!(parsed.context_window, Some(10_000));
    assert_eq!(parsed.compaction_threshold, Some(0.57));
    assert_eq!(
        parsed
            .latest_context
            .as_ref()
            .map(|context| context.accounting.estimated_input_tokens),
        Some(650)
    );
}

#[nuclei::test]
async fn sessions_get_fails_usage_totals_closed_for_partial_rows() {
    let db = seeded_node().await;
    let node = db.node.clone();
    let response = node
        .execute(r#"{ AgentRequest(filter: {request_id: {_eq: "request-a-new"}}) { _docID } }"#)
        .await;
    let request_doc_id = response
        .data
        .as_ref()
        .and_then(|data| data.get("AgentRequest"))
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .and_then(|row| row.get("_docID"))
        .and_then(Value::as_str)
        .unwrap();
    let mutation = format!(
        r#"mutation {{ create_InferenceCall(input: {{
                call_id: "session-a:partial"
                request_id: "request-a-new"
                request_doc_id: "{}"
                node_did: "did:key:z6Mkmuzzq2Ea9TgVB5EnaeY655fERuo15hrBtsL2oT3arco7"
                call_kind: "inference"
                backend_id: "backend-a"
                call_state: "completed"
                call_seq: 2
                queued_at: "2026-06-03T10:05:31Z"
                prompt_tokens: 999
            }}) {{ _docID }} }}"#,
        escape_graphql_string(request_doc_id)
    );
    let response = node
        .execute(&gents_store::test_support::filed_rows(&node, &mutation).await)
        .await;
    assert!(
        !response.has_errors(),
        "partial usage seed: {:?}",
        response.errors
    );
    let mutation = format!(
        r#"mutation {{ create_InferenceCall(input: {{
                call_id: "session-a:invalid-cache"
                request_id: "request-a-new"
                request_doc_id: "{}"
                node_did: "did:key:z6Mkmuzzq2Ea9TgVB5EnaeY655fERuo15hrBtsL2oT3arco7"
                call_kind: "inference"
                backend_id: "backend-a"
                call_state: "completed"
                call_seq: 3
                queued_at: "2026-06-03T10:05:32Z"
                prompt_tokens: 100
                completion_tokens: 10
                cached_input_tokens: 101
            }}) {{ _docID }} }}"#,
        escape_graphql_string(request_doc_id)
    );
    let response = node
        .execute(&gents_store::test_support::filed_rows(&node, &mutation).await)
        .await;
    assert!(
        !response.has_errors(),
        "invalid cache seed: {:?}",
        response.errors
    );

    let snapshot = load_session_investigation(
        &gents_store::config_client::ConfigAccess::local_as(
            node.clone(),
            db.node_identity.did().parse().unwrap(),
        ),
        "did:key:z6Mkmuzzq2Ea9TgVB5EnaeY655fERuo15hrBtsL2oT3arco7",
        "session-a",
    )
    .await
    .unwrap();
    assert_eq!(snapshot.token_usage.model_calls, 3);
    assert_eq!(snapshot.token_usage.calls_with_usage, 1);
    assert_eq!(snapshot.token_usage.input_tokens, None);
    assert_eq!(snapshot.token_usage.output_tokens, None);
    assert_eq!(snapshot.token_usage.charged_tokens, None);
    assert!(snapshot.token_usage.incomplete);
    assert!(snapshot
        .parent_inclusive_audit_usage
        .iter()
        .any(|observation| {
            matches!(observation, crate::native::ParentAuditUsageObservation::Unavailable {
                parent_request_id, error, ..
            } if parent_request_id == "request-a-new"
                && error.contains("cache read exceeds"))
        }));
}

#[nuclei::test]
async fn sessions_get_does_not_join_duplicate_logical_request_ids() {
    let db = seeded_node().await;
    let node = db.node.clone();
    let identities = tempfile::tempdir().unwrap();
    let identity = pin_fixed_signing_identity(identities.path());
    let mut duplicate = gents_protocol::request_admission::AgentRequestCreate::base(
        gents_protocol::request_admission::RequestPurpose::Normal,
        "request-a-new",
        gents_protocol::request_admission::RequestScope::new(
            PIN_FIXED_DID,
            PIN_FIXED_DID,
            "agent-b",
            "session-b",
        ),
        "duplicate-label request fixture",
        "interactive",
        "2026-06-03T11:05:00Z",
        gents_protocol::request_admission::AgentRequestAdmissionRecord::local_self(PIN_FIXED_DID),
    );
    gents_session::request::admission::sign_agent_request_create(&identity, &mut duplicate)
        .await
        .unwrap();
    let response = gents_store::config_client::ConfigAccess::write_local_response(
        &node,
        "test.session_history.duplicate_request",
        &gents_store::test_support::filed_rows(&node, &duplicate.graphql_mutation().unwrap()).await,
    )
    .await
    .unwrap();
    gents_store::graphql::ensure_no_errors(&response, "duplicate-label request").unwrap();
    let response = node
        .execute(
            r#"{
                    AgentRequest(filter: {
                        request_id: {_eq: "request-a-new"},
                        session_id: {_eq: "session-b"}
                    }) { _docID }
                }"#,
        )
        .await;
    assert!(
        !response.has_errors(),
        "duplicate-label request lookup: {:?}",
        response.errors
    );
    let outsider_doc_id = response
        .data
        .as_ref()
        .and_then(|data| data.get("AgentRequest"))
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .and_then(|row| row.get("_docID"))
        .and_then(Value::as_str)
        .expect("outsider request document ID");
    let mutation = format!(
        r#"mutation {{ create_InferenceCall(input: {{
                call_id: "session-b:duplicate-label-call"
                request_id: "request-a-new"
                request_doc_id: "{}"
                node_did: "did:key:z6Mkmuzzq2Ea9TgVB5EnaeY655fERuo15hrBtsL2oT3arco7"
                call_kind: "inference"
                backend_id: "backend-a"
                call_state: "completed"
                call_seq: 1
                queued_at: "2026-06-03T11:05:01Z"
                prompt_tokens: 900
                completion_tokens: 90
                usage_completeness: "complete"
            }}) {{ _docID }} }}"#,
        escape_graphql_string(outsider_doc_id)
    );
    let response = node
        .execute(&gents_store::test_support::filed_rows(&node, &mutation).await)
        .await;
    assert!(
        !response.has_errors(),
        "outsider inference: {:?}",
        response.errors
    );

    let snapshot = load_session_investigation(
        &gents_store::config_client::ConfigAccess::local_as(
            node.clone(),
            db.node_identity.did().parse().unwrap(),
        ),
        "did:key:z6Mkmuzzq2Ea9TgVB5EnaeY655fERuo15hrBtsL2oT3arco7",
        "session-a",
    )
    .await
    .unwrap();
    assert_eq!(snapshot.token_usage.model_calls, 1);
    assert_eq!(snapshot.token_usage.input_tokens, Some(100));
    assert_eq!(snapshot.token_usage.charged_tokens, Some(120));
}

#[nuclei::test]
async fn sessions_report_only_rows_filed_under_them() {
    let db = seeded_node().await;
    let node = db.node.clone();
    let access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        db.node_identity.did().parse().unwrap(),
    );
    let before = load_session_investigation(&access, PIN_FIXED_DID, "session-a")
        .await
        .unwrap();
    let listed = load_session_history_snapshot_with_access(&access, PIN_FIXED_DID, Some(10))
        .await
        .unwrap();
    let sessions = node
        .execute(r#"{ AgentSession(filter: { session_id: { _eq: "session-b" } }) { _docID } }"#)
        .await;
    let session_b = sessions.data.as_ref().unwrap()["AgentSession"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    for mutation in [
        r#"mutation { create_AgentToolCall(input: {
            _filed_underID: "SESSION_B", tool_call_key: "misfiled", tool_call_id: "misfiled",
            request_id: "request-a-new", session_id: "session-a", node_did: "NODE",
            tool_name: "read", status: "completed", lifecycle_state: "completed"
        }) { _docID } }"#,
        r#"mutation { create_InferenceCall(input: {
            _filed_underID: "SESSION_B", call_id: "misfiled", request_id: "request-a-new",
            session_id: "session-a", node_did: "NODE", call_kind: "inference",
            call_state: "completed", call_seq: 9, queued_at: "2026-06-05T10:05:30Z",
            prompt_tokens: 7, completion_tokens: 7, usage_completeness: "complete"
        }) { _docID } }"#,
        r#"mutation { create_CompactionEntry(input: {
            _filed_underID: "SESSION_B", compaction_key: "misfiled", session_id: "session-a",
            node_did: "NODE", sequence: 7, original_tokens: 1, compacted_tokens: 1,
            created_at: "2026-06-05T10:07:00Z"
        }) { _docID } }"#,
        r#"mutation { create_AgentRequest(input: {
            _filed_underID: "SESSION_B", request_id: "misfiled", purpose: "normal",
            session_id: "session-a", node_did: "NODE", agent_did: "agent-a",
            lifecycle_state: "completed", created_at: "2026-06-05T10:00:00Z"
        }) { _docID } }"#,
    ] {
        let mutation = mutation
            .replace("NODE", PIN_FIXED_DID)
            .replace("SESSION_B", &session_b);
        let response = node.execute(&mutation).await;
        assert!(!response.has_errors(), "{:?}", response.errors);
    }
    let after = load_session_investigation(&access, PIN_FIXED_DID, "session-a")
        .await
        .unwrap();
    assert_eq!(after.requests.len(), before.requests.len());
    assert_eq!(after.tool_calls.total, before.tool_calls.total);
    assert_eq!(
        after.token_usage.model_calls,
        before.token_usage.model_calls
    );
    assert_eq!(after.compactions.len(), before.compactions.len());
    let relisted = load_session_history_snapshot_with_access(&access, PIN_FIXED_DID, Some(10))
        .await
        .unwrap();
    let counts = |snapshot: &SessionHistorySnapshot, session: &str| {
        let row = snapshot
            .sessions
            .iter()
            .find(|row| row.session_id == session)
            .unwrap();
        (row.request_count, row.message_count, row.compaction_count)
    };
    assert_eq!(counts(&relisted, "session-a"), counts(&listed, "session-a"));
}
