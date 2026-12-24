//! A person's file in the desktop: its chip, its bytes when opened, and a
//! send kept while the runtime is away.

use std::sync::Arc;

use gents_inference::test_support::scripted_backend::{StreamPlan, StreamResponse};
use gents_protocol::operations::request::MessageSendInput;
use gents_protocol::request_input::{QueueDelivery, RequestAttachment, RequestInput};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::runtime_connection::RuntimeConnection;
use gents_session::request::lifecycle::{PendingMessageEdit, PendingQueueEdit};
use gents_store::client_error::BridgeErrorCode;
use gents_store::client_journal::{outbox, paths::DesktopPaths};
use gents_store::test_support::STALL_CEILING;

use crate::client_runtime::{ClientRuntime, SavedForDelivery};
use crate::commands::{request_attachments, send_chat_message, session_snapshot};
use crate::tests::support::RunningDesktop;
use crate::types::{ChatSendRequest, RenderedTimelineItem};

const SESSION: &str = "files";

fn image() -> RequestAttachment {
    RequestAttachment {
        name: "pixel.png".into(),
        media_type: "image/png".into(),
        data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aWQAAAABJRU5ErkJggg==".into(),
    }
}

fn note() -> RequestAttachment {
    RequestAttachment {
        name: "note.txt".into(),
        media_type: "text/plain".into(),
        data: "bm90ZSBmcm9tIGZpbGU=".into(),
    }
}

async fn send(
    desktop: &RunningDesktop,
    request_id: &str,
    content: &str,
    files: Vec<RequestAttachment>,
) -> String {
    deliver(desktop, request_id, content, files, None).await
}

