use super::*;
use gents_loop::tool::Tool;
use gents_store::identity::{KeyIdentity, NodeIdentity};
use gents_store::node_scope::ContextCalls as _;
use gents_store::test_support::{filed_rows, pin_fixed_signing_identity, PIN_FIXED_DID};
use std::sync::Arc;

async fn seed(
    node: &Arc<defra_node::Node>,
    agent: &str,
    requester: Option<&str>,
    id: &str,
    title: &str,
    closed: bool,
) {
    ConfigAccess::write_local(node, "test.sessions.discovery", &filed_rows(node, &format!(r#"mutation {{create_AgentSession(input: {{node_did: {},requester_did: {},session_id: {},agent_did: "engineer",created_at: "2025-01-01T00:00:00Z",closed_at: {},title: {{text: {},source: "user"}},tags: ["release"]}}) {{_docID}}}}"#,quoted(agent),requester.map(quoted).unwrap_or_else(||"null".into()),quoted(id),if closed {quoted("2025-01-02T00:00:00Z")}else{"null".into()},quoted(title))).await).await.unwrap();
}

async fn call(tool: &SessionHistoryTool, params: Value) -> Value {
    serde_json::from_str(
        &Tool::call(
            tool,
            serde_json::from_value(params).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap(),
    )
    .unwrap()
}

#[nuclei::test]
async fn sessions_reads_cross_agent_documents_only_when_acp_allows_the_caller() {
    let identities = tempfile::tempdir().unwrap();
    let owner = pin_fixed_signing_identity(identities.path());
    let reader = KeyIdentity::load_or_create(identities.path().join("reader.key"), None).unwrap();
    let denied = KeyIdentity::load_or_create(identities.path().join("denied.key"), None).unwrap();
    // The owner is the runtime: a document it creates is signed by its real
    // actor, and ACP alone decides who else may read it.
    let node = Arc::new(
        defra_node::Node::builder()
            .with_node_identity_did(owner.did())
            .build()
            .await
            .unwrap(),
    );
    let policy = node
        .add_dac_policy_as(
            &defra_core::RequestContext::default().with_identity(Some(owner.did().to_owned())),
            r#"
name: Sessions reader test
resources:
  - name: sessions
    relations:
      - name: reader
    permissions:
      - name: read
        expr: reader
      - name: update
      - name: delete
"#,
        )
        .await
        .unwrap();
    ConfigAccess::local(node.clone())
        .add_collection(
            &gents_protocol::schemas::HomePolicyIds::node_store()
                .render(gents_store::schema::AGENT_SESSION_SCHEMA)
                .replace(
                    &format!(
                        "@policy(id: \"{}\", resource: \"sessions\")",
                        gents_protocol::schemas::HomePolicyIds::node_store()
                            .id(gents_protocol::schemas::BuiltInPolicy::Household)
                    ),
                    &format!("@policy(id: \"{policy}\", resource: \"sessions\")"),
                )
                .replace(
                    "    agent: Agent @immutable @policy(relation: \"parent\")\n",
                    "",
                ),
        )
        .await
        .unwrap();
    let owner_did = owner.did().to_owned();
    let doc = ConfigAccess::transact_local_write(&node, Some(owner_did.parse().unwrap()), "test.sessions.acp.create", |txn| {
            let did = owner_did.clone();
            Box::pin(async move {
                let value = txn.execute(&format!("mutation {{add_AgentSession(input: {{node_did: {}, requester_did: \"different-requester\", session_id: \"shared\", agent_did: \"engineer\", created_at: \"2026-01-01T00:00:00Z\"}}) {{_docID}}}}", quoted(&did))).await?;
                Ok::<_, anyhow::Error>(value["data"]["add_AgentSession"][0]["_docID"].as_str().with_context(|| format!("ACP session fixture creation failed: {value}"))?.to_owned())
            })
        }).await.unwrap();
    node.add_dac_actor_relationship_by(owner.did(), "AgentSession", &doc, "reader", reader.did())
        .await
        .unwrap();
    let allowed_tool = SessionHistoryTool::new(
        node.clone(),
        owner.did(),
        identity::Did::new((reader.did()).to_string()).unwrap(),
    );
    assert_eq!(
        call(&allowed_tool, json!({"argv":["count"]})).await["count"],
        1
    );
    let found = call(&allowed_tool, json!({"argv":["get","shared"]})).await;
    assert_eq!(found["session"]["node_did"], owner.did());
    assert_eq!(found["session"]["requester_did"], "different-requester");
    let denied_tool = SessionHistoryTool::new(
        node.clone(),
        owner.did(),
        identity::Did::new((denied.did()).to_string()).unwrap(),
    );
    assert_eq!(
        call(&denied_tool, json!({"argv":["count"]})).await["count"],
        0
    );
    assert!(
        call(&denied_tool, json!({"argv":["list"]})).await["sessions"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let error = Tool::call(
        &denied_tool,
        serde_json::from_value(json!({"argv":["get","shared"]})).unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap_err();
    assert!(error
        .to_string()
        .contains("unavailable or ambiguous under ACP"));
    let error = Tool::call(
        &denied_tool,
        serde_json::from_value(
            json!({"argv":["output"],"options":{"session_id":"shared","call_id":"any"}}),
        )
        .unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap_err();
    assert!(error
        .to_string()
        .contains("unavailable or ambiguous under ACP"));
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn discovery_counts_and_pages_canonical_sessions_without_requests() {
    let identities = tempfile::tempdir().unwrap();
    let owner = pin_fixed_signing_identity(identities.path());
    let foreign = KeyIdentity::load_or_create(identities.path().join("foreign.key"), None).unwrap();
    // The fixture writes as the runtime, so the caller is that runtime.
    let node = Arc::new(
        defra_node::Node::builder()
            .with_node_identity_did(owner.did())
            .build()
            .await
            .unwrap(),
    );
    gents_store::schema::ensure_runtime_schemas(&node)
        .await
        .unwrap();
    seed(&node, owner.did(), None, "atlas-a", "Atlas original", true).await;
    seed(&node, owner.did(), None, "atlas-b", "Atlas followup", true).await;
    seed(&node, owner.did(), None, "support", "Support", false).await;
    seed(
        &node,
        foreign.did(),
        None,
        "foreign-session",
        "Foreign private",
        true,
    )
    .await;
    seed(
        &node,
        owner.did(),
        Some(foreign.did()),
        "restricted",
        "Requester private",
        true,
    )
    .await;
    for start in (0..5001).step_by(500) {
        let rows = (start..(start+500).min(5001)).map(|index|format!("{{node_did: {},request_id: {},session_id: \"support\",purpose: \"normal\",created_at: \"2026-01-01T00:00:00Z\"}}",quoted(owner.did()),quoted(&format!("noise-{index}")))).collect::<Vec<_>>().join(",");
        ConfigAccess::write_local(
            &node,
            "test.sessions.scan_bound",
            &filed_rows(
                &node,
                &format!("mutation {{create_AgentRequest(input: [{rows}]) {{_docID}}}}"),
            )
            .await,
        )
        .await
        .unwrap();
    }
    let tool = SessionHistoryTool::new(
        node.clone(),
        owner.did(),
        identity::Did::new((owner.did()).to_string()).unwrap(),
    );
    let filter = json!({"status":"closed","tag":"release","text":"atlas"});
    assert_eq!(
        call(&tool, json!({"argv":["count"],"options":{"filter":filter}})).await["count"],
        2
    );
    assert_eq!(call(&tool, json!({"argv":["count"]})).await["count"], 4);
    let first = call(
        &tool,
        json!({"argv":["list"],"options":{"filter":filter,"limit":1}}),
    )
    .await;
    assert_eq!(first["sessions"][0]["session_id"], "atlas-b");
    let second = call(
        &tool,
        json!({"argv":["list"],"options":{"filter":filter,"limit":1,"cursor":first["next_cursor"]}}),
    )
    .await;
    assert_eq!(second["sessions"][0]["session_id"], "atlas-a");
    assert!(second["next_cursor"].is_null());
    assert_eq!(
        call(
            &tool,
            json!({"argv":["count"],"options":{"filter":{"text":"atlas"}}})
        )
        .await["count"],
        2
    );
    let recovery = Tool::call(
        &tool,
        serde_json::from_value(json!({"argv":["get","atlas-typo"]})).unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap_err();
    assert!(recovery.to_string().contains("next call: sessions"));
    let cross_requester = call(&tool, json!({"argv":["get","restricted"]})).await;
    assert_eq!(cross_requester["session"]["requester_did"], foreign.did());
    let other_node = Tool::call(
        &tool,
        serde_json::from_value(json!({"argv":["get","foreign-session"]})).unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap_err();
    assert!(other_node
        .to_string()
        .contains("unavailable or ambiguous under ACP"));
    node.shutdown().await.expect("shut down test node");
}

#[test]
fn search_recovery_preserves_literal_text_and_requires_a_query_when_none_was_supplied() {
    for text in ["quoted \"decision\"\nline", "日本語", ""] {
        let args = serde_json::from_value(json!({"filter":{"text":text}})).unwrap();
        let error = missing_search_query(&args).to_string();
        let next: Value =
            serde_json::from_str(error.split_once("next call: sessions ").unwrap().1).unwrap();
        assert_eq!(next["argv"], json!(["search"]));
        assert_eq!(
            next["options"]["query"],
            if text.is_empty() {
                "<text to find>"
            } else {
                text
            }
        );
        assert!(next["options"].get("filter").is_none());
    }
}

#[nuclei::test]
async fn transcript_search_reconstructs_canonical_text_and_pages_hits() {
    let identities = tempfile::tempdir().unwrap();
    let owner = pin_fixed_signing_identity(identities.path());
    // The fixture writes as the runtime, so the caller is that runtime.
    let node = Arc::new(
        defra_node::Node::builder()
            .with_node_identity_did(owner.did())
            .build()
            .await
            .unwrap(),
    );
    gents_store::schema::ensure_runtime_schemas(&node)
        .await
        .unwrap();
    seed(&node, owner.did(), None, "work", "Investigation", false).await;
    for (sequence, text) in [
        (1, "The retry decision was retain state."),
        (2, "The retry budget was three calls."),
    ] {
        gents_session::session::import_history_observation(
            &node,
            gents_session::session::HistoryObservation {
                request_id: "physical-request",
                session_id: "work",
                node_did: owner.did(),
                requester_did: None,
                text,
                message_key_suffix: &format!("evidence-{sequence}"),
                sequence,
                tool_call: None,
            },
        )
        .await;
    }
    gents_session::session::import_history_observation(
        &node,
        gents_session::session::HistoryObservation {
            request_id: "foreign-request",
            session_id: "foreign",
            node_did: PIN_FIXED_DID,
            requester_did: Some("other-requester"),
            text: "The retry secret is protected.",
            message_key_suffix: "private-evidence",
            sequence: 1,
            tool_call: None,
        },
    )
    .await;
    ConfigAccess::write_local(
        &node,
        "test.sessions.removed",
        r#"mutation { delete_AgentSession(filter: { session_id: { _eq: "foreign" } }) { _docID } }"#,
    )
    .await
    .unwrap();
    let tool = SessionHistoryTool::new(
        node.clone(),
        owner.did(),
        identity::Did::new((owner.did()).to_string()).unwrap(),
    );
    let error = Tool::call(
        &tool,
        serde_json::from_value(json!({
            "argv": ["search"],
            "options": {"filter":{"text":"retry decision","tag":"release"},"limit":1}
        }))
        .unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap_err();
    let error = error.to_string();
    let recovery: Value =
        serde_json::from_str(error.split_once("next call: sessions ").unwrap().1).unwrap();
    assert_eq!(recovery["argv"], json!(["search"]));
    assert_eq!(recovery["options"]["query"], "retry decision");
    assert_eq!(recovery["options"]["filter"], json!({"tag":"release"}));
    assert_eq!(recovery["options"]["limit"], 1);
    let recovered = call(&tool, recovery).await;
    assert_eq!(recovered["hits"][0]["session_id"], "work");
    assert_eq!(recovered["hits"][0]["sequence"], 1);
    let definition = Tool::definition(&tool, String::new()).await;
    for combinator in ["oneOf", "allOf", "anyOf"] {
        assert!(
            definition.parameters.get(combinator).is_none(),
            "top-level {combinator} is rejected by Claude Messages"
        );
    }
    for missing in [
        json!({"argv":["search"]}),
        json!({"argv":["get"]}),
        json!({"argv":["transcript"]}),
        json!({"argv":["output"]}),
    ] {
        let error = Tool::call(
            &tool,
            serde_json::from_value(missing.clone()).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("next call: sessions"), "{missing}: {error}");
        assert_eq!(error.matches("next call:").count(), 1, "{missing}: {error}");
    }
    let validator = jsonschema::validator_for(&definition.parameters).unwrap();
    for valid in [
        json!({"argv":["list"]}),
        json!({"argv":["search"],"options":{"query":"retry"}}),
        json!({"argv":["get","work"]}),
        json!({"argv":["transcript","work"]}),
        json!({"argv":["output"],"options":{"call_id":"call-1"}}),
        json!({"argv":["output"],"options":{"tool_call_doc_id":"bae-1","offset_bytes":4,"expected_hash":"sha256:x"}}),
    ] {
        assert!(validator.is_valid(&valid), "{valid}");
    }
    let help = call(&tool, json!({"argv":["help","search"]})).await;
    assert!(help["help"].as_str().unwrap().contains("literal"));
    assert!(!help["help"].as_str().unwrap().contains("compaction"));
    let first = call(
        &tool,
        json!({"argv":["search"],"options":{"query":"retry","limit":1}}),
    )
    .await;
    assert_eq!(first["hits"][0]["sequence"], 1);
    assert!(first["hits"][0]["message_doc_id"].is_string());
    assert!(first["hits"][0]["payload_references"][0]["close_doc_id"].is_string());
    let second = call(
        &tool,
        json!({"argv":["search"],"options":{"query":"retry","limit":1,"cursor":first["next_cursor"]}}),
    )
    .await;
    assert_eq!(second["hits"][0]["sequence"], 2);
    assert!(second["next_cursor"].is_null());
    let first = call(
        &tool,
        json!({"argv":["transcript","work"],"options":{"limit":1}}),
    )
    .await;
    assert_eq!(
        first["messages"][0],
        json!({"sequence":1,"role":first["messages"][0]["role"],"text":"The retry decision was retain state."}),
        "a whole message is its sequence, role and text"
    );
    let detailed = call(
        &tool,
        json!({"argv":["transcript","work"],"options":{"limit":1,"details":true}}),
    )
    .await;
    assert!(detailed["messages"][0]["message_doc_id"].is_string());
    assert!(detailed["messages"][0]["payload_references"][0]["close_doc_id"].is_string());
    let summary = call(&tool, json!({"argv":["get","work"]})).await;
    assert_eq!(summary["session"]["session_id"], "work");
    assert!(
        summary.get("details").is_none()
            && summary["session"]["provenance"]
                .get("creation_receipt")
                .is_none()
            && !summary.to_string().contains("null"),
        "{summary}"
    );
    assert!(
        summary.to_string().len() <= 320,
        "sessions get is {} chars: {summary}",
        summary.to_string().len()
    );
    let whole = call(
        &tool,
        json!({"argv":["get","work"],"options":{"details":true}}),
    )
    .await;
    assert!(whole["details"].is_object(), "{whole}");
    assert!(
        whole["session"].as_object().unwrap().len()
            >= summary["session"].as_object().unwrap().len(),
        "{whole}"
    );
    let second = call(
        &tool,
        json!({"argv":["transcript","work"],"options":{"limit":1,"cursor":first["next_cursor"]}}),
    )
    .await;
    assert_eq!(second["messages"][0]["sequence"], 2);
    assert!(second["next_cursor"].is_null());

    let tail_one = call(
        &tool,
        json!({"argv":["transcript","work"],"options":{"limit":1,"tail":true}}),
    )
    .await;
    assert_eq!(tail_one["messages"].as_array().unwrap().len(), 1);
    assert_eq!(tail_one["messages"][0]["sequence"], 2, "{tail_one}");
    assert_eq!(tail_one["has_older"], json!(true), "{tail_one}");
    assert_eq!(tail_one["older_to_sequence"], json!(1), "{tail_one}");
    assert!(tail_one["next_cursor"].is_null(), "{tail_one}");

    let tail_int = call(
        &tool,
        json!({"argv":["transcript","work"],"options":{"tail":1}}),
    )
    .await;
    assert_eq!(tail_int["messages"].as_array().unwrap().len(), 1);
    assert_eq!(tail_int["messages"][0]["sequence"], 2, "{tail_int}");
    assert_eq!(tail_int["has_older"], json!(true), "{tail_int}");
    assert_eq!(tail_int["older_to_sequence"], json!(1), "{tail_int}");

    let tail_int_with_explicit_limit = call(
        &tool,
        json!({"argv":["transcript","work"],"options":{"tail":10,"limit":1}}),
    )
    .await;
    assert_eq!(
        tail_int_with_explicit_limit["messages"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "explicit limit takes precedence over integer tail: {tail_int_with_explicit_limit}"
    );
    assert_eq!(tail_int_with_explicit_limit["messages"][0]["sequence"], 2);

    let tail_int_all = call(
        &tool,
        json!({"argv":["transcript","work"],"options":{"tail":10}}),
    )
    .await;
    let int_seqs: Vec<u64> = tail_int_all["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|msg| msg["sequence"].as_u64().unwrap())
        .collect();
    assert_eq!(int_seqs, vec![1, 2], "{tail_int_all}");

    for bad_tail in [json!(0), json!(-2), json!("5"), json!(1.5)] {
        let bad_tail_err = Tool::call(
            &tool,
            serde_json::from_value(json!({
                "argv": ["transcript", "work"],
                "options": {"tail": bad_tail}
            }))
            .unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            bad_tail_err.contains("tail must be a boolean or a positive integer"),
            "bad_tail={bad_tail}: {bad_tail_err}"
        );
    }

    for lifecycle_verb in ["close", "stop", "archive", "end", "cancel", "resume"] {
        let lifecycle_err = Tool::call(
            &tool,
            serde_json::from_value(json!({"argv": [lifecycle_verb, "work"]})).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            lifecycle_err.contains("read-only") && lifecycle_err.contains("agent stop"),
            "verb={lifecycle_verb}: {lifecycle_err}"
        );
    }

    let unknown_help_err = Tool::call(
        &tool,
        serde_json::from_value(json!({"argv": ["help", "bogus"]})).unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        unknown_help_err.contains("unknown help topic")
            && unknown_help_err.contains("transcript")
            && unknown_help_err.contains("output"),
        "{unknown_help_err}"
    );

    let transcript_help = call(&tool, json!({"argv": ["help", "transcript"]})).await;
    assert!(
        transcript_help["help"]
            .as_str()
            .unwrap()
            .contains("positive integer N"),
        "{transcript_help}"
    );
    let def = Tool::definition(&tool, String::new()).await;
    assert!(
        def.description.contains("tail: true|N"),
        "{}",
        def.description
    );

    let tail_all = call(
        &tool,
        json!({"argv":["transcript","work"],"options":{"limit":6,"tail":true}}),
    )
    .await;
    let seqs: Vec<u64> = tail_all["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|msg| msg["sequence"].as_u64().unwrap())
        .collect();
    assert_eq!(
        seqs,
        vec![1, 2],
        "tail returns chronological order: {tail_all}"
    );
    assert!(tail_all.get("has_older").is_none(), "{tail_all}");

    let tail_cursor_err = Tool::call(
        &tool,
        serde_json::from_value(json!({
            "argv": ["transcript", "work"],
            "options": {"tail": true, "cursor": first["next_cursor"]}
        }))
        .unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        tail_cursor_err.contains("tail cannot be combined with cursor"),
        "{tail_cursor_err}"
    );

    seed(&node, owner.did(), None, "long-tail", "Long Tail", false).await;
    let oversized = "a".repeat(9_000);
    for (sequence, text) in [(1, oversized.as_str()), (2, "newest reply")] {
        gents_session::session::import_history_observation(
            &node,
            gents_session::session::HistoryObservation {
                request_id: "long-tail-request",
                session_id: "long-tail",
                node_did: owner.did(),
                requester_did: None,
                text,
                message_key_suffix: &format!("long-tail-{sequence}"),
                sequence,
                tool_call: None,
            },
        )
        .await;
    }
    let long_tail = call(
        &tool,
        json!({"argv":["transcript","long-tail"],"options":{"limit":6,"tail":true}}),
    )
    .await;
    let msgs = long_tail["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 2, "{long_tail}");
    assert_eq!(msgs[0]["sequence"], 1);
    assert_eq!(msgs[0]["text_complete"], json!(false), "{long_tail}");
    assert_eq!(msgs[1]["sequence"], 2);
    assert_eq!(msgs[1]["text"], json!("newest reply"), "{long_tail}");
    assert!(long_tail["next_cursor"].is_null(), "{long_tail}");

    node.shutdown().await.expect("shut down test node");
}

/// Another Agent that reads a session sees the children its Agent created,
/// and no request the reader itself filed.
#[nuclei::test]
async fn a_granted_reader_sees_the_children_of_the_sessions_own_agent() {
    use gents_session::test_support::{
        file_row, no_lifecycle_plugins, AgentHome, ClaimedRequest, Stage,
    };

    let home = AgentHome::start_with("session-children", no_lifecycle_plugins()).await;
    let parent = ClaimedRequest::client_signed(&home, &home.binding)
        .ids("parent", "shared")
        .drive(Stage::Executing)
        .await;
    let reader = home
        .create_agent("Reader", &gents_documents::test_support::AdmitAllProfiles)
        .await;
    let reader_access = home.agent_access(&reader);
    let reader_did: identity::Did = reader.agent_did.parse().unwrap();
    let user = home.store.client_access(&home.user);
    let session = user
        .execute(r#"{ AgentSession(filter: { session_id: { _eq: "shared" } }) { _docID } }"#)
        .await
        .unwrap();
    let session = session["data"]["AgentSession"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    user.add_actor_relationship("AgentSession", &session, "reader", &reader_did)
        .await
        .unwrap();
    for (author, author_did, filed) in [
        (&home.agent_access, home.agent_did(), "child"),
        (&reader_access, reader.agent_did.as_str(), "unrelated"),
    ] {
        file_row(
            author,
            home.node_did(),
            filed,
            &reader.agent_did,
            ("AgentRequest", gents_protocol::schemas::AGENT_REQUEST),
            json!({
                "purpose": "normal", "node_did": home.node_did(), "agent_did": author_did,
                "requester_did": home.user.did(), "session_id": filed, "request_id": filed,
                "retry_key": filed, "content": "work", "lifecycle_state": "completed",
                "created_at": "2026-01-01T00:00:00Z",
                "caused_by_parent_request_doc_id": parent.doc_id,
            }),
        )
        .await;
    }
    for caller in [home.agent_did(), reader.agent_did.as_str()] {
        let tool = SessionHistoryTool::new(
            home.node.clone(),
            home.node_did(),
            caller.parse::<identity::Did>().unwrap(),
        );
        let found = call(
            &tool,
            json!({"argv":["get","shared"],"options":{"details":true}}),
        )
        .await;
        assert_eq!(
            found["details"]["child_session_ids"],
            json!(["child"]),
            "{caller}"
        );
    }
    home.node.shutdown().await.expect("node shutdown");
}
