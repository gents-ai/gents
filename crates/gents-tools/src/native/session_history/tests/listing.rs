use super::*;

#[nuclei::test]
async fn sessions_marks_only_the_callers_own_session_in_concurrent_tool_scopes() {
    use crate::runtime_context::ToolRequestIdentity;
    use gents_store::config_client::ConfigAccess;

    let identities = tempfile::tempdir().unwrap();
    let owner = pin_fixed_signing_identity(identities.path());
    let other = KeyIdentity::load_or_create(identities.path().join("other.key"), None).unwrap();
    // The fixture writes as the runtime, so the caller is that runtime.
    let node_db = gents_store::test_support::TestStore::start_as(
        "sessions-marks-only-the-callers-own-sess",
        owner.did(),
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = node_db.node.clone();
    gents_store::schema::ensure_runtime_schemas(node.as_ref())
        .await
        .unwrap();
    for (identity, session_id, request_id) in [
        (&owner, "session-a", "latest-request-a"),
        (&owner, "session-b", "latest-request-b"),
        (&other, "session-a", "foreign-latest-request"),
    ] {
        let mutation = format!(
            r#"mutation {{ create_AgentSession(input: {{
                    node_did: "{}", requester_did: "{}", session_id: "{}",
                    agent_did: "shared-agent", created_at: "2026-09-01T00:00:00Z"
                }}) {{ _docID }} }}"#,
            escape_graphql_string(identity.did()),
            escape_graphql_string(identity.did()),
            escape_graphql_string(session_id),
        );
        ConfigAccess::write_local(
            &node,
            "test.sessions.current.session",
            &filed_rows(&node, &mutation).await,
        )
        .await
        .unwrap();
        let mut request = gents_protocol::request_admission::AgentRequestCreate::base(
            gents_protocol::request_admission::RequestPurpose::Normal,
            request_id,
            gents_protocol::request_admission::RequestScope::new(
                identity.did(),
                identity.did(),
                "shared-agent",
                session_id,
            ),
            "sessions current caller fixture",
            "interactive",
            "2026-09-01T00:00:00Z",
            gents_protocol::request_admission::AgentRequestAdmissionRecord::local_self(
                identity.did(),
            ),
        );
        gents_session::request::admission::sign_agent_request_create(identity, &mut request)
            .await
            .unwrap();
        ConfigAccess::write_local(
            &node,
            "test.sessions.current.request",
            &gents_store::test_support::filed_rows(&node, &request.graphql_mutation().unwrap())
                .await,
        )
        .await
        .unwrap();
    }
    let tool = SessionHistoryTool::new(
        node,
        owner.did(),
        identity::Did::new((owner.did()).to_string()).unwrap(),
    );
    let tool = &tool;
    let owner_did = owner.did().to_owned();
    let owner_did = &owner_did;
    let list = |call: gents_loop::tool::ToolCallEnvelope| async move {
        let output = Tool::call(
            tool,
            serde_json::from_value(serde_json::json!({
                "argv": ["list"],
                "options": { "limit": 10 }
            }))
            .unwrap(),
            &call,
        )
        .await
        .unwrap();
        let snapshot: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(snapshot["scope"]["node_did"], owner_did.as_str());
        snapshot["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["is_current"] == true)
            .map(|row| row["session_id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let scoped_list = |node_did: String, session_id: &str| {
        let scope_call = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry {
            identity: Some(ToolRequestIdentity::new(
                Some(node_did.clone()),
                Some(node_did),
                Some("shared-agent".into()),
                Some("caller-request-not-the-latest-request".into()),
            )),
            session_id: Some(session_id.to_owned()),
            ..gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
                None,
                nuclei::sync::CancellationToken::new(),
            )
        }
        .call();
        list(scope_call)
    };
    let (a, b) = nuclei::join!(
        scoped_list(owner.did().to_owned(), "session-a"),
        scoped_list(owner.did().to_owned(), "session-b"),
    );
    assert_eq!(a, vec!["session-a"]);
    assert_eq!(b, vec!["session-b"]);
    let scope_call = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry {
        identity: Some(ToolRequestIdentity::new(
            Some(other.did().to_owned()),
            Some(other.did().to_owned()),
            None,
            None,
        )),
        session_id: Some("session-a".to_owned()),
        ..gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
            None,
            nuclei::sync::CancellationToken::new(),
        )
    }
    .call();
    let unauthorized = Tool::call(
        tool,
        serde_json::from_value(serde_json::json!({"argv": ["list"]})).unwrap(),
        &scope_call,
    )
    .await
    .unwrap_err();
    assert!(unauthorized.to_string().contains("running node"));
    assert!(list(gents_loop::tool::ToolCallEnvelope::default())
        .await
        .is_empty());
}

