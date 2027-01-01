use crate::views::context_calls::*;
use serde_json::json;

async fn request(
    access: &gents_store::config_client::ConfigAccess,
    session: &str,
    requester: Option<&str>,
    created: &str,
) -> String {
    let input = gents_protocol::graphql::graphql_input_literal(&json!({
            "purpose": "normal", "request_id": "shared-logical-id", "node_did": "did:test:accounting",
            "requester_did": requester, "session_id": session, "created_at": created,
            "lifecycle_state": "pending", "agent_did": "default", "backend_id": "backend", "content": "test",
        })).unwrap();
    let data = access
        .write(
            "context_accounting.request_fixture",
            &gents_store::test_support::filed_rows_as(
                access,
                &format!("mutation {{ create_AgentRequest(input: {input}) {{ _docID }} }}"),
            )
            .await,
        )
        .await
        .unwrap();
    gents_store::graphql::created_doc_id(&data, "AgentRequest").unwrap()
}

async fn call(
    access: &gents_store::config_client::ConfigAccess,
    doc: &str,
    call_id: &str,
    session: Option<&str>,
    queued_at: Option<&str>,
    sequence: Option<i64>,
) {
    let mut row = json!({
        "call_id": call_id, "request_id": "shared-logical-id", "request_doc_id": doc,
        "session_id": session, "node_did": "did:test:accounting", "call_kind": "inference",
        "queued_at": queued_at, "call_seq": sequence, "context_accounting_json": "{}",
    });
    if session == Some("") {
        row["_filed_underID"] = session_of(access, doc).await.into();
    }
    let input = gents_protocol::graphql::graphql_input_literal(&row).unwrap();
    access
        .write(
            "context_accounting.call_fixture",
            &gents_store::test_support::filed_rows_as(
                access,
                &format!("mutation {{ create_InferenceCall(input: {input}) {{ _docID }} }}"),
            )
            .await,
        )
        .await
        .unwrap();
}

