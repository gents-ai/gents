use super::*;
use gents_observe::client_projection::observe::StoreProjectionRevision;
use gents_observe::client_projection::store::ClientStoreRows;
use gents_protocol::output::rows::OutputSegmentRow;
use gents_protocol::output::{
    OutputSegment, OutputSource, OutputWriter, SegmentRun, StreamDeclaration, StreamPayload,
};
use gents_protocol::rendered_request::{CaptureScope, CaptureScopeKind};
use std::sync::Arc;

fn rows() -> ClientStoreRows {
    ClientStoreRows {
        requests: vec![AgentRequestRow {
            purpose: Some(gents_protocol::request_admission::RequestPurpose::Normal),
            doc_id: Some("physical".into()),
            request_id: "logical".into(),
            session_id: Some("session".into()),
            node_did: Some("node".into()),
            lifecycle_state: Some(RequestLifecycleState::Processing),
            execution_generation: Some("generation".into()),
            execution_lease_secs: Some(300),
            execution_lease_expires_at: Some("2026-10-07T12:05:00Z".into()),
            ..Default::default()
        }],
        output_segments: vec![segment(0, "hello")],
        ..Default::default()
    }
}

fn segment(ordinal: u32, text: &str) -> OutputSegmentRow {
    OutputSegmentRow {
        doc_id: format!("segment-{ordinal}"),
        segment: OutputSegment {
            node_did: "node".into(),
            requester_did: None,
            session_id: "session".into(),
            request_doc_id: "physical".into(),
            source: OutputSource::ProviderTurn {
                scope: CaptureScope {
                    kind: CaptureScopeKind::Inference,
                    seq: 0,
                },
                turn_index: 0,
                attempt: 0,
            },
            writer: OutputWriter::RequestExecution {
                execution_generation: "generation".into(),
            },
            ordinal: Some(ordinal),
            runs: vec![SegmentRun {
                stream: 0,
                bytes: text.len() as u32,
                declaration: (ordinal == 0).then_some(StreamDeclaration {
                    block_index: 0,
                    part_index: 0,
                    payload: StreamPayload::Text,
                }),
            }],
            stream_bytes_after: None,
            payload: text.into(),
            close: None,
            created_at: "2026-10-07T12:00:00Z".into(),
        },
    }
}

fn cursor(store: &ClientStore) -> String {
    canonical_live_text(store, store, "session", Some("node"), "logical")
        .unwrap()
        .cursor
}

fn delta(store: &ClientStore, cursor: &str) -> SessionLiveDeltaView {
    build_session_live_delta_from_store(
        LiveDeltaStores {
            request: store,
            store,
            revision: StoreProjectionRevision {
                store_version: 900,
                provenance_version: 1,
                request_event_version: 1,
            },
        },
        "session",
        Some("node"),
        "logical",
        LiveDeltaBase {
            cursor,
            content_byte_len: 5,
            content_hash: "4f9f2cab",
            reasoning_byte_len: 0,
            reasoning_hash: "811c9dc5",
        },
    )
}

#[test]
fn generated_live_cursor_contract() {
    gents_lean_vocab::families::client_live_delta_contracts_cursor::replay(|i| {
        let base = i.base.map(|v| v.to_string());
        let current = i.current.map(|v| v.to_string());
        gents_lean_vocab::families::client_live_delta_contracts_cursor::CursorOutput {
            accepted: accepts_live_cursor(base.as_deref(), current.as_deref(), i.terminal),
        }
    });
}

/// The empty-base decision is the Lean owner `ClientLiveDelta.startsFromEmpty`:
/// a follower with no prior live text adopts the first cursor while the request
/// is live, and needs the bounded read once it is finished.
#[test]
fn generated_empty_base_contract() {
    gents_lean_vocab::families::client_live_delta_contracts_empty_base::replay(|i| {
        let current = i.current.map(|v| v.to_string());
        starts_from_empty(true, current.as_deref(), i.terminal)
    });
}

