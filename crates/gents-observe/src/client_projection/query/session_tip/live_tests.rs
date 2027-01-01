use super::*;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_store::config_client::ConfigAccess;

#[nuclei::test]
async fn live_read_observes_exact_request_lifecycle_and_every_crdt_record_without_history() {
    let node = std::sync::Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .unwrap(),
    );
    gents_store::schema::ensure_runtime_schemas(&node)
        .await
        .unwrap();
    ConfigAccess::write_local(&node, "test.live_request", &gents_store::test_support::filed_rows(&node, r#"mutation {
        create_AgentRequest(input: {request_id:"logical", purpose:"normal", node_did:"agent",
            requester_did:"reader", session_id:"session", lifecycle_state:"processing",
            execution_generation:"generation"}) { _docID }
        create_AgentOutputSegment(input: {node_did:"agent", session_id:"session",
            request_doc_id:"historic", source:{kind:"invalid"}, payload:"must not be decoded"}) { _docID }
    }"#).await).await.unwrap();
    let request = fixture_view_access(&node)
        .read_view(
            &RequestRows::new(Scope::Node("agent".into())).request_ids(vec!["logical".into()]),
        )
        .await
        .unwrap()
        .remove(0);
    let doc = escape_graphql_string(request.doc_id.as_deref().unwrap());
    let source = r#"{kind:"provider_turn", scope:"inference.0", turn_index:0, attempt:0}"#;
    let writer = r#"{kind:"request_execution", execution_generation:"generation"}"#;
    for (ordinal, text, requester) in [
        (2, "later", "reader"),
        (0, "first", "reader"),
        (0, "twin", "reader"),
        (1, "foreign", "other"),
    ] {
        let bytes = text.len();
        let text = escape_graphql_string(text);
        let requester = escape_graphql_string(requester);
        ConfigAccess::write_local(&node, "test.live_segment", &gents_store::test_support::filed_rows(&node, &format!(r#"mutation {{
            create_AgentOutputSegment(input: {{node_did:"agent", requester_did:"{requester}",
                session_id:"session", request_doc_id:"{doc}", source:{source}, source_key:"provider_turn:inference.0:0:0", writer:{writer},
                ordinal:{ordinal}, runs:[{{stream:0, bytes:{bytes}, declaration:{{block_index:0, part_index:0,
                    payload:{{kind:"text"}}}}}}], payload:"{text}", created_at:"2026-10-07T12:00:00Z"}}) {{ _docID }}
        }}"#)).await).await.unwrap();
    }
    ConfigAccess::write_local(
        &node,
        "test.live_close",
        &gents_store::test_support::filed_rows(
            &node,
            &format!(
                r#"mutation {{
        create_AgentOutputSegment(input: {{node_did:"agent", requester_did:"reader",
            session_id:"session", request_doc_id:"{doc}", source:{source}, source_key:"provider_turn:inference.0:0:0", writer:{writer},
            ordinal:null, runs:null, payload:"", close:{{kind:"retracted"}},
            created_at:"2026-10-07T12:00:01Z"}}) {{ _docID }}
    }}"#
            ),
        )
        .await,
    )
    .await
    .unwrap();
    const INERT_ROWS: usize = MAX_TIP_REQUEST_ROWS + 1;
    for start in (0..INERT_ROWS).step_by(32) {
        let batch = (start..(start + 32).min(INERT_ROWS)).map(|i| {
            let key = escape_graphql_string(&format!("tool-{i}"));
            format!(r#"s{i}: create_AgentOutputSegment(input: {{node_did:"agent", requester_did:"reader",
                session_id:"session", request_doc_id:"{doc}", source:{{kind:"tool_call", tool_call_doc_id:"{key}"}}, source_key:"tool_call:{key}",
                writer:{{kind:"tool_execution", tool_call_doc_id:"{key}"}}, ordinal:0,
                runs:[{{stream:0, bytes:5, declaration:{{block_index:0, part_index:0, payload:{{kind:"tool_output"}}}}}}],
                payload:"inert", created_at:"2026-10-07T12:00:01Z"}}) {{ _docID }}"#)
        }).collect::<Vec<_>>().join("\n");
        ConfigAccess::write_local(
            &node,
            "test.request_cardinality",
            &gents_store::test_support::filed_rows(&node, &format!("mutation {{ {batch} }}")).await,
        )
        .await
        .unwrap();
    }
    let history = (0..32).map(|i| {
        let history_id = escape_graphql_string(&format!("history-{i}"));
        format!(r#"h{i}: create_AgentOutputSegment(input: {{
            node_did:"agent", requester_did:"reader", session_id:"session", request_doc_id:"{history_id}",
            source:{{kind:"invalid"}}, payload:"unrelated history"}}) {{ _docID }}
            m{i}: create_AgentMessage(input: {{message_key:"{history_id}",
                node_did:"agent", requester_did:"reader", session_id:"session", request_doc_id:"{history_id}",
                publication:{{kind:"invalid"}}, blocks:"must not be decoded"}}) {{ _docID }}
            r{i}: create_AgentRequest(input: {{request_id:"{history_id}", purpose:"normal",
                node_did:"agent", requester_did:"reader", session_id:"session", lifecycle_state:"completed"}}) {{ _docID }}"#)
    }).collect::<Vec<_>>().join("\n");
    ConfigAccess::write_local(
        &node,
        "test.live_history",
        &gents_store::test_support::filed_rows(&node, &format!("mutation {{ {history} }}")).await,
    )
    .await
    .unwrap();
    let tip = load_session_tip_store_on(&fixture_view_access(&node), &request)
        .await
        .expect("tool history cannot exhaust the live output budget on a full refresh");
    assert_eq!(tip.output_segments.len(), 4);
    let large_payload = escape_graphql_string(&"inert payload ".repeat(16_384));
    for (inert_source, inert_key) in [
        (
            r#"{kind:"tool_call", tool_call_doc_id:"tool"}"#,
            "tool_call:tool",
        ),
        (r#"{kind:"authored", key:"prompt"}"#, "authored:prompt"),
        (
            r#"{kind:"provider_turn", scope:"compaction.0", turn_index:0, attempt:0}"#,
            "provider_turn:compaction.0:0:0",
        ),
    ] {
        ConfigAccess::write_local(
            &node,
            "test.inert_payload",
            &gents_store::test_support::filed_rows(
                &node,
                &format!(
                    r#"mutation {{
            create_AgentOutputSegment(input: {{node_did:"agent", requester_did:"reader",
                session_id:"session", request_doc_id:"{doc}", source:{inert_source}, source_key:"{inert_key}",
                payload:"{large_payload}"}}) {{ _docID }}
        }}"#
                ),
            )
            .await,
        )
        .await
        .unwrap();
    }
    let mut oversized = read_tip(&fixture_view_access(&node), &request, true)
        .await
        .unwrap();
    assert_eq!(oversized.segments.len(), 4);
    assert!(
        serde_json::to_vec(&oversized.segments).unwrap().len() < 8192,
        "inert payloads must not cross the query boundary"
    );
    let served = |mut row: serde_json::Value| {
        row["filed_under"] = serde_json::json!({"node_did": "agent", "session_id": "session"});
        row
    };
    let request_rows = oversized
        .requests
        .iter()
        .map(|row| {
            let mut value = serde_json::to_value(row).unwrap();
            value["_docID"] = serde_json::to_value(&row.doc_id).unwrap();
            served(value)
        })
        .collect::<Vec<_>>();
    let segment_rows = oversized
        .segments
        .iter()
        .map(|row| served(serde_json::to_value(row).unwrap()))
        .collect::<Vec<_>>();
    assert!(oversized.messages.is_empty());
    let response_body =
        serde_json::json!({"data": {"view_0":request_rows,"view_1":[],"view_2":segment_rows}});
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hits_handler = hits.clone();
    let (addr, _server) = gents_store::test_support::spawn_test_router(axum::Router::new().route(
        "/api/v0/graphql",
        axum::routing::post(move || {
            hits_handler.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let body = response_body.clone();
            async move { axum::Json(body) }
        }),
    ))
    .await;
    let remote = ConfigAccess::Graphql(
        gents_store::config_client::GraphqlEndpoint::with_authenticated_delegation(
            format!("http://{addr}/api/v0/graphql"),
            "Bearer fixture",
            node.node_identity_did().unwrap().parse().unwrap(),
        )
        .unwrap(),
    );
    assert_eq!(
        load_session_live_store_on(&remote, &request)
            .await
            .unwrap()
            .output_segments
            .len(),
        4
    );
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    let record = oversized.segments[0].clone();
    oversized.segments = vec![record; MAX_TIP_REQUEST_ROWS + 1];
    assert!(live_store(oversized, &request)
        .unwrap_err()
        .to_string()
        .contains("bounded session-tip"));
    let access = fixture_view_access(&node);
    let start = std::time::Instant::now();
    let live = load_session_live_store_on(&access, &request).await.unwrap();
    tracing::info!(
        elapsed_ms = start.elapsed().as_secs_f64() * 1000.0,
        segments = live.output_segments.len(),
        "bounded live query regression"
    );
    assert_eq!(live.requests.len(), 1);
    assert_eq!(live.output_segments.len(), 4);
    let ids = |store: &ClientStore| {
        store
            .output_segments
            .iter()
            .map(|row| row.doc_id.clone())
            .collect::<std::collections::BTreeSet<_>>()
    };
    assert_eq!(ids(&tip), ids(&live));
    assert_eq!(
        live.output_segments
            .iter()
            .filter(|s| s.segment.ordinal == Some(0))
            .count(),
        2
    );
    assert_eq!(
        live.output_segments
            .iter()
            .filter(|s| s.segment.ordinal.is_none())
            .count(),
        1
    );
    let local = load_session_live_store_on(&fixture_view_access(&node), &request)
        .await
        .unwrap();
    assert_eq!(local.output_segments.len(), live.output_segments.len());
    ConfigAccess::write_local(&node, "test.live_terminal", &format!(r#"mutation {{
        update_AgentRequest(filter: {{_docID: {{_eq:"{doc}"}}}}, input: {{lifecycle_state:"completed"}}) {{ _docID }}
    }}"#)).await.unwrap();
    let completed = load_session_live_store_on(&fixture_view_access(&node), &request)
        .await
        .unwrap();
    assert_eq!(
        completed.requests[0].lifecycle_state,
        Some(RequestLifecycleState::Completed)
    );
    let wrong_scope = AgentRequestRow {
        requester_did: Some("other".into()),
        ..request.clone()
    };
    assert!(
        load_session_live_store_on(&fixture_view_access(&node), &wrong_scope)
            .await
            .unwrap()
            .requests
            .is_empty()
    );
    ConfigAccess::write_local(
        &node,
        "test.live_remove",
        &format!(
            r#"mutation {{
        delete_AgentRequest(filter: {{_docID: {{_eq:"{doc}"}}}}) {{ _docID }}
    }}"#
        ),
    )
    .await
    .unwrap();
    assert!(
        load_session_live_store_on(&fixture_view_access(&node), &request)
            .await
            .unwrap()
            .requests
            .is_empty()
    );
}

