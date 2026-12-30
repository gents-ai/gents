use super::super::*;
use gents_protocol::schemas::AGENT_MESSAGE_NAME;
use gents_store::schema::ensure_runtime_schemas;
use std::sync::Arc;

fn visible(read: SelectedSessionRead) -> ClientStore {
    match read {
        SelectedSessionRead::Visible(patch) => *patch,
        SelectedSessionRead::Absent => panic!("expected the canonical session row"),
    }
}

#[nuclei::test]
async fn pending_edit_request_patch_reads_only_selected_and_replacement_documents() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .expect("node"),
    );
    ensure_runtime_schemas(node.as_ref())
        .await
        .expect("schemas");
    let access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        node.node_identity_did()
            .expect("fixture reader identity")
            .parse()
            .expect("fixture DID"),
    );
    let response = access
        .write(
            "test.pending_edit_request_patch",
            &gents_store::test_support::filed_rows_as(
                &access,
                r#"mutation {
                retired: create_AgentRequest(input: {
                    request_id: "edit-retired",
                    purpose: "normal",
                    node_did: "did:test:agent",
                    requester_did: "did:test:requester",
                    agent_did: "default",
                    session_id: "edit-session",
                    content: "old text",
                    lifecycle_state: "superseded",
                    execution_origin: "interactive",
                    created_at: "2026-09-01T00:00:00Z"
                }) { _docID }
                replacement: create_AgentRequest(input: {
                    request_id: "edit-replacement",
                    purpose: "normal",
                    node_did: "did:test:agent",
                    requester_did: "did:test:requester",
                    agent_did: "default",
                    session_id: "edit-session",
                    content: "new text",
                    lifecycle_state: "pending",
                    execution_origin: "interactive",
                    created_at: "2026-09-01T00:00:01Z"
                }) { _docID }
                unrelated: create_AgentRequest(input: {
                    request_id: "other-session-request",
                    purpose: "normal",
                    node_did: "did:test:agent",
                    requester_did: "did:test:requester",
                    agent_did: "default",
                    session_id: "other-session",
                    content: "unrelated",
                    lifecycle_state: "pending",
                    execution_origin: "interactive",
                    created_at: "2026-09-01T00:00:02Z"
                }) { _docID }
            }"#,
            )
            .await,
        )
        .await
        .expect("seed edit and unrelated requests");
    let doc_id = |alias: &str| {
        response["data"][alias][0]["_docID"]
            .as_str()
            .expect("physical request identity")
            .to_owned()
    };
    let selected = doc_id("retired");
    let replacement = doc_id("replacement");
    let patch = load_request_documents_on(
        &access,
        "did:test:agent",
        &[selected.clone(), replacement.clone()],
    )
    .await
    .expect("exact edit request patch");

    assert_eq!(
        patch
            .iter()
            .filter_map(|row| row.doc_id.as_deref())
            .collect::<rapidhash::RapidHashSet<_>>(),
        [selected.as_str(), replacement.as_str()]
            .into_iter()
            .collect()
    );
    assert_eq!(patch.len(), 2, "unrelated session rows stay unread");
    assert!(patch.iter().any(|row| {
        row.request_id == "edit-retired"
            && row.lifecycle_state
                == Some(gents_protocol::request_lifecycle::RequestLifecycleState::Superseded)
    }));
    assert!(patch.iter().any(|row| {
        row.request_id == "edit-replacement"
            && row.lifecycle_state
                == Some(gents_protocol::request_lifecycle::RequestLifecycleState::Pending)
    }));
    let existing_unrelated = serde_json::from_value(serde_json::json!({
        "request_id": "already-local",
        "purpose": "normal",
        "node_did": "did:test:agent",
        "requester_did": "did:test:requester",
        "session_id": "another-session",
        "content": "keep this local row",
        "lifecycle_state": "pending",
        "created_at": "2026-09-01T00:00:03Z"
    }))
    .expect("unrelated local request");
    let merged = ClientStore::from_rows(ClientStoreRows {
        requests: vec![existing_unrelated],
        ..ClientStoreRows::default()
    })
    .merge_chat_patch(ClientStore::from_rows(ClientStoreRows {
        requests: patch,
        ..ClientStoreRows::default()
    }));
    assert_eq!(merged.requests.len(), 3);
    assert!(merged
        .requests
        .iter()
        .any(|row| row.request_id == "already-local"));
}