#[nuclei::test]
async fn session_history_snapshot_reports_recent_agent_sessions() {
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

    let access =
        gents_store::config_client::ConfigAccess::local_as(tool.node.clone(), tool.actor.clone());
    let snapshot = load_session_history_snapshot_with_access(&access, &tool.node_did, Some(2))
        .await
        .unwrap();

    assert_eq!(
        snapshot.node_did,
        "did:key:z6Mkmuzzq2Ea9TgVB5EnaeY655fERuo15hrBtsL2oT3arco7"
    );
    assert_eq!(snapshot.limit, 2);
    assert_eq!(
        snapshot
            .sessions
            .iter()
            .map(|session| session.session_id.as_str())
            .collect::<Vec<_>>(),
        vec!["session-b", "session-a"]
    );

    let session_a = snapshot
        .sessions
        .iter()
        .find(|session| session.session_id == "session-a")
        .unwrap();
    assert_eq!(
        session_a.title.as_ref().map(|title| title.text.as_str()),
        Some("OpenAI Agent")
    );
    assert_eq!(session_a.tags, vec!["review"]);
    assert_eq!(session_a.agent_did.as_deref(), Some("agent-a"));
    assert_eq!(session_a.closed_at, None);
    assert_eq!(
        session_a.created_at.as_deref(),
        Some("2026-06-03T09:55:00Z")
    );
    assert_eq!(
        session_a.latest_request_id.as_deref(),
        Some("request-a-new")
    );
    assert_eq!(
        session_a.latest_request_lifecycle_state,
        Some(RequestLifecycleState::Processing)
    );
    assert_eq!(session_a.request_count, 2);
    assert_eq!(session_a.message_count, 2);
    assert_eq!(
        session_a.latest_message_at.as_deref(),
        Some("2026-06-03T10:06:00Z")
    );
    assert_eq!(session_a.compaction_count, 1);
    assert_eq!(
        session_a.last_compacted_at.as_deref(),
        Some("2026-06-03T10:07:00Z")
    );
    let read_transcript = Tool::call(
        &tool,
        serde_json::from_value(serde_json::json!({"argv": ["read", "session-a"]})).unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect("sessions read aliases transcript");
    let read_json: serde_json::Value = serde_json::from_str(&read_transcript).unwrap();
    assert_eq!(read_json["session_id"], "session-a");
    assert!(read_json["messages"].is_array(), "{read_json}");

    let error = Tool::call(
        &tool,
        serde_json::from_value(serde_json::json!({"argv": ["messages"]})).unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap_err();
    let msg = error.to_string();
    assert!(
        msg.contains("unsupported sessions action") && msg.contains("transcript"),
        "{msg}"
    );

    let doc_id_err = Tool::call(
        &tool,
        serde_json::from_value(
            serde_json::json!({"argv": ["transcript", "bae-00000000-0000-0000-0000-000000000001"]}),
        )
        .unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        doc_id_err.contains("_docID") && doc_id_err.contains("session_id"),
        "{doc_id_err}"
    );
}