#[test]
fn observed_store_can_stay_payload_free_while_scoped_rows_produce_a_verified_suffix() {
    let mut rows = rows();
    let initial = ClientStore::from_rows(rows.clone());
    let cursor = cursor(&initial);
    let observed =
        gents_observe::client_projection::observe::ObservedStores::new().ensure("did:test:node");
    observed.replace_snapshot(initial);
    assert!(observed.snapshot().output_segments.is_empty());
    rows.output_segments.push(segment(1, " world 🌍"));
    let store = ClientStore::from_rows(rows);
    let result = delta(&store, &cursor);
    assert_eq!(result.outcome, "delta");
    assert_eq!(result.live_cursor.as_deref(), Some(cursor.as_str()));
    let patch = result.content.unwrap();
    assert_eq!(patch.mode, "append");
    assert_eq!(patch.value, " world 🌍");
    assert_eq!(patch.byte_len, "hello world 🌍".len());
    assert_eq!(patch.hash, live_text_hash("hello world 🌍"));
}

#[test]
fn a_lagging_replica_request_row_binds_the_same_cursor_as_the_full_snapshot() {
    let mut rows = rows();
    let observed = ClientStore::from_rows(rows.clone());
    rows.requests[0].execution_generation = Some("reclaimed".into());
    rows.output_segments.push(segment(1, " world"));
    let fresh = ClientStore::from_rows(rows);
    let snapshot_cursor =
        canonical_live_text(&observed, &fresh, "session", Some("node"), "logical")
            .unwrap()
            .cursor;
    let result = build_session_live_delta_from_store(
        LiveDeltaStores {
            request: &observed,
            store: &fresh,
            revision: StoreProjectionRevision {
                store_version: 900,
                provenance_version: 1,
                request_event_version: 1,
            },
        },
        "session",
        Some("node"),
        "logical",
        LiveDeltaBase {
            cursor: &snapshot_cursor,
            content_byte_len: 5,
            content_hash: "4f9f2cab",
            reasoning_byte_len: 0,
            reasoning_hash: "811c9dc5",
        },
    );
    assert_eq!(result.outcome, "delta");
    assert_eq!(
        result.live_cursor.as_deref(),
        Some(snapshot_cursor.as_str())
    );
    assert_eq!(result.content.unwrap().value, " world");
}

#[test]
fn a_new_attempt_cannot_patch_the_previous_source_even_with_identical_text() {
    let mut rows = rows();
    let old = cursor(&ClientStore::from_rows(rows.clone()));
    if let OutputSource::ProviderTurn { attempt, .. } = &mut rows.output_segments[0].segment.source
    {
        *attempt += 1;
    }
    let store = ClientStore::from_rows(rows);
    assert_ne!(cursor(&store), old);
    assert_eq!(delta(&store, &old).outcome, "snapshotRequired");
}

#[test]
fn fresh_terminal_or_missing_request_requires_a_snapshot() {
    let mut rows = rows();
    let old = cursor(&ClientStore::from_rows(rows.clone()));
    rows.requests[0].lifecycle_state = Some(RequestLifecycleState::Completed);
    assert_eq!(
        delta(&ClientStore::from_rows(rows.clone()), &old).outcome,
        "snapshotRequired"
    );
    rows.requests.clear();
    assert_eq!(
        delta(&ClientStore::from_rows(rows), &old).outcome,
        "snapshotRequired"
    );
}

