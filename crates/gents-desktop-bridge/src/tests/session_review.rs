//! A running Agent edits real files; the person keeps or undoes the result.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use gents_inference::test_support::scripted_backend::{
    StreamChunk, StreamPlan, StreamResponse, StreamScript,
};
use gents_protocol::session_review::{ReviewUndoRequest, ReviewUndone, SessionReview};

use gents_session::workspace::{git, init_test_repo};
use gents_store::config_client::ConfigAccess;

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

fn message(id: &str, session: &str, text: &str) -> StreamChunk {
    StreamChunk::tool_call(
        id,
        "agent",
        serde_json::json!({"argv": ["message", session], "options": {"message": text}}).to_string(),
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

fn file_state(path: &Path) -> (Vec<u8>, u32) {
    let mode = fs::metadata(path).unwrap().permissions().mode();
    (fs::read(path).unwrap(), mode)
}

#[derive(Debug, PartialEq)]
struct Neighbours {
    text: (Vec<u8>, u32),
    edited: (Vec<u8>, u32),
    binary: (Vec<u8>, u32),
    index: String,
}

async fn neighbours(root: &Path) -> Neighbours {
    let root = root.to_owned();
    nuclei::task::spawn_blocking(move || {
        assert_eq!(
            git(&root, &["ls-files", "--others", "--", "local.bin"]),
            "local.bin"
        );
        Neighbours {
            text: file_state(&root.join("clean.txt")),
            edited: file_state(&root.join("edited.txt")),
            binary: file_state(&root.join("local.bin")),
            index: git(
                &root,
                &[
                    "ls-files",
                    "--stage",
                    "--",
                    "clean.txt",
                    "edited.txt",
                    "local.bin",
                ],
            ),
        }
    })
    .await
}

async fn edit_neighbours(root: &Path) {
    let root = root.to_owned();
    nuclei::task::spawn_blocking(move || {
        init_test_repo(&root, &[]);
        fs::write(
            root.join(".git/info/attributes"),
            "clean.txt text eol=crlf\n",
        )
        .unwrap();
        let text = root.join("clean.txt");
        let edited = root.join("edited.txt");
        fs::write(&text, b"line\n").unwrap();
        fs::write(&edited, b"base\n").unwrap();
        git(&root, &["add", "-f", "clean.txt", "edited.txt"]);
        git(&root, &["commit", "-m", "Track neighbours"]);

        let normalized = fs::read(&text).unwrap();
        fs::write(&text, b"line\r\n").unwrap();
        assert_ne!(fs::read(&text).unwrap(), normalized);
        assert!(git(&root, &["diff", "--name-only", "--", "clean.txt"]).is_empty());

        fs::write(&edited, b"staged\n").unwrap();
        git(&root, &["add", "-f", "edited.txt"]);
        fs::write(&edited, b"staged\nunstaged\n").unwrap();
        assert_eq!(
            git(&root, &["status", "--porcelain", "--", "edited.txt"]),
            "MM edited.txt"
        );
        fs::write(root.join("local.bin"), [0, 255, 128, 10]).unwrap();
    })
    .await;
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn an_agents_edits_are_listed_across_turns_and_undone_only_while_untouched() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let (existing, created) = (root.join("existing.txt"), root.join("created.txt"));
    gents_store::test_support::write_executable_script(&existing, "one\ntwo\n").unwrap();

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
    desktop.publish_endpoint();

    run(&desktop, "req_first", "REVIEW-FIRST").await;
    let original = file_state(&existing);
    assert_eq!(original.0, b"ONE\ntwo\n");
    assert_eq!(original.1 & 0o111, 0o111);
    run(&desktop, "req_second", "REVIEW-SECOND").await;
    assert_eq!(std::fs::read_to_string(&existing).unwrap(), "ONE\nTWO\n");
    let listed = review(&desktop).await;
    assert!(!listed.working);
    assert_eq!(listed.unreadable_edits, 0);
    assert_eq!(calls(&listed, &existing).len(), 2);
    assert_eq!(calls(&listed, &created).len(), 1);

    edit_neighbours(&root).await;
    let before = neighbours(&root).await;

    // The person's own edit on top is never overwritten.
    std::fs::write(&existing, "ONE\nTWO\nmine\n").unwrap();
    let refused = undo(&desktop, &existing, 1).await.unwrap_err();
    assert!(refused.to_string().contains("changed after"), "{refused:#}");
    assert_eq!(
        std::fs::read_to_string(&existing).unwrap(),
        "ONE\nTWO\nmine\n"
    );
    assert_eq!(neighbours(&root).await, before);

    // So is a permission change, which Undo would otherwise restore over.
    std::fs::write(&existing, "ONE\nTWO\n").unwrap();
    let mode = std::fs::metadata(&existing).unwrap().permissions().mode();
    std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(mode & !0o111)).unwrap();
    let refused = undo(&desktop, &existing, 0).await.unwrap_err();
    assert!(refused.to_string().contains("changed after"), "{refused:#}");
    assert_eq!(std::fs::read_to_string(&existing).unwrap(), "ONE\nTWO\n");
    std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(mode)).unwrap();

    // Undoing the second edit alone returns to what the first one left.
    assert_eq!(
        undo(&desktop, &existing, 1).await.unwrap(),
        ReviewUndone::Restored
    );
    assert_eq!(file_state(&existing), original);
    assert_eq!(neighbours(&root).await, before);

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

const FORK: &str = "sess_review_fork";

/// What another User records about `call`, a tool call of `session`: that it
/// changed the file at `path` under `root`, once readable and once not.
async fn record_as_another_user(
    desktop: &RunningDesktop,
    session: &str,
    call: &str,
    (root, path): (&Path, &str),
) {
    use gents_protocol::file_changes::{
        content_hash, FileChangeImages, FileImage, FilePermissions, ToolFileChanges,
        FILE_CHANGES_VERSION,
    };
    let node = desktop.node_did();
    let reader: identity::Did = desktop.user_did().parse().unwrap();
    let row = desktop
        .core
        .operator_access(desktop.node_did())
        .unwrap()
        .execute(&format!(
            "{{ AgentToolCall(docID: \"{call}\") {{ request_doc_id }} }}"
        ))
        .await
        .unwrap();
    let request = row["data"]["AgentToolCall"][0]["request_doc_id"].clone();
    let disk = std::fs::read(root.join(path)).unwrap();
    let file = |bytes: &[u8]| {
        use base64::Engine as _;
        FileImage::File {
            content_hash: content_hash(bytes),
            data: base64::engine::general_purpose::STANDARD.encode(bytes),
            permissions: FilePermissions {
                readonly: false,
                unix_mode: None,
            },
            links: None,
        }
    };
    let images = ToolFileChanges {
        version: FILE_CHANGES_VERSION,
        tool_call_doc_id: call.to_owned(),
        changes: vec![FileChangeImages {
            root: root.to_str().unwrap().into(),
            path: path.into(),
            before: file(b"another user's bytes\n"),
            after: file(&disk),
        }],
    };
    let metadata = images
        .changes
        .iter()
        .map(gents_protocol::file_inventory::FileChangeMetadata::from)
        .collect::<Vec<_>>();
    let inventory = |changes: serde_json::Value| {
        serde_json::json!({
            "tool_call_doc_id": call, "request_doc_id": request, "node_did": node, "session_id": session,
            "requester_did": reader.as_str(), "changes": changes,
        })
    };
    desktop
        .runtime
        .user_graphql_access()
        .transact_write("test.review.another_user", |txn| {
            let (reader, images, metadata) = (&reader, &images, &metadata);
            let (request, inventory) = (&request, &inventory);
            Box::pin(async move {
                let mut observation = String::new();
                for (collection, input) in [
                    (
                        "ToolFileChange",
                        serde_json::json!({
                            "tool_call_doc_id": call, "request_doc_id": request,
                            "node_did": node, "session_id": session,
                            "requester_did": reader.as_str(), "file_changes": images,
                        }),
                    ),
                    ("ToolFileInventory", inventory(serde_json::json!(metadata))),
                    ("ToolFileInventory", inventory(serde_json::json!({"not": "a list"}))),
                ] {
                    let mut input = input;
                    if collection == "ToolFileInventory" {
                        input["observation_doc_id"] = observation.clone().into();
                    }
                    let created = txn
                        .execute_with_variables(
                            &format!("mutation($input: {collection}MutationInputArg!) {{ create_{collection}(input: $input) {{ _docID }} }}"),
                            &serde_json::json!({ "input": input }),
                        )
                        .await?;
                    let doc = gents_store::graphql::created_doc_id(&created, collection)?;
                    txn.add_actor_relationship(collection, &doc, "reader", reader)
                        .await?;
                    if collection == "ToolFileChange" {
                        observation = doc;
                    }
                }
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();
}

/// The desktop's access to the runtime over HTTP, and the same User's inside
/// the runtime's process.
fn readers(desktop: &RunningDesktop) -> [(&'static str, ConfigAccess); 2] {
    [
        (
            "http",
            desktop.core.operator_access(desktop.node_did()).unwrap(),
        ),
        (
            "embedded",
            ConfigAccess::local_as(
                desktop.runtime.node().clone(),
                desktop.user_did().parse().unwrap(),
            ),
        ),
    ]
}

async fn call_named(desktop: &RunningDesktop, tool_call_id: &str) -> (String, String) {
    let rows = desktop
        .core
        .operator_access(desktop.node_did())
        .unwrap()
        .execute(&format!(
            "{{ AgentToolCall(filter: {{ tool_call_id: {{ _eq: \"{tool_call_id}\" }} }}) {{ _docID request_id }} }}"
        ))
        .await
        .unwrap();
    let [row] = rows["data"]["AgentToolCall"].as_array().unwrap().as_slice() else {
        panic!("one call {tool_call_id}: {rows}")
    };
    (
        row["_docID"].as_str().unwrap().to_owned(),
        row["request_id"].as_str().unwrap().to_owned(),
    )
}

/// `session`'s one edit of `path`, `after` over `before`, is listed, shown and
/// undone for each reader while other Users' records of it are there.
async fn edit_is_reviewed_and_undone(
    desktop: &RunningDesktop,
    session: &str,
    tool_call_id: &str,
    path: &Path,
    (before, after): (&str, &str),
) {
    use gents_observe::session_review::{load_session_review, undo::undo_file};
    let node = desktop.node_did();
    let (call, request) = call_named(desktop, tool_call_id).await;
    let name = path.file_name().unwrap().to_str().unwrap();
    record_as_another_user(desktop, session, &call, (path.parent().unwrap(), name)).await;
    for (reader, access) in readers(desktop) {
        assert_eq!(std::fs::read_to_string(path).unwrap(), after, "{reader}");
        let listed = load_session_review(&access, node, session).await.unwrap();
        assert_eq!(calls(&listed, path), [call.as_str()], "{reader}");
        assert_eq!(listed.unreadable_edits, 0, "{reader}");
        let shown = gents_observe::client_file_review::tool_file_changes_on(
            &access, node, session, &request, &call,
        )
        .await
        .unwrap()
        .unwrap();
        let gents_protocol::file_changes::FileImage::File { content_hash, .. } =
            &shown.changes[0].before
        else {
            panic!("{reader}: {shown:?}")
        };
        assert_eq!(
            *content_hash,
            gents_protocol::file_changes::content_hash(before.as_bytes()),
            "{reader}"
        );
        let undone = undo_file(
            &access,
            true,
            &ReviewUndoRequest {
                node_did: node.into(),
                session_id: session.into(),
                path: path.to_str().unwrap().into(),
                from: call.clone(),
                through: call.clone(),
            },
        )
        .await
        .unwrap();
        assert_eq!(undone, ReviewUndone::Restored, "{reader}");
        assert_eq!(std::fs::read_to_string(path).unwrap(), before, "{reader}");
        std::fs::write(path, after).unwrap();
    }
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn only_the_agents_own_recordings_are_reviewed_and_undone() {
    use gents_observe::session_review::{load_session_review, undo::undo_file};
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let (untouched, edited, forked) = (
        root.join("untouched.txt"),
        root.join("edited.txt"),
        root.join("forked.txt"),
    );
    std::fs::write(&untouched, "mine\n").unwrap();
    std::fs::write(&edited, "one\n").unwrap();
    std::fs::write(&forked, "two\n").unwrap();
    let desktop = RunningDesktop::start_with_files(
        vec![
            turn(
                "REVIEW-READS",
                vec![StreamChunk::tool_call(
                    "tc_reads",
                    "read",
                    serde_json::json!({"path": "untouched.txt"}).to_string(),
                )],
            ),
            turn(
                "REVIEW-EDITS",
                vec![edit("tc_edits", "edited.txt", "one", "ONE")],
            ),
            turn(
                "REVIEW-FORKED",
                vec![edit("tc_forked", "forked.txt", "two", "TWO")],
            ),
        ],
        Some(&root),
    )
    .await;
    let node = desktop.node_did().to_owned();

    // A call that recorded no change has none, whoever else says it has.
    run(&desktop, "req_reads", "REVIEW-READS").await;
    let (reads, _) = call_named(&desktop, "tc_reads").await;
    record_as_another_user(&desktop, SESSION, &reads, (&root, "untouched.txt")).await;
    for (reader, access) in readers(&desktop) {
        let listed = load_session_review(&access, &node, SESSION).await.unwrap();
        assert!(listed.files.is_empty(), "{reader}: {:?}", listed.files);
        let refused = undo_file(
            &access,
            true,
            &ReviewUndoRequest {
                node_did: node.clone(),
                session_id: SESSION.into(),
                path: untouched.to_str().unwrap().into(),
                from: reads.clone(),
                through: reads.clone(),
            },
        )
        .await
        .unwrap_err();
        assert!(
            refused.to_string().contains("No recorded changes"),
            "{reader}: {refused:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&untouched).unwrap(),
            "mine\n",
            "{reader}"
        );
    }

    let request = desktop.send(SESSION, "req_edits", "REVIEW-EDITS").await;
    desktop.wait_for_request_state(&request, "completed").await;
    edit_is_reviewed_and_undone(&desktop, SESSION, "tc_edits", &edited, ("one\n", "ONE\n")).await;

    desktop
        .core
        .fork_session_before_message(
            &node,
            SESSION,
            &format!("authored:{request}:prompt"),
            &desktop.user_did(),
            FORK,
        )
        .await
        .unwrap();
    let request = desktop.send(FORK, "req_forked", "REVIEW-FORKED").await;
    desktop.wait_for_request_state(&request, "completed").await;
    edit_is_reviewed_and_undone(&desktop, FORK, "tc_forked", &forked, ("two\n", "TWO\n")).await;

    desktop.shutdown().await;
}

/// Sessions the worker Agent opens for itself and messages, one for each
/// `(session, call, state)`, whose receipt, signed by that Agent, names
/// `SESSION` as its starter; each message is in its state.
async fn worker_sessions_naming_the_chat(
    desktop: &RunningDesktop,
    marker: &str,
    sessions: &[(&str, &str, &str)],
) {
    use gents_session::test_support::lineage_fixtures::{fixture_session, started_provenance};
    let node = desktop.node_did();
    let worker = gents_store::identity::resolve_agent_identity(
        desktop.runtime.runtime().as_ref(),
        &desktop.worker,
    )
    .unwrap();
    let source = gents_protocol::session::SessionReference {
        node_did: node.into(),
        session_id: SESSION.into(),
        requester_did: Some(desktop.user_did()),
    };
    let mut docs = Vec::new();
    for (session, _, _) in sessions {
        docs.push(
            desktop
                .runtime
                .agent_session_naming(&desktop.worker, session, worker.did(), Some(&source))
                .await,
        );
    }
    let access = desktop.runtime.agent_access(&desktop.worker).await;
    let parent = super::support::submit_signed(
        &access,
        worker.as_ref(),
        &desktop.runtime,
        &desktop.worker,
        "sess_worker",
        "req_worker",
        |create| create.content = marker.to_owned(),
    )
    .await
    .unwrap();
    desktop.wait_for_request_state(&parent, "completed").await;
    for ((session_id, call, state), session_doc) in sessions.iter().zip(docs) {
        let opening = desktop.wait_for_caused(call, state).await;
        assert_eq!(opening["session_id"], *session_id);
        let mut session = fixture_session(worker.did(), session_id);
        session.node_did = node.into();
        let provenance = started_provenance(
            worker.as_ref(),
            &session_doc,
            session,
            source.clone(),
            &parent,
            opening["_docID"].as_str().unwrap(),
            gents_protocol::session::SessionCreationCause::AgentNew,
        )
        .await;
        let input =
            serde_json::json!({ "doc": session_doc, "input": { "provenance": provenance } });
        access
            .transact_write("test.review.named_starter", |txn| {
                let input = &input;
                Box::pin(async move {
                    txn.execute_with_variables(
                        "mutation($doc: [ID!], $input: AgentSessionMutationInputArg!) { update_AgentSession(docID: $doc, input: $input) { _docID } }",
                        input,
                    )
                    .await
                })
            })
            .await
            .unwrap();
    }
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn only_sessions_the_chats_agent_started_are_reviewed_with_it() {
    use gents_observe::session_review::{load_session_review, undo::undo_file};
    const NESTED: &str = "sess_review_fork_of_fork";
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let file = |name: &str| root.join(name);
    for name in ["edited.txt", "worker.txt", "named.txt", "nested.txt"] {
        std::fs::write(file(name), "one\n").unwrap();
    }
    let edits = |marker, id, path| turn(marker, vec![edit(id, path, "one", "ONE")]);
    let desktop = RunningDesktop::start_with_files(
        vec![
            edits("REVIEW-EDITS", "tc_edits", "edited.txt"),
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
            edits("REVIEW-WORKER", "tc_worker", "worker.txt"),
            turn(
                "WORKER-MESSAGES",
                vec![
                    message("tc_message", "sess_named", "REVIEW-NAMED"),
                    message("tc_unfinished", "sess_unfinished", "REVIEW-UNFINISHED"),
                ],
            ),
            edits("REVIEW-NAMED", "tc_named", "named.txt"),
            StreamPlan::current_authored_user(
                "REVIEW-UNFINISHED",
                vec![StreamResponse::Stream(StreamScript::paused(
                    "REVIEW-UNFINISHED",
                    ["working"],
                ))],
            ),
            turn("REVIEW-FORKED", Vec::new()),
            edits("REVIEW-NESTED", "tc_nested", "nested.txt"),
        ],
        Some(&root),
    )
    .await;
    desktop.publish_endpoint();
    let node = desktop.node_did().to_owned();

    run(&desktop, "req_edits", "REVIEW-EDITS").await;
    let delegates = desktop
        .send(SESSION, "req_delegates", "REVIEW-DELEGATES")
        .await;
    desktop
        .wait_for_request_state(&delegates, "completed")
        .await;
    desktop.wait_for_caused("tc_delegate", "completed").await;
    worker_sessions_naming_the_chat(
        &desktop,
        "WORKER-MESSAGES",
        &[
            ("sess_named", "tc_message", "completed"),
            ("sess_unfinished", "tc_unfinished", "processing"),
        ],
    )
    .await;

    let (named, _) = call_named(&desktop, "tc_named").await;
    for (reader, access) in readers(&desktop) {
        let listed = load_session_review(&access, &node, SESSION).await.unwrap();
        assert_eq!(calls(&listed, &file("named.txt")).len(), 0, "{reader}");
        assert!(!listed.working, "{reader}");
        for (name, id) in [("edited.txt", "tc_edits"), ("worker.txt", "tc_worker")] {
            let (call, _) = call_named(&desktop, id).await;
            assert_eq!(calls(&listed, &file(name)), [call.as_str()], "{reader}");
            let undone = undo_file(&access, true, &undo_request(&node, &file(name), &call)).await;
            assert_eq!(undone.unwrap(), ReviewUndone::Restored, "{reader}");
            assert_eq!(std::fs::read_to_string(file(name)).unwrap(), "one\n");
            std::fs::write(file(name), "ONE\n").unwrap();
        }
        let refused = undo_file(
            &access,
            true,
            &undo_request(&node, &file("named.txt"), &named),
        )
        .await
        .unwrap_err();
        assert!(
            refused.to_string().contains("No recorded changes"),
            "{reader}: {refused:#}"
        );
        assert_eq!(
            std::fs::read_to_string(file("named.txt")).unwrap(),
            "ONE\n",
            "{reader}"
        );
    }

    let user = desktop.user_did();
    let forks = [
        (SESSION, FORK, "req_forked", "REVIEW-FORKED"),
        (FORK, NESTED, "req_nested", "REVIEW-NESTED"),
    ];
    let mut before = delegates;
    for (source, fork, request, marker) in forks {
        desktop
            .core
            .fork_session_before_message(
                &node,
                source,
                &format!("authored:{before}:prompt"),
                &user,
                fork,
            )
            .await
            .unwrap();
        before = desktop.send(fork, request, marker).await;
        desktop.wait_for_request_state(&before, "completed").await;
    }
    edit_is_reviewed_and_undone(
        &desktop,
        NESTED,
        "tc_nested",
        &file("nested.txt"),
        ("one\n", "ONE\n"),
    )
    .await;
    desktop.shutdown().await;
}

fn undo_request(node: &str, path: &Path, call: &str) -> ReviewUndoRequest {
    ReviewUndoRequest {
        node_did: node.into(),
        session_id: SESSION.into(),
        path: path.to_str().unwrap().into(),
        from: call.into(),
        through: call.into(),
    }
}
