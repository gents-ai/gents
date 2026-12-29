use super::*;
use crate::request::lifecycle::queue::{next_append_sequence_in_transaction, SequenceExhausted};
use crate::test_support::{ClaimedRequest, Stage};
use gents_store::test_support::{bare_session, filed_rows, filed_rows_as};

/// A request is queued in the session it is filed under, whatever session its
/// own text names.
#[nuclei::test]
async fn a_request_filed_under_another_session_does_not_hold_the_named_one() {
    let home = gents_documents::test_support::SignedHome::start(
        "queue-filed-session",
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let binding = gents_inference::test_support::default_agent(&home).await;
    let waiting = ClaimedRequest::client_signed(&home, &binding)
        .ids("waiting-request", "waiting-session")
        .drive(Stage::Admitted)
        .await;
    let request = waiting.lifecycle.request().clone();
    let access = &waiting.agent_access;
    let other = crate::test_support::create_agent_owned_session(
        access,
        &request.node_did,
        "other-session",
        request.requester_did.as_deref(),
    )
    .await;
    let create = |request_id: &str, relation: &str| {
        format!(
            r#"mutation {{ create_AgentRequest(input: {{ {relation}
                request_id: "{request_id}", purpose: "normal", node_did: "{}", agent_did: "{}",
                session_id: "{}", content: "work", lifecycle_state: "processing",
                created_at: "2020-01-01T00:00:00Z", retry_count: 0, request_hop: 0
            }}) {{ _docID }} }}"#,
            escape_graphql_string(&request.node_did),
            escape_graphql_string(&request.agent_did),
            escape_graphql_string(&request.session_id),
        )
    };
    let allowed = async || {
        access
            .transact_readonly("test.queue_filed_session", |txn| {
                let request = &request;
                Box::pin(async move {
                    crate::request::lifecycle::query::claim_queue_allows(txn, request).await
                })
            })
            .await
            .unwrap()
    };

    access
        .write(
            "test.misfiled_request",
            &create("misfiled", &format!(r#"_filed_underID: "{other}","#)),
        )
        .await
        .unwrap();
    assert!(allowed().await);

    access
        .write(
            "test.filed_request",
            &filed_rows_as(access, &create("filed", "")).await,
        )
        .await
        .unwrap();
    assert!(!allowed().await);
}

#[nuclei::test]
async fn the_next_sequence_counts_only_the_filed_session_and_never_wraps() {
    for (collection, field) in [
        ("AgentMessage", "sequence"),
        ("AgentToolCall", "message_sequence"),
    ] {
        let db = AgentHome::start(&format!("sequence-{collection}")).await;
        let session = "sequence-session";
        bare_session(&db.node, db.node_did(), session).await;
        let other = bare_session(&db.node, db.node_did(), "other-session").await;
        let create = |relation: &str| {
            format!(
                r#"mutation {{ create_{collection}(input: {{ {relation}
                    node_did: "{}", session_id: "{session}", {field}: {}{}
                }}) {{ _docID }} }}"#,
                escape_graphql_string(db.node_did()),
                u32::MAX,
                if collection == "AgentToolCall" {
                    r#", await_mode: "background""#
                } else {
                    ""
                },
            )
        };
        let next = async || {
            let txn = ConfigApplyTxn::begin_local(&db.node, None).await.unwrap();
            let next = next_append_sequence_in_transaction(&txn, db.node_did(), session).await;
            txn.discard().await.unwrap();
            next
        };
        let misfiled = create(&format!(r#"_filed_underID: "{other}","#));
        let written = db.node.execute(&misfiled).await;
        assert!(!written.has_errors(), "{:?}", written.errors);
        assert_eq!(next().await.unwrap(), 1);

        let filed = filed_rows(&db.node, &create("")).await;
        let written = db.node.execute(&filed).await;
        assert!(!written.has_errors(), "{:?}", written.errors);
        let refused = next().await.unwrap_err();
        assert_eq!(
            refused.downcast_ref::<SequenceExhausted>(),
            Some(&SequenceExhausted {
                session_id: session.to_owned(),
                collection,
            }),
            "{refused:#}"
        );
    }
}