#[nuclei::test]
async fn fetch_doc_patch_returns_only_matching_rows() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .expect("node"),
    );
    ensure_runtime_schemas(node.as_ref())
        .await
        .expect("schemas");

    let mutation = r#"mutation {
        create_AgentMessage(input: {
            message_key: "sess-1:1",
            session_id: "sess-1",
            node_did: "did:test:agent",
            request_doc_id: "request-sess-1",
            publication: {kind: "request_execution", execution_generation: "generation"},
            outcome: "complete",
            sequence: 1,
            role: "user",
            blocks: [],
            created_at: "2026-05-07T00:00:00Z"
        }) { _docID }
        second: create_AgentMessage(input: {
            message_key: "sess-1:2",
            session_id: "sess-1",
            node_did: "did:test:agent",
            request_doc_id: "request-sess-1",
            publication: {kind: "request_execution", execution_generation: "generation"},
            outcome: "complete",
            sequence: 2,
            role: "assistant",
            blocks: [],
            created_at: "2026-05-07T00:00:01Z"
        }) { _docID }
    }"#;
    let response = node
        .execute(&gents_store::test_support::filed_rows(&node, mutation).await)
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);

    let doc_ids: Vec<String> = response
        .data
        .as_ref()
        .and_then(|d| d.as_object())
        .map(|o| {
            o.values()
                .filter_map(|v| {
                    v.as_array()
                        .and_then(|a| a.first())
                        .and_then(|x| x.get("_docID"))
                        .and_then(|x| x.as_str())
                        .map(String::from)
                })
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(doc_ids.len(), 2);

    let target_id = doc_ids[0].clone();
    let patch = fetch_doc_patch(
        &gents_store::config_client::ConfigAccess::local_as(
            node.clone(),
            identity::Did::new(node.node_identity_did().expect("fixture reader identity"))
                .expect("fixture DID"),
        ),
        "did:test:agent",
        AGENT_MESSAGE_NAME,
        &[&target_id],
    )
    .await
    .expect("fetch_doc_patch");
    assert_eq!(
        patch.store.transcript_messages.len(),
        1,
        "expected exactly one row"
    );
}

#[nuclei::test]
async fn observer_snapshot_excludes_transcript_while_context_read_stays_authoritative() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .expect("node"),
    );
    ensure_runtime_schemas(node.as_ref())
        .await
        .expect("schemas");
    let response = node
        .execute(
            r#"mutation { create_Agent(input: {
                node_did: "did:test:selected", agent_did: "did:test:selected", creation_nonce: "selected", inference_profile_id: "fixture"
            }) { _docID } }"#,
        )
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);
    let response = node
        .execute(
            &gents_store::test_support::filed_rows(
                &node,
                r#"mutation {
                root: create_Node(input: {
                    node_did: "did:test:selected",
                    display_name: "selected",
                    enabled: true,
                    created_at: "2026-08-26T00:00:00Z",
                    created_by: "user"
                }) { _docID }
                message: create_AgentMessage(input: {
                    message_key: "resident:1",
                    session_id: "resident",
                    node_did: "did:test:selected",
                    requester_did: "did:test:local",
                    request_doc_id: "request-resident",
                    publication: {kind: "request_execution", execution_generation: "generation"},
                    outcome: "complete",
                    sequence: 1,
                    role: "user",
                    blocks: [],
                    created_at: "2026-08-26T00:00:00Z"
                }) { _docID }
                tool: create_AgentToolCall(input: {
                    tool_call_key: "resident:tool:1",
                    session_id: "resident",
                    node_did: "did:test:selected",
                    message_sequence: 1,
                    tool_name: "read"
                }) { _docID }
                compaction: create_CompactionEntry(input: {
                    compaction_key: "resident:compaction:1",
                    session_id: "resident",
                    node_did: "did:test:selected",
                    requester_did: "did:test:local",
                    sequence: 1,
                    summary: "summary",
                    messages_compacted: 1,
                    compacted_through_sequence: 1,
                    original_tokens: 10,
                    compacted_tokens: 2,
                    created_at: "2026-08-26T00:00:01Z"
                }) { _docID }
            }"#,
            )
            .await,
        )
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);

    let observed = load_node_snapshot_on(
        &gents_store::config_client::ConfigAccess::local_as(
            node.clone(),
            node.node_identity_did().unwrap().parse().unwrap(),
        ),
        "did:test:selected",
    )
    .await
    .expect("observer snapshot");
    assert!(observed.transcript_messages.is_empty());
    assert!(observed.tool_calls.is_empty());
    assert!(observed.compaction_entries.is_empty());

    let context = load_session_context_store_on(
        &gents_store::config_client::ConfigAccess::local_as(
            node.clone(),
            node.node_identity_did().unwrap().parse().unwrap(),
        ),
        "resident",
        Some("did:test:selected"),
        Some("did:test:local"),
    )
    .await
    .expect("ephemeral context");
    assert_eq!(context.transcript_messages.len(), 1);
    assert_eq!(context.compaction_entries.len(), 1);
    assert_eq!(
        context.compaction_entries[0].summary.as_deref(),
        Some("summary")
    );
    let compaction_metadata = load_session_compaction_entries_on(
        &gents_store::config_client::ConfigAccess::local_as(
            node.clone(),
            node.node_identity_did().unwrap().parse().unwrap(),
        ),
        "resident",
        "did:test:selected",
        Some("did:test:local"),
    )
    .await
    .expect("lightweight session compaction metadata");
    assert_eq!(compaction_metadata.len(), 1);
    assert_eq!(
        compaction_metadata[0].compaction_key,
        "resident:compaction:1"
    );
    assert_eq!(compaction_metadata[0].compacted_through_sequence, Some(1));
}

