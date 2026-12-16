use std::collections::BTreeMap;

use gents_protocol::request_input::QueueDelivery;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_session::request::lifecycle::pending_user_queue;
use gents_store::graphql::escape_graphql_string;
use gents_store::identity::NodeIdentity;

use crate::support::agent_requests::submit_user_request;
use crate::support::builder_runtime::{builder_actors, fixture_agent, runtime_builder};
use crate::support::interrupt::spawn_runtime;
use crate::support::live_inference::wait_for_request_terminal;
use crate::support::trial_store;
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamPlan, StreamResponse, StreamScript,
};

#[nuclei::test(threads = 2)]
async fn a_followup_is_claimed_after_a_mid_turn_failure() {
    use crate::support::interrupt::wait_for_request_terminal_state;
    use crate::support::snapshots::fetch_request_snapshot;
    use gents::runtime::agent::DocumentRuntimeOptions;
    use gents::test_support::running_runtime::{AgentRuntimeHome, BootedRuntime};

    let backend = ScriptedBackend::start_with_plans(
        "default",
        vec![
            StreamPlan::current_authored_user(
                "first-input",
                vec![
                    StreamResponse::Stream(StreamScript::paused("partial-stream", ["partial"])),
                    StreamResponse::bad_request("turn refused"),
                ],
            ),
            StreamPlan::current_authored_user(
                "next-input",
                vec![StreamResponse::completes("next-input", ["reply"])],
            ),
        ],
    )
    .unwrap();
    let home = AgentRuntimeHome::start(
        "failed-head",
        None,
        backend.endpoint(),
        1,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
    )
    .await;
    let runtime = BootedRuntime::boot(&home, DocumentRuntimeOptions::default()).await;
    let agent = &home.binding.agent_did;
    let access = home.agent_access();
    let first = home
        .submit_request(agent, "first", "session", "first-input")
        .await;
    backend.wait_for_chunks("partial-stream", 1).await;
    backend.hold("partial-stream").fail(400, "turn refused");
    assert_eq!(
        wait_for_request_terminal_state(&access, &first).await,
        RequestLifecycleState::Failed,
    );

    let next = home
        .submit_request(agent, "next", "session", "next-input")
        .await;
    assert_eq!(
        wait_for_request_terminal_state(&access, &next).await,
        RequestLifecycleState::Completed,
    );
    assert!(
        fetch_request_snapshot(&access, &next)
            .await
            .claimed_at_present
    );
    runtime.shutdown().await.unwrap();
}

