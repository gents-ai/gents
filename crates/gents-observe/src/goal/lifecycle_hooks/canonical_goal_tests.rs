use serde_json::json;

use super::*;

fn row(collection: &str, value: serde_json::Value) -> Row {
    Row {
        doc: DocRef::new(collection, value["_docID"].as_str().unwrap()),
        revision: 0,
        value,
    }
}

/// An older Goal that carries the session's text, filed under another
/// session, is neither chosen nor decoded.
#[test]
fn the_canonical_goal_is_filed_under_the_session() {
    let sessions = [row(
        "AgentSession",
        json!({
            "_docID": "session-doc", "session_id": "subject", "node_did": "node",
            "requester_did": null, "agent_did": "agent",
            "created_at": "2026-01-01T00:00:00Z",
        }),
    )];
    let goal = |doc: &str, filed_under: &str, created_at: &str| {
        row(
            "Goal",
            json!({
                "_docID": doc, FILED_UNDER_ID: filed_under, "session_doc_id": "session-doc",
                "goal_id": doc, "session_id": "subject", "node_did": "node",
                "status": "active", "created_at": created_at,
            }),
        )
    };
    let goals = [
        row(
            "Goal",
            json!({ "_docID": "undecodable", FILED_UNDER_ID: "elsewhere", "session_doc_id": "session-doc" }),
        ),
        goal("foreign", "elsewhere", "2020-01-01T00:00:00Z"),
        goal("own", "session-doc", "2026-01-01T00:00:00Z"),
    ];
    let (chosen, shown) = canonical_goal("subject", &sessions, &goals)
        .unwrap()
        .expect("the session's own Goal");
    assert_eq!(chosen.doc_id, "own");
    assert_eq!(shown.doc.doc_id, "own");
    assert!(canonical_goal("subject", &sessions, &goals[..2])
        .unwrap()
        .is_none());
}
