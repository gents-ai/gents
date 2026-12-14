//! A running Agent edits real files; the person keeps or undoes the result.

use std::path::Path;

use gents_inference::test_support::scripted_backend::{StreamChunk, StreamPlan, StreamResponse};
use gents_protocol::session_review::{ReviewUndoRequest, ReviewUndone, SessionReview};

use super::support::RunningDesktop;

const SESSION: &str = "sess_review";

fn turn(marker: &'static str, calls: Vec<StreamChunk>) -> StreamPlan {
    StreamPlan::current_authored_user(
        marker,
        vec![
            StreamResponse::streams(marker, calls),
            StreamResponse::completes(marker, ["done"]),
        ],
    )
}

fn write(id: &str, path: &str, content: &str) -> StreamChunk {
    StreamChunk::tool_call(
        id,
        "write",
        serde_json::json!({"path": path, "content": content}).to_string(),
    )
}

fn edit(id: &str, path: &str, old: &str, new: &str) -> StreamChunk {
    StreamChunk::tool_call(
        id,
        "edit",
        serde_json::json!({"path": path, "edits": [{"old_text": old, "new_text": new}]})
            .to_string(),
    )
}

async fn run(desktop: &RunningDesktop, request_id: &str, marker: &str) {
    let request = desktop.send(SESSION, request_id, marker).await;
    desktop.wait_for_request_state(&request, "completed").await;
}

async fn review(desktop: &RunningDesktop) -> SessionReview {
    desktop
        .core
        .session_review(desktop.node_did(), SESSION)
        .await
        .unwrap()
}

fn calls<'a>(review: &'a SessionReview, path: &Path) -> Vec<&'a str> {
    review
        .files
        .iter()
        .find(|file| Path::new(&file.path) == path)
        .map(|file| {
            file.edits
                .iter()
                .map(|edit| edit.tool_call_doc_id.as_str())
                .collect()
        })
        .unwrap_or_default()
}

/// Undoes `path` from its `from`th recorded edit through its last one.
async fn undo(desktop: &RunningDesktop, path: &Path, from: usize) -> anyhow::Result<ReviewUndone> {
    let review = review(desktop).await;
    let calls = calls(&review, path);
    desktop
        .core
        .undo_reviewed_file(&ReviewUndoRequest {
            node_did: desktop.node_did().into(),
            session_id: SESSION.into(),
            path: path.to_str().unwrap().into(),
            from: calls[from].into(),
            through: calls.last().unwrap().to_string(),
        })
        .await
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn an_agents_edits_are_listed_across_turns_and_undone_only_while_untouched() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let (existing, created) = (root.join("existing.txt"), root.join("created.txt"));
    std::fs::write(&existing, "one\ntwo\n").unwrap();

    let desktop = RunningDesktop::start_with_files(
        vec![
            turn(
                "REVIEW-FIRST",
                vec![
                    edit("tc_first", "existing.txt", "one", "ONE"),
                    write("tc_created", "created.txt", "new\n"),
                ],
            ),
            turn(
                "REVIEW-SECOND",
                vec![edit("tc_second", "existing.txt", "two", "TWO")],
            ),
            turn(
                "REVIEW-THIRD",
                vec![edit("tc_third", "existing.txt", "ONE", "1")],
            ),
        ],
        Some(&root),
    )
    .await;
    std::fs::write(
        desktop
            .runtime
            .home_path()
            .join(gents_store::local::home::RUNTIME_STATE_FILE_NAME),
        serde_json::json!({
            "graphql": desktop.runtime.graphql(),
            "node_name": "Served Runtime",
            "node_did": desktop.node_did(),
        })
        .to_string(),
    )
    .unwrap();

    run(&desktop, "req_first", "REVIEW-FIRST").await;
    run(&desktop, "req_second", "REVIEW-SECOND").await;
    assert_eq!(std::fs::read_to_string(&existing).unwrap(), "ONE\nTWO\n");
    let listed = review(&desktop).await;
    assert!(!listed.working);
    assert_eq!(calls(&listed, &existing).len(), 2);
    assert_eq!(calls(&listed, &created).len(), 1);

    // The person's own edit on top is never overwritten.
    std::fs::write(&existing, "ONE\nTWO\nmine\n").unwrap();
    let refused = undo(&desktop, &existing, 0).await.unwrap_err();
    assert!(refused.to_string().contains("changed after"), "{refused:#}");
    assert_eq!(
        std::fs::read_to_string(&existing).unwrap(),
        "ONE\nTWO\nmine\n"
    );

    // Undoing the second edit alone returns to what the first one left.
    std::fs::write(&existing, "ONE\nTWO\n").unwrap();
    assert_eq!(
        undo(&desktop, &existing, 1).await.unwrap(),
        ReviewUndone::Restored
    );
    assert_eq!(std::fs::read_to_string(&existing).unwrap(), "ONE\ntwo\n");

    // A file the Agent created is removed.
    assert_eq!(
        undo(&desktop, &created, 0).await.unwrap(),
        ReviewUndone::Removed
    );
    assert!(!created.exists());

    // The undone edit sits between the first and the third, so only the third
    // can be undone.
    run(&desktop, "req_third", "REVIEW-THIRD").await;
    let refused = undo(&desktop, &existing, 0).await.unwrap_err();
    assert!(refused.to_string().contains("between"), "{refused:#}");
    assert_eq!(
        undo(&desktop, &existing, 2).await.unwrap(),
        ReviewUndone::Restored
    );
    assert_eq!(std::fs::read_to_string(&existing).unwrap(), "ONE\ntwo\n");

    desktop.shutdown().await;
}