#[test]
fn snapshot_and_delta_preserve_the_same_markdown_bytes() {
    let mut rows = rows();
    rows.sessions.push(gents_protocol::session::AgentSession {
        session_id: "session".into(),
        node_did: "node".into(),
        requester_did: None,
        agent_did: "default".into(),
        created_at: "2026-10-07T12:00:00Z".into(),
        closed_at: None,
        archived_at: None,
        archive_revision: 0,
        stopped_at: None,
        title: None,
        tags: Vec::new(),
        provenance: None,
        observation: None,
    });
    rows.output_segments = vec![segment(0, "  hello\r\n\r\n\r\nworld  ")];
    let store = ClientStore::from_rows(rows);
    let snapshot =
        crate::snapshot::build_session_snapshot_from_store(&store, "session", Some("logical"))
            .unwrap();
    let content = snapshot
        .timeline_items
        .iter()
        .find_map(|item| match item {
            crate::types::RenderedTimelineItem::LiveAssistant { content, .. } => content.as_deref(),
            _ => None,
        })
        .unwrap();
    assert_eq!(content, "hello\r\n\r\n\r\nworld");
    let result = build_session_live_delta_from_store(
        LiveDeltaStores {
            request: &store,
            store: &store,
            revision: StoreProjectionRevision {
                store_version: 1,
                provenance_version: 1,
                request_event_version: 1,
            },
        },
        "session",
        Some("node"),
        "logical",
        LiveDeltaBase {
            cursor: snapshot.live_cursor.as_deref().unwrap(),
            content_byte_len: content.len(),
            content_hash: &live_text_hash(content),
            reasoning_byte_len: 0,
            reasoning_hash: "811c9dc5",
        },
    );
    assert_eq!(result.outcome, "unchanged");
}

