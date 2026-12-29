use gents_loop::tool::ToolCallEnvelope;
use gents_session::test_support::{AgentHome, ClaimedRequest, Stage};
use gents_store::config_client::ConfigAccess;
use gents_store::identity::NodeIdentity as _;
use gents_tools::native::build_session_history_tool;
use gents_tools::session_index::{
    index_session, reindex_sessions, SessionIndexOptions, SessionIndexOutcome, SessionIndexTarget,
    TriggerKind,
};
use serde_json::{json, Value};

async fn session_chunks(access: &ConfigAccess, session_id: &str) -> Vec<Value> {
    let query = format!(
        r#"{{ SessionSearchChunk(filter: {{ session_id: {{ _eq: "{session_id}" }} }}, order: [{{ chunk_index: ASC }}]) {{ _docID chunk_index turn_start turn_end text parent_linked superseded_at }} }}"#
    );
    access
        .execute(&query)
        .await
        .expect("query SessionSearchChunk")
        .pointer("/data/SessionSearchChunk")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

#[nuclei::test]
async fn native_session_index_defer_flush_incremental_search_and_acp() {
    let db = AgentHome::start("native-session-index-e2e").await;
    let node_did = db.node_identity.did().to_owned();
    let agent_did = db.agent_did().to_owned();
    let user_access = db.home.user_access.clone();
    let agent_access = ConfigAccess::local_managed_agent(
        db.node.clone(),
        identity::Did::new(&agent_did).expect("valid agent did"),
        db.agent_identity.as_ref(),
    )
    .expect("managed agent access");
    let session_id = "native-indexed-session-1";

    // Drive a real native request to Executing and publish its user prompt message.
    let claimed = ClaimedRequest::client_signed(&db.home, &db.binding)
        .ids("req-native-idx-1", session_id)
        .content("Investigate why the quorum checkpoint stalled during compaction")
        .drive(Stage::Executing)
        .await;
    claimed
        .writer()
        .publish_authored_message(
            &claimed.lifecycle,
            "prompt",
            &gents_protocol::message::Message::user(
                "Investigate why the quorum checkpoint stalled during compaction",
            ),
        )
        .await
        .expect("publish turn 1 user message");

    let session_row = user_access
        .execute(&format!(
            r#"{{ AgentSession(filter: {{ session_id: {{ _eq: "{session_id}" }} }}, limit: 1) {{ _docID agent_did requester_did }} }}"#
        ))
        .await
        .expect("load AgentSession")["data"]["AgentSession"][0]
        .clone();
    let target = SessionIndexTarget {
        session_doc_id: session_row["_docID"]
            .as_str()
            .expect("session doc id")
            .to_owned(),
        session_id: session_id.to_owned(),
        agent_did: agent_did.clone(),
        requester_did: session_row["requester_did"].as_str().map(str::to_owned),
        title: Some("Quorum checkpoint investigation".to_owned()),
    };

    // While request is active with only 1 message (UnderBatch), background trigger defers.
    let deferred = index_session(&agent_access, &node_did, &target, TriggerKind::Background)
        .await
        .expect("background index check");
    assert_eq!(deferred, SessionIndexOutcome::Deferred);
    assert!(session_chunks(&user_access, session_id).await.is_empty());

    // Explicit reindex flushes immediately even while request is active.
    let summary = reindex_sessions(
        &user_access,
        &node_did,
        &SessionIndexOptions {
            session_id: Some(session_id.to_owned()),
            include_archived: false,
            include_imported: false,
            trigger: TriggerKind::ExplicitReindex,
        },
    )
    .await
    .expect("explicit reindex");
    assert!(summary.errors.is_empty(), "errors: {:?}", summary.errors);
    assert_eq!(summary.sessions_indexed, 1);
    assert_eq!(summary.chunks_written, 1);

    let first_chunks = session_chunks(&user_access, session_id).await;
    assert_eq!(first_chunks.len(), 1);
    assert_eq!(first_chunks[0]["chunk_index"], 1);
    assert_eq!(first_chunks[0]["parent_linked"], true);
    let first_turn_end = first_chunks[0]["turn_end"].as_i64().expect("turn_end");
    assert!(first_turn_end >= 1);

    // Second explicit reindex is an idempotent no-op (zero duplicate chunks).
    let noop = reindex_sessions(
        &user_access,
        &node_did,
        &SessionIndexOptions {
            session_id: Some(session_id.to_owned()),
            include_archived: false,
            include_imported: false,
            trigger: TriggerKind::ExplicitReindex,
        },
    )
    .await
    .expect("idempotent reindex");
    assert_eq!(noop.sessions_indexed, 0);
    assert_eq!(noop.sessions_skipped, 1);
    assert_eq!(noop.chunks_written, 0);

    // Publish a second canonical message in the same session, then explicitly reindex: appends chunk 2 contiguously.
    claimed
        .writer()
        .publish_authored_message(
            &claimed.lifecycle,
            "followup",
            &gents_protocol::message::Message::assistant(
                "Confirm the diskann segment barrier fix eliminated the compaction stall",
            ),
        )
        .await
        .expect("publish turn 2 assistant message");
    drop(claimed);

    let incremental = reindex_sessions(
        &user_access,
        &node_did,
        &SessionIndexOptions {
            session_id: Some(session_id.to_owned()),
            include_archived: false,
            include_imported: false,
            trigger: TriggerKind::ExplicitReindex,
        },
    )
    .await
    .expect("incremental reindex");
    assert_eq!(incremental.sessions_indexed, 1);
    assert_eq!(incremental.chunks_written, 1);

    let two_chunks = session_chunks(&user_access, session_id).await;
    assert_eq!(two_chunks.len(), 2);
    assert_eq!(two_chunks[0]["chunk_index"], 1);
    assert_eq!(two_chunks[1]["chunk_index"], 2);
    let second_turn_start = two_chunks[1]["turn_start"].as_i64().expect("turn_start");
    assert_eq!(
        second_turn_start,
        first_turn_end + 1,
        "incremental chunks must be contiguous with zero overlap"
    );

    // Hybrid sessions search finds the native session via SessionSearchChunk.
    let history_tool = build_session_history_tool(
        db.node.clone(),
        node_did.clone(),
        identity::Did::new(db.home.user.did()).expect("user did"),
    );
    let search_raw = history_tool
        .call(
            json!({
                "argv": ["search", "quorum checkpoint compaction"],
                "options": { "limit": 5 }
            })
            .to_string(),
            &ToolCallEnvelope::new(None),
        )
        .await
        .expect("sessions search succeeds");
    let search_json: Value = serde_json::from_str(&search_raw).expect("valid search json");
    let hits = search_json["hits"].as_array().expect("hits array");
    assert!(
        hits.iter()
            .any(|row| row["session_id"].as_str() == Some(session_id)),
        "expected native session in hybrid search results: {search_json}"
    );

    // ACP isolation: the node refuses an ungranted agent's read of the chunks.
    let stranger_binding = db.home.provision_agent().await;
    let stranger_access = ConfigAccess::local_as(
        db.node.clone(),
        identity::Did::new(&stranger_binding.agent_did).expect("stranger did"),
    );
    let stranger_read = stranger_access
        .execute(&format!(
            r#"{{ SessionSearchChunk(filter: {{ session_id: {{ _eq: "{session_id}" }} }}) {{ _docID }} }}"#
        ))
        .await;
    assert!(
        stranger_read
            .as_ref()
            .is_err_and(|error| error.is_permission_denied()),
        "ungranted outsider must not read native session chunks: {stranger_read:?}"
    );

    // A changed cut waits for the active request in the background, and an
    // explicit reindex replaces every chunk at once.
    gents_documents::test_support::set_test_node_field_as(
        &user_access,
        &node_did,
        "memory_chunking",
        json!({ "session_chars": 200 }),
    )
    .await;
    index_session(&agent_access, &node_did, &target, TriggerKind::Background)
        .await
        .expect("background pass over a stale active session");
    assert_eq!(
        session_chunks(&user_access, session_id).await,
        two_chunks,
        "the old cut stays searchable while the request runs"
    );
    let options = SessionIndexOptions {
        session_id: Some(session_id.to_owned()),
        ..Default::default()
    };
    let recut = reindex_sessions(&user_access, &node_did, &options)
        .await
        .expect("explicit reindex after a changed cut");
    assert!(recut.errors.is_empty(), "errors: {:?}", recut.errors);
    assert_eq!(recut.sessions_indexed, 1);
    let rows = session_chunks(&user_access, session_id).await;
    let (superseded, active): (Vec<_>, Vec<_>) = rows
        .iter()
        .partition(|row| row["superseded_at"].is_string());
    assert_eq!(superseded.len(), two_chunks.len(), "{rows:?}");
    assert_eq!(active.first().unwrap()["turn_start"], 1, "{rows:?}");
    assert_eq!(
        active.last().unwrap()["turn_end"],
        two_chunks[1]["turn_end"],
        "{rows:?}"
    );
    gents_documents::test_support::set_test_node_field_as(
        &user_access,
        &node_did,
        "memory_chunking",
        json!({ "session_chars": 400 }),
    )
    .await;
    let replaced = index_session(
        &agent_access,
        &node_did,
        &target,
        TriggerKind::ExplicitReindex,
    )
    .await
    .expect("the selected Agent can replace the User's chunks");
    assert!(matches!(replaced, SessionIndexOutcome::Indexed { .. }));
    let replaced_rows = session_chunks(&user_access, session_id).await;
    for chunk in active {
        assert!(
            replaced_rows.iter().any(|row| {
                row["_docID"] == chunk["_docID"] && row["superseded_at"].is_string()
            }),
            "{replaced_rows:?}"
        );
    }
    let again = reindex_sessions(&user_access, &node_did, &options)
        .await
        .expect("reindex of a current cut");
    assert_eq!(again.chunks_written, 0);
}
