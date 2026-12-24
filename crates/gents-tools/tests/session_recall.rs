use gents_documents::tool_limits::MemoryRecallLimits;
use gents_protocol::request_admission::{AgentRequestAdmissionRecord, RequestPurpose};
use gents_session::request::lifecycle::{
    build_signed_client_request, submit_client_request, ExecutionOrigin, RequestIdentity,
    RequestSigner, RequestSpec,
};
use gents_session::test_support::{AgentHome, ClaimedRequest, Stage};
use gents_store::config_client::ConfigAccess;
use gents_store::identity::{KeyIdentity, NodeIdentity as _};
use gents_tools::external_import::{search_session_chunks_in_txn, ChunkSearchScope};
use gents_tools::memory::StaticEmbedder;
use gents_tools::session_index::{reindex_sessions, SessionIndexOptions, TriggerKind};
use gents_tools::session_recall::{inject, RecallRequest};

const PROMPT: &str = "why did the quorum checkpoint stall";

struct Requester<'a> {
    user: &'a KeyIdentity,
    access: ConfigAccess,
}

/// Submits `content` as `requester`, publishes it to the transcript of
/// `session_id` and indexes that session as the Agent.
async fn indexed_session(
    db: &AgentHome,
    requester: &Requester<'_>,
    session_id: &str,
    content: &str,
) {
    let request_id = format!("request-{session_id}");
    let create = build_signed_client_request(
        &requester.access,
        RequestSpec::new(
            RequestPurpose::Normal,
            RequestIdentity {
                request_id: request_id.clone(),
                node_did: db.node_did().to_owned(),
                requester_did: Some(requester.user.did().to_owned()),
                agent_did: db.agent_did().to_owned(),
                session_id: session_id.to_owned(),
                content: content.to_owned(),
                execution_origin: ExecutionOrigin::Interactive,
                created_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            },
            AgentRequestAdmissionRecord::client(requester.user.did()),
        ),
        RequestSigner::Identity(requester.user),
    )
    .await
    .expect("the requester signs");
    submit_client_request(&requester.access, &create)
        .await
        .expect("the requester submits");
    let rows = db
        .agent_access
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{request_id}" }} }}) {{ _docID }} }}"#
        ))
        .await
        .expect("the Agent reads the request");
    let doc_id = rows["data"]["AgentRequest"][0]["_docID"]
        .as_str()
        .expect("the request row")
        .to_owned();
    let claimed = ClaimedRequest::existing(&db.home, &db.binding, &doc_id)
        .drive(Stage::Executing)
        .await;
    claimed
        .writer()
        .publish_authored_message(
            &claimed.lifecycle,
            "prompt",
            &gents_protocol::message::Message::user(content),
        )
        .await
        .expect("publish the message");
    let summary = reindex_sessions(
        &db.agent_access,
        db.node_did(),
        &SessionIndexOptions {
            session_id: Some(session_id.to_owned()),
            include_archived: false,
            include_imported: false,
            trigger: TriggerKind::ExplicitReindex,
        },
    )
    .await
    .expect("index the session");
    assert_eq!(summary.sessions_indexed, 1, "{summary:?}");
}

async fn recalled(
    db: &AgentHome,
    requester_did: Option<&str>,
    session_id: &str,
    limits: &MemoryRecallLimits,
) -> Option<String> {
    inject(
        &db.agent_access,
        &RecallRequest {
            node_did: db.node_did(),
            agent_did: db.agent_did(),
            requester_did,
            session_id,
        },
        PROMPT,
        limits,
    )
    .await
}

async fn session_doc(access: &ConfigAccess, session_id: &str) -> String {
    access
        .execute(&format!(
            r#"{{ AgentSession(filter: {{ session_id: {{ _eq: "{session_id}" }} }}) {{ _docID }} }}"#
        ))
        .await
        .expect("read the session")["data"]["AgentSession"][0]["_docID"]
        .as_str()
        .expect("the session row")
        .to_owned()
}

