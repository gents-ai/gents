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
            turn(
                "REVIEW-DELEGATES",
                vec![StreamChunk::tool_call(
                    "tc_delegate",
                    "agent",
                    serde_json::json!({
                        "argv": ["new", "worker"], "options": {"prompt": "REVIEW-WORKER"}
                    })
                    .to_string(),
                )],
            ),
            turn(
                "REVIEW-WORKER",
                vec![write("tc_worker", "worker.txt", "from the worker\n")],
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
    assert_eq!(listed.unreadable_edits, 0);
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

    // So is a permission change, which Undo would otherwise restore over.
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::write(&existing, "ONE\nTWO\n").unwrap();
    let mode = std::fs::metadata(&existing).unwrap().permissions().mode();
    std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(mode | 0o111)).unwrap();
    let refused = undo(&desktop, &existing, 0).await.unwrap_err();
    assert!(refused.to_string().contains("changed after"), "{refused:#}");
    assert_eq!(std::fs::read_to_string(&existing).unwrap(), "ONE\nTWO\n");
    std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(mode)).unwrap();

    // Undoing the second edit alone returns to what the first one left.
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

    // An Agent the chat's Agent started is listed for the same person, who can
    // read what it recorded.
    run(&desktop, "req_delegates", "REVIEW-DELEGATES").await;
    let worker = desktop.wait_for_caused("tc_delegate", "completed").await;
    let listed = review(&desktop).await;
    assert_eq!(listed.unreadable_edits, 0);
    let file = listed
        .files
        .iter()
        .find(|file| Path::new(&file.path) == root.join("worker.txt"))
        .expect("the worker's file is listed");
    let [made] = file.edits.as_slice() else {
        panic!("one edit: {file:?}")
    };
    assert_eq!(worker["session_id"], made.session_id.as_str());
    assert!(desktop
        .core
        .tool_file_changes(
            desktop.node_did(),
            &made.session_id,
            &made.request_id,
            &made.tool_call_doc_id,
            None,
        )
        .await
        .unwrap()
        .is_some());

    desktop.shutdown().await;
}