#[tokio::test]
async fn operator_delta_uses_fresh_rows_with_a_payload_free_observer_and_snapshot_cursor() {
    use gents_store::client_journal::paths::DesktopPaths;
    let home = tempfile::tempdir().unwrap();
    let core = ClientRuntime::start_with_paths_and_options(
        DesktopPaths::from_root(home.path()),
        crate::client_test_support::file_journal_options(),
    )
    .await
    .unwrap();
    let server = wiremock::MockServer::start().await;
    let node_did = core.node_identity().did().to_owned();
    let runtime_home = home.path().join("runtime");
    std::fs::create_dir_all(&runtime_home).unwrap();
    let graphql = format!("{}/api/v0/graphql", server.uri());
    std::fs::write(
        runtime_home.join("runtime.json"),
        serde_json::json!({
            "graphql": graphql, "node_name": "Live test", "node_did": node_did,
            "p2p_transport": "pinc"
        })
        .to_string(),
    )
    .unwrap();
    let runtime_key = crate::client_test_support::RuntimeKey::of_principal(core.node_identity());
    crate::client_test_support::runtime_metadata(&server, &runtime_key).await;
    core.connect_runtime(gents_protocol::runtime_connection::RuntimeConnection {
        node_did: node_did.to_string(),
        label: ("Live test").to_string(),
        graphql: graphql.to_string(),
        local_node_home: Some((runtime_home.to_str().unwrap()).to_string()),
        access_request: None,
        access_state: None,
    })
    .await
    .unwrap();
    let mut rows = rows();
    rows.requests[0].node_did = Some(node_did.clone());
    rows.requests[0].requester_did = Some(node_did.clone());
    rows.output_segments[0].segment.node_did = node_did.clone();
    rows.output_segments[0].segment.requester_did = Some(node_did.clone());
    rows.sessions.push(gents_protocol::session::AgentSession {
        session_id: "session".into(),
        node_did: node_did.clone(),
        requester_did: Some(node_did.clone()),
        agent_did: "default".into(),
        created_at: "2026-10-07T12:00:00Z".into(),
        closed_at: None,
        archived_at: None,
        archive_revision: 0,
        stopped_at: None,
        title: None,
        tags: Vec::new(),
        provenance: None,
        observation: None,
    });
    let full = ClientStore::from_rows(rows.clone());
    core.stores()
        .ensure(&node_did)
        .merge_chat_patch(full.clone());
    let observed = core.stores().snapshot(&node_did);
    assert!(observed.output_segments.is_empty());
    let cursor = canonical_live_text(&observed, &full, "session", Some(&node_did), "logical")
        .unwrap()
        .cursor;
    rows.requests[0].execution_lease_expires_at = Some("2026-10-07T12:10:00Z".into());
    let mut append = segment(1, " world");
    append.segment.node_did = node_did.clone();
    append.segment.requester_did = Some(node_did.clone());
    rows.output_segments.push(append);
    let segments: Vec<_> = rows
        .output_segments
        .iter()
        .map(|row| {
            let mut value = serde_json::to_value(&row.segment).unwrap();
            value["_docID"] = serde_json::json!(row.doc_id);
            value
        })
        .collect();
    let mut held = serde_json::json!({
        "AgentRequest": rows.requests,
        "AgentOutputSegment": segments,
    });
    held["AgentRequest"][0]["_docID"] = serde_json::json!(full.requests[0].doc_id);
    fn tip(
        held: serde_json::Value,
    ) -> impl Fn(&wiremock::Request) -> wiremock::ResponseTemplate + Send + Sync + 'static {
        move |request| {
            let body: serde_json::Value = request.body_json().unwrap();
            wiremock::ResponseTemplate::new(200).set_body_json(
                gents_store::test_support::wire_database::answer(
                    &held,
                    body["query"].as_str().unwrap_or_default(),
                ),
            )
        }
    }
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/api/v0/graphql"))
        .and(wiremock::matchers::body_string_contains(
            ": AgentOutputSegment(",
        ))
        .respond_with(tip(held.clone()))
        .expect(1)
        .mount(&server)
        .await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/inference/activity"))
        .and(wiremock::matchers::header_exists("authorization"))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "node": node_did, "session": "session", "request": "logical",
                "generation": "generation", "turn": 0, "attempt": 0,
                "sequence": 1, "activity": "retrying"
            })),
        )
        .expect(1)
        .mount(&server)
        .await;
    let result = build_session_live_delta(
        &core,
        "session",
        Some(&node_did),
        "logical",
        LiveDeltaBase {
            cursor: &cursor,
            content_byte_len: 5,
            content_hash: &live_text_hash("hello"),
            reasoning_byte_len: 0,
            reasoning_hash: &live_text_hash(""),
        },
    )
    .await
    .unwrap();
    assert_eq!(result.outcome, "delta");
    assert_eq!(result.inference_activity.as_deref(), Some("retrying"));
    assert_eq!(result.content.unwrap().value, " world");
    assert_eq!(result.live_cursor.as_deref(), Some(cursor.as_str()));
    let missing = build_session_live_delta(
        &core,
        "session",
        Some(&node_did),
        "missing",
        LiveDeltaBase {
            cursor: &cursor,
            content_byte_len: 5,
            content_hash: &live_text_hash("hello"),
            reasoning_byte_len: 0,
            reasoning_hash: &live_text_hash(""),
        },
    )
    .await
    .unwrap();
    assert_eq!(missing.outcome, "snapshotRequired");
    server.verify().await;
    server.reset().await;
    crate::client_test_support::runtime_metadata(&server, &runtime_key).await;
    for (status, expected) in [(404, None), (500, Some("unavailable"))] {
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/inference/activity"))
            .respond_with(
                wiremock::ResponseTemplate::new(status).set_body_string("private metadata"),
            )
            .expect(1)
            .mount(&server)
            .await;
        let activity = super::super::inference_activity::read_activity(
            &core,
            &full.requests[0],
            &node_did,
            "session",
            "logical",
        )
        .await
        .unwrap();
        assert_eq!(activity.as_deref(), expected);
        server.verify().await;
        server.reset().await;
        crate::client_test_support::runtime_metadata(&server, &runtime_key).await;
    }
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/inference/activity"))
        .respond_with(wiremock::ResponseTemplate::new(403).set_body_string("private metadata"))
        .expect(1)
        .mount(&server)
        .await;
    let error = super::super::inference_activity::read_activity(
        &core,
        &full.requests[0],
        &node_did,
        "session",
        "logical",
    )
    .await
    .unwrap_err();
    let denied = gents_store::client_error::BridgeError::classify_transport_error(error);
    assert_eq!(
        denied.code,
        gents_store::client_error::BridgeErrorCode::PermissionDenied
    );
    assert!(!denied.message.contains("private metadata"));
    server.verify().await;
    server.reset().await;
    crate::client_test_support::runtime_metadata(&server, &runtime_key).await;
    held["AgentRequest"][0]["lifecycle_state"] = serde_json::json!("completed");
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/api/v0/graphql"))
        .and(wiremock::matchers::body_string_contains(
            ": AgentOutputSegment(",
        ))
        .respond_with(tip(held))
        .expect(1)
        .mount(&server)
        .await;
    let terminal = build_session_live_delta(
        &core,
        "session",
        Some(&node_did),
        "logical",
        LiveDeltaBase {
            cursor: &cursor,
            content_byte_len: 5,
            content_hash: &live_text_hash("hello"),
            reasoning_byte_len: 0,
            reasoning_hash: &live_text_hash(""),
        },
    )
    .await
    .unwrap();
    assert_eq!(terminal.outcome, "snapshotRequired");
    assert!(core.stores().snapshot(&node_did).output_segments.is_empty());
    Arc::new(core).shutdown().await.unwrap();
}

