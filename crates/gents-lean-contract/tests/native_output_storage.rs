use crypto::Key;
use defra_core::signing::{SigningConfig, SigningKeyType};
use defra_node::{Node as EmbeddedNode, QueryRequest};
use gents_protocol::output::{
    OutputSegment, OutputSource, OutputWriter, SegmentRun, StreamDeclaration, StreamPayload,
};
use identity::{Identity as _, RawIdentity};

/// A signed node actor: DefraDB enforces document ACP on every store, so the segment's
/// ownership policy is registered by a real identity before its collection binds it.
fn node_identity() -> String {
    let key = crypto::generate_ed25519().expect("node key");
    let identity = RawIdentity::from_ed25519(key.clone()).expect("node identity");
    let did = identity.did().expect("node DID").to_string();
    let public = identity.public_key_bytes();
    defra_core::signing::store_identity(
        &did,
        SigningConfig {
            key_type: SigningKeyType::Ed25519,
            private_key_bytes: key.raw().to_vec(),
            public_key_hex: hex::encode(&public),
            public_key_bytes: public,
            remote_signer: None,
            signing_authorization: None,
        },
    )
    .expect("the signing identity registers");
    did
}

/// Creates one row and returns its physical identity.
async fn create(node: &EmbeddedNode, collection: &str, input: serde_json::Value) -> String {
    let response = node
        .execute_request(
            QueryRequest::new(format!(
                "mutation($input: {collection}MutationInputArg!) {{ create_{collection}(input: $input) {{ _docID }} }}"
            ))
            .with_variables(serde_json::json!({ "input": input })),
        )
        .await;
    assert!(
        !response.has_errors(),
        "fixture create errors: {:?}",
        response.errors
    );
    let data = response.data.expect("create data");
    let rows = data[format!("create_{collection}")]
        .as_array()
        .unwrap_or_else(|| panic!("create response shape: {data}"));
    assert_eq!(rows.len(), 1);
    rows[0]["_docID"].as_str().unwrap().to_owned()
}

#[nuclei::test]
async fn canonical_segment_create_returns_physical_identity_and_exact_json() {
    // DefraDB can leave background tasks alive after shutdown, so the store outlives the node.
    let data = tempfile::tempdir().unwrap();
    let node = EmbeddedNode::builder()
        .data_path(data.path())
        .with_edge(edge::testing::edge())
        .with_node_identity_did(node_identity())
        .build()
        .await
        .unwrap();
    let policy = node
        .add_dac_policy_with_counter(gents_schemas::AGENT_OWNERSHIP_POLICY, 0)
        .await
        .unwrap();
    assert_eq!(
        policy,
        gents_schemas::HomePolicyIds::node_store().id(gents_schemas::BuiltInPolicy::Household)
    );
    for schema in [
        gents_schemas::AGENT,
        gents_schemas::AGENT_SESSION,
        gents_schemas::AGENT_OUTPUT_SEGMENT,
    ] {
        node.add_collection(&gents_schemas::HomePolicyIds::node_store().render(schema))
            .await
            .unwrap();
    }
    let agent = create(
        &node,
        "Agent",
        serde_json::json!({"node_did": "did:test:storage", "agent_did": "did:test:agent"}),
    )
    .await;
    let session = create(
        &node,
        "AgentSession",
        serde_json::json!({
            "node_did": "did:test:storage", "agent_did": "did:test:agent",
            "session_id": "session", "_agentID": agent,
        }),
    )
    .await;
    let segment = OutputSegment {
        node_did: "did:test:storage".into(),
        requester_did: None,
        session_id: "session".into(),
        request_doc_id: "request-doc".into(),
        source: OutputSource::Authored {
            key: "prompt".into(),
        },
        writer: OutputWriter::RequestExecution {
            execution_generation: "generation".into(),
        },
        ordinal: Some(0),
        runs: vec![SegmentRun {
            stream: 0,
            bytes: 3,
            declaration: Some(StreamDeclaration {
                block_index: 0,
                part_index: 0,
                payload: StreamPayload::Text,
            }),
        }],
        stream_bytes_after: None,
        payload: "雪".into(),
        close: None,
        created_at: "2026-09-21T00:00:00Z".into(),
    };
    let mut input = serde_json::to_value(&segment).unwrap();
    input["_filed_underID"] = session.into();
    assert!(!create(&node, "AgentOutputSegment", input).await.is_empty());
    let response = node.execute("{ AgentOutputSegment { node_did requester_did session_id request_doc_id source writer ordinal runs payload close created_at } }").await;
    assert!(
        !response.has_errors(),
        "fixture read errors: {:?}",
        response.errors
    );
    let data = response.data.unwrap();
    let observed: OutputSegment =
        serde_json::from_value(data["AgentOutputSegment"][0].clone()).unwrap();
    assert_eq!(observed, segment);
    node.shutdown().await.expect("node shutdown");
    std::mem::forget(data);
}