#[nuclei::test(threads = 2)]
async fn queued_and_continue_messages_drain_after_execution_lease_expired() {
    use crate::support::interrupt::wait_for_request_terminal_state;
    use crate::support::snapshots::fetch_request_snapshot;
    use gents::runtime::agent::DocumentRuntimeOptions;
    use gents::test_support::running_runtime::{AgentRuntimeHome, BootedRuntime};
    use gents_protocol::operations::request::{ReissueKind, RequestRef, RequestReissueInput};

    let backend = ScriptedBackend::start_with_plans(
        "default",
        vec![
            StreamPlan::current_authored_user(
                "turn-a-input",
                vec![
                    StreamResponse::Stream(StreamScript::paused("turn-a-stream", ["partial-a"])),
                    StreamResponse::completes("turn-a-resent", ["resent-reply"]),
                ],
            ),
            StreamPlan::current_authored_user(
                "turn-b-input",
                vec![StreamResponse::completes("turn-b-stream", ["reply-b"])],
            ),
            StreamPlan::current_authored_user(
                "turn-c-input",
                vec![StreamResponse::completes("turn-c-stream", ["reply-c"])],
            ),
        ],
    )
    .unwrap();
    let home = AgentRuntimeHome::start(
        "expired-lease-drain",
        None,
        backend.endpoint(),
        1,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
    )
    .await;
    let runtime = BootedRuntime::boot(&home, DocumentRuntimeOptions::default()).await;
    let agent = &home.binding.agent_did;
    let access = home.agent_access();
    let session = "expired-lease-session";

    let first_doc = home
        .submit_request(agent, "turn-a", session, "turn-a-input")
        .await;
    backend.wait_for_chunks("turn-a-stream", 1).await;

    // Queue follow-up B and a `--continue` follow-up C while turn A is active.
    let queued_b_doc = home
        .submit_request(agent, "turn-b", session, "turn-b-input")
        .await;
    let continue_c_doc = home
        .submit_request(agent, "turn-c", session, "turn-c-input")
        .await;

    // Expire turn A's execution lease and run production expired-lease recovery.
    let expired_at = (chrono::Utc::now() - chrono::Duration::seconds(60)).to_rfc3339();
    let expire_mutation = format!(
        r#"mutation {{ update_AgentRequest(docID: "{}", input: {{ execution_lease_expires_at: "{}" }}) {{ _docID }} }}"#,
        escape_graphql_string(&first_doc),
        escape_graphql_string(&expired_at),
    );
    access
        .write("test.e2e.expire_turn_a", &expire_mutation)
        .await
        .unwrap();
    // Drive recovery immediately instead of waiting for periodic_recovery's
    // interval; either periodic_recovery or this call wins the single-winner CAS.
    let recovered =
        gents_session::request::lifecycle::RequestLifecycle::recover_all_with_identities(
            &home.home.store.node,
            home.home.node_did(),
            std::slice::from_ref(&home.agent),
        )
        .await
        .unwrap();
    assert!(recovered.requests_recovered <= 1);

    // Release turn A's held stream so the superseded turn exits cleanly.
    backend.hold("turn-a-stream").close();

    assert_eq!(
        wait_for_request_terminal_state(&access, &first_doc).await,
        RequestLifecycleState::Failed,
    );
    let first_snapshot = fetch_request_snapshot(&access, &first_doc).await;
    assert_eq!(first_snapshot.failure_reason, "execution lease expired");

    // Both queued follow-up B and `--continue` follow-up C must drain and complete
    // without stranding.
    assert_eq!(
        wait_for_request_terminal_state(&access, &queued_b_doc).await,
        RequestLifecycleState::Completed,
    );
    assert_eq!(
        wait_for_request_terminal_state(&access, &continue_c_doc).await,
        RequestLifecycleState::Completed,
    );

    // `resend` must recover the failed `execution lease expired` request in a
    // fresh session even though follow-ups were appended to the original session.
    let resent = gents_session::operations::request::reissue(
        &home.home.user_access,
        &home.home.user,
        RequestReissueInput {
            kind: ReissueKind::Resend,
            parent: RequestRef {
                node_did: home.home.node_did().to_owned(),
                requester_did: Some(home.home.user.did().to_owned()),
                request_id: "turn-a".to_owned(),
            },
            request_id: None,
        },
    )
    .await
    .expect("resend must recover expired-lease failed request");
    assert_ne!(resent.session_id, session);
    let resent_row = gents_session::operations::request::get(
        &home.home.user_access,
        &RequestRef {
            node_did: home.home.node_did().to_owned(),
            requester_did: Some(home.home.user.did().to_owned()),
            request_id: resent.request_id.clone(),
        },
    )
    .await
    .unwrap();
    let resent_doc = resent_row.doc_id.expect("resent request doc_id");
    assert_eq!(
        wait_for_request_terminal_state(&access, &resent_doc).await,
        RequestLifecycleState::Completed,
    );

    runtime.shutdown().await.unwrap();
}

#[nuclei::test(threads = 2)]
async fn ordinary_queued_turns_follow_the_model_after_client_rediscovery() {
    use gents_lean_vocab::families::fold_queue_contracts_queued_turn_rediscovery as family;
    for case in family::cases::<String, String, String, String, String>() {
        replay_queued_turn_rediscovery_case(&case).await;
    }
}

