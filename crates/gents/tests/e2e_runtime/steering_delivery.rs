use std::sync::Arc;

use gents::test_support::tools::{FixedOutputTool, HeldTool};
use gents::Gents;
use gents_protocol::operations::session::{SessionRef, SteerStatus};
use gents_protocol::request_admission::{
    AgentRequestAdmissionRecord, AgentRequestCreate, RequestPurpose, RequestScope,
};
use gents_protocol::request_input::{
    QueueDelivery, QueuePolicy, QueueSource, RequestInput, RequestQueue,
};
use gents_session::request::lifecycle::{
    pending_user_queue, submit_pending_user_edit, PendingMessageEdit, PendingQueueEdit,
};
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;
use gents_store::identity::NodeIdentity;
use gents_store::test_support::UNREACHED_DEADLINE;
use nuclei::sync::Notify;

use super::queue_management::{enqueue_owned, row_as};
use crate::support::agent_requests::{
    canonical_now, submit_user_request_to, RequestActors, UserMessage,
};
use crate::support::agent_transcript;
use crate::support::builder_runtime::{builder_actors, fixture_agent, runtime_builder};
use crate::support::fixtures::bind_managed_agent_backend;
use crate::support::interrupt::spawn_runtime;
use crate::support::trial_store;
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamChunk, StreamPlan, StreamResponse, StreamScript,
};
use gents_store::test_support::STALL_CEILING;

const MODEL: &str = "steering-model";
const BACKEND: &str = "steering-backend";

async fn wait_for_signed_request_terminal(access: &ConfigAccess, request_id: &str) -> String {
    crate::support::live_inference::wait_for_request_terminal(access, request_id).await
}