async fn deliver(
    desktop: &RunningDesktop,
    request_id: &str,
    content: &str,
    files: Vec<RequestAttachment>,
    delivery: Option<QueueDelivery>,
) -> String {
    send_chat_message(
        &desktop.core,
        ChatSendRequest {
            request_id: Some(request_id.into()),
            client_did: None,
            node_did: desktop.node_did().into(),
            agent_did: Some(desktop.lead.agent_did.clone()),
            session_id: Some(SESSION.into()),
            content: content.into(),
            captured_context: None,
            attachments: Some(files),
            delivery,
            caused_by_source_doc_id: None,
            answer: None,
            cwd: None,
        },
    )
    .await
    .unwrap();
    desktop
        .wait_for(
            request_id,
            &format!(
                r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{request_id}" }} }}) {{ _docID }} }}"#
            ),
            |data| data["AgentRequest"].as_array().is_some_and(|rows| rows.len() == 1),
        )
        .await["AgentRequest"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// The session as the app reads it. A read that a newer projection overtakes
/// answers that a refresh is pending, and the app reads again when it lands.
async fn snapshot(desktop: &RunningDesktop) -> crate::types::DesktopSessionSnapshot {
    desktop.core.refresh_node(desktop.node_did()).await.unwrap();
    let mut updates = desktop.core.store_updates();
    loop {
        let read = session_snapshot(
            &desktop.core,
            SESSION.into(),
            Some(desktop.node_did().into()),
            None,
            None,
        )
        .await;
        match read {
            Err(error) if error.code == BridgeErrorCode::ProjectionPending => {
                nuclei::time::timeout(STALL_CEILING, updates.changed())
                    .await
                    .expect("no update follows a pending projection")
                    .unwrap()
            }
            read => break read.unwrap().unwrap(),
        }
    }
}

/// The key, text and chips (name, type, size) of the message `request_id` sent.
fn sent_message(
    snapshot: &crate::types::DesktopSessionSnapshot,
    request_id: &str,
) -> (String, Option<String>, Vec<(String, String, usize)>) {
    snapshot
        .timeline_items
        .iter()
        .find_map(|item| match item {
            RenderedTimelineItem::UserMessage {
                item_key,
                request_id: Some(request),
                content,
                attachments,
                ..
            } if request == request_id => Some((
                item_key.clone(),
                content.clone(),
                attachments
                    .iter()
                    .flatten()
                    .map(|chip| (chip.name.clone(), chip.media_type.clone(), chip.size))
                    .collect(),
            )),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{request_id} is not listed: {:?}", snapshot.timeline_items))
}

fn replies() -> Vec<StreamPlan> {
    vec![StreamPlan::new("", vec![StreamResponse::text("seen")])]
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn a_message_with_only_a_file_is_listed_with_its_chip() {
    let desktop = RunningDesktop::start(replies()).await;
    let sent = send(&desktop, "only-a-file", "", vec![image(), note()]).await;
    desktop.wait_for_request_state(&sent, "completed").await;
    let (_, content, chips) = sent_message(&snapshot(&desktop).await, "only-a-file");
    assert_eq!(content, None);
    assert_eq!(
        chips,
        vec![
            ("pixel.png".to_owned(), "image/png".to_owned(), 67),
            ("note.txt".to_owned(), "text/plain".to_owned(), 14),
        ]
    );
    desktop.shutdown().await;
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn a_sent_file_opens_from_the_transcript_and_the_queue() {
    let desktop = RunningDesktop::start(replies()).await;
    let node = desktop.node_did().to_owned();
    let sent = send(&desktop, "sent", "Read both", vec![image(), note()]).await;
    desktop.wait_for_request_state(&sent, "completed").await;
    let (key, ..) = sent_message(&snapshot(&desktop).await, "sent");
    let open = async |request: &str, key: Option<&str>, index| {
        request_attachments(&desktop.core, &node, SESSION, request, key, index).await
    };
    assert_eq!(
        open("sent", Some(&key), None).await.unwrap(),
        vec![image(), note()]
    );
    assert_eq!(
        open("sent", Some(&key), Some(1)).await.unwrap(),
        vec![note()]
    );
    assert!(open("sent", Some(&key), Some(2)).await.is_err());

    let held = desktop.provider.hold("running-message");
    let running = send(&desktop, "running", "running-message", Vec::new()).await;
    held.entered().await;
    let queued = send(&desktop, "queued", "Then this", vec![image()]).await;
    desktop.wait_for_request_state(&queued, "pending").await;
    let waiting = snapshot(&desktop).await.pending_queue.unwrap();
    assert_eq!(waiting.len(), 1);
    let chips = waiting[0].attachments.as_ref().unwrap();
    assert_eq!(chips.len(), 1);
    assert_eq!((chips[0].name.as_str(), chips[0].size), ("pixel.png", 67));
    // Subscription events from the running runtime cannot supersede the read.
    desktop.core.stop_observer_for_test().await;
    assert_eq!(open("queued", None, Some(0)).await.unwrap(), vec![image()]);
    held.release();
    desktop.wait_for_request_state(&running, "completed").await;
    desktop.wait_for_request_state(&queued, "completed").await;
    desktop.shutdown().await;
}

/// An update of its session lands while the file is being read.
#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn a_queued_file_opens_while_updates_arrive() {
    let desktop = RunningDesktop::start(replies()).await;
    let node = desktop.node_did().to_owned();
    let held = desktop.provider.hold("running-message");
    let running = send(&desktop, "running", "running-message", Vec::new()).await;
    held.entered().await;
    let queued = send(&desktop, "queued", "Then this", vec![image()]).await;
    desktop.wait_for_request_state(&queued, "pending").await;
    desktop.core.stop_observer_for_test().await;

    let store = desktop.core.stores().ensure(&node);
    let updates = async {
        loop {
            store.observe_scope_event(&[SESSION.to_owned()]);
            nuclei::task::yield_now().await;
        }
    };
    let open = request_attachments(&desktop.core, &node, SESSION, "queued", None, None);
    let opened = match futures::future::select(Box::pin(open), Box::pin(updates)).await {
        futures::future::Either::Left((opened, _)) => opened,
        futures::future::Either::Right((never, _)) => never,
    };
    assert_eq!(opened.unwrap(), vec![image()]);

    let absent = request_attachments(&desktop.core, &node, "absent", "queued", None, None)
        .await
        .unwrap_err();
    assert_ne!(absent.code, BridgeErrorCode::ProjectionPending);
    assert_eq!(
        absent.message,
        "Attachment session is unavailable or unreadable"
    );
    held.release();
    desktop.wait_for_request_state(&running, "completed").await;
    desktop.wait_for_request_state(&queued, "completed").await;
    desktop.shutdown().await;
}

/// Submits a message with a file as an earlier version writes it: the bytes
/// inside the request's input; `retry_of` names the request and document it
/// retries. Returns the request's document.
async fn send_as_an_earlier_version(
    desktop: &RunningDesktop,
    request_id: &str,
    content: &str,
    retry_of: Option<(&str, &str)>,
) -> String {
    use gents_protocol::request_admission::{
        AgentRequestAdmissionRecord, AgentRequestCreate, RequestPurpose, RequestScope,
    };
    let user = desktop.user_did();
    let access = desktop.runtime.user_access();
    let mut create = AgentRequestCreate::base(
        RequestPurpose::Normal,
        request_id,
        RequestScope::new(desktop.node_did(), &user, &desktop.lead.agent_did, SESSION),
        content.to_owned(),
        "interactive",
        chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        AgentRequestAdmissionRecord::client(&user),
    );
    let session = gents_session::request::lifecycle::reserve_goal_session(&access, &create)
        .await
        .unwrap();
    let agent = desktop.runtime.agent_doc_id(&desktop.lead).await;
    create.session_doc_id = Some(session.clone());
    create.agent_doc_id = Some(agent.clone());
    if let Some((parent, parent_doc)) = retry_of {
        create.retry_parent_request = Some(parent.into());
        create.retry_parent_request_doc_id = Some(parent_doc.into());
        create.retry_root_request = Some(parent.into());
    }
    gents_session::request::admission::sign_agent_request_create(
        desktop.core.node_identity(),
        &mut create,
    )
    .await
    .unwrap();
    let mut input = gents_store::config_client::client_request_input(&create).unwrap();
    input["input"] = serde_json::json!({"attachments": [image()]});
    let variables = serde_json::json!({"input": gents_store::test_support::filed_input_as(&access, "AgentRequest", input).await});
    access
        .transact_write("test.attachment_paths.earlier_version", |txn| {
            let (variables, session, agent) = (&variables, &session, &agent);
            Box::pin(async move {
                let created = txn
                    .execute_client_signed_create(
                        "mutation($input: AgentRequestMutationInputArg!) { create_AgentRequest(input: $input) { _docID } }",
                        variables,
                        gents_protocol::schemas::AGENT_REQUEST,
                    )
                    .await?;
                let request = gents_store::graphql::created_doc_id(&created, "AgentRequest")?;
                gents_session::request::lifecycle::stage_request_relationships_in_txn(
                    txn, &request, agent, session, &desktop.lead.agent_did,
                )
                .await?;
                anyhow::Ok(request)
            })
        })
        .await
        .unwrap()
}

/// The message an earlier version sent, as the transcript shows it.
fn unreadable_message(
    snapshot: &crate::types::DesktopSessionSnapshot,
) -> Option<RequestLifecycleState> {
    snapshot
        .timeline_items
        .iter()
        .find_map(|item| match item {
            RenderedTimelineItem::PendingUserTurn {
                request_id,
                content,
                attachments,
                lifecycle_state,
                ..
            } if request_id == "older" => {
                assert_eq!((content.as_str(), attachments), ("Read this", &None));
                Some(*lifecycle_state)
            }
            _ => None,
        })
        .expect("the message stays in the transcript")
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn a_file_message_of_an_earlier_version_hides_and_stops_nothing_else() {
    let desktop = RunningDesktop::start(replies()).await;
    let (core, node) = (&desktop.core, desktop.node_did());
    let other = desktop.send("other", "elsewhere", "Hi").await;
    desktop.wait_for_request_state(&other, "completed").await;
    let held = desktop.provider.hold("running-message");
    let running = send(&desktop, "running", "running-message", Vec::new()).await;
    held.entered().await;
    let older = send_as_an_earlier_version(&desktop, "older", "Read this", None).await;

    core.refresh_node(node).await.unwrap();
    let mut sessions = core
        .stores()
        .snapshot(node)
        .sessions
        .iter()
        .map(|session| session.session_id.clone())
        .collect::<Vec<_>>();
    sessions.sort();
    assert_eq!(sessions, [SESSION, "other"]);
    assert_eq!(
        unreadable_message(&snapshot(&desktop).await),
        Some(RequestLifecycleState::Pending)
    );
    let edited = core
        .edit_pending_queue(
            node,
            SESSION,
            PendingQueueEdit {
                expected_request_doc_ids: vec![older.clone()],
                selected_request_doc_ids: vec![older.clone()],
                messages: vec![PendingMessageEdit {
                    request_doc_id: older.clone(),
                    content: "Read that".into(),
                    authored_input: None,
                }],
            },
        )
        .await;
    assert!(edited.is_err(), "{edited:?}");

    held.release();
    desktop.wait_for_request_state(&running, "completed").await;
    desktop.wait_for_request_state(&older, "failed").await;
    core.refresh_node(node).await.unwrap();
    assert_eq!(
        unreadable_message(&snapshot(&desktop).await),
        Some(RequestLifecycleState::Failed)
    );
    let again = crate::commands::retry_request(core, "older", node).await;
    assert!(again.is_err(), "{again:?}");
    for message_key in [format!("authored:{older}:prompt"), "pending-older".into()] {
        let forked = core
            .fork_session_before_message(node, SESSION, &message_key, &desktop.user_did(), "fork")
            .await;
        assert!(forked.is_err(), "{forked:?}");
    }

    // Sorts after "older", which decides between two messages of one second
    // (Lean `AgentSession.newer`).
    let then = send(&desktop, "then", "And now?", Vec::new()).await;
    desktop.wait_for_request_state(&then, "completed").await;
    let settled = snapshot(&desktop).await;
    assert_eq!(settled.latest_request_id.as_deref(), Some("then"));
    assert_eq!(settled.turn_state.as_deref(), Some("completed"));
    assert!(settled.pending_turn.is_none() && settled.inference_activity.is_none());
    let stored = desktop
        .runtime
        .user_access()
        .execute(r#"{ AgentRequest(filter: {purpose: {_eq: "normal"}}, order: {request_id: ASC}) { request_id } }"#)
        .await
        .unwrap();
    assert_eq!(
        stored["data"]["AgentRequest"],
        serde_json::json!([
            {"request_id": "elsewhere"},
            {"request_id": "older"},
            {"request_id": "running"},
            {"request_id": "then"},
        ])
    );
    desktop.shutdown().await;
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn a_steer_waits_behind_a_file_message_of_an_earlier_version() {
    let desktop = RunningDesktop::start(replies()).await;
    let held = desktop.provider.hold("running-message");
    let running = send(&desktop, "running", "running-message", Vec::new()).await;
    held.entered().await;
    let older = send_as_an_earlier_version(&desktop, "older", "Read this", None).await;
    let steer = deliver(
        &desktop,
        "steer",
        "And this",
        Vec::new(),
        Some(QueueDelivery::Steer),
    )
    .await;
    held.release();
    desktop.wait_for_request_state(&running, "completed").await;
    desktop.wait_for_request_state(&older, "failed").await;
    desktop.wait_for_request_state(&steer, "completed").await;
    desktop.shutdown().await;
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn stop_leaves_no_file_message_of_an_earlier_version_waiting() {
    let desktop = RunningDesktop::start(replies()).await;
    let held = desktop.provider.hold("running-message");
    let running = send(&desktop, "running", "running-message", Vec::new()).await;
    held.entered().await;
    let older = send_as_an_earlier_version(&desktop, "older", "Read this", None).await;
    crate::interrupt::interrupt_request(
        &desktop.core,
        &crate::types::DesktopInterruptRequest {
            request_doc_id: None,
            request_id: "running".into(),
            node_did: Some(desktop.node_did().into()),
            cause: "userCancelled".into(),
        },
    )
    .await
    .unwrap();
    desktop
        .wait_for_request_state(&running, "interrupted")
        .await;
    desktop.wait_for_request_state(&older, "failed").await;
    desktop.shutdown().await;
}

#[nuclei::test(threads = 4)]
async fn an_offline_send_with_a_file_arrives_after_a_restart() {
    let directory = tempfile::tempdir().unwrap();
    let start = async || {
        Arc::new(
            ClientRuntime::start_with_paths_and_options(
                DesktopPaths::from_root(directory.path()),
                crate::client_test_support::file_journal_options(),
            )
            .await
            .unwrap(),
        )
    };
    let core = start().await;
    core.stop_observer_for_test().await;
    let runtime = gents::client_test_support::ServedRuntimeHome::start_unpublished_for(Arc::new(
        core.node_identity().clone(),
    ))
    .await;
    runtime.publish_node(serde_json::json!({})).await;
    let agent = runtime.publish_chat_agent().await;
    let node = runtime.node_did().to_owned();
    let connection = |graphql: &str| RuntimeConnection {
        node_did: node.clone(),
        label: "Hosted runtime".into(),
        graphql: graphql.into(),
        local_node_home: None,
        access_request: None,
        access_state: None,
    };
    core.connect_runtime(connection("http://127.0.0.1:9/api/v0/graphql"))
        .await
        .unwrap();
    let kept = core
        .send_message(MessageSendInput {
            node_did: node.clone(),
            session_id: Some(SESSION.into()),
            request_id: Some("offline".into()),
            agent_did: Some(agent.agent_did.clone()),
            content: "Read this later".into(),
            input: RequestInput {
                attachments: vec![image(), note()],
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(
        kept.downcast_ref::<SavedForDelivery>().is_some(),
        "{kept:#}"
    );
    core.connect_runtime(connection(runtime.graphql()))
        .await
        .unwrap();
    core.shutdown().await.unwrap();
    drop(core);

    let core = start().await;
    let mut updates = core.journal_store().subscribe();
    core.start_authored_delivery();
    while !outbox::pending(core.journal_store(), core.node_identity().did(), &node)
        .await
        .unwrap()
        .is_empty()
    {
        nuclei::time::timeout(gents_store::test_support::STALL_CEILING, updates.changed())
            .await
            .expect("the client journal changes within the stall ceiling")
            .expect("the client journal stays open");
    }
    let requests = runtime
        .user_access()
        .execute("{ AgentRequest { request_id content } }")
        .await
        .unwrap();
    assert_eq!(
        requests["data"]["AgentRequest"],
        serde_json::json!([{"request_id": "offline", "content": "Read this later"}])
    );
    core.stop_observer_for_test().await;
    core.refresh_node(&node).await.unwrap();
    assert_eq!(
        request_attachments(&core, &node, SESSION, "offline", None, None)
            .await
            .unwrap(),
        vec![image(), note()]
    );
    core.shutdown().await.unwrap();
    runtime.shutdown().await;
}

/// An earlier version retries its file message that failed here; the failed
/// message still opens.
#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn a_retry_by_an_earlier_version_leaves_its_message_readable() {
    let desktop = RunningDesktop::start(replies()).await;
    let (core, node) = (&desktop.core, desktop.node_did());
    let first = send(&desktop, "first", "Hello", Vec::new()).await;
    desktop.wait_for_request_state(&first, "completed").await;
    let older = send_as_an_earlier_version(&desktop, "older", "Read this", None).await;
    desktop.wait_for_request_state(&older, "failed").await;
    let again = send_as_an_earlier_version(
        &desktop,
        "older-again",
        "Read this",
        Some(("older", &older)),
    )
    .await;
    desktop.wait_for_request_state(&again, "failed").await;
    core.refresh_local_request(node, SESSION, Some("older"), None, &[])
        .await
        .unwrap();
    let turns = snapshot(&desktop)
        .await
        .timeline_items
        .iter()
        .filter_map(|item| match item {
            RenderedTimelineItem::PendingUserTurn {
                request_id,
                content,
                attachments,
                lifecycle_state,
                ..
            } => Some((
                request_id.clone(),
                content.clone(),
                attachments.clone(),
                *lifecycle_state,
            )),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        turns,
        [(
            "older".into(),
            "Read this".into(),
            None,
            Some(RequestLifecycleState::Failed)
        )]
    );
    desktop.shutdown().await;
}