#[nuclei::test]
async fn load_chat_patch_reads_only_the_selected_local_session() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .expect("node"),
    );
    ensure_runtime_schemas(node.as_ref())
        .await
        .expect("schemas");
    let access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        node.node_identity_did()
            .expect("fixture reader identity")
            .parse()
            .expect("fixture DID"),
    );

    let mutation = r#"mutation {
        selected_session: create_AgentSession(input: {
            session_id: "sess-selected",
            node_did: "did:test:agent",
            requester_did: "did:test:requester",
            agent_did: "default",
            created_at: "2026-07-24T00:00:00Z"
        }) { _docID }
        first_request: create_AgentRequest(input: {
            request_id: "req-selected",
            purpose: "normal",
            node_did: "did:test:agent",
            requester_did: "did:test:requester",
            agent_did: "default",
            session_id: "sess-selected",
            content: "selected",
            lifecycle_state: "processing",
            execution_generation: "generation-selected",
            created_at: "2026-07-24T00:00:00Z"
        }) { _docID }
        foreign_request_twin: create_AgentRequest(input: {
            request_id: "req-selected",
            purpose: "normal",
            node_did: "did:test:agent",
            requester_did: "did:test:foreign-requester",
            agent_did: "default",
            session_id: "sess-selected",
            content: "foreign twin",
            lifecycle_state: "processing",
            execution_generation: "generation-foreign",
            created_at: "2026-07-24T00:00:00Z"
        }) { _docID }
        second_request: create_AgentRequest(input: {
            request_id: "req-unrelated",
            purpose: "normal",
            node_did: "did:test:agent",
            requester_did: "did:test:requester",
            agent_did: "default",
            session_id: "sess-unrelated",
            content: "unrelated",
            lifecycle_state: "completed",
            created_at: "2026-07-24T00:00:00Z"
        }) { _docID }
    }"#;
    let response = node
        .execute(&gents_store::test_support::filed_rows(&node, mutation).await)
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);

    let selected_doc_id = response.data.as_ref().expect("mutation data")["first_request"][0]
        ["_docID"]
        .as_str()
        .expect("physical request identity");
    let observation = gents_protocol::graphql::graphql_input_literal(&serde_json::json!({
        "last_activity_at": "2026-07-24T00:00:01Z",
        "latest_request": {
            "request_doc_id": selected_doc_id,
            "request_id": "req-selected",
            "lifecycle_state": "processing"
        }
    }))
    .expect("session observation literal");
    let response = node
        .execute(&format!(
            r#"mutation {{ update_AgentSession(
                filter: {{ node_did: {{ _eq: "did:test:agent" }}, session_id: {{ _eq: "sess-selected" }} }}
                input: {{ observation: {observation} }}
            ) {{ _docID }} }}"#
        ))
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);

    let patch = visible(
        load_chat_patch(&access, "did:test:agent", "sess-selected", None, None, &[])
            .await
            .expect("selected local chat patch"),
    );
    assert_eq!(patch.requests.len(), 1);
    assert_eq!(patch.requests[0].request_id, "req-selected");
    assert_eq!(
        patch.requests[0].execution_generation.as_deref(),
        Some("generation-selected")
    );
    assert!(
        patch
            .requests
            .iter()
            .all(|row| row.session_id.as_deref() == Some("sess-selected")),
        "unrelated session leaked into selected patch"
    );

    let terminal = gents_protocol::output::TerminalOutput::Message {
        message_doc_id: "bae-terminal-message".to_string(),
    };
    let terminal_literal = gents_protocol::graphql::graphql_input_literal(
        &serde_json::to_value(&terminal).expect("serialize terminal output"),
    )
    .expect("render terminal output");
    let response = node
        .execute(&format!(
            r#"mutation {{
                update_AgentRequest(
                    filter: {{request_id: {{_eq: "req-selected"}}}}
                    input: {{lifecycle_state: "completed", terminal_output: {terminal_literal}}}
                ) {{ _docID }}
            }}"#,
        ))
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);
    let terminal_patch = visible(
        load_chat_patch(
            &access,
            "did:test:agent",
            "sess-selected",
            Some("req-selected"),
            None,
            &[],
        )
        .await
        .expect("terminal selected chat patch"),
    );
    assert_eq!(terminal_patch.requests[0].terminal_output, Some(terminal));
}