#[nuclei::test(threads = 2)]
async fn steering_arriving_during_terminal_response_continues_same_physical_request() {
    let name = "steering-terminal-arrival";
    let db = trial_store(name).await;
    let fixture = crate::support::managed_agent_fixture(&db).await;
    let did = db.node_identity.did();
    let user_did = fixture.user.did();
    let agent_did = fixture.binding.agent_did.as_str();
    let access = fixture.access.clone();
    let backend = ScriptedBackend::start_with_plans(
        MODEL,
        vec![StreamPlan::new(
            name,
            vec![
                StreamResponse::Stream(StreamScript::paused(name, ["first terminal answer"])),
                StreamResponse::completes(name, ["corrected final answer"]),
            ],
        )],
    )
    .unwrap();
    bind_managed_agent_backend(&db, &fixture, BACKEND, backend.endpoint(), MODEL).await;
    let active = enqueue_owned(
        &db,
        &fixture,
        name,
        "active-steering-request",
        name,
        QueueDelivery::Steer,
    )
    .await;
    access
        .transact_write("test.steering.title", |txn| {
            Box::pin(async move {
                gents_session::session::apply_title_in_txn(
                    txn,
                    did,
                    Some(user_did),
                    name,
                    Some("Steering test"),
                    gents_protocol::session::SessionTitleSource::Generated,
                    &canonical_now(),
                )
                .await
            })
        })
        .await
        .unwrap();
    let agent = Gents::builder()
        .node(db.node.clone())
        .backend_admission(db.backend_admission())
        .identity(db.node_identity.clone())
        .default_agent_did(agent_did)
        .tool_ceiling(gents_tools::surface::ToolCeiling::meta_only())
        .agent(agent_did)
        .identity_binding(fixture.binding.clone())
        .backend_id(BACKEND)
        .model_name(MODEL)
        .stream_batch_ms(0)
        .deadline_duration_secs(UNREACHED_DEADLINE.as_secs())
        .done()
        .build()
        .await
        .unwrap();
    let runtime = spawn_runtime(&db, agent).await;
    backend.wait_for_chunks(name, 1).await;
    assert_eq!(
        row_as(&fixture, &active).await["lifecycle_state"],
        "processing"
    );
    let old = enqueue_owned(
        &db,
        &fixture,
        name,
        "old-steering",
        "withdrawn steering content",
        QueueDelivery::Steer,
    )
    .await;
    let cancelled = enqueue_owned(
        &db,
        &fixture,
        name,
        "cancelled-steering",
        "cancelled steering content",
        QueueDelivery::Steer,
    )
    .await;
    let snapshot = pending_user_queue(&access, did, name, user_did)
        .await
        .unwrap();
    let replacement = submit_pending_user_edit(
        &access,
        &fixture.user,
        AgentRequestAdmissionRecord::client(user_did),
        did,
        name,
        PendingQueueEdit {
            expected_request_doc_ids: snapshot
                .entries
                .iter()
                .map(|entry| entry.request_doc_id.clone())
                .collect(),
            selected_request_doc_ids: vec![old.clone()],
            messages: vec![PendingMessageEdit {
                authored_input: None,
                request_doc_id: old.clone(),
                content: "accepted correction".into(),
            }],
        },
    )
    .await
    .unwrap();
    let snapshot = pending_user_queue(&access, did, name, user_did)
        .await
        .unwrap();
    submit_pending_user_edit(
        &access,
        &fixture.user,
        AgentRequestAdmissionRecord::client(user_did),
        did,
        name,
        PendingQueueEdit {
            expected_request_doc_ids: snapshot
                .entries
                .iter()
                .map(|entry| entry.request_doc_id.clone())
                .collect(),
            selected_request_doc_ids: vec![cancelled.clone()],
            messages: Vec::new(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        row_as(&fixture, &old).await["lifecycle_state"],
        "superseded"
    );
    assert_eq!(
        row_as(&fixture, &cancelled).await["lifecycle_state"],
        "interrupted"
    );
    backend.release(name);
    assert_eq!(
        wait_for_signed_request_terminal(&access, "active-steering-request").await,
        "completed"
    );
    let consumed = row_as(&fixture, &replacement.request_doc_ids[0]).await;
    assert_eq!(consumed["lifecycle_state"], "superseded");
    assert_eq!(consumed["superseded_by_request_doc_id"], active);
    assert!(!crate::support::live_inference::terminal_assistant_answer(
        &access,
        "active-steering-request"
    )
    .await
    .trim()
    .is_empty());
    runtime.shutdown().await;
}

struct ToolCallMessage<'a> {
    tool_call_doc: &'a str,
    tool_call_id: &'a str,
    request_id: &'a str,
    content: &'a str,
    queue: Option<RequestQueue>,
}

async fn caller_message(
    caller: &RequestActors,
    cause: &agent_transcript::Source,
    target_agent_did: &str,
    session_id: &str,
    message: ToolCallMessage<'_>,
) -> String {
    let ToolCallMessage {
        tool_call_doc,
        tool_call_id,
        request_id,
        content,
        queue,
    } = message;
    let caller_did = caller.agent_did();
    let mut create = AgentRequestCreate::base(
        RequestPurpose::Normal,
        request_id,
        RequestScope::new(caller.node_did(), caller_did, target_agent_did, session_id),
        content,
        "interactive",
        canonical_now(),
        AgentRequestAdmissionRecord::client(caller_did),
    );
    create.request_hop = 1;
    create.caused_by_parent_request_id = Some(cause.request_id.clone());
    create.caused_by_parent_request_doc_id = Some(cause.request_doc.clone());
    create.caused_by_parent_tool_call_id = Some(tool_call_id.into());
    create.caused_by_parent_tool_call_doc_id = Some(tool_call_doc.into());
    create.input.queue = queue;
    create.session_doc_id = Some(
        gents_session::request::lifecycle::reserve_goal_session(&caller.agent_access, &create)
            .await
            .expect("reserve the caller's target session"),
    );
    let node_did = caller.node_did().to_owned();
    create.agent_doc_id = Some(
        caller
            .agent_access
            .transact_readonly("test.steering.target_agent", |txn| {
                let node_did = &node_did;
                Box::pin(async move {
                    Ok::<_, anyhow::Error>(
                        gents_documents::read_desired_state_record_in_txn(
                            txn,
                            gents_store::collection::Collection::Agent,
                            node_did,
                            target_agent_did,
                        )
                        .await?
                        .expect("target Agent")
                        .0,
                    )
                })
            })
            .await
            .expect("read the target Agent as the caller"),
    );
    gents_session::request::admission::sign_agent_request_create(
        caller.agent().as_ref(),
        &mut create,
    )
    .await
    .expect("sign the caller's session message");
    gents_session::request::lifecycle::submit_client_request(&caller.agent_access, &create)
        .await
        .expect("submit the caller's session message");
    let response = caller
        .agent_access
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{}" }} }}, limit: 2) {{ _docID }} }}"#,
            escape_graphql_string(request_id),
        ))
        .await
        .expect("read the caller's session message");
    response["data"]["AgentRequest"][0]["_docID"]
        .as_str()
        .expect("the caller reads its own session message")
        .to_owned()
}

fn steering_queue(delivery: QueueDelivery, after: &str) -> RequestQueue {
    RequestQueue {
        source: QueueSource::Steering,
        policy: QueuePolicy::Append,
        delivery,
        position: None,
        key: None,
        queued_after_request_id: Some(after.into()),
        interrupted_request_id: None,
        background_completion_wake_version: None,
    }
}