#[nuclei::test]
async fn recall_serves_each_requester_only_their_own_readable_sessions() {
    let db = AgentHome::start("session-recall-requesters").await;
    let alice = Requester {
        user: &db.home.user,
        access: db.home.user_access.clone(),
    };
    let bob_key = KeyIdentity::generate().expect("the second requester's key");
    gents_store::test_support::grant_operator_user(&db.node, db.node_identity.as_ref(), &bob_key)
        .await;
    let agent_rows = alice
        .access
        .execute(&format!(
            r#"{{ Agent(filter: {{ agent_did: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
            db.agent_did()
        ))
        .await
        .expect("read the Agent");
    alice
        .access
        .add_actor_relationship(
            "Agent",
            agent_rows["data"]["Agent"][0]["_docID"]
                .as_str()
                .expect("the Agent row"),
            "session_writer",
            &bob_key.did().parse().expect("the second requester's DID"),
        )
        .await
        .expect("let the second requester use the Agent");
    let bob = Requester {
        user: &bob_key,
        access: db.client_access(&bob_key),
    };

    indexed_session(
        &db,
        &alice,
        "alice-earlier",
        "The quorum checkpoint stalled because ALICEFINDING held the lock",
    )
    .await;
    indexed_session(
        &db,
        &bob,
        "bob-earlier",
        "The quorum checkpoint stalled because BOBFINDING filled the disk",
    )
    .await;
    indexed_session(&db, &alice, "alice-now", "quorum checkpoint ALICENOW").await;
    indexed_session(&db, &bob, "bob-now", "quorum checkpoint BOBNOW").await;

    let visible = db
        .agent_access
        .transact_readonly("test.agent_visible_chunks", |txn| {
            let node_did = db.node_did();
            Box::pin(async move {
                search_session_chunks_in_txn(
                    txn,
                    &ChunkSearchScope {
                        node_did,
                        within: None,
                    },
                    PROMPT,
                    10,
                )
                .await
            })
        })
        .await
        .expect("the Agent searches");
    let mut readable: Vec<&str> = visible
        .hits
        .iter()
        .map(|hit| hit.session_id.as_str())
        .collect();
    readable.sort_unstable();
    assert_eq!(
        readable,
        ["alice-earlier", "alice-now", "bob-earlier", "bob-now"],
        "the Agent itself may read every requester's session"
    );

    let nearest = StaticEmbedder::load()
        .await
        .expect("the embedder")
        .embed_one(PROMPT)
        .await
        .expect("embed the prompt");
    let names_bob = serde_json::json!({ "input": {
        "chunk_key": "alice-earlier:chunk", "session_id": "alice-earlier",
        "_filed_underID": session_doc(&db.agent_access, "alice-earlier").await,
        "node_did": db.node_did(), "agent_did": db.agent_did(),
        "requester_did": bob.user.did(), "chunk_index": 99, "turn_start": 0, "turn_end": 0,
        "text": format!("{PROMPT} NAMESBOB"), "content_hash": "names-bob", "embedding": nearest,
        "created_at": "2026-01-01T00:00:00Z",
    }});
    db.agent_access
        .transact_write("test.chunk_naming_another_requester", |txn| {
            let input = &names_bob;
            Box::pin(async move {
                txn.execute_client_signed_create(
                    "mutation($input: SessionSearchChunkMutationInputArg!) { create_SessionSearchChunk(input: $input) { _docID } }",
                    input,
                    gents_protocol::schemas::SESSION_SEARCH_CHUNK,
                )
                .await
            })
        })
        .await
        .expect("the Agent files the chunk");

    let limits = MemoryRecallLimits {
        inject_sessions: true,
        ..Default::default()
    };
    let for_alice = recalled(&db, Some(alice.user.did()), "alice-now", &limits)
        .await
        .expect("the first requester's session is recalled");
    assert!(for_alice.contains("ALICEFINDING"), "{for_alice}");
    assert!(for_alice.contains("alice-earlier"), "{for_alice}");
    assert!(!for_alice.contains("BOB"), "{for_alice}");
    assert!(!for_alice.contains("ALICENOW"), "{for_alice}");
    let for_bob = recalled(&db, Some(bob.user.did()), "bob-now", &limits)
        .await
        .expect("the second requester's session is recalled");
    assert!(for_bob.contains("BOBFINDING"), "{for_bob}");
    assert!(!for_bob.contains("ALICE"), "{for_bob}");

    assert_eq!(recalled(&db, None, "alice-now", &limits).await, None);
    assert_eq!(
        recalled(&db, Some(bob.user.did()), "alice-now", &limits).await,
        None,
        "a requester that does not own the current session recalls nothing"
    );
    assert_eq!(
        recalled(
            &db,
            Some(alice.user.did()),
            "alice-now",
            &MemoryRecallLimits::default()
        )
        .await,
        None,
        "recall is opt-in"
    );
    assert_eq!(
        recalled(
            &db,
            Some(alice.user.did()),
            "alice-now",
            &MemoryRecallLimits {
                inject_imported_sessions: true,
                ..Default::default()
            }
        )
        .await,
        None,
        "the imported switch does not admit a native session"
    );
    let whole = for_alice.chars().count();
    for max_session_chars in [1, 250, 350, 450, whole - 1, whole] {
        let section = recalled(
            &db,
            Some(alice.user.did()),
            "alice-now",
            &MemoryRecallLimits {
                max_session_chars,
                ..limits
            },
        )
        .await;
        assert!(
            section
                .as_ref()
                .is_none_or(|section| section.chars().count() <= max_session_chars),
            "{max_session_chars}: {section:?}"
        );
    }

    let alice_earlier = session_doc(&alice.access, "alice-earlier").await;
    alice
        .access
        .delete_actor_relationship(
            "AgentSession",
            &alice_earlier,
            "working_agent",
            &db.agent_did().parse().expect("the Agent's DID"),
        )
        .await
        .expect("withdraw the Agent's grant");
    assert_eq!(
        recalled(&db, Some(alice.user.did()), "alice-now", &limits).await,
        None,
        "a session the Agent may no longer read is not recalled"
    );
}