#[nuclei::test]
async fn session_live_text_reads_the_running_turn_and_ends_with_its_lifecycle() {
    use gents_protocol::output::rows::OutputSegmentRow;
    use gents_protocol::output::{
        OutputSegment, OutputSource, OutputWriter, SegmentRun, StreamDeclaration, StreamPayload,
    };
    use gents_protocol::rendered_request::{CaptureScope, CaptureScopeKind};

    let request = AgentRequestRow {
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
    };
    let session: gents_protocol::session::AgentSession =
        serde_json::from_value(serde_json::json!({
            "session_id": "session", "node_did": "node", "agent_did": "agent",
            "created_at": "2026-10-07T12:00:00Z",
        }))
        .unwrap();
    let observed = ClientStore::from_rows(ClientStoreRows {
        requests: vec![request.clone()],
        sessions: vec![session],
        ..Default::default()
    });
    let segment = OutputSegmentRow {
        doc_id: "segment-0".into(),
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
            ordinal: Some(0),
            runs: vec![SegmentRun {
                stream: 0,
                bytes: 5,
                declaration: Some(StreamDeclaration {
                    block_index: 0,
                    part_index: 0,
                    payload: StreamPayload::Text,
                }),
            }],
            stream_bytes_after: None,
            payload: "hello".into(),
            close: None,
            created_at: "2026-10-07T12:00:00Z".into(),
        },
    };
    let mut segment_json = serde_json::to_value(&segment.segment).unwrap();
    segment_json["_docID"] = serde_json::json!(segment.doc_id);
    let mut body = serde_json::json!({"data": {
        "view_0": [request],
        "view_1": [],
        "view_2": [segment_json],
    }});
    body["data"]["view_0"][0]["_docID"] = serde_json::json!("physical");
    for view in ["view_0", "view_2"] {
        body["data"][view][0]["filed_under"] =
            serde_json::json!({"node_did": "node", "session_id": "session"});
    }
    let current_body = std::sync::Arc::new(std::sync::Mutex::new(body.clone()));
    let body_handler = current_body.clone();
    let (addr, _server) = gents_store::test_support::spawn_test_router(axum::Router::new().route(
        "/api/v0/graphql",
        axum::routing::post(move || {
            let body = body_handler.lock().unwrap().clone();
            async move { axum::Json(body) }
        }),
    ))
    .await;
    let reader = nuclei::task::spawn_blocking(|| {
        gents_store::test_support::test_identity("live-text-view-reader")
    })
    .await;
    let access = ConfigAccess::Graphql(
        gents_store::config_client::GraphqlEndpoint::as_principal(
            format!("http://{addr}/api/v0/graphql"),
            gents_store::identity::NodeIdentity::did(&reader),
        )
        .with_client_signing_capability(
            gents_store::identity::NodeIdentity::client_signing_capability(&reader).unwrap(),
        )
        .unwrap(),
    );
    let live = load_session_live_text_on(&access, &observed, "session", "node")
        .await
        .unwrap()
        .expect("running turn has live text");
    assert_eq!(live.content, "hello");
    assert!(live.reasoning.is_empty());
    body["data"]["view_0"][0]["lifecycle_state"] = serde_json::json!("completed");
    *current_body.lock().unwrap() = body;
    assert!(
        load_session_live_text_on(&access, &observed, "session", "node")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        load_session_live_text_on(&access, &observed, "session", "other")
            .await
            .unwrap()
            .is_none()
    );
}