/// The session the request `doc` is filed under.
async fn session_of(access: &gents_store::config_client::ConfigAccess, doc: &str) -> String {
    let doc = gents_store::graphql::escape_graphql_string(doc);
    let rows = access
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{doc}" }} }}) {{ _filed_underID }} }}"#
        ))
        .await
        .unwrap();
    rows["data"]["AgentRequest"][0]["_filed_underID"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[nuclei::test]
async fn inference_order_and_physical_scope_survive_index_hints() {
    let db = gents_store::test_support::TestStore::start(
        "indexed-context-scopes",
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let access = gents_store::config_client::ConfigAccess::local_as(
        db.node.clone(),
        db.node_identity.did().parse().unwrap(),
    );
    let old = request(
        &access,
        "session",
        Some("did:test:reader"),
        "2026-10-01T00:00:00Z",
    )
    .await;
    let new = request(
        &access,
        "session",
        Some("did:test:reader"),
        "2026-10-02T00:00:00Z",
    )
    .await;
    let foreign_session = request(
        &access,
        "other",
        Some("did:test:reader"),
        "2026-10-03T00:00:00Z",
    )
    .await;
    let foreign_requester = request(&access, "session", None, "2026-10-03T00:00:00Z").await;
    let input = gents_protocol::graphql::graphql_input_literal(&json!({
        "purpose": "normal", "request_id": "shared-logical-id", "node_did": "did:test:other-node",
        "requester_did": "did:test:reader", "session_id": "session",
        "created_at": "2026-10-03T00:00:00Z", "lifecycle_state": "pending",
        "agent_did": "default", "backend_id": "backend", "content": "other node",
    }))
    .unwrap();
    let other = access
        .write(
            "context_accounting.other_node_fixture",
            &gents_store::test_support::filed_rows_as(
                &access,
                &format!("mutation {{ create_AgentRequest(input: {input}) {{ _docID }} }}"),
            )
            .await,
        )
        .await
        .unwrap();
    let other = gents_store::graphql::created_doc_id(&other, "AgentRequest").unwrap();
    let input = gents_protocol::graphql::graphql_input_literal(&json!({
        "call_id": "other-node-call", "request_id": "shared-logical-id", "request_doc_id": other,
        "node_did": "did:test:other-node", "session_id": "session", "call_kind": "inference",
        "queued_at": "2026-10-12T00:00:00Z", "call_seq": 12, "context_accounting_json": "{}",
    }))
    .unwrap();
    access
        .write(
            "context_accounting.other_node_call",
            &gents_store::test_support::filed_rows_as(
                &access,
                &format!("mutation {{ create_InferenceCall(input: {input}) {{ _docID }} }}"),
            )
            .await,
        )
        .await
        .unwrap();
    call(
        &access,
        &old,
        "old-executes-late",
        Some("session"),
        Some("2026-10-05T00:00:00Z"),
        Some(2),
    )
    .await;
    call(
        &access,
        &new,
        "new-executes-early",
        None,
        Some("2026-10-04T00:00:00Z"),
        Some(1),
    )
    .await;
    call(
        &access,
        &foreign_session,
        "spoofed-session-hint",
        Some("session"),
        Some("2026-10-06T00:00:00Z"),
        Some(3),
    )
    .await;
    call(
        &access,
        &foreign_requester,
        "null-requester",
        Some("session"),
        Some("2026-10-07T00:00:00Z"),
        Some(4),
    )
    .await;
    let rows = load_latest_session_context_calls(
        &access,
        "did:test:accounting",
        Some("did:test:reader"),
        "session",
    )
    .await
    .unwrap();
    assert_eq!(
        rows.iter()
            .map(|row| row["call_id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["old-executes-late", "new-executes-early"]
    );
    let rows = load_latest_session_context_calls(&access, "did:test:accounting", None, "session")
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["call_id"], "null-requester");

    for i in 0..CONTEXT_CALL_LIMIT + 2 {
        call(
            &access,
            &old,
            &format!("tied-{i:02}"),
            Some("session"),
            Some("2026-10-08T00:00:00Z"),
            Some(8),
        )
        .await;
    }
    let rows = load_latest_session_context_calls(
        &access,
        "did:test:accounting",
        Some("did:test:reader"),
        "session",
    )
    .await
    .unwrap();
    assert_eq!(rows.len(), CONTEXT_CALL_LIMIT);
    assert_eq!(rows[0]["call_id"], "tied-11");
    assert_eq!(rows[9]["call_id"], "tied-02");

    call(
        &access,
        &old,
        "retained-after-modern-window",
        None,
        Some("2026-10-09T00:00:00Z"),
        Some(9),
    )
    .await;
    let rows = load_latest_session_context_calls(
        &access,
        "did:test:accounting",
        Some("did:test:reader"),
        "session",
    )
    .await
    .unwrap();
    assert_eq!(rows.len(), CONTEXT_CALL_LIMIT);
    assert_eq!(rows[0]["call_id"], "retained-after-modern-window");
    assert_eq!(rows[9]["call_id"], "tied-03");

    let corrupt = gents_protocol::graphql::graphql_input_literal(&json!({
        "call_id": "mismatched-logical-request", "request_id": "another-logical-id",
        "request_doc_id": old, "session_id": "session", "node_did": "did:test:accounting",
        "call_kind": "inference", "queued_at": "2026-10-10T00:00:00Z",
        "context_accounting_json": "{}",
    }))
    .unwrap();
    access
        .write(
            "context_accounting.identity_fixture",
            &gents_store::test_support::filed_rows_as(
                &access,
                &format!("mutation {{ create_InferenceCall(input: {corrupt}) {{ _docID }} }}"),
            )
            .await,
        )
        .await
        .unwrap();
    let error = load_latest_session_context_calls(
        &access,
        "did:test:accounting",
        Some("did:test:reader"),
        "session",
    )
    .await
    .unwrap_err();
    assert!(error
        .to_string()
        .contains("request identity does not match"));
}

#[nuclei::test]
async fn retained_calls_page_past_foreign_rows_and_nullable_cursor_keys() {
    let db = gents_store::test_support::TestStore::start(
        "paged-context-null-keys",
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let access = gents_store::config_client::ConfigAccess::local_as(
        db.node.clone(),
        db.node_identity.did().parse().unwrap(),
    );
    let own = request(&access, "session", None, "2026-10-01T00:00:00Z").await;
    let foreign = request(&access, "other", None, "2026-10-01T00:00:00Z").await;
    for i in 0..PAGE_SIZE + 1 {
        call(
            &access,
            &foreign,
            &format!("z-foreign-{i:04}"),
            Some("session"),
            None,
            None,
        )
        .await;
    }
    call(&access, &own, "a-retained-empty-hint", Some(""), None, None).await;
    let rows = load_latest_session_context_calls(&access, "did:test:accounting", None, "session")
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["call_id"], "a-retained-empty-hint");
}

#[nuclei::test]
async fn retained_call_selection_pages_the_scoped_requests() {
    let db = gents_store::test_support::TestStore::start(
        "paged-context-retained-requests",
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let access = gents_store::config_client::ConfigAccess::local_as(
        db.node.clone(),
        db.node_identity.did().parse().unwrap(),
    );
    let mut ids = Vec::new();
    for i in 0..PAGE_SIZE + 1 {
        ids.push(
            request(
                &access,
                "session",
                None,
                &format!("2026-10-01T00:{:02}:{:02}Z", i / 60, i % 60),
            )
            .await,
        );
    }
    ids.sort();
    call(
        &access,
        ids.last().unwrap(),
        "last-physical-request",
        None,
        None,
        None,
    )
    .await;
    let rows = load_latest_session_context_calls(&access, "did:test:accounting", None, "session")
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["call_id"], "last-physical-request");
}

#[nuclei::test]
async fn retained_branches_truncate_to_latest_before_validating_older_rows() {
    let db = gents_store::test_support::TestStore::start(
        "retained-merge-before-validate",
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let access = gents_store::config_client::ConfigAccess::local_as(
        db.node.clone(),
        db.node_identity.did().parse().unwrap(),
    );
    let own = request(&access, "session", None, "2026-10-01T00:00:00Z").await;
    // 10 newer valid rows in the empty-string retained branch.
    for i in 0..CONTEXT_CALL_LIMIT {
        call(
            &access,
            &own,
            &format!("empty-valid-{i:02}"),
            Some(""),
            Some(&format!("2026-10-02T00:00:{i:02}Z")),
            Some(i as i64),
        )
        .await;
    }
    // 1 older malformed row (mismatched logical request_id) in the null retained branch.
    let older_malformed = gents_protocol::graphql::graphql_input_literal(&json!({
        "call_id": "null-older-malformed",
        "request_id": "mismatched-logical-id",
        "request_doc_id": own,
        "node_did": "did:test:accounting",
        "call_kind": "inference",
        "queued_at": "2026-10-01T00:00:00Z",
        "context_accounting_json": "{}",
    }))
    .unwrap();
    access
        .write(
            "context_accounting.older_malformed_fixture",
            &gents_store::test_support::filed_rows_as(
                &access,
                &format!(
                    "mutation {{ create_InferenceCall(input: {older_malformed}) {{ _docID }} }}"
                ),
            )
            .await,
        )
        .await
        .unwrap();

    let rows = load_latest_session_context_calls(&access, "did:test:accounting", None, "session")
        .await
        .expect("older malformed row outside top CONTEXT_CALL_LIMIT must not poison newer rows");
    assert_eq!(rows.len(), CONTEXT_CALL_LIMIT);
    assert_eq!(rows[0]["call_id"], "empty-valid-09");
    assert_eq!(rows[CONTEXT_CALL_LIMIT - 1]["call_id"], "empty-valid-00");
}

#[nuclei::test]
async fn calls_filed_elsewhere_without_a_session_name_reach_no_other_session() {
    let db = gents_store::test_support::TestStore::start(
        "retained-filed-elsewhere",
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let access = gents_store::config_client::ConfigAccess::local_as(
        db.node.clone(),
        db.node_identity.did().parse().unwrap(),
    );
    let own = request(&access, "session", None, "2026-10-01T00:00:00Z").await;
    let other = request(&access, "other", None, "2026-10-01T00:00:00Z").await;
    let elsewhere = session_of(&access, &other).await;
    let load =
        || load_latest_session_context_calls(&access, "did:test:accounting", None, "session");
    let mut expected = Vec::new();
    for (index, session) in [None, Some("")]
        .into_iter()
        .cycle()
        .take(CONTEXT_CALL_LIMIT)
        .enumerate()
    {
        let call_id = format!("own-{index:02}");
        call(
            &access,
            &own,
            &call_id,
            session,
            Some(&format!("2026-10-02T00:00:{index:02}Z")),
            Some(index as i64),
        )
        .await;
        expected.insert(0, call_id);
    }
    for (index, (session, request_id)) in [
        (None, "shared-logical-id"),
        (Some(""), "shared-logical-id"),
        (None, "another-logical-id"),
        (Some(""), "another-logical-id"),
    ]
    .into_iter()
    .enumerate()
    {
        let input = gents_protocol::graphql::graphql_input_literal(&json!({
            "_filed_underID": elsewhere, "call_id": format!("elsewhere-{index}"),
            "request_id": request_id, "request_doc_id": own, "session_id": session,
            "node_did": "did:test:accounting", "call_kind": "inference",
            "queued_at": format!("2026-10-03T00:00:{index:02}Z"),
            "context_accounting_json": "{}",
        }))
        .unwrap();
        access
            .write(
                "context_accounting.filed_elsewhere",
                &format!("mutation {{ create_InferenceCall(input: {input}) {{ _docID }} }}"),
            )
            .await
            .unwrap();
        let rows = load()
            .await
            .expect("a call of another session does not fail this session's read");
        assert_eq!(
            rows.iter()
                .map(|row| row["call_id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            expected
        );
    }
}

mod query_cost;