#[test]
fn canonical_head_waits_for_its_exact_physical_row_without_fallback() {
    use gents_store::client_error::{BridgeError, BridgeErrorCode};

    let lookup = || super::super::SelectedRequestLookup {
        view: super::super::request_view("did:test:agent", "session", None),
        expected_doc_id: Some("canonical-doc".into()),
        expected_request_id: Some("canonical-request".into()),
    };
    let error = lookup()
        .decode(Vec::new(), "did:test:agent", "session", None)
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<BridgeError>().map(|error| error.code),
        Some(BridgeErrorCode::ProjectionPending)
    );

    let row = serde_json::json!({
        "_docID": "canonical-doc", "request_id": "canonical-request",
        "node_did": "did:test:agent", "session_id": "session",
        "requester_did": null, "purpose": "normal"
    });
    for (field, value) in [
        ("_docID", serde_json::json!("logical-twin-doc")),
        ("request_id", serde_json::json!("different-request")),
        ("node_did", serde_json::json!("did:test:other-node")),
        ("session_id", serde_json::json!("other-session")),
        ("requester_did", serde_json::json!("did:test:other-user")),
        ("purpose", Value::Null),
    ] {
        let mut changed = row.clone();
        changed[field] = value;
        let data = serde_json::json!({"AgentRequest": [changed]});
        let error = lookup()
            .decode(
                serde_json::from_value(data["AgentRequest"].clone()).unwrap(),
                "did:test:agent",
                "session",
                None,
            )
            .unwrap_err();
        assert!(
            error.downcast_ref::<BridgeError>().is_none(),
            "{field} must fail rather than wait: {error}"
        );
    }
    let duplicated = serde_json::json!({"AgentRequest": [row.clone(), row.clone()]});
    assert!(lookup()
        .decode(
            serde_json::from_value(duplicated["AgentRequest"].clone()).unwrap(),
            "did:test:agent",
            "session",
            None,
        )
        .unwrap_err()
        .downcast_ref::<BridgeError>()
        .is_none());
    let arrived = serde_json::json!({"AgentRequest": [row]});
    let rows = lookup()
        .decode(
            serde_json::from_value(arrived["AgentRequest"].clone()).unwrap(),
            "did:test:agent",
            "session",
            None,
        )
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].doc_id.as_deref(), Some("canonical-doc"));
    assert_eq!(rows[0].request_id, "canonical-request");
}

