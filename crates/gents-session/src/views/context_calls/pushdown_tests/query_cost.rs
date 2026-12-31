use super::*;
use crate::test_support::MeasuredRead;
use crate::views::context_calls::CONTEXT_CALL_LIMIT;
use serde_json::json;
use std::sync::atomic::Ordering;

async fn seed_unrelated_completed_requests(
    access: &gents_store::config_client::ConfigAccess,
    count: usize,
) -> usize {
    let inputs = (0..count).map(|i| json!({
        "purpose": "normal", "request_id": format!("unrelated-{i}"),
        "node_did": "did:test:accounting", "requester_did": null,
        "session_id": "session", "created_at": format!("2026-10-01T00:{:02}:{:02}Z", i / 60, i % 60),
        "lifecycle_state": "completed", "agent_did": "default", "backend_id": "backend",
        "content": "unrelated completed request",
    })).collect::<Vec<_>>();
    let input = gents_protocol::graphql::graphql_input_literal(&json!(inputs)).unwrap();
    let data = access
        .write(
            "context_accounting.unrelated_fixture",
            &gents_store::test_support::filed_rows_as(
                access,
                &format!("mutation {{ create_AgentRequest(input: {input}) {{ _docID }} }}"),
            )
            .await,
        )
        .await
        .unwrap();
    let documents = gents_store::graphql::mutation_documents(&data, "create_AgentRequest")
        .unwrap()
        .unwrap();
    assert_eq!(documents.len(), count);
    documents
        .iter()
        .map(|row| row["_docID"].as_str().unwrap().len())
        .sum()
}

#[nuclei::test]
async fn query_inputs_do_not_grow_with_unrelated_completed_requests() {
    let db = gents_store::test_support::TestStore::start(
        "context-query-input-cost",
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let access = gents_store::config_client::ConfigAccess::local_as(
        db.node.clone(),
        db.node_identity.did().parse().unwrap(),
    );
    let own = request(&access, "session", None, "2026-10-01T00:00:00Z").await;
    for i in 0..CONTEXT_CALL_LIMIT {
        call(
            &access,
            &own,
            &format!("modern-{i:02}"),
            Some("session"),
            Some("2026-10-08T00:00:00Z"),
            Some(i64::try_from(i).unwrap()),
        )
        .await;
    }
    let before = MeasuredRead::new(&access);
    let original =
        load_latest_session_context_calls(&before, "did:test:accounting", None, "session")
            .await
            .unwrap();
    assert_eq!(original.len(), CONTEXT_CALL_LIMIT);

    let unrelated_id_bytes = seed_unrelated_completed_requests(&access, 1000).await;
    let after = MeasuredRead::new(&access);
    let same = load_latest_session_context_calls(&after, "did:test:accounting", None, "session")
        .await
        .unwrap();
    assert_eq!(same, original);
    assert!(after.queries.load(Ordering::Relaxed) <= before.queries.load(Ordering::Relaxed));
    assert!(after.max_bytes.load(Ordering::Relaxed) <= before.max_bytes.load(Ordering::Relaxed));

    call(
        &access,
        &own,
        "retained-late",
        None,
        Some("2026-10-09T00:00:00Z"),
        Some(10),
    )
    .await;
    let retained = MeasuredRead::new(&access);
    let rows = load_latest_session_context_calls(&retained, "did:test:accounting", None, "session")
        .await
        .unwrap();
    assert_eq!(rows.len(), CONTEXT_CALL_LIMIT);
    assert_eq!(rows[0]["call_id"], "retained-late");
    assert!(retained.max_bytes.load(Ordering::Relaxed) < unrelated_id_bytes);

    if let Ok(path) = std::env::var("GENTS_CONTEXT_READ_PROFILE") {
        let profile = json!({
            "unrelated_completed_requests": 1000,
            "unrelated_physical_id_bytes": unrelated_id_bytes,
            "hot_before": before.snapshot(),
            "hot_after": after.snapshot(),
            "retained_after": retained.snapshot(),
        });
        nuclei::fs::write(path, serde_json::to_vec_pretty(&profile).unwrap())
            .await
            .unwrap();
    }
}

/// Calls an import brought: they name no request of this node and account no tokens.
async fn imported_calls(access: &gents_store::config_client::ConfigAccess, count: usize) {
    let inputs = (0..count)
        .map(|i| {
            json!({
                "call_id": format!("imported-{i}"), "request_id": "import:session",
                "request_doc_id": "import:session", "node_did": "did:test:accounting",
                "session_id": "session", "call_kind": "inference", "call_seq": i,
                "queued_at": format!("2026-09-01T00:{:02}:{:02}Z", i / 60, i % 60),
            })
        })
        .collect::<Vec<_>>();
    let input = gents_protocol::graphql::graphql_input_literal(&json!(inputs)).unwrap();
    access
        .write(
            "context_accounting.imported_fixture",
            &gents_store::test_support::filed_rows_as(
                access,
                &format!("mutation {{ create_InferenceCall(input: {input}) {{ _docID }} }}"),
            )
            .await,
        )
        .await
        .unwrap();
}

#[nuclei::test]
async fn calls_without_accounting_are_not_paged_through() {
    let db = gents_store::test_support::TestStore::start(
        "context-unaccounted-history",
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let access = gents_store::config_client::ConfigAccess::local_as(
        db.node.clone(),
        db.node_identity.did().parse().unwrap(),
    );
    let own = request(&access, "session", None, "2026-10-01T00:00:00Z").await;
    imported_calls(&access, 300).await;

    let imported = MeasuredRead::new(&access);
    let rows = load_latest_session_context_calls(&imported, "did:test:accounting", None, "session")
        .await
        .unwrap();
    assert!(rows.is_empty(), "{rows:?}");
    // The indexed page, and one request for the two probes of calls that name no session.
    assert_eq!(imported.queries.load(Ordering::Relaxed), 2);

    // The session goes on after its import.
    for (sequence, call_id) in ["native-first", "native-second"].into_iter().enumerate() {
        call(
            &access,
            &own,
            call_id,
            Some("session"),
            Some(&format!("2026-10-08T00:00:0{sequence}Z")),
            Some(i64::try_from(sequence).unwrap()),
        )
        .await;
    }
    let mixed = MeasuredRead::new(&access);
    let rows = load_latest_session_context_calls(&mixed, "did:test:accounting", None, "session")
        .await
        .unwrap();
    assert_eq!(
        rows.iter()
            .map(|row| row["call_id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["native-second", "native-first"]
    );
    // One indexed page, its calls' requests, and the probes.
    assert_eq!(mixed.queries.load(Ordering::Relaxed), 3);
}
