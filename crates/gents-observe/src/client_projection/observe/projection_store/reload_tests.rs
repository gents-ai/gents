use super::*;
use crate::client_projection::store::ClientStoreRows;
use gents_protocol::row::AgentRequestRow;

const NODE: &str = "did:test:reload";

fn requests(ids: &[&str]) -> ClientStore {
    ClientStore::from_rows(ClientStoreRows {
        requests: ids
            .iter()
            .map(|id| AgentRequestRow {
                request_id: (*id).into(),
                node_did: Some(NODE.into()),
                session_id: Some("session".into()),
                purpose: Some(gents_protocol::request_admission::RequestPurpose::Normal),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    })
}

fn node_store(initial: ClientStore) -> (Arc<ObservedStores>, Arc<ObservedStore>) {
    let stores = ObservedStores::new();
    let store = stores.insert_for_test(NODE, initial);
    (stores, store)
}

#[test]
fn notice_delivery_matches_the_lean_model() {
    use gents_lean_vocab::families::client_data_publication_notice_delivery as notice_family;
    let decode = |notice: &notice_family::Notice| StoreUpdateNotice {
        revision: StoreProjectionRevision {
            store_version: notice.version,
            provenance_version: notice.provenance,
            request_event_version: notice.request_event,
        },
    };
    gents_lean_vocab::families::client_data_publication_notice_delivery::replay(|trace| {
        let (_stores, store) = node_store(ClientStore::default());
        let versions = store.subscribe();
        let changes = store.change_tx.subscribe();
        store.publish_notice(decode(&trace.initial));
        trace
            .deliveries
            .iter()
            .map(|incoming| {
                store.publish_notice(decode(incoming));
                let change = changes.borrow().revision;
                notice_family::Delivered {
                    change: notice_family::Notice {
                        version: change.store_version,
                        provenance: change.provenance_version,
                        request_event: change.request_event_version,
                    },
                    watched_version: *versions.borrow(),
                }
            })
            .collect()
    });
}

#[test]
fn chat_patch_notices_match_the_lean_model() {
    use gents_protocol::request_lifecycle::RequestLifecycleState;
    use gents_protocol::session::{SessionTitle, SessionTitleSource};

    gents_lean_vocab::families::client_data_publication_chat_patch_notice::replay(|case| {
        let mut initial = requests(&["request"]).to_rows();
        initial.requests[0].doc_id = Some("request-doc".into());
        initial.requests[0].lifecycle_state = Some(RequestLifecycleState::Pending);
        initial.sessions.push(
            serde_json::from_value(serde_json::json!({
                "node_did": NODE,
                "session_id": "session",
                "agent_did": "agent",
                "created_at": "2026-01-01T00:00:00Z"
            }))
            .unwrap(),
        );
        initial.goals.push(
            serde_json::from_value(serde_json::json!({
                "goal_id": "goal",
                "session_id": "session",
                "node_did": NODE,
                "objective": "original goal"
            }))
            .unwrap(),
        );
        let mut incoming = initial.clone();
        if case.requests_changed {
            incoming.requests[0].lifecycle_state = Some(RequestLifecycleState::Processing);
        }
        if case.sessions_changed {
            incoming.sessions[0].title = Some(SessionTitle {
                text: "New title".into(),
                source: SessionTitleSource::User,
            });
        }
        if case.goals_changed {
            incoming.goals[0].objective = Some("updated goal".into());
        }

        let stores = ObservedStores::new();
        let store = stores.ensure(NODE);
        store.replace_snapshot(ClientStore::from_rows(initial));
        let fleet = stores.subscribe();
        let changes = store.subscribe_changes();
        let versions = store.subscribe();
        let previous_version = *versions.borrow();
        let previous_fleet_version = *fleet.borrow();
        let captured = store.capture_read();
        let patch = ClientStore::from_rows(incoming);
        let version = store
            .merge_chat_patch_at_read(&captured, patch.clone())
            .expect("a fresh read is accepted");
        let noticed = changes.has_changed().unwrap();
        assert_eq!(fleet.has_changed().unwrap(), noticed);
        assert_eq!(versions.has_changed().unwrap(), noticed);
        assert_eq!(version, *versions.borrow());
        assert_eq!(version, previous_version + u64::from(noticed));
        assert_eq!(*fleet.borrow(), previous_fleet_version + u64::from(noticed));
        assert_eq!(store.projection_revision(), changes.borrow().revision);
        assert!(store.merge_chat_patch_at_read(&captured, patch).is_none());
        noticed
    });
}

#[test]
fn provenance_revision_ignores_transcript_and_lease_but_tracks_remote_completion() {
    use gents_protocol::request_lifecycle::RequestLifecycleState;

    let mut initial = requests(&["parent", "remote-child"]);
    initial.requests[0].doc_id = Some("parent-doc".into());
    initial.requests[1].caused_by_parent_request_doc_id = Some("parent-doc".into());
    initial.requests[1].lifecycle_state = Some(RequestLifecycleState::Processing);
    let (_stores, store) = node_store(initial);
    let original = store.projection_revision();
    for _ in 0..50 {
        store.invalidate_projection(false);
    }
    assert_eq!(
        store.projection_revision().provenance_version,
        original.provenance_version
    );
    assert_eq!(
        store.projection_revision().store_version,
        original.store_version + 50
    );

    let mut renewed = store.snapshot().as_ref().clone();
    renewed.requests[1].execution_lease_expires_at = Some("later".into());
    store.merge_chat_patch(renewed);
    assert_eq!(
        store.projection_revision().provenance_version,
        original.provenance_version
    );

    let mut completed = store.snapshot().as_ref().clone();
    completed.requests[1].lifecycle_state = Some(RequestLifecycleState::Completed);
    store.merge_chat_patch(completed);
    assert_eq!(
        store.projection_revision().provenance_version,
        original.provenance_version + 1
    );
    let settled = store.projection_revision();
    store.merge_chat_patch(store.snapshot().as_ref().clone());
    assert_eq!(
        store.projection_revision().provenance_version,
        settled.provenance_version
    );
}

#[test]
fn accepted_reload_refreshes_unretained_lineage_but_rejected_reload_does_not() {
    let (_stores, store) = node_store(requests(&["parent"]));
    let captured = store.capture_read();
    store.merge_chat_patch(requests(&["parent"]));
    let current = store.projection_revision();
    assert!(!store.replace_reloaded_snapshot_at_read(&captured, requests(&["parent"])));
    assert_eq!(store.projection_revision(), current);
    let current_snapshot = store.capture_read();
    assert!(store.replace_reloaded_snapshot_at_read(&current_snapshot, requests(&["parent"])));
    assert_eq!(
        store.projection_revision().provenance_version,
        current.provenance_version + 1
    );
}

#[test]
fn data_publications_match_the_lean_model() {
    use gents_lean_vocab::families::client_data_publication_publication as publication_family;
    gents_lean_vocab::families::client_data_publication_publication::replay::<String>(|case| {
        let initial = case
            .initial_request_ids
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let publish = case
            .publish_request_ids
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let (_stores, store) = node_store(requests(&initial));
        let captured = store.capture_read();
        for action in &case.actions {
            match action.as_str() {
                "request_event" => {
                    store.observe_request_event();
                }
                "transcript_invalidation" => {
                    store.invalidate_projection(false);
                }
                "replace_requests" => {
                    store.replace_snapshot(requests(&[]));
                }
                other => panic!("unrecognized modeled publication action {other}"),
            }
        }
        publication_family::PublicationOutput {
            accepted: store
                .merge_chat_patch_at_read(&captured, requests(&publish))
                .is_some(),
        }
    });
}

#[test]
fn reload_fence_matches_the_lean_model() {
    gents_lean_vocab::families::client_data_publication_reload_accepted_since::replay(|i| {
        let (_stores, store) = node_store(requests(&["old"]));
        let read = store.capture_read();
        if i.publication {
            store.merge_chat_patch(requests(&["concurrent"]));
        }
        if i.event {
            store.observe_request_event();
        }
        store.replace_reloaded_snapshot_at_read(&read, requests(&["incoming"]))
    });
}

/// Two nodes, each in its own store. A read of node 1 publishes after the
/// modeled actions; nothing done to node 2's store moves node 1's.
#[test]
fn node_publications_match_the_lean_model() {
    use gents_lean_vocab::families::client_data_publication_node_publication as node_family;
    let did = |node: u64| format!("did:node:{node}");
    let sessions = |node: u64, title: &str| {
        ClientStore::from_rows(ClientStoreRows {
            sessions: vec![serde_json::from_value(serde_json::json!({
                "node_did": did(node),
                "session_id": format!("session-{node}"),
                "agent_did": "agent",
                "created_at": "2026-01-01T00:00:00Z",
                "title": {"text": title, "source": "user"}
            }))
            .expect("modeled session")],
            ..Default::default()
        })
    };
    gents_lean_vocab::families::client_data_publication_node_publication::replay::<String>(
        |case| {
            let stores = ObservedStores::new();
            for node in [1, 2] {
                stores.insert_for_test(&did(node), sessions(node, "initial"));
            }
            let read_store = stores.store(&did(1)).unwrap();
            let read = read_store.capture_read();
            for action in &case.actions {
                let store = stores.store(&did(action.node)).unwrap();
                match action.op.as_str() {
                    "merge" => {
                        store.merge_chat_patch(sessions(action.node, "concurrent"));
                    }
                    "request" => {
                        store.observe_request_event();
                    }
                    "transcript" => {
                        store.invalidate_projection(false);
                    }
                    other => panic!("unknown modeled publication action {other}"),
                }
            }
            let incoming = sessions(1, "incoming");
            let accepted = if case.merge {
                let read_accepted = read_store.accepts_chat_patch_read(&read, &incoming);
                let published = read_store
                    .merge_chat_patch_at_read(&read, incoming)
                    .is_some();
                assert_eq!(read_accepted, published, "{}", case.name);
                published
            } else {
                read_store.replace_reloaded_snapshot_at_read(&read, incoming)
            };
            let shown = [1, 2]
                .into_iter()
                .flat_map(|node| {
                    stores
                        .snapshot(&did(node))
                        .sessions
                        .iter()
                        .map(|row| {
                            assert_eq!(
                                row.node_did,
                                did(node),
                                "{}: node {node} shows only its own rows",
                                case.name
                            );
                            node_family::NodeRow {
                                node,
                                value: row.title.as_ref().unwrap().text.clone(),
                            }
                        })
                        .collect::<Vec<_>>()
                })
                .collect();
            node_family::NodePublicationOutput {
                accepted,
                expected: shown,
            }
        },
    );
}

#[nuclei::test]
async fn recovery_matches_the_lean_model() {
    use gents_lean_vocab::families::client_data_publication_recovery as recovery_family;
    let scope = |value: u64| format!("scope-{value}");
    let scopes = |taken: Vec<String>| -> Vec<u64> {
        taken
            .iter()
            .map(|taken| {
                taken
                    .strip_prefix("scope-")
                    .and_then(|value| value.parse().ok())
                    .expect("modeled scope")
            })
            .collect()
    };
    for case in gents_lean_vocab::families::client_data_publication_recovery::cases::<String>() {
        let name = &case.input.name;
        let stores = ObservedStores::new();
        let mut wake = stores.subscribe_resync_requests();
        let now = nuclei::time::Instant::now();
        let mut retry_not_before = None;
        let initial = recovery_family::Recovery {
            pending_scopes: scopes(stores.take_resync_requests()),
            generation: *wake.borrow(),
            retry_scheduled: !super::super::resync_retry_ready(retry_not_before, now),
        };
        let mut in_flight = Vec::new();
        let mut observed_generation = 0;
        let mut batch_taken = false;
        for action in &case.input.actions {
            match (action.op.as_str(), action.scope) {
                ("request_scope", Some(requested)) if batch_taken => {
                    stores.ensure(&scope(requested)).request_resync();
                    assert!(wake.has_changed().expect("watch remains open"));
                    observed_generation = *wake.borrow_and_update();
                }
                ("request_scope", Some(requested)) => {
                    stores.ensure(&scope(requested)).request_resync();
                }
                ("take_batch", _) => {
                    wake.changed().await.expect("initial batch notification");
                    in_flight = stores.take_resync_requests();
                    observed_generation = *wake.borrow_and_update();
                    batch_taken = true;
                }
                ("fail_batch", _) => {
                    for failed in &action.scopes {
                        let failed = scope(*failed);
                        assert!(
                            in_flight.contains(&failed),
                            "failed scope was not in flight"
                        );
                        stores.ensure(&failed).enqueue_resync_request();
                    }
                    assert!(!wake.has_changed().expect("watch remains open"));
                    assert_eq!(*wake.borrow(), observed_generation);
                    retry_not_before = Some(now + std::time::Duration::from_millis(1));
                }
                ("retry_timer", _) => {
                    retry_not_before = None;
                }
                other => panic!("unrecognized modeled recovery action {other:?} in {name}"),
            }
        }
        if let Some(deadline) = retry_not_before {
            assert!(super::super::resync_retry_ready(Some(deadline), deadline));
        }
        let retry_scheduled = !super::super::resync_retry_ready(retry_not_before, now);
        let generation = *wake.borrow();
        case.check(recovery_family::RecoveryOutput {
            initial,
            pending_scopes: scopes(stores.take_resync_requests()),
            generation,
            retry_scheduled,
        });
    }
}

#[test]
fn denied_resource_read_invalidates_stale_snapshot_and_allows_fresh_visible_rows() {
    let (stores, store) = node_store(requests(&["before"]));
    let read = store.capture_read();
    stores.observe_runtime_connection(NODE, RuntimeConnectionEvent::SnapshotSucceeded);
    store.clear_after_refused_read();
    assert_eq!(
        stores.runtime_connection(NODE),
        Some(RuntimeConnectionStatus::Connected)
    );
    assert!(store.snapshot().requests.is_empty());
    assert!(!store.replace_reloaded_snapshot_at_read(&read, requests(&["stale"])));
    assert!(store.snapshot().requests.is_empty());
    assert_eq!(stores.take_resync_requests(), vec![NODE.to_owned()]);
    let fresh = store.capture_read();
    assert!(store.replace_reloaded_snapshot_at_read(&fresh, requests(&["unrelated-visible"])));
    assert_eq!(store.snapshot().requests[0].request_id, "unrelated-visible");
    assert_eq!(
        stores.runtime_connection(NODE),
        Some(RuntimeConnectionStatus::Connected)
    );
}

/// A patch of session scope 1 (or of scopes 1 and 3, or with a request naming
/// no scope) is read, the modeled steps happen through the store's own entry
/// points, and it publishes through the fence.
#[test]
fn patch_fence_matches_the_lean_model() {
    use crate::client_projection::query::{CollectionRoot, PartialRead};
    use gents_lean_vocab::families::client_data_publication_patch_fence as fence_family;
    use gents_protocol::session::SessionScope;

    let session = |scope: u64| format!("session-{scope}");
    let patch = |scopes: Option<&[u64]>| {
        ClientStore::from_rows(ClientStoreRows {
            requests: match scopes {
                Some(scopes) => scopes
                    .iter()
                    .map(|scope| AgentRequestRow {
                        request_id: format!("request-{scope}"),
                        node_did: Some(NODE.into()),
                        session_id: Some(session(*scope)),
                        purpose: Some(gents_protocol::request_admission::RequestPurpose::Normal),
                        ..Default::default()
                    })
                    .collect(),
                None => vec![AgentRequestRow {
                    request_id: "unscoped".into(),
                    node_did: Some(NODE.into()),
                    purpose: Some(gents_protocol::request_admission::RequestPurpose::Normal),
                    ..Default::default()
                }],
            },
            ..Default::default()
        })
    };
    let scopes = |named: &[u64]| {
        named
            .iter()
            .map(|scope| SessionScope {
                node_did: NODE.into(),
                session_id: session(*scope),
                requester_did: None,
            })
            .collect::<BTreeSet<_>>()
    };
    gents_lean_vocab::families::client_data_publication_patch_fence::replay::<String>(|case| {
        let (_stores, store) = node_store(ClientStore::default());
        let captured = store.capture_read();
        for step in &case.steps {
            let reload = |read: PartialRead| {
                assert_eq!(
                    store.publish_partial_at_read(
                        &store.capture_read(),
                        read,
                        ClientStore::default()
                    ),
                    PartialPublication::Published,
                    "{}",
                    case.name
                );
            };
            let roots = |root| PartialRead {
                roots: BTreeSet::from([root]),
                ..Default::default()
            };
            match step.step.as_str() {
                "scope_event" => {
                    let named: Vec<_> = step.named.iter().map(|scope| session(*scope)).collect();
                    store.observe_scope_event(&named);
                }
                "unscoped_event" => {
                    store.observe_request_event();
                }
                "collection_event" => {
                    store.observe_collection_event(CollectionRoot::Skills);
                }
                "carried_collection_event" => {
                    store.observe_collection_event(CollectionRoot::Goals);
                }
                "provenance_event" => {
                    store.invalidate_projection(true);
                }
                "node_reload" => {
                    store.replace_snapshot(ClientStore::default());
                }
                "scope_reload" => reload(PartialRead {
                    scopes: scopes(&step.named),
                    ..Default::default()
                }),
                "collection_reload" => reload(roots(CollectionRoot::Skills)),
                "carried_collection_reload" => reload(roots(CollectionRoot::Goals)),
                "patch" => {
                    store.merge_chat_patch(patch(Some(&step.named)));
                }
                "unscoped_patch" => {
                    store.merge_chat_patch(patch(None));
                }
                other => panic!("unrecognized modeled patch step {other}"),
            }
        }
        let incoming = patch(case.carried.as_deref());
        let accepted = store.accepts_chat_patch_read(&captured, &incoming);
        assert_eq!(
            store
                .merge_chat_patch_at_read(&captured, incoming)
                .is_some(),
            accepted,
            "{}",
            case.name
        );
        fence_family::PatchFenceOutput { accepted }
    });
}

#[test]
fn goal_single_doc_patch_uses_named_reach_and_preserves_other_sessions_chat_patch() {
    use crate::client_projection::observe::{delivery, ObserverMetrics};
    use crate::client_projection::query::PartialRead;
    use gents_protocol::row::GoalRow;

    let goal = |id: &str, session: &str, objective: &str| -> GoalRow {
        serde_json::from_value(serde_json::json!({
            "goal_id": id,
            "session_id": session,
            "node_did": NODE,
            "objective": objective,
            "status": "active",
            "created_at": "2026-11-28T00:00:00Z",
        }))
        .unwrap()
    };
    let initial = ClientStore::from_rows(ClientStoreRows {
        goals: vec![
            goal("g-1", "session-1", "first"),
            goal("g-2", "session-2", "second"),
        ],
        ..Default::default()
    });
    let (stores, store) = node_store(initial);
    let metrics = ObserverMetrics::default();
    let captured_session_2 = store.capture_read();
    let captured_session_1 = store.capture_read();

    delivery::deliver(
        &store,
        &metrics,
        gents_protocol::schemas::GOAL_NAME,
        &serde_json::json!({
            "data": {
                "Goal": [{
                    "_docID": "goal-doc-1",
                    "_deleted": false,
                    "session_id": "session-1"
                }]
            }
        }),
    )
    .unwrap();
    let queued = stores.take_partial_requests();
    let expected_read = PartialRead {
        goal_docs: BTreeMap::from([("goal-doc-1".to_owned(), "session-1".to_owned())]),
        ..Default::default()
    };
    assert_eq!(queued.get(NODE), Some(&expected_read));

    let incoming = ClientStore::from_rows(ClientStoreRows {
        goals: vec![goal("g-1", "session-1", "updated-first")],
        ..Default::default()
    });
    assert_eq!(
        store.publish_partial_at_read(&store.capture_read(), expected_read, incoming),
        PartialPublication::Published
    );

    let chat_session_2 = ClientStore::from_rows(ClientStoreRows {
        requests: vec![AgentRequestRow {
            request_id: "req-2".into(),
            node_did: Some(NODE.into()),
            session_id: Some("session-2".into()),
            purpose: Some(gents_protocol::request_admission::RequestPurpose::Normal),
            ..Default::default()
        }],
        ..Default::default()
    });
    let chat_session_1 = ClientStore::from_rows(ClientStoreRows {
        requests: vec![AgentRequestRow {
            request_id: "req-1".into(),
            node_did: Some(NODE.into()),
            session_id: Some("session-1".into()),
            purpose: Some(gents_protocol::request_admission::RequestPurpose::Normal),
            ..Default::default()
        }],
        ..Default::default()
    });
    assert!(
        store.accepts_chat_patch_read(&captured_session_2, &chat_session_2),
        "single-doc Goal patch on session-1 must not reject concurrent chat patch on session-2"
    );
    assert!(
        !store.accepts_chat_patch_read(&captured_session_1, &chat_session_1),
        "single-doc Goal patch on session-1 must fence session-1"
    );
    let snap = store.snapshot();
    assert_eq!(snap.goals.len(), 2);
    assert_eq!(
        snap.goals
            .iter()
            .find(|g| g.session_id == "session-1")
            .unwrap()
            .objective
            .as_deref(),
        Some("updated-first")
    );
    assert_eq!(
        snap.goals
            .iter()
            .find(|g| g.session_id == "session-2")
            .unwrap()
            .objective
            .as_deref(),
        Some("second")
    );

    let captured_session_2_after = store.capture_read();
    delivery::deliver(
        &store,
        &metrics,
        gents_protocol::schemas::GOAL_NAME,
        &serde_json::json!({
            "data": {
                "Goal": [{
                    "_docID": "goal-doc-1",
                    "_deleted": true,
                    "session_id": "session-1"
                }]
            }
        }),
    )
    .unwrap();
    let delete_queued = stores.take_partial_requests();
    let expected_delete = PartialRead {
        goal_sessions: BTreeSet::from(["session-1".to_owned()]),
        ..Default::default()
    };
    assert_eq!(delete_queued.get(NODE), Some(&expected_delete));
    assert_eq!(
        store.publish_partial_at_read(
            &store.capture_read(),
            expected_delete,
            ClientStore::default()
        ),
        PartialPublication::Published
    );
    assert!(
        store.accepts_chat_patch_read(&captured_session_2_after, &chat_session_2),
        "scoped Goal deletion on session-1 must not reject session-2"
    );
    assert_eq!(store.snapshot().goals.len(), 1);
    assert_eq!(store.snapshot().goals[0].session_id, "session-2");
}

#[test]
fn full_reload_and_refusal_publish_rows_metrics_and_status_in_one_notice() {
    let (stores, store) = node_store(ClientStore::default());
    stores.observe_runtime_connection(NODE, RuntimeConnectionEvent::SourceStarted);
    let metrics = ObserverMetrics::default();

    let stale = store.capture_read();
    let _ = store.replace_snapshot(requests(&["newer"]));
    let before_superseded = stores.version();
    assert!(!stores.replace_reloaded_snapshot_with_connection(
        &store,
        &stale,
        requests(&["stale"]),
        RuntimeConnectionEvent::SnapshotSucceeded,
        || {
            metrics.scope_reloads.fetch_add(1, Ordering::Release);
        },
    ));
    assert_eq!(stores.version(), before_superseded);
    assert_eq!(
        stores.runtime_connection(NODE),
        Some(RuntimeConnectionStatus::Connecting)
    );
    assert_eq!(metrics.snapshot().scope_reloads, 0);

    let captured = store.capture_read();
    let before_publish = stores.version();
    assert!(stores.replace_reloaded_snapshot_with_connection(
        &store,
        &captured,
        requests(&["fresh"]),
        RuntimeConnectionEvent::SnapshotSucceeded,
        || {
            metrics.scope_reloads.fetch_add(1, Ordering::Release);
        },
    ));
    assert_eq!(stores.version(), before_publish + 1);
    assert_eq!(store.snapshot().requests.len(), 1);
    assert_eq!(store.snapshot().requests[0].request_id, "fresh");
    assert_eq!(
        stores.runtime_connection(NODE),
        Some(RuntimeConnectionStatus::Connected)
    );
    assert_eq!(metrics.snapshot().scope_reloads, 1);

    let before_refuse = stores.version();
    stores.clear_node_with_connection(NODE, RuntimeConnectionEvent::Refused);
    assert_eq!(stores.version(), before_refuse + 1);
    assert!(store.snapshot().requests.is_empty());
    assert_eq!(
        stores.runtime_connection(NODE),
        Some(RuntimeConnectionStatus::Refused)
    );
}

#[test]
fn concurrent_readers_never_observe_torn_settlement_state() {
    use std::sync::Barrier;

    for _ in 0..200 {
        let (stores, store) = node_store(ClientStore::default());
        stores.observe_runtime_connection(NODE, RuntimeConnectionEvent::SourceStarted);
        let metrics = Arc::new(ObserverMetrics::default());
        let captured = store.capture_read();
        let publish_start = Arc::new(Barrier::new(4));
        let refuse_start = Arc::new(Barrier::new(4));

        std::thread::scope(|scope| {
            let s1 = Arc::clone(&stores);
            let st1 = Arc::clone(&store);
            let m1 = Arc::clone(&metrics);
            let p1 = Arc::clone(&publish_start);
            let r1 = Arc::clone(&refuse_start);
            scope.spawn(move || {
                p1.wait();
                while st1.snapshot().requests.is_empty() {
                    std::hint::spin_loop();
                }
                assert_eq!(
                    s1.runtime_connection(NODE),
                    Some(RuntimeConnectionStatus::Connected)
                );
                assert_eq!(m1.snapshot().scope_reloads, 1);
                r1.wait();
                while !st1.snapshot().requests.is_empty() {
                    std::hint::spin_loop();
                }
                assert_eq!(
                    s1.runtime_connection(NODE),
                    Some(RuntimeConnectionStatus::Refused)
                );
            });

            let s2 = Arc::clone(&stores);
            let st2 = Arc::clone(&store);
            let m2 = Arc::clone(&metrics);
            let p2 = Arc::clone(&publish_start);
            let r2 = Arc::clone(&refuse_start);
            scope.spawn(move || {
                p2.wait();
                while s2.runtime_connection(NODE) != Some(RuntimeConnectionStatus::Connected) {
                    std::hint::spin_loop();
                }
                assert_eq!(st2.snapshot().requests.len(), 1);
                assert_eq!(m2.snapshot().scope_reloads, 1);
                r2.wait();
                while s2.runtime_connection(NODE) != Some(RuntimeConnectionStatus::Refused) {
                    std::hint::spin_loop();
                }
                assert!(st2.snapshot().requests.is_empty());
            });

            let s3 = Arc::clone(&stores);
            let st3 = Arc::clone(&store);
            let m3 = Arc::clone(&metrics);
            let p3 = Arc::clone(&publish_start);
            let r3 = Arc::clone(&refuse_start);
            scope.spawn(move || {
                p3.wait();
                while m3.snapshot().scope_reloads < 1 {
                    std::hint::spin_loop();
                }
                assert_eq!(st3.snapshot().requests.len(), 1);
                assert_eq!(
                    s3.runtime_connection(NODE),
                    Some(RuntimeConnectionStatus::Connected)
                );
                r3.wait();
            });

            publish_start.wait();
            assert!(stores.replace_reloaded_snapshot_with_connection(
                &store,
                &captured,
                requests(&["fresh"]),
                RuntimeConnectionEvent::SnapshotSucceeded,
                || {
                    metrics.scope_reloads.fetch_add(1, Ordering::Release);
                },
            ));
            refuse_start.wait();
            stores.clear_node_with_connection(NODE, RuntimeConnectionEvent::Refused);
        });
    }
}