#[test]
fn selected_request_lookup_keeps_unobserved_rows_pending() {
    use gents_store::client_error::{BridgeError, BridgeErrorCode};

    let data = serde_json::json!({ "AgentRequest": [] });
    let lookup = super::super::SelectedRequestLookup {
        view: super::super::request_view("did:test:agent", "session", None),
        expected_doc_id: None,
        expected_request_id: None,
    };
    let error = lookup
        .decode(
            serde_json::from_value(data["AgentRequest"].clone()).unwrap(),
            "did:test:agent",
            "session",
            None,
        )
        .expect_err("unobserved request is pending");
    assert_eq!(
        error.downcast_ref::<BridgeError>().map(|error| error.code),
        Some(BridgeErrorCode::ProjectionPending)
    );

    let head = super::super::SelectedRequestLookup {
        view: super::super::request_view("did:test:agent", "session", None),
        expected_doc_id: Some("canonical-doc".to_string()),
        expected_request_id: Some("canonical-request".to_string()),
    };
    let error = head
        .decode(
            serde_json::from_value(data["AgentRequest"].clone()).unwrap(),
            "did:test:agent",
            "session",
            None,
        )
        .expect_err("unobserved canonical head is pending");
    assert_eq!(
        error.downcast_ref::<BridgeError>().map(|error| error.code),
        Some(BridgeErrorCode::ProjectionPending)
    );
}

#[test]
fn direct_session_read_matches_the_lean_model() {
    let row = serde_json::json!({"node_did":"node", "session_id":"session", "agent_did":"agent", "created_at":"now"});
    for case in gents_lean_vocab::families::client_session_delivery_direct_read::cases::<
        String,
        gents_protocol::client_protocol::SessionRowObservation,
    >() {
        let rows = match case.input.session_row {
            gents_protocol::client_protocol::SessionRowObservation::Absent => vec![],
            gents_protocol::client_protocol::SessionRowObservation::Canonical => vec![row.clone()],
            gents_protocol::client_protocol::SessionRowObservation::Duplicate => {
                vec![row.clone(), row.clone()]
            }
            gents_protocol::client_protocol::SessionRowObservation::OutOfScope => vec![
                serde_json::json!({"node_did":"other", "session_id":"session", "agent_did":"agent", "created_at":"now"}),
            ],
        };
        let result = selected_session_from_rows(
            rows.into_iter()
                .map(|row| serde_json::from_value(row).unwrap())
                .collect(),
            "node",
            "session",
        );
        let actual = match result {
            Ok(None) => "empty",
            Ok(Some(_)) => "visible",
            Err(_) => "integrity_fault",
        };
        case.check(
            gents_lean_vocab::families::client_session_delivery_direct_read::ReadOutput {
                expected: actual.to_owned(),
            },
        );
    }
}

#[nuclei::test]
async fn absent_session_is_empty_even_when_a_request_is_visible() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .unwrap(),
    );
    ensure_runtime_schemas(&node).await.unwrap();
    let access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        node.node_identity_did()
            .expect("fixture reader identity")
            .parse()
            .expect("fixture DID"),
    );
    let response = node
        .execute(
            &gents_store::test_support::filed_rows(
                &node,
                r#"mutation { create_AgentRequest(input: {
        request_id: "request", purpose: "normal", node_did: "node", agent_did: "agent",
        session_id: "missing", content: "hello", lifecycle_state: "pending", created_at: "now"
    }) { _docID } }"#,
            )
            .await,
        )
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);
    let response = node
        .execute(
            r#"mutation { delete_AgentSession(filter: { session_id: { _eq: "missing" } }) { _docID } }"#,
        )
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);
    assert!(matches!(
        load_chat_patch(&access, "node", "missing", Some("request"), None, &[])
            .await
            .unwrap(),
        SelectedSessionRead::Absent
    ));
    node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn load_chat_patch_uses_the_canonical_nullable_session_requester() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .expect("node"),
    );
    ensure_runtime_schemas(node.as_ref())
        .await
        .expect("schemas");
    let access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        node.node_identity_did()
            .expect("fixture reader identity")
            .parse()
            .expect("fixture DID"),
    );
    let response = node
        .execute(
            &gents_store::test_support::filed_rows(
                &node,
                r#"mutation {
                session: create_AgentSession(input: {
                    session_id: "sess-public",
                    node_did: "did:test:agent",
                    requester_did: null,
                    agent_did: "default",
                    created_at: "2026-07-24T00:00:00Z"
                }) { _docID }
                request: create_AgentRequest(input: {
                    request_id: "req-public",
                    purpose: "normal",
                    node_did: "did:test:agent",
                    requester_did: null,
                    agent_did: "default",
                    session_id: "sess-public",
                    content: "public session",
                    lifecycle_state: "completed",
                    created_at: "2026-07-24T00:00:00Z"
                }) { _docID }
            }"#,
            )
            .await,
        )
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);

    let patch = visible(
        load_chat_patch(
            &access,
            "did:test:agent",
            "sess-public",
            Some("req-public"),
            None,
            &[],
        )
        .await
        .expect("canonical nullable requester resolves"),
    );
    assert_eq!(patch.sessions.len(), 1);
    assert_eq!(patch.sessions[0].requester_did, None);
    assert_eq!(patch.requests.len(), 1);
    assert_eq!(patch.requests[0].requester_did, None);
}