/// A follower that has never read this request has no cursor, no text and no
/// request row in its own store. The first live update must reach it as a
/// delta, with the cursor it adopts, not as a snapshot or a wrong patch.
#[test]
fn an_empty_base_starts_from_the_live_text_before_the_client_knows_the_session() {
    let rows = rows();
    let live = ClientStore::from_rows(rows.clone());
    let live_cursor = cursor(&live);
    let unknown = ClientStore::default();
    let empty = LiveDeltaBase {
        cursor: "",
        content_byte_len: 0,
        content_hash: &live_text_hash(""),
        reasoning_byte_len: 0,
        reasoning_hash: &live_text_hash(""),
    };
    let result = build_session_live_delta_from_store(
        LiveDeltaStores {
            request: &unknown,
            store: &live,
            revision: StoreProjectionRevision {
                store_version: 900,
                provenance_version: 1,
                request_event_version: 1,
            },
        },
        "session",
        Some("node"),
        "logical",
        empty,
    );
    assert_eq!(result.outcome, "delta");
    assert_eq!(result.live_cursor.as_deref(), Some(live_cursor.as_str()));
    let patch = result.content.unwrap();
    // From no text, the whole live text is the patch either way.
    assert_eq!(patch.mode, "append");
    assert_eq!(patch.value, "hello");
    assert_eq!(patch.hash, live_text_hash("hello"));

    // A request with no live text yet answers unchanged, never snapshotRequired.
    let waiting = ClientStore::from_rows(ClientStoreRows {
        requests: rows.requests.clone(),
        ..Default::default()
    });
    let unchanged = build_session_live_delta_from_store(
        LiveDeltaStores {
            request: &unknown,
            store: &waiting,
            revision: StoreProjectionRevision {
                store_version: 900,
                provenance_version: 1,
                request_event_version: 1,
            },
        },
        "session",
        Some("node"),
        "logical",
        LiveDeltaBase {
            cursor: "",
            content_byte_len: 0,
            content_hash: &live_text_hash(""),
            reasoning_byte_len: 0,
            reasoning_hash: &live_text_hash(""),
        },
    );
    assert_eq!(unchanged.outcome, "unchanged");
    assert!(unchanged.live_cursor.is_none());

    // A finished request keeps the snapshot path.
    let mut completed = rows;
    completed.requests[0].lifecycle_state = Some(RequestLifecycleState::Completed);
    let finished = build_session_live_delta_from_store(
        LiveDeltaStores {
            request: &unknown,
            store: &ClientStore::from_rows(completed),
            revision: StoreProjectionRevision {
                store_version: 900,
                provenance_version: 1,
                request_event_version: 1,
            },
        },
        "session",
        Some("node"),
        "logical",
        LiveDeltaBase {
            cursor: "",
            content_byte_len: 0,
            content_hash: &live_text_hash(""),
            reasoning_byte_len: 0,
            reasoning_hash: &live_text_hash(""),
        },
    );
    assert_eq!(finished.outcome, "snapshotRequired");
}