async fn replay_queued_turn_rediscovery_case(
    case: &gents_lean_vocab::family::Case<
        gents_lean_vocab::families::fold_queue_contracts_queued_turn_rediscovery::FoldInput<
            String,
            String,
            String,
            String,
            String,
        >,
        Option<
            gents_lean_vocab::families::fold_queue_contracts_queued_turn_rediscovery::FoldObservation,
        >,
    >,
) {
    use gents_lean_vocab::families::fold_queue_contracts_queued_turn_rediscovery as family;
    let entries = case
        .input
        .inputs
        .iter()
        .filter_map(|event| event.entry.as_ref())
        .collect::<Vec<_>>();
    let markers = entries
        .iter()
        .map(|entry| format!("independent-queued-turn-{}", entry.request_id))
        .collect::<Vec<_>>();
    let backend = ScriptedBackend::start_with_plans(
        "queued-turn-model",
        markers
            .iter()
            .map(|marker| {
                StreamPlan::current_authored_user(
                    marker,
                    vec![StreamResponse::Stream(StreamScript::paused(
                        marker,
                        ["independent reply"],
                    ))],
                )
            })
            .collect(),
    )
    .unwrap();
    let db = trial_store("ordinary-queued-turn-rediscovery").await;
    let actors = builder_actors(
        &db,
        "queued-turn-backend",
        backend.endpoint(),
        "queued-turn-model",
        1,
    )
    .await;
    let session = case.input.session_id.to_string();
    let mut documents = BTreeMap::new();
    let first = entries[0];
    let doc = submit_user_request(
        actors.node_did(),
        &actors.fixture,
        &session,
        &first.request_id.to_string(),
        &markers[0],
        QueueDelivery::Queue,
    )
    .await;
    documents.insert(first.request_id, doc);
    let agent = fixture_agent(runtime_builder(&db, &actors), &actors, actors.agent_did())
        .backend_id("queued-turn-backend")
        .model_name("queued-turn-model")
        .stream_batch_ms(0)
        .deadline_duration_secs(60)
        .done()
        .build()
        .await
        .unwrap();
    let runtime = spawn_runtime(&db, agent).await;
    backend.wait_for_request(&markers[0]).await;
    for (entry, marker) in entries.iter().zip(&markers).skip(1) {
        assert_eq!(entry.delivery, "queue");
        let doc = submit_user_request(
            actors.node_did(),
            &actors.fixture,
            &session,
            &entry.request_id.to_string(),
            marker,
            QueueDelivery::Queue,
        )
        .await;
        documents.insert(entry.request_id, doc);
    }
    let before = pending_user_queue(
        &actors.fixture.access,
        actors.node_did(),
        &session,
        actors.fixture.user.did(),
    )
    .await
    .unwrap();
    let reconnected = db.client_access(&actors.fixture.user);
    let after = pending_user_queue(
        &reconnected,
        actors.node_did(),
        &session,
        actors.fixture.user.did(),
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::to_value(&before).unwrap(),
        serde_json::to_value(&after).unwrap()
    );
    assert_eq!(
        after
            .entries
            .iter()
            .map(|entry| &entry.request_doc_id)
            .collect::<Vec<_>>(),
        entries
            .iter()
            .skip(1)
            .map(|entry| &documents[&entry.request_id])
            .collect::<Vec<_>>()
    );
    for (index, marker) in markers.iter().enumerate().skip(1) {
        assert_eq!(backend.observed_requests(marker), 0);
        backend.release(&markers[index - 1]);
        assert_eq!(
            wait_for_request_terminal(&reconnected, &entries[index - 1].request_id.to_string())
                .await,
            "completed"
        );
        backend.wait_for_request(marker).await;
    }
    let ids = documents
        .values()
        .map(|doc| format!("\"{}\"", escape_graphql_string(doc)))
        .collect::<Vec<_>>()
        .join(",");
    let observed = reconnected.execute(&format!(r#"{{
        AgentRequest(filter: {{_docID: {{_in: [{ids}]}}}}) {{_docID request_id lifecycle_state superseded_by_request_doc_id}}
        AgentMessage(filter: {{request_doc_id: {{_in: [{ids}]}}, role: {{_eq: "user"}}}}, order: {{sequence: ASC}}) {{request_doc_id sequence message_key}}
    }}"#)).await.unwrap();
    let rows = observed["data"]["AgentRequest"].as_array().unwrap();
    assert_eq!(rows.len(), documents.len());
    let state = |row: &serde_json::Value| {
        RequestLifecycleState::parse(row["lifecycle_state"].as_str().unwrap()).unwrap()
    };
    let mut active = rows
        .iter()
        .filter(|row| state(row).is_active_runtime())
        .map(|row| row["request_id"].as_str().unwrap().parse::<u64>().unwrap());
    let active_head = active.next();
    assert!(active.next().is_none());
    let pending = pending_user_queue(
        &reconnected,
        actors.node_did(),
        &session,
        actors.fixture.user.did(),
    )
    .await
    .unwrap();
    let mut terminal = rows
        .iter()
        .filter(|row| state(row).is_terminal())
        .map(|row| row["request_id"].as_str().unwrap().parse::<u64>().unwrap())
        .collect::<Vec<_>>();
    terminal.sort_unstable();
    let authored = observed["data"]["AgentMessage"].as_array().unwrap();
    let claims = authored
        .iter()
        .filter(|message| {
            !gents_protocol::output::rows::is_runtime_context_key(
                message["message_key"].as_str().unwrap(),
            )
        })
        .map(|message| {
            let doc = message["request_doc_id"].as_str().unwrap();
            let head = documents
                .iter()
                .find(|(_, physical)| physical.as_str() == doc)
                .unwrap()
                .0;
            let folded = rows
                .iter()
                .filter(|row| row["superseded_by_request_doc_id"].as_str() == Some(doc))
                .map(|row| row["request_id"].as_str().unwrap().parse().unwrap())
                .collect();
            family::ClaimWire {
                head: *head,
                folded,
            }
        })
        .collect();
    case.check(Some(family::FoldObservation {
        active: active_head,
        pending: pending
            .entries
            .iter()
            .map(|entry| entry.request_id.parse().unwrap())
            .collect(),
        folding: Vec::new(),
        terminal,
        claims,
    }));
    backend.release(markers.last().unwrap());
    assert_eq!(
        wait_for_request_terminal(
            &reconnected,
            &entries.last().unwrap().request_id.to_string()
        )
        .await,
        "completed"
    );
    for marker in &markers {
        assert_eq!(
            backend.observed_requests(marker),
            1,
            "one dispatch for {marker}"
        );
    }
    assert_eq!(
        backend.observed_turn_completion_bodies().len(),
        entries.len()
    );
    let replies = reconnected.execute(&format!(r#"{{ AgentMessage(filter: {{request_doc_id: {{_in: [{ids}]}}, role: {{_eq: "assistant"}}}}, order: {{sequence: ASC}}) {{request_doc_id}} }}"#)).await.unwrap();
    assert_eq!(
        replies["data"]["AgentMessage"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["request_doc_id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        entries
            .iter()
            .map(|entry| documents[&entry.request_id].as_str())
            .collect::<Vec<_>>()
    );
    runtime.shutdown().await;
    db.node.shutdown().await.unwrap();
}

#[nuclei::test(threads = 2)]
async fn two_steers_behind_a_busy_turn_are_answered_by_one_inference() {
    use gents_lean_vocab::families::fold_queue_contracts_steers_behind_busy_turn as family;
    for case in family::cases::<String>() {
        replay_steers_behind_busy_turn_case(&case).await;
    }
}

async fn replay_steers_behind_busy_turn_case(
    case: &gents_lean_vocab::family::Case<
        gents_lean_vocab::families::fold_queue_contracts_steers_behind_busy_turn::BusyTurnSteeringInput<String>,
        Option<gents_lean_vocab::families::fold_queue_contracts_steers_behind_busy_turn::BusyTurnSteeringObservation>,
    >,
) {
    use gents_lean_vocab::families::fold_queue_contracts_steers_behind_busy_turn as family;
    let head = case.input.head;
    let steers = case
        .input
        .steps
        .iter()
        .filter(|step| step.kind == "enqueue_steering")
        .map(|step| step.request_id.unwrap())
        .collect::<Vec<_>>();
    assert_eq!(steers.len(), 2);
    let marker = |id: u64| format!("busy-turn-{id}");
    let head_marker = marker(head);
    let backend = ScriptedBackend::start_with_plans(
        "busy-turn-model",
        vec![StreamPlan::new(
            &head_marker,
            vec![
                StreamResponse::Stream(StreamScript::paused(&head_marker, ["first answer"])),
                StreamResponse::completes(&head_marker, ["answer to both steers"]),
            ],
        )],
    )
    .unwrap();
    let db = trial_store("busy-turn-steering").await;
    let actors = builder_actors(
        &db,
        "busy-turn-backend",
        backend.endpoint(),
        "busy-turn-model",
        1,
    )
    .await;
    let session = "busy-turn-steering";
    let head_doc = submit_user_request(
        actors.node_did(),
        &actors.fixture,
        session,
        &head.to_string(),
        &head_marker,
        QueueDelivery::Queue,
    )
    .await;
    let agent = fixture_agent(runtime_builder(&db, &actors), &actors, actors.agent_did())
        .backend_id("busy-turn-backend")
        .model_name("busy-turn-model")
        .stream_batch_ms(0)
        .done()
        .build()
        .await
        .unwrap();
    let runtime = spawn_runtime(&db, agent).await;
    backend.wait_for_request(&head_marker).await;
    let mut steer_docs = Vec::new();
    for id in &steers {
        let doc = submit_user_request(
            actors.node_did(),
            &actors.fixture,
            session,
            &id.to_string(),
            &marker(*id),
            QueueDelivery::Steer,
        )
        .await;
        steer_docs.push((*id, doc));
    }
    backend.release(&head_marker);
    let access = &actors.fixture.access;
    assert_eq!(
        wait_for_request_terminal(access, &head.to_string()).await,
        "completed"
    );

    let ids = std::iter::once(&head_doc)
        .chain(steer_docs.iter().map(|(_, doc)| doc))
        .map(|doc| format!("\"{}\"", escape_graphql_string(doc)))
        .collect::<Vec<_>>()
        .join(",");
    let observed = access
        .execute(&format!(
            r#"{{
        AgentRequest(filter: {{_docID: {{_in: [{ids}]}}}}) {{_docID lifecycle_state superseded_by_request_doc_id}}
        AgentMessage(filter: {{request_doc_id: {{_eq: "{head_doc}"}}, role: {{_eq: "user"}}}}, order: {{sequence: ASC}}) {{message_key}}
    }}"#,
            head_doc = escape_graphql_string(&head_doc)
        ))
        .await
        .unwrap();
    let row = |doc: &str| {
        observed["data"]["AgentRequest"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["_docID"] == doc)
            .unwrap()
    };
    let state = |doc: &str| {
        RequestLifecycleState::parse(row(doc)["lifecycle_state"].as_str().unwrap()).unwrap()
    };
    let pending = pending_user_queue(
        access,
        actors.node_did(),
        session,
        actors.fixture.user.did(),
    )
    .await
    .unwrap()
    .entries
    .iter()
    .map(|entry| entry.request_id.parse::<u64>().unwrap())
    .collect::<Vec<_>>();
    let prefix = gents_protocol::output::rows::authored_message_key(&head_doc, "");
    let authored_keys = observed["data"]["AgentMessage"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| {
            !gents_protocol::output::rows::is_runtime_context_key(
                row["message_key"].as_str().unwrap(),
            )
        })
        .map(|row| {
            let key = row["message_key"]
                .as_str()
                .unwrap()
                .strip_prefix(&prefix)
                .unwrap();
            steer_docs
                .iter()
                .find(|(_, doc)| {
                    key == gents_session::request::lifecycle::queue::folded_input_key(doc)
                })
                .map_or_else(|| key.to_owned(), |(id, _)| format!("folded:{id}"))
        })
        .collect();
    case.check(Some(family::BusyTurnSteeringObservation {
        active: state(&head_doc).is_active_runtime().then_some(head),
        folding: steer_docs
            .iter()
            .filter(|(id, doc)| {
                state(doc) == RequestLifecycleState::Pending && !pending.contains(id)
            })
            .map(|(id, _)| *id)
            .collect(),
        pending,
        authored_keys,
    }));
    for (id, doc) in &steer_docs {
        assert_eq!(state(doc), RequestLifecycleState::Superseded, "steer {id}");
        assert_eq!(
            row(doc)["superseded_by_request_doc_id"],
            head_doc.as_str(),
            "steer {id} is answered by the head"
        );
    }

    let bodies = backend
        .observed_turn_completion_bodies()
        .iter()
        .map(serde_json::Value::to_string)
        .collect::<Vec<_>>();
    assert_eq!(bodies.len(), 2);
    assert!(
        steers.iter().all(|id| !bodies[0].contains(&marker(*id))),
        "the first dispatch is sent before either steer"
    );
    assert!(
        steers.iter().all(|id| bodies[1].contains(&marker(*id))),
        "the dispatch after the first carries both steers"
    );
    runtime.shutdown().await;
    db.node.shutdown().await.unwrap();
}
