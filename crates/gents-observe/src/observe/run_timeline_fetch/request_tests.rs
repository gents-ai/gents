use gents_session::test_support::{
    file_row, no_lifecycle_plugins, AgentHome, ClaimedRequest, Stage,
};
use gents_store::identity::NodeIdentity;
use serde_json::{json, Value};

use super::{
    load_run_timeline_rows, load_settled_run_timeline_rows_in_session, RUN_TIMELINE_SETTLE_BOUND,
};

/// A timeline's root and the requests it caused are filed in the session they
/// name and agree with their cause; two sessions that hold the root's ID need
/// the session to select one.
#[nuclei::test]
async fn a_timeline_holds_requests_filed_in_the_session_they_name() {
    let home = AgentHome::start_with("timeline-requests", no_lifecycle_plugins()).await;
    let own = ClaimedRequest::client_signed(&home, &home.binding)
        .ids("shared", "own-session")
        .drive(Stage::Executing)
        .await;
    let user = home.store.client_access(&home.user);
    let file = async |filed: &str, fields: Value| {
        let mut row = json!({
            "purpose": "normal", "node_did": home.node_did(), "agent_did": home.agent_did(),
            "requester_did": home.user.did(), "session_id": filed, "content": "other",
            "lifecycle_state": "failed", "created_at": "2026-01-01T00:00:00Z",
            "retry_key": format!("{filed}:{fields}"),
        });
        for (name, value) in fields.as_object().unwrap() {
            row[name] = value.clone();
        }
        file_row(
            &user,
            home.node_did(),
            filed,
            home.agent_did(),
            ("AgentRequest", gents_protocol::schemas::AGENT_REQUEST),
            row,
        )
        .await
    };
    file(
        "other-session",
        json!({ "request_id": "shared", "session_id": "own-session" }),
    )
    .await;
    for (request_id, session_id, cause) in [
        ("caused", "caused-session", "shared"),
        ("caused-elsewhere", "own-session", "shared"),
        ("caused-otherwise", "caused-session", "another"),
    ] {
        file(
            "caused-session",
            json!({
                "request_id": request_id, "session_id": session_id,
                "caused_by_parent_request_id": cause,
                "caused_by_parent_request_doc_id": own.doc_id,
            }),
        )
        .await;
    }

    let rows = load_run_timeline_rows(&home.agent_access, "shared")
        .await
        .unwrap();
    assert_eq!(rows.request.doc_id.as_ref(), Some(&own.doc_id));
    let mut requests: Vec<_> = rows
        .requests
        .iter()
        .map(|request| request.request_id.as_str())
        .collect();
    requests.sort_unstable();
    assert_eq!(requests, ["caused", "shared"]);

    file("other-session", json!({ "request_id": "shared" })).await;
    assert!(load_run_timeline_rows(&home.agent_access, "shared")
        .await
        .is_err());
    for content in ["first", "second"] {
        file(
            "own-session",
            json!({
                "request_id": "shared", "node_did": "did:key:zAnotherNode", "content": content,
                "created_at": "2126-01-01T00:00:00Z",
            }),
        )
        .await;
    }
    let selected = load_settled_run_timeline_rows_in_session(
        &home.agent_access,
        "shared",
        Some("own-session"),
        RUN_TIMELINE_SETTLE_BOUND,
    )
    .await
    .unwrap();
    assert_eq!(selected.request.doc_id.as_ref(), Some(&own.doc_id));
    home.node.shutdown().await.expect("node shutdown");
}