/// A cursor that is not the live text's still requires a snapshot, even when
/// the content matches: the cursor is the continuity check.
#[test]
fn a_foreign_cursor_still_requires_a_snapshot() {
    let rows = rows();
    let store = ClientStore::from_rows(rows);
    let foreign = LiveDeltaBase {
        cursor: "some-other-cursor",
        content_byte_len: 5,
        content_hash: &live_text_hash("hello"),
        reasoning_byte_len: 0,
        reasoning_hash: &live_text_hash(""),
    };
    let result = build_session_live_delta_from_store(
        LiveDeltaStores {
            request: &store,
            store: &store,
            revision: StoreProjectionRevision {
                store_version: 900,
                provenance_version: 1,
                request_event_version: 1,
            },
        },
        "session",
        Some("node"),
        "logical",
        foreign,
    );
    assert_eq!(result.outcome, "snapshotRequired");
}

/// Profile: the first live text for a follower that does not know the session,
/// as a full session snapshot (before) versus a delta from an empty base
/// (after). Run with `--ignored --nocapture`.
#[test]
#[ignore = "profile: reports measurements rather than asserting them"]
fn first_live_text_profile() {
    let mut rows = rows();
    // A session with history, so a snapshot does real work.
    for index in 0..200 {
        rows.output_segments.push(segment(index + 1, " history"));
    }
    let store = ClientStore::from_rows(rows);
    let empty_hash = live_text_hash("");
    let empty = || LiveDeltaBase {
        cursor: "",
        content_byte_len: 0,
        content_hash: &empty_hash,
        reasoning_byte_len: 0,
        reasoning_hash: &empty_hash,
    };
    let mut snapshot = Vec::new();
    let mut delta = Vec::new();
    for _ in 0..30 {
        let started = std::time::Instant::now();
        let _ = super::super::build_session_snapshot_from_store(&store, "session", Some("logical"));
        snapshot.push(started.elapsed());
        let started = std::time::Instant::now();
        let _ = build_session_live_delta_from_store(
            LiveDeltaStores {
                request: &store,
                store: &store,
                revision: StoreProjectionRevision {
                    store_version: 900,
                    provenance_version: 1,
                    request_event_version: 1,
                },
            },
            "session",
            Some("node"),
            "logical",
            empty(),
        );
        delta.push(started.elapsed());
    }
    snapshot.sort();
    delta.sort();
    let snapshot_json =
        super::super::build_session_snapshot_from_store(&store, "session", Some("logical"))
            .unwrap();
    let snapshot_bytes = serde_json::to_vec(&snapshot_json).unwrap().len();
    let delta_json = build_session_live_delta_from_store(
        LiveDeltaStores {
            request: &store,
            store: &store,
            revision: StoreProjectionRevision {
                store_version: 900,
                provenance_version: 1,
                request_event_version: 1,
            },
        },
        "session",
        Some("node"),
        "logical",
        empty(),
    );
    let delta_bytes = serde_json::to_vec(&delta_json).unwrap().len();
    println!(
        "first_live_text snapshot p50={:?} p90={:?} delta p50={:?} p90={:?} \
         snapshot_json={snapshot_bytes}B delta_json={delta_bytes}B segments={}",
        snapshot[15],
        snapshot[27],
        delta[15],
        delta[27],
        store.output_segments.len()
    );
}