async fn queue_background_completion(
    db: &gents_store::test_support::TestStore,
    fixture: &crate::support::ManagedAgentFixture,
    session_id: &str,
    parent_doc_id: &str,
) -> String {
    use gents_session::request::lifecycle::queue::mutation::{
        build_session_request_at_hop_with_signer, SessionRequestFields,
    };

    let parent = gents_session::request::binding::load_agent_request_by_doc_id_with_access(
        &fixture.access,
        parent_doc_id,
    )
    .await
    .expect("load steering parent")
    .expect("steering parent exists");
    let signer = fixture
        .agent
        .managed_agent_signer()
        .expect("managed Agent signer");
    let created_at = canonical_now();
    let create = build_session_request_at_hop_with_signer(
        &parent,
        parent.request_hop,
        SessionRequestFields {
            agent_did: &parent.agent_did,
            content: "background work finished",
            execution_origin: gents_session::request::lifecycle::ExecutionOrigin::Scheduled,
            input: RequestInput {
                queue: Some(RequestQueue {
                    delivery: QueueDelivery::Queue,
                    position: None,
                    source: QueueSource::BackgroundCompletion,
                    policy: QueuePolicy::Coalesce,
                    key: Some(QueueSource::BackgroundCompletion.queue_key(session_id)),
                    queued_after_request_id: Some(parent.request_id.clone()),
                    interrupted_request_id: None,
                    background_completion_wake_version: Some(1),
                }),
                ..Default::default()
            },
            request_id: "queued-background-completion",
            created_at: &created_at,
            retry_key: None,
        },
        Some(&signer),
    )
    .await
    .expect("build background completion request");
    let access = ConfigAccess::local_with_agent_signer(
        db.node.clone(),
        ::identity::Did::new(signer.did()).expect("valid Agent DID"),
        signer,
    )
    .expect("Agent access for background completion");
    access
        .transact_write("test.steering.background_completion", |txn| {
            let create = create.clone();
            Box::pin(async move {
                let doc =
                    gents_session::request::lifecycle::runtime_publication::publish(txn, &create)
                        .await?;
                Ok::<_, anyhow::Error>(doc)
            })
        })
        .await
        .expect("publish queued background completion")
}

fn held_runtime(
    db: &gents_store::test_support::TestStore,
    actors: &RequestActors,
    entered: &Arc<Notify>,
    release: &Arc<Notify>,
) -> gents::GentsBuilder {
    fixture_agent(runtime_builder(db, actors), actors, actors.agent_did())
        .backend_id(BACKEND)
        .model_name(MODEL)
        .stream_batch_ms(0)
        .deadline_duration_secs(UNREACHED_DEADLINE.as_secs())
        .custom_tool(HeldTool::notified(
            "held_probe",
            "Wait for the caller to release the tool",
            serde_json::json!({"type":"object","properties":{}}),
            "held tool settled",
            entered.clone(),
            release.clone(),
        ))
        .done()
        .tool_ceiling(gents_tools::surface::ToolCeiling::meta_only())
}