/// A chunk naming one requester's session is that session's only when it is
/// filed there, whatever its own fields say.
#[nuclei::test]
async fn recall_takes_no_chunk_filed_under_another_session() {
    let db = AgentHome::start("session-recall-misfiled").await;
    let alice = Requester {
        user: &db.home.user,
        access: db.home.user_access.clone(),
    };
    indexed_session(
        &db,
        &alice,
        "earlier",
        "The quorum checkpoint stalled because ALICEFINDING held the lock",
    )
    .await;
    indexed_session(&db, &alice, "elsewhere", "an unrelated errand").await;
    indexed_session(&db, &alice, "now", "quorum checkpoint ALICENOW").await;
    let limits = MemoryRecallLimits {
        inject_sessions: true,
        ..Default::default()
    };
    let before = recalled(&db, Some(alice.user.did()), "now", &limits)
        .await
        .expect("the earlier session is recalled");
    assert!(before.contains("ALICEFINDING"), "{before}");

    let elsewhere = session_doc(&alice.access, "elsewhere").await;
    let earlier = session_doc(&alice.access, "earlier").await;
    for chunk_index in 100..140 {
        let input = serde_json::json!({
            "_filed_underID": elsewhere,
            "chunk_key": format!("misfiled-{chunk_index}"),
            "session_id": "earlier",
            "session_doc_id": earlier,
            "node_did": db.node_did(),
            "agent_did": db.agent_did(),
            "requester_did": alice.user.did(),
            "chunk_index": chunk_index,
            "turn_start": 1,
            "turn_end": 1,
            "text": format!("{PROMPT} {PROMPT} MISFILED"),
            "content_hash": format!("misfiled-{chunk_index}"),
            "created_at": "2030-01-01T00:00:00Z",
        });
        alice
            .access
            .transact_write("test.misfiled_chunk", |txn| {
                let variables = serde_json::json!({ "input": input });
                Box::pin(async move {
                    txn.execute_client_signed_create(
                        "mutation($input: SessionSearchChunkMutationInputArg!) { create_SessionSearchChunk(input: $input) { _docID } }",
                        &variables,
                        gents_protocol::schemas::SESSION_SEARCH_CHUNK,
                    )
                    .await
                })
            })
            .await
            .expect("the owner of a session files a chunk under it");
    }
    let node_did = db.node_did();
    let visible = db
        .agent_access
        .execute(
            r#"{ SessionSearchChunk(filter: { chunk_key: { _like: "misfiled-%" } }) { _docID } }"#,
        )
        .await
        .expect("the Agent reads the chunks");
    assert_eq!(
        visible["data"]["SessionSearchChunk"]
            .as_array()
            .map(Vec::len),
        Some(40),
        "the Agent may read the misfiled chunks of {node_did}"
    );

    assert_eq!(
        recalled(&db, Some(alice.user.did()), "now", &limits).await,
        Some(before)
    );
}