#[nuclei::test]
async fn title_request_patch_preserves_existence_without_public_projection() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .expect("node"),
    );
    ensure_runtime_schemas(node.as_ref())
        .await
        .expect("schemas");
    let access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        node.node_identity_did()
            .expect("fixture reader identity")
            .parse()
            .expect("fixture DID"),
    );
    access
        .write(
            "test.title_request_patch",
            &gents_store::test_support::filed_rows_as(
                &access,
                r#"mutation {
                normal: create_AgentRequest(input: {
                    request_id: "patch-normal",
                    caused_by_parent_tool_call_doc_id: "parent-tool-physical",
                    purpose: "normal",
                    node_did: "did:test:agent",
                    agent_did: "default",
                    session_id: "patch-session",
                    content: "normal request",
                    lifecycle_state: "completed",
                    execution_origin: "interactive",
                    created_at: "2026-07-24T00:00:00Z"
                }) { _docID }
                title: create_AgentRequest(input: {
                    request_id: "patch-title",
                    purpose: "title-audit",
                    node_did: "did:test:agent",
                    agent_did: "default",
                    session_id: "patch-session",
                    content: "title audit",
                    lifecycle_state: "completed",
                    execution_origin: "interactive",
                    created_at: "2026-07-24T00:00:01Z"
                }) { _docID }
            }"#,
            )
            .await,
        )
        .await
        .expect("seed title and normal request rows");
    let rows = access
        .execute("{ AgentRequest(filter: {session_id: {_eq: \"patch-session\"}}) { _docID request_id purpose } }")
        .await
        .expect("read exact request identities");
    let rows = rows["data"]["AgentRequest"].as_array().unwrap();
    let id = |request_id: &str| {
        rows.iter()
            .find(|row| row["request_id"] == request_id)
            .and_then(|row| row["_docID"].as_str())
            .expect("created request physical ID")
    };
    let normal_id = id("patch-normal");
    let title_id = id("patch-title");
    let title_only = fetch_doc_patch(
        &gents_store::config_client::ConfigAccess::local_as(
            node.clone(),
            identity::Did::new(node.node_identity_did().expect("fixture reader identity"))
                .expect("fixture DID"),
        ),
        "did:test:agent",
        AGENT_REQUEST_NAME,
        &[title_id],
    )
    .await
    .expect("title-only patch");
    assert_eq!(title_only.observed_documents, 1);
    assert!(title_only
        .missing_doc_ids
        .as_ref()
        .is_some_and(Vec::is_empty));
    assert!(title_only.store.requests.is_empty());

    let mixed = fetch_doc_patch(
        &gents_store::config_client::ConfigAccess::local_as(
            node.clone(),
            identity::Did::new(node.node_identity_did().expect("fixture reader identity"))
                .expect("fixture DID"),
        ),
        "did:test:agent",
        AGENT_REQUEST_NAME,
        &[normal_id, title_id],
    )
    .await
    .expect("mixed patch");
    assert_eq!(mixed.observed_documents, 2);
    assert!(mixed.missing_doc_ids.as_ref().is_some_and(Vec::is_empty));
    assert_eq!(mixed.store.requests.len(), 1);
    assert_eq!(mixed.store.requests[0].request_id, "patch-normal");
    assert_eq!(
        mixed.store.requests[0]
            .caused_by_parent_tool_call_doc_id
            .as_deref(),
        Some("parent-tool-physical")
    );

    let missing = fetch_doc_patch(
        &gents_store::config_client::ConfigAccess::local_as(
            node.clone(),
            identity::Did::new(node.node_identity_did().expect("fixture reader identity"))
                .expect("fixture DID"),
        ),
        "did:test:agent",
        AGENT_REQUEST_NAME,
        &[title_id, "physically-absent-request"],
    )
    .await
    .expect("mixed present/missing patch");
    assert_eq!(missing.observed_documents, 1);
    assert_eq!(
        missing.missing_doc_ids.as_ref().unwrap(),
        &["physically-absent-request".to_owned()]
    );
    assert!(missing.store.requests.is_empty());
    assert!(
        missing.observed_documents < 2,
        "the observer's missing-document predicate must distinguish this batch"
    );
}