#[nuclei::test(threads = 2)]
async fn signed_agent_steering_survives_a_forced_mid_turn_crash() {
    let name = "agent-steer-past-queue";
    let db = trial_store(name).await;
    let backend = ScriptedBackend::start_with_plans(
        MODEL,
        vec![
            StreamPlan::new(
                name,
                vec![
                    StreamResponse::streams(
                        name,
                        vec![StreamChunk::tool_call("held-call", "held_probe", "{}")],
                    ),
                    StreamResponse::Stream(StreamScript::paused(name, ["head result"])),
                ],
            ),
            StreamPlan::current_authored_user(
                "queued turn",
                vec![StreamResponse::completes("queued turn", ["queued result"])],
            ),
        ],
    )
    .unwrap();
    let worker = builder_actors(&db, BACKEND, backend.endpoint(), MODEL, 1).await;
    let (caller_agent, caller_binding) = crate::support::install_managed_agent(
        &db,
        &worker.fixture.access,
        &worker.fixture.user,
        "Steering caller",
    )
    .await;
    crate::support::grant_agent_session_writer(
        &db,
        &worker.fixture.access,
        worker.agent_did(),
        &caller_binding.agent_did,
    )
    .await;
    let caller = RequestActors::from_fixture(
        &db,
        crate::support::ManagedAgentFixture {
            user: crate::support::load_managed_fixture_user(&db).await,
            access: worker.fixture.access.clone(),
            agent: caller_agent,
            binding: caller_binding,
        },
    )
    .await;
    let cause = agent_transcript::source(&caller, "caller-turn").await;
    let open_call = agent_transcript::tool_call(&caller, &cause, 1, "agent-new-call").await;
    let steer_call = agent_transcript::tool_call(&caller, &cause, 2, "agent-message-steer").await;
    let queue_call = agent_transcript::tool_call(&caller, &cause, 3, "agent-message-queue").await;

    let active = caller_message(
        &caller,
        &cause,
        worker.agent_did(),
        name,
        ToolCallMessage {
            tool_call_doc: &open_call,
            tool_call_id: "agent-new-call",
            request_id: "priority-head",
            content: name,
            queue: None,
        },
    )
    .await;
    let caller_did = caller.agent_did().to_owned();
    caller
        .agent_access
        .transact_write("test.steering.title", |txn| {
            let node_did = worker.node_did();
            let caller_did = caller_did.as_str();
            Box::pin(async move {
                gents_session::session::apply_title_in_txn(
                    txn,
                    node_did,
                    Some(caller_did),
                    name,
                    Some("Agent steering replay"),
                    gents_protocol::session::SessionTitleSource::Generated,
                    &canonical_now(),
                )
                .await
            })
        })
        .await
        .expect("title the caller's session");
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let runtime = spawn_runtime(
        &db,
        held_runtime(&db, &worker, &entered, &release)
            .build()
            .await
            .unwrap(),
    )
    .await;
    let reached = nuclei::time::timeout(STALL_CEILING, entered.notified()).await;
    assert!(reached.is_ok(), "head did not reach the held tool");
    let queued = caller_message(
        &caller,
        &cause,
        worker.agent_did(),
        name,
        ToolCallMessage {
            tool_call_doc: &queue_call,
            tool_call_id: "agent-message-queue",
            request_id: "priority-queued",
            content: "queued turn",
            queue: Some(steering_queue(QueueDelivery::Queue, "priority-head")),
        },
    )
    .await;
    let steer_doc = caller_message(
        &caller,
        &cause,
        worker.agent_did(),
        name,
        ToolCallMessage {
            tool_call_doc: &steer_call,
            tool_call_id: "agent-message-steer",
            request_id: "priority-steer",
            content: "steer at tool boundary",
            queue: Some(steering_queue(QueueDelivery::Steer, "priority-head")),
        },
    )
    .await;
    const FIELDS: &str = "lifecycle_state failure_reason superseded_by_request_doc_id";
    release.notify_one();
    backend.wait_for_chunks(name, 2).await;
    assert_eq!(
        worker.request_row(&queued, FIELDS).await["lifecycle_state"],
        "pending"
    );
    let consumed = worker.request_row(&steer_doc, FIELDS).await;
    assert_eq!(consumed["lifecycle_state"], "superseded", "{consumed}");
    assert_eq!(consumed["superseded_by_request_doc_id"], active);
    runtime.crash().await;
    let runtime = spawn_runtime(
        &db,
        held_runtime(&db, &worker, &entered, &release)
            .build()
            .await
            .unwrap(),
    )
    .await;
    let head_state = wait_for_signed_request_terminal(&worker.agent_access, "priority-head").await;
    let head_row = worker.request_row(&active, FIELDS).await;
    assert_eq!(head_state, "failed", "head={head_row}");
    assert_eq!(
        head_row["failure_reason"], "execution lease expired",
        "head={head_row}"
    );
    let queued_state =
        wait_for_signed_request_terminal(&worker.agent_access, "priority-queued").await;
    let queued_row = worker.request_row(&queued, FIELDS).await;
    assert_eq!(
        queued_state, "completed",
        "head={head_row} queued={queued_row}"
    );
    assert!(!crate::support::live_inference::terminal_assistant_answer(
        &worker.agent_access,
        "priority-queued"
    )
    .await
    .trim()
    .is_empty());
    assert_eq!(
        worker.request_row(&steer_doc, FIELDS).await["superseded_by_request_doc_id"],
        active
    );
    backend.release(name);
    runtime.shutdown().await;
}

#[nuclei::test(threads = 2)]
async fn user_steer_passes_a_queued_background_completion() {
    let name = "user-steer-background-completion";
    let db = trial_store(name).await;
    let backend = ScriptedBackend::start_with_plans(
        MODEL,
        vec![StreamPlan::new(
            name,
            vec![
                StreamResponse::streams(
                    name,
                    vec![StreamChunk::tool_call("held-call", "held_probe", "{}")],
                ),
                StreamResponse::completes(name, ["steered result"]),
            ],
        )],
    )
    .expect("start steering backend");
    let actors = builder_actors(&db, BACKEND, backend.endpoint(), MODEL, 1).await;
    let active = enqueue_owned(
        &db,
        &actors.fixture,
        name,
        "steering-head",
        name,
        QueueDelivery::Steer,
    )
    .await;
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let runtime = spawn_runtime(
        &db,
        held_runtime(&db, &actors, &entered, &release)
            .build()
            .await
            .expect("build steering runtime"),
    )
    .await;
    assert!(
        nuclei::time::timeout(STALL_CEILING, entered.notified())
            .await
            .is_ok(),
        "the active turn did not reach the held tool"
    );

    let completion = queue_background_completion(&db, &actors.fixture, name, &active).await;
    assert_eq!(
        row_as(&actors.fixture, &completion).await["lifecycle_state"],
        "pending"
    );
    let steer = enqueue_owned(
        &db,
        &actors.fixture,
        name,
        "direct-steer",
        "change course at the next boundary",
        QueueDelivery::Steer,
    )
    .await;
    release.notify_one();
    backend.wait_for_chunks(name, 2).await;
    let consumed = row_as(&actors.fixture, &steer).await;
    assert_eq!(consumed["lifecycle_state"], "superseded", "{consumed}");
    assert_eq!(
        consumed["superseded_by_request_doc_id"], active,
        "{consumed}"
    );
    backend
        .wait_for_completion_bodies("steer in the next provider input", |bodies| {
            bodies
                .iter()
                .any(|body| {
                    body.to_string()
                        .contains("change course at the next boundary")
                })
                .then_some(())
        })
        .await;
    assert_eq!(
        wait_for_signed_request_terminal(&actors.fixture.access, "steering-head").await,
        "completed"
    );
    runtime.shutdown().await;
}

