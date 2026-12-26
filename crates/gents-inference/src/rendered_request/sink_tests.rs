use serde_json::{json, Value};

use super::*;

struct CaptureFixture {
    db: gents_store::test_support::TestStore,
    signer: gents_store::identity::ManagedAgentSigner,
    access: gents_store::config_client::ConfigAccess,
    sink: DefraRenderedRequestSink,
    session_id: String,
}

async fn capture_fixture(name: &str, request_id: &str) -> CaptureFixture {
    let signed_home = gents_documents::test_support::SignedHome::start(
        name,
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let binding = crate::test_support::default_agent(&signed_home).await;
    let (db, _user, _access) = signed_home.into_parts();
    let agent = gents_store::identity::resolve_agent_identity(db.node_identity.as_ref(), &binding)
        .expect("resolve fixture agent");
    let signer = agent.managed_agent_signer().expect("managed agent signer");
    crate::admission::tests::grant_test_agent(&db, &signer).await;
    let access = gents_store::config_client::ConfigAccess::local_with_agent_signer(
        db.node.clone(),
        identity::Did::new(signer.did()).unwrap(),
        signer.clone(),
    )
    .unwrap();
    let request = crate::admission::tests::seeded_request(&db.node, &signer, request_id).await;
    let sink = DefraRenderedRequestSink::new_managed(db.node.clone(), agent.as_ref()).unwrap();
    CaptureFixture {
        db,
        signer,
        access,
        sink,
        session_id: request.session_id,
    }
}

#[allow(clippy::too_many_arguments)]
fn rendered_request(
    fixture: &CaptureFixture,
    request_id: &str,
    request_doc_id: String,
    request_commit_cid: String,
    turn_index: usize,
    attempt: u32,
    request_json: Value,
) -> RenderedCompletionRequest {
    let capture_scope = "inference.1".to_string();
    let assembly_trace = gents_protocol::rendered_request::AssemblyTrace::from_effective_messages(
        gents_protocol::rendered_request::AssemblyBuildPath::Budgeted,
        Vec::new(),
    );
    RenderedCompletionRequest {
        capture_key: super::capture_key(
            fixture.signer.node_did(),
            &fixture.session_id,
            &request_doc_id,
            &capture_scope,
            turn_index,
            attempt,
        )
        .expect("capture key"),
        capture_version: gents_protocol::rendered_request::CAPTURE_VERSION,
        request_doc_id,
        request_commit_cid,
        request_id: request_id.to_string(),
        capture_scope: capture_scope.clone(),
        turn_index,
        attempt,
        node_did: fixture.signer.node_did().to_owned(),
        requester_did: fixture.signer.did().to_owned(),
        agent_did: fixture.signer.did().to_owned(),
        session_id: fixture.session_id.clone(),
        model_name: "m".to_string(),
        source: gents_protocol::rendered_request::RenderedRequestSource::OpenAiChatCompletions,
        request_json,
        messages_json: json!([]),
        tools_json: json!([]),
        tool_choice_json: Value::Null,
        sampling_json: Value::Null,
        provenance_json: serde_json::to_value(
            gents_protocol::rendered_request::ProvenanceManifest::captured_only(
                capture_scope,
                None,
                None,
                assembly_trace.clone(),
            ),
        )
        .expect("provenance manifest"),
        provenance_payload_json: serde_json::to_value(&assembly_trace).expect("provenance payload"),
        assembly_trace,
    }
}

async fn stored_capture_row(
    access: &gents_store::config_client::ConfigAccess,
    capture_key: &str,
) -> Value {
    let query = format!(
        r#"{{ RenderedRequest(filter: {{ capture_key: {{ _eq: "{}" }} }}, limit: 2) {{ capture_version request_json }} }}"#,
        gents_store::graphql::escape_graphql_string(capture_key),
    );
    let response = access.execute(&query).await.expect("read captures");
    let mut rows = response["data"]["RenderedRequest"]
        .as_array()
        .cloned()
        .expect("RenderedRequest rows");
    assert_eq!(rows.len(), 1, "expected one capture row for {capture_key}");
    rows.remove(0)
}

async fn decoded_capture(
    access: &gents_store::config_client::ConfigAccess,
    row: &Value,
) -> (Value, Value) {
    let version = row["capture_version"]
        .as_u64()
        .and_then(|value| u32::try_from(value).ok())
        .expect("numeric capture version");
    let stored = row["request_json"].as_str().expect("request_json string");
    let request = super::decode_capture_json(
        access,
        version,
        stored,
        super::CapturePayloadKind::RequestBody,
    )
    .await
    .expect("stored request_json decodes");
    let provenance = super::decode_capture_json(
        access,
        version,
        stored,
        super::CapturePayloadKind::ProvenancePayload,
    )
    .await
    .expect("stored provenance_payload decodes");
    (request, provenance)
}

fn long_message(text: &str) -> Value {
    json!([{"role": "user", "content": text}])
}

#[nuclei::test]
async fn follow_up_capture_reuses_cached_pins_and_both_decode() {
    let fixture = capture_fixture("sink-pin-cache-reuse", "req-sink-cache").await;
    let shared = "alpha-".repeat(700);
    let added = "beta-".repeat(700);
    let first_json = json!({"model": "m", "messages": long_message(&shared)});
    let second_json = json!({
        "model": "m",
        "messages": [
            {"role": "user", "content": shared},
            {"role": "assistant", "content": added},
        ],
    });

    let first = rendered_request(
        &fixture,
        "req-sink-cache",
        "bae-request-doc-1".into(),
        "bafy-commit-1".into(),
        0,
        0,
        first_json,
    );
    fixture
        .sink
        .capture(first.clone())
        .await
        .expect("first capture commits");
    let second = rendered_request(
        &fixture,
        "req-sink-cache",
        "bae-request-doc-1".into(),
        "bafy-commit-1".into(),
        1,
        0,
        second_json,
    );
    fixture
        .sink
        .capture(second.clone())
        .await
        .expect("second capture commits through the cached pins");

    for rendered in [&first, &second] {
        let row = stored_capture_row(&fixture.access, &rendered.capture_key).await;
        let (request, provenance) = decoded_capture(&fixture.access, &row).await;
        assert_eq!(request, super::canonical_json(&rendered.request_json));
        assert_eq!(
            provenance,
            super::canonical_json(&rendered.provenance_payload_json)
        );
    }
    fixture.db.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn failed_capture_commit_caches_no_pins() {
    let fixture = capture_fixture("sink-pin-cache-rollback", "req-sink-rollback").await;
    let content = "gamma-".repeat(700);
    let request_json = json!({"model": "m", "messages": long_message(&content)});

    let uncommitted = rendered_request(
        &fixture,
        "req-sink-rollback",
        "bae-request-doc-rollback".into(),
        String::new(),
        0,
        0,
        request_json.clone(),
    );
    let error = fixture
        .sink
        .capture(uncommitted)
        .await
        .expect_err("a capture without a commit CID cannot commit");
    assert!(
        format!("{error:#}").contains("claimed DefraDB commit CID"),
        "{error:#}"
    );

    let committed = rendered_request(
        &fixture,
        "req-sink-rollback",
        "bae-request-doc-rollback".into(),
        "bafy-commit-rollback".into(),
        1,
        0,
        request_json,
    );
    fixture
        .sink
        .capture(committed.clone())
        .await
        .expect("the later capture does not trust the rolled-back pins");
    let row = stored_capture_row(&fixture.access, &committed.capture_key).await;
    let (request, provenance) = decoded_capture(&fixture.access, &row).await;
    assert_eq!(request, super::canonical_json(&committed.request_json));
    assert_eq!(
        provenance,
        super::canonical_json(&committed.provenance_payload_json)
    );
    fixture.db.node.shutdown().await.expect("node shutdown");
}