#[nuclei::test]
async fn open_questions_put_to_the_reader_arrive_and_answers_follow_by_patch() {
    use crate::client_projection::observe::{reread, Reread};
    use std::collections::BTreeSet;

    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .expect("node"),
    );
    ensure_runtime_schemas(node.as_ref())
        .await
        .expect("schemas");
    let reader = node.node_identity_did().expect("fixture reader identity");
    let question = |alias: &str, node_did: &str, addressee: &str, status: &str, at: &str| {
        format!(
            r#"{alias}: create_Question(input: {{
                question_key: "{alias}",
                node_did: "{node_did}",
                asker_did: "did:agent",
                addressee_did: "{}",
                status: "{status}",
                title: "Plan",
                question: "{{\"prompt\":\"Which plan?\",\"options\":[{{\"id\":\"small\",\"label\":\"Small\"}},{{\"id\":\"large\",\"label\":\"Large\"}}]}}",
                session_id: "alpha-1",
                request_id: "asking",
                reply_agent_did: "did:agent",
                created_at: "{at}",
                updated_at: "{at}"
            }}) {{ _docID }}"#,
            gents_protocol::graphql::escape_graphql_string(addressee)
        )
    };
    let response = node
        .execute(&format!(
            r#"mutation {{
                root: create_Node(input: {{
                    node_did: "did:alpha",
                    display_name: "alpha",
                    enabled: true,
                    created_at: "2026-05-07T00:00:00Z",
                    created_by: "user"
                }}) {{ _docID }}
                {}
                {}
                {}
                {}
            }}"#,
            question("mine", "did:alpha", reader, "open", "2026-05-07T00:00:00Z"),
            question(
                "theirs",
                "did:alpha",
                "did:someone-else",
                "open",
                "2026-05-07T00:00:00Z"
            ),
            question(
                "other_node",
                "did:beta",
                reader,
                "open",
                "2026-05-07T00:00:00Z"
            ),
            question(
                "settled",
                "did:alpha",
                reader,
                "answered",
                "2026-05-08T00:00:00Z"
            )
        ))
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);
    let data = response.data.expect("created questions");
    let mine = data["mine"][0]["_docID"]
        .as_str()
        .expect("doc id")
        .to_owned();
    let theirs = data["theirs"][0]["_docID"]
        .as_str()
        .expect("doc id")
        .to_owned();
    let other_node = data["other_node"][0]["_docID"]
        .as_str()
        .expect("doc id")
        .to_owned();

    let access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(reader).expect("fixture DID"),
    );
    let store = load_node_snapshot_on(&access, "did:alpha")
        .await
        .expect("snapshot");
    assert_eq!(
        store
            .questions
            .iter()
            .map(|row| row.doc_id.as_str())
            .collect::<Vec<_>>(),
        vec![mine.as_str()],
        "the open questions put to the reader, however many newer ones are settled"
    );
    assert_eq!(
        store
            .question_answers
            .iter()
            .map(|row| row.doc_id.as_str())
            .collect::<Vec<_>>(),
        Vec::<&str>::new(),
        "an open question has no answer yet"
    );

    let answer = |alias: &str, question: &str| {
        let escaped = gents_protocol::graphql::escape_graphql_string(question);
        format!(
            r#"{alias}: create_QuestionAnswer(input: {{
                _questionID: "{escaped}",
                question_doc_id: "{escaped}",
                answerer_did: "did:person",
                answer: "{{\"option_ids\":[\"small\"]}}",
                question_hash: "hash",
                reply_request_doc_id: "reply",
                created_at: "2026-05-07T00:01:00Z"
            }}) {{ _docID }}"#
        )
    };
    let response = node
        .execute(&format!(
            "mutation {{ {} {} {} }}",
            answer("mine", &mine),
            answer("theirs", &theirs),
            answer("other_node", &other_node)
        ))
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);
    let data = response.data.expect("created answers");
    let mine_answer = data["mine"][0]["_docID"]
        .as_str()
        .expect("doc id")
        .to_owned();
    let theirs_answer = data["theirs"][0]["_docID"]
        .as_str()
        .expect("doc id")
        .to_owned();
    let other_node_answer = data["other_node"][0]["_docID"]
        .as_str()
        .expect("doc id")
        .to_owned();

    let response = node
        .execute(&format!(
            r#"mutation {{ update_Question(docID: "{}", input: {{ status: "answered" }}) {{ _docID }} }}"#,
            gents_protocol::graphql::escape_graphql_string(&mine)
        ))
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);
    let patch = fetch_doc_patch(&access, "did:alpha", QUESTION_NAME, &[&mine, &theirs])
        .await
        .expect("question patch");
    assert_eq!(patch.store.questions.len(), 1);
    assert_eq!(patch.store.questions[0].status, "answered");
    let patch = fetch_doc_patch(
        &access,
        "did:alpha",
        QUESTION_ANSWER_NAME,
        &[&mine_answer, &theirs_answer, &other_node_answer],
    )
    .await
    .expect("answer patch");
    assert_eq!(
        patch
            .store
            .question_answers
            .iter()
            .map(|row| row.doc_id.as_str())
            .collect::<Vec<_>>(),
        vec![mine_answer.as_str()],
        "other-reader and other-node answers must not leak in answer patches"
    );

    let roots = BTreeSet::from([CollectionRoot::Questions, CollectionRoot::QuestionAnswers]);
    let reloaded = load_collection_roots_on(&access, "did:alpha", &roots)
        .await
        .expect("collection root reload");
    assert!(reloaded.questions.is_empty());
    assert_eq!(
        reloaded
            .question_answers
            .iter()
            .map(|row| row.doc_id.as_str())
            .collect::<Vec<_>>(),
        vec![mine_answer.as_str()]
    );
    let full = load_node_snapshot_on(&access, "did:alpha")
        .await
        .expect("full resync");
    assert!(full.questions.is_empty());
    assert_eq!(
        full.question_answers
            .iter()
            .map(|row| row.doc_id.as_str())
            .collect::<Vec<_>>(),
        vec![mine_answer.as_str()],
        "full node resync must retain question_answers rather than wiping them"
    );

    assert_eq!(
        reread(
            "did:alpha",
            QUESTION_NAME,
            &serde_json::json!({"data": {"Question": [{"_docID": mine, "_deleted": false}]}}),
        )
        .expect("question reread"),
        Reread::Partial(PartialRead {
            roots: BTreeSet::from([CollectionRoot::Questions]),
            ..Default::default()
        })
    );
    assert_eq!(
        reread(
            "did:alpha",
            QUESTION_ANSWER_NAME,
            &serde_json::json!({"data": {"QuestionAnswer": [{"_docID": mine_answer, "_deleted": false}]}}),
        )
        .expect("question answer reread"),
        Reread::Partial(PartialRead {
            roots: BTreeSet::from([CollectionRoot::QuestionAnswers]),
            ..Default::default()
        })
    );
    assert!(supports_doc_patch_collection(QUESTION_NAME));
    assert!(supports_doc_patch_collection(QUESTION_ANSWER_NAME));
}