#[nuclei::test(threads = 2)]
async fn a_steer_without_a_limit_outlasts_the_held_call_and_a_lapsed_one_does_not() {
    let name = "steer-validity-boundary";
    let db = trial_store(name).await;
    let backend = ScriptedBackend::start_with_plans(
        MODEL,
        vec![StreamPlan::new(
            name,
            vec![
                StreamResponse::streams(
                    name,
                    vec![StreamChunk::tool_call("held-call", "held_probe", "{}")],
                ),
                StreamResponse::completes(name, ["steered result"]),
            ],
        )],
    )
    .expect("start steering backend");
    let actors = builder_actors(&db, BACKEND, backend.endpoint(), MODEL, 1).await;
    let active = enqueue_owned(
        &db,
        &actors.fixture,
        name,
        "steering-head",
        name,
        QueueDelivery::Steer,
    )
    .await;
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let runtime = spawn_runtime(
        &db,
        held_runtime(&db, &actors, &entered, &release)
            .build()
            .await
            .expect("build steering runtime"),
    )
    .await;
    assert!(
        nuclei::time::timeout(STALL_CEILING, entered.notified())
            .await
            .is_ok(),
        "the active turn did not reach the held tool"
    );

    let unlimited = submit_user_request_to(
        &actors.fixture.access,
        &actors.fixture.user,
        db.node_identity.did(),
        &actors.fixture.binding.agent_did,
        UserMessage {
            session: name,
            id: "unlimited-steer",
            text: "unlimited correction",
            delivery: QueueDelivery::Steer,
            valid_until: None,
        },
    )
    .await;
    let lapsed = submit_user_request_to(
        &actors.fixture.access,
        &actors.fixture.user,
        db.node_identity.did(),
        &actors.fixture.binding.agent_did,
        UserMessage {
            session: name,
            id: "lapsed-steer",
            text: "lapsed correction",
            delivery: QueueDelivery::Steer,
            valid_until: Some("2000-01-01T00:00:00Z"),
        },
    )
    .await;
    release.notify_one();
    backend.wait_for_chunks(name, 2).await;
    let consumed = row_as(&actors.fixture, &unlimited).await;
    assert_eq!(consumed["lifecycle_state"], "superseded", "{consumed}");
    assert_eq!(
        consumed["superseded_by_request_doc_id"], active,
        "{consumed}"
    );
    let lapsed_row = row_as(&actors.fixture, &lapsed).await;
    assert!(
        lapsed_row["superseded_by_request_doc_id"].is_null(),
        "{lapsed_row}"
    );
    assert_eq!(
        wait_for_signed_request_terminal(&actors.fixture.access, "steering-head").await,
        "completed"
    );
    runtime.shutdown().await;
}

#[nuclei::test(threads = 2)]
async fn a_sender_reads_what_became_of_its_steer() {
    let name = "steer-receipts";
    let db = trial_store(name).await;
    let backend = ScriptedBackend::start_with_plans(
        MODEL,
        vec![StreamPlan::new(
            name,
            vec![
                StreamResponse::streams(
                    name,
                    vec![StreamChunk::tool_call("held-call", "held_probe", "{}")],
                ),
                StreamResponse::completes(name, ["steered result"]),
                StreamResponse::completes(name, ["own turn"]),
            ],
        )],
    )
    .expect("start steering backend");
    let actors = builder_actors(&db, BACKEND, backend.endpoint(), MODEL, 1).await;
    let node_did = db.node_identity.did().to_owned();
    let session_ref = SessionRef {
        node_did: node_did.clone(),
        session_id: name.to_owned(),
        requester_did: None,
    };
    enqueue_owned(
        &db,
        &actors.fixture,
        name,
        "steering-head",
        name,
        QueueDelivery::Steer,
    )
    .await;
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let runtime = spawn_runtime(
        &db,
        held_runtime(&db, &actors, &entered, &release)
            .build()
            .await
            .expect("build steering runtime"),
    )
    .await;
    assert!(
        nuclei::time::timeout(STALL_CEILING, entered.notified())
            .await
            .is_ok(),
        "the active turn did not reach the held tool"
    );

    submit_user_request_to(
        &actors.fixture.access,
        &actors.fixture.user,
        &node_did,
        &actors.fixture.binding.agent_did,
        UserMessage {
            session: name,
            id: "unlimited-steer",
            text: "unlimited correction",
            delivery: QueueDelivery::Steer,
            valid_until: None,
        },
    )
    .await;
    let pending = gents_session::operations::session::get(&actors.fixture.access, &session_ref)
        .await
        .expect("sessions show entry");
    let steer = pending
        .steers
        .iter()
        .find(|steer| steer.request_id == "unlimited-steer")
        .expect("the sent steer is listed");
    assert_eq!(steer.status, SteerStatus::Pending, "{pending:?}");
    release.notify_one();
    backend.wait_for_chunks(name, 2).await;
    let folded = gents_session::operations::session::get(&actors.fixture.access, &session_ref)
        .await
        .expect("sessions show entry");
    let steer = folded
        .steers
        .iter()
        .find(|steer| steer.request_id == "unlimited-steer")
        .expect("the sent steer is listed");
    assert_eq!(steer.status, SteerStatus::Folded, "{folded:?}");
    assert_eq!(
        steer.by_request.as_deref(),
        Some("steering-head"),
        "{folded:?}"
    );
    assert_eq!(steer.read_by_turn, Some(2), "{folded:?}");
    assert_eq!(
        wait_for_signed_request_terminal(&actors.fixture.access, "steering-head").await,
        "completed"
    );

    submit_user_request_to(
        &actors.fixture.access,
        &actors.fixture.user,
        &node_did,
        &actors.fixture.binding.agent_did,
        UserMessage {
            session: name,
            id: "late-steer",
            text: "late correction",
            delivery: QueueDelivery::Steer,
            valid_until: None,
        },
    )
    .await;
    assert_eq!(
        wait_for_signed_request_terminal(&actors.fixture.access, "late-steer").await,
        "completed"
    );
    let ran = gents_session::operations::session::get(&actors.fixture.access, &session_ref)
        .await
        .expect("sessions show entry");
    let steer = ran
        .steers
        .iter()
        .find(|steer| steer.request_id == "late-steer")
        .expect("the late steer is listed");
    assert_eq!(steer.status, SteerStatus::Ran, "{ran:?}");
    assert!(steer.by_request.is_none(), "{ran:?}");
    runtime.shutdown().await;
}

#[nuclei::test(threads = 2)]
async fn steering_publication_commit_timeout_parks_request_on_store_wait() {
    use gents_protocol::document_query::{
        fields::agent_request_backend_wait as wait, Filter, Query, Selection,
    };

    let name = "steering-publication-commit-timeout";
    let steering_content = "steering correction during transient store timeout";
    let db = trial_store(name).await;
    let fixture = crate::support::managed_agent_fixture(&db).await;
    let agent_did = fixture.binding.agent_did.as_str();
    let backend = ScriptedBackend::start_with_plans(
        MODEL,
        vec![
            StreamPlan::new(
                steering_content,
                vec![StreamResponse::completes(
                    steering_content,
                    ["steered answer"],
                )],
            ),
            StreamPlan::new(
                name,
                vec![
                    StreamResponse::Stream(StreamScript::paused(name, ["first answer"])),
                    StreamResponse::completes(name, ["resumed answer"]),
                ],
            ),
        ],
    )
    .unwrap();
    bind_managed_agent_backend(&db, &fixture, BACKEND, backend.endpoint(), MODEL).await;
    let active = enqueue_owned(
        &db,
        &fixture,
        name,
        "steering-timeout-head",
        name,
        QueueDelivery::Steer,
    )
    .await;
    let agent = Gents::builder()
        .node(db.node.clone())
        .backend_admission(db.backend_admission())
        .identity(db.node_identity.clone())
        .default_agent_did(agent_did)
        .tool_ceiling(gents_tools::surface::ToolCeiling::meta_only())
        .agent(agent_did)
        .identity_binding(fixture.binding.clone())
        .backend_id(BACKEND)
        .model_name(MODEL)
        .stream_batch_ms(0)
        .deadline_duration_secs(UNREACHED_DEADLINE.as_secs())
        .done()
        .build()
        .await
        .unwrap();
    let runtime = spawn_runtime(&db, agent).await;
    backend.wait_for_chunks(name, 1).await;
    assert_eq!(
        row_as(&fixture, &active).await["lifecycle_state"],
        "processing"
    );

    let steer = enqueue_owned(
        &db,
        &fixture,
        name,
        "steering-timeout-followup",
        steering_content,
        QueueDelivery::Steer,
    )
    .await;
    // Arm exactly one `IdempotentTransactionRetry::Standard` budget (4 attempts)
    // of commit timeouts on authored-message publication: the assistant turn
    // commits via `streaming.publish_provider_turn`, the steering boundary hits
    // `streaming.publish_authored_message` and parks on store wait, and once
    // those 4 attempts exhaust, the scheduled resume publishes the steer once
    // and completes the request.
    let fault = gents_store::config_client::arm_node_operation_commit_timeout(
        &db.node,
        "streaming.publish_authored_message",
        4,
    );
    backend.release(name);

    let agent_access = ConfigAccess::local_as(
        db.node.clone(),
        identity::Did::new(agent_did).expect("valid agent DID"),
    );
    let wait_rendered = Query::select(
        Selection::new()
            .field(wait::WAIT_KIND)
            .field(wait::ATTEMPTS),
    )
    .filter(Filter::eq(wait::REQUEST_DOC_ID, active.as_str()))
    .render();
    let (wait_kind, wait_attempts) = gents_store::test_support::found_on_node(
        &db.node,
        "steering publication commit timeout parks request with durable store wait row",
        || {
            let agent_access = agent_access.clone();
            let wait_rendered = wait_rendered.clone();
            async move {
                let value = agent_access.read(&wait_rendered).await.ok()?;
                let row = value["data"]["AgentRequestBackendWait"]
                    .as_array()?
                    .first()?;
                let kind = row.get("wait_kind")?.as_str()?.to_owned();
                let attempts = row.get("attempts")?.as_i64()?;
                (attempts >= 1).then_some((kind, attempts))
            }
        },
    )
    .await;
    assert_eq!(
        wait_kind, "store",
        "parked request must record a store wait kind"
    );
    assert!(
        wait_attempts >= 1,
        "parked request must record at least one store-wait attempt"
    );
    assert_eq!(
        fault.injected_count(),
        4,
        "injected commit timeout must have exhausted the standard 4-attempt retry budget"
    );
    drop(fault);

    assert_eq!(
        wait_for_signed_request_terminal(&fixture.access, "steering-timeout-head").await,
        "completed",
        "parked request must resume after transient store timeout clears and complete"
    );
    let head_answer = crate::support::live_inference::terminal_assistant_answer(
        &fixture.access,
        "steering-timeout-head",
    )
    .await;
    assert!(
        head_answer.contains("resumed answer"),
        "resumed request must produce the resumed turn answer, got: {head_answer:?}"
    );
    // Per Lean `CurrentInput.answersSelection`, a resumed retry leaves queued
    // steering messages pending rather than folding them into the retry; the
    // steering request then runs as its own turn and completes without loss.
    assert_eq!(
        wait_for_signed_request_terminal(&fixture.access, "steering-timeout-followup").await,
        "completed",
        "queued steering request must remain intact and complete after the parked head finishes"
    );
    let steer_row = row_as(&fixture, &steer).await;
    assert_eq!(steer_row["lifecycle_state"], "completed");
    let steered_answer = crate::support::live_inference::terminal_assistant_answer(
        &fixture.access,
        "steering-timeout-followup",
    )
    .await;
    assert!(
        steered_answer.contains("steered answer"),
        "queued steering request must be answered after the parked head finishes, got: {steered_answer:?}"
    );

    let transcript = gents_session::session::load_history_with_access(
        &fixture.access,
        name,
        db.node_identity.did(),
        Some(fixture.user.did()),
    )
    .await
    .expect("load session transcript");
    let steering_deliveries = transcript
        .iter()
        .filter(|message| {
            matches!(
                message,
                gents_protocol::message::Message::User { .. }
                    if format!("{message:?}").contains(steering_content)
            )
        })
        .count();
    assert_eq!(
        steering_deliveries, 1,
        "steering message must appear exactly once in the session transcript: {transcript:?}"
    );
    runtime.shutdown().await;
}

fn user_texts(body: &serde_json::Value) -> Vec<String> {
    body["messages"]
        .as_array()
        .expect("provider messages")
        .iter()
        .filter(|message| message["role"] == "user")
        .map(|message| match &message["content"] {
            serde_json::Value::String(text) => text.clone(),
            content => content
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|part| part["text"].as_str())
                .collect(),
        })
        .collect()
}

#[nuclei::test(threads = 2)]
async fn user_messages_outlive_every_summary_of_a_long_run() {
    const SUMMARIZER: &str = "Produce the required structured continuation checkpoint now.";
    const SUMMARY: &str = "SUMMARY-MARKER";
    const PROMPT: &str = "long-run-prompt: port the parser and keep the old tests";
    const STEER: &str = "long-run-steer: leave the public names alone";
    const ROUNDS: usize = 14;
    let name = "long-run-prompt";
    let checkpoint = serde_json::json!({
        "goal": SUMMARY,
        "constraints_and_preferences": [],
        "completed_work": [],
        "in_progress": [],
        "blockers": [],
        "current_work": ["porting"],
        "key_decisions": [],
        "errors_and_fixes": [],
        "verification": [],
        "uncertainties": [],
        "next_actions": ["go on"],
        "critical_context": [],
    })
    .to_string();
    let mut rounds = vec![StreamResponse::streams(
        name,
        vec![StreamChunk::tool_call("held-call", "held_probe", "{}")],
    )];
    rounds.extend((0..ROUNDS).map(|round| {
        StreamResponse::streams(
            name,
            vec![
                StreamChunk::text(format!("round {round} {}", "words ".repeat(2_500))),
                StreamChunk::tool_call(
                    format!("note-{round}"),
                    "note",
                    format!(r#"{{"note":"{round}"}}"#),
                ),
            ],
        )
    }));
    rounds.push(StreamResponse::completes(name, ["done"]));
    let db = trial_store(name).await;
    let backend = ScriptedBackend::start_with_plans(
        MODEL,
        vec![
            StreamPlan::current_authored_user(
                SUMMARIZER,
                (0..ROUNDS)
                    .map(|_| {
                        StreamResponse::streams(
                            SUMMARIZER,
                            vec![StreamChunk::text(checkpoint.clone())],
                        )
                    })
                    .collect(),
            ),
            StreamPlan::new(name, rounds),
        ],
    )
    .expect("start long run backend");
    let actors = builder_actors(&db, BACKEND, backend.endpoint(), MODEL, 1).await;
    let head = enqueue_owned(
        &db,
        &actors.fixture,
        name,
        "long-run-head",
        PROMPT,
        QueueDelivery::Steer,
    )
    .await;
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let runtime = spawn_runtime(
        &db,
        fixture_agent(runtime_builder(&db, &actors), &actors, actors.agent_did())
            .backend_id(BACKEND)
            .model_name(MODEL)
            .stream_batch_ms(0)
            .deadline_duration_secs(UNREACHED_DEADLINE.as_secs())
            .enable_meta_tools(false)
            .enable_context_budget(false)
            .context_window(40_000)
            .compaction_threshold(0.5)
            .compaction_strategy(
                gents_inference::compaction::CompactionStrategy::StripThenSummarize,
            )
            .custom_tool(HeldTool::notified(
                "held_probe",
                "Wait for the caller to release the tool",
                serde_json::json!({"type":"object","properties":{}}),
                "held tool settled",
                entered.clone(),
                release.clone(),
            ))
            .custom_tool(FixedOutputTool::new("note", "noted"))
            .done()
            .tool_ceiling(gents_tools::surface::ToolCeiling::meta_only())
            .build()
            .await
            .expect("build long run runtime"),
    )
    .await;
    assert!(
        nuclei::time::timeout(STALL_CEILING, entered.notified())
            .await
            .is_ok(),
        "the run did not reach the held tool"
    );
    enqueue_owned(
        &db,
        &actors.fixture,
        name,
        "long-run-steer",
        STEER,
        QueueDelivery::Steer,
    )
    .await;
    release.notify_one();
    let ended = wait_for_signed_request_terminal(&actors.fixture.access, "long-run-head").await;
    assert_eq!(
        ended,
        "completed",
        "after {} provider calls: {}",
        backend.observed_completion_requests(),
        row_as(&actors.fixture, &head).await["failure_reason"]
    );

    let (summaries, turns): (Vec<_>, Vec<_>) = backend
        .observed_turn_completion_bodies()
        .iter()
        .map(user_texts)
        .partition(|texts| texts.last().is_some_and(|text| text.contains(SUMMARIZER)));
    assert!(summaries.len() >= 2, "{} summaries", summaries.len());
    let summarized = turns
        .iter()
        .enumerate()
        .filter(|(_, texts)| texts.iter().any(|text| text.contains(SUMMARY)))
        .collect::<Vec<_>>();
    assert!(!summarized.is_empty(), "no turn carried a summary");
    for (turn, texts) in summarized {
        let positions = [SUMMARY, PROMPT, STEER].map(|wanted| {
            texts
                .iter()
                .enumerate()
                .filter(|(_, text)| text.contains(wanted))
                .map(|(position, _)| position)
                .collect::<Vec<_>>()
        });
        let shown = texts
            .iter()
            .map(|text| text.chars().take(80).collect::<String>())
            .collect::<Vec<_>>();
        let [[summary], [prompt], [steer]] = positions.each_ref().map(Vec::as_slice) else {
            panic!("turn {turn} carries {positions:?}: {shown:?}");
        };
        assert!(
            summary < prompt && prompt < steer,
            "turn {turn} orders {positions:?}: {shown:?}"
        );
    }
    runtime.shutdown().await;
}
