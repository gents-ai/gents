use super::*;
use gents_session::usage::context_details::load_session_context_details;
use gents_store::graphql::{commit_holds_field, FIELD_COMMIT_SELECTION};

/// A current capture record holding `body` as one block document, committed
/// as written.
async fn single_block_capture(node: &defra_node::Node, body: &str) -> String {
    let session = gents_store::test_support::bare_session(node, PIN_FIXED_DID, "session-a").await;
    let created = node
        .execute(&format!(
            r#"mutation {{create_RenderedRequestBlock(input: {{
                _filed_underID:"{session}", content_key:"{}", payload:"{}", byte_len:{}
            }}) {{_docID}}}}"#,
            gents_inference::rendered_request::encoding::block_content_key(body.as_bytes()),
            escape_graphql_string(body),
            body.len()
        ))
        .await;
    assert!(!created.has_errors(), "{:?}", created.errors);
    let block = created.data.as_ref().unwrap()["create_RenderedRequestBlock"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    let commits = node
        .execute(&format!(
            r#"{{_commits(docID:"{}") {{{FIELD_COMMIT_SELECTION}}}}}"#,
            escape_graphql_string(&block)
        ))
        .await;
    let commit = commits.data.as_ref().unwrap()["_commits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|commit| commit_holds_field(commit, "payload"))
        .and_then(|commit| commit["cid"].as_str())
        .unwrap()
        .to_owned();
    gents_inference::rendered_request::encoding::single_block_container(&block, &commit, body)
        .unwrap()
}

#[nuclei::test]
async fn captured_context_details_require_exact_owner_and_admission_identity() {
    let db = seeded_node().await;
    let node = db.node.clone();
    let mut context = load_session_investigation(
        &gents_store::config_client::ConfigAccess::local_as(
            node.clone(),
            db.node_identity.did().parse().unwrap(),
        ),
        PIN_FIXED_DID,
        "session-a",
    )
    .await
    .unwrap()
    .latest_context
    .unwrap();
    context.accounting.estimator = "openai_chat_wire_json_bytes_div_4_v1".into();
    context.accounting.components.documents = 0;
    let body = json!({"messages":[{"role":"system","content":"private system"},{"role":"user","content":"hello"}],"tools":[{"type":"function"}]});
    context.accounting.components.messages =
        gents_loop::provider_input::estimate_json(&body["messages"]).unwrap();
    let owner = node
        .execute(r#"{AgentRequest(filter:{request_id:{_eq:"request-a-new"}}){_docID}}"#)
        .await;
    let doc = owner.data.as_ref().unwrap()["AgentRequest"][0]["_docID"]
        .as_str()
        .unwrap();
    let mutation = format!(
        r#"mutation {{create_RenderedRequest(input: {{
            capture_key:"context-details", request_doc_id:"{}", request_id:"misleading-alias",
            node_did:"did:key:z6Mkmuzzq2Ea9TgVB5EnaeY655fERuo15hrBtsL2oT3arco7", session_id:"session-a", capture_scope:"inference.1",
            turn_index:{}, attempt:{}, capture_version:4, source:"openai_chat_completions",
            request_json:"{}", provenance_json:"{}"
        }}) {{_docID}}}}"#,
        escape_graphql_string(doc),
        context.accounting.turn_index,
        context.accounting.attempt,
        escape_graphql_string(&single_block_capture(&node, &body.to_string()).await),
        escape_graphql_string(&json!({"admission":{"call_id":context.call_id}}).to_string())
    );
    let inserted = node
        .execute(&gents_store::test_support::filed_rows(&node, &mutation).await)
        .await;
    assert!(!inserted.has_errors(), "{:?}", inserted.errors);
    let details = load_session_context_details(
        &gents_store::config_client::ConfigAccess::local_as(
            node.clone(),
            db.node_identity.did().parse().unwrap(),
        ),
        PIN_FIXED_DID,
        Some(PIN_FIXED_DID),
        "session-a",
        &context,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(details.tool_definitions_count, 1);
    assert_eq!(details.message_count, 1);
    assert!(details.system_prompt_tokens > 0);
    for (agent, requester, session) in [
        ("did:key:foreign", Some(PIN_FIXED_DID), "session-a"),
        (
            "did:key:z6Mkmuzzq2Ea9TgVB5EnaeY655fERuo15hrBtsL2oT3arco7",
            Some("did:key:foreign"),
            "session-a",
        ),
        (PIN_FIXED_DID, Some(PIN_FIXED_DID), "session-b"),
    ] {
        assert!(load_session_context_details(
            &gents_store::config_client::ConfigAccess::local_as(
                node.clone(),
                db.node_identity.did().parse().unwrap(),
            ),
            agent,
            requester,
            session,
            &context
        )
        .await
        .unwrap()
        .is_none());
    }
    let mut missing_block_context = context.clone();
    missing_block_context.accounting.turn_index += 1;
    let missing_block_capture =
        gents_inference::rendered_request::encoding::single_block_container(
            doc,
            "missing-block-commit",
            &body.to_string(),
        )
        .unwrap();
    let mutation = format!(
        r#"mutation {{create_RenderedRequest(input: {{
                capture_key:"context-details-missing-block", request_doc_id:"{}",
                request_id:"missing-block", node_did:"did:key:z6Mkmuzzq2Ea9TgVB5EnaeY655fERuo15hrBtsL2oT3arco7",
                session_id:"session-a", capture_scope:"inference.1",
                turn_index:{}, attempt:{}, capture_version:4,
                source:"openai_chat_completions", request_json:"{}", provenance_json:"{}"
            }}) {{_docID}}}}"#,
        escape_graphql_string(doc),
        missing_block_context.accounting.turn_index,
        missing_block_context.accounting.attempt,
        escape_graphql_string(&missing_block_capture),
        escape_graphql_string(&json!({"admission":{"call_id":context.call_id}}).to_string())
    );
    let inserted = node
        .execute(&gents_store::test_support::filed_rows(&node, &mutation).await)
        .await;
    assert!(!inserted.has_errors(), "{:?}", inserted.errors);
    assert!(load_session_context_details(
        &gents_store::config_client::ConfigAccess::local_as(
            node.clone(),
            db.node_identity.did().parse().unwrap(),
        ),
        "did:key:z6Mkmuzzq2Ea9TgVB5EnaeY655fERuo15hrBtsL2oT3arco7",
        Some(PIN_FIXED_DID),
        "session-a",
        &missing_block_context
    )
    .await
    .unwrap()
    .is_none());
    for (offset, key, request_json, provenance_json) in [
        (
            2,
            "context-details-malformed-provenance",
            json!({"messages":[]}).to_string(),
            "not-json".to_string(),
        ),
        (
            3,
            "context-details-malformed-messages",
            json!({"messages":{}}).to_string(),
            json!({"admission":{"call_id":context.call_id}}).to_string(),
        ),
    ] {
        let mut malformed_context = context.clone();
        malformed_context.accounting.turn_index += offset;
        let mutation = format!(
            r#"mutation {{create_RenderedRequest(input: {{
                    capture_key:"{key}", request_doc_id:"{}", request_id:"{key}",
                    node_did:"did:key:z6Mkmuzzq2Ea9TgVB5EnaeY655fERuo15hrBtsL2oT3arco7", session_id:"session-a",
                    capture_scope:"inference.1", turn_index:{}, attempt:{},
                    capture_version:4, source:"openai_chat_completions",
                    request_json:"{}", provenance_json:"{}"
                }}) {{_docID}}}}"#,
            escape_graphql_string(doc),
            malformed_context.accounting.turn_index,
            malformed_context.accounting.attempt,
            escape_graphql_string(&single_block_capture(&node, &request_json).await),
            escape_graphql_string(&provenance_json),
        );
        let inserted = node
            .execute(&gents_store::test_support::filed_rows(&node, &mutation).await)
            .await;
        assert!(!inserted.has_errors(), "{:?}", inserted.errors);
        assert!(load_session_context_details(
            &gents_store::config_client::ConfigAccess::local_as(
                node.clone(),
                db.node_identity.did().parse().unwrap(),
            ),
            "did:key:z6Mkmuzzq2Ea9TgVB5EnaeY655fERuo15hrBtsL2oT3arco7",
            Some(PIN_FIXED_DID),
            "session-a",
            &malformed_context
        )
        .await
        .unwrap()
        .is_none());
    }
    context.call_id = "foreign-call".into();
    assert!(load_session_context_details(
        &gents_store::config_client::ConfigAccess::local_as(
            node.clone(),
            db.node_identity.did().parse().unwrap(),
        ),
        "did:key:z6Mkmuzzq2Ea9TgVB5EnaeY655fERuo15hrBtsL2oT3arco7",
        Some(PIN_FIXED_DID),
        "session-a",
        &context
    )
    .await
    .unwrap()
    .is_none());
}

#[nuclei::test]
async fn ui_accounting_separates_compaction_usage_from_current_context() {
    let db = seeded_node().await;
    let node = db.node.clone();
    let before = load_session_investigation(
        &gents_store::config_client::ConfigAccess::local_as(
            node.clone(),
            db.node_identity.did().parse().unwrap(),
        ),
        PIN_FIXED_DID,
        "session-a",
    )
    .await
    .unwrap();
    let response = node
        .execute(r#"{ AgentRequest(filter: {request_id: {_eq: "request-a-new"}}) {_docID} }"#)
        .await;
    let doc = response.data.as_ref().unwrap()["AgentRequest"][0]["_docID"]
        .as_str()
        .unwrap();
    for (id, kind, input, sequence) in [
        ("summarizer", "compaction", 9000, 2),
        ("reduced", "inference", 250, 3),
    ] {
        let mut accounting = before.latest_context.as_ref().unwrap().accounting.clone();
        accounting.estimated_input_tokens = input;
        let encoded = escape_graphql_string(&serde_json::to_string(&accounting).unwrap());
        let response = node.execute(&gents_store::test_support::filed_rows(&node, &format!(r#"mutation {{ create_InferenceCall(input: {{
                call_id: "{id}", call_kind: "{kind}", backend_id: "backend-a", call_state: "completed", call_seq: {sequence}, request_id: "request-a-new",
                request_doc_id: "{}", node_did: "did:key:z6Mkmuzzq2Ea9TgVB5EnaeY655fERuo15hrBtsL2oT3arco7", queued_at: "2026-06-04T12:00:00Z",
                prompt_tokens: 10, completion_tokens: 5, cached_input_tokens: 0, usage_completeness: "complete", context_accounting_json: "{encoded}"
            }}) {{_docID}} }}"#, escape_graphql_string(doc))).await).await;
        gents_store::graphql::ensure_no_errors(&response, "context generation fixture").unwrap();
        let observed = load_session_investigation(
            &gents_store::config_client::ConfigAccess::local_as(
                node.clone(),
                db.node_identity.did().parse().unwrap(),
            ),
            PIN_FIXED_DID,
            "session-a",
        )
        .await
        .unwrap();
        assert_eq!(
            observed
                .latest_context
                .as_ref()
                .unwrap()
                .accounting
                .estimated_input_tokens,
            if kind == "compaction" { 650 } else { 250 }
        );
        assert!(observed.token_usage.charged_tokens > before.token_usage.charged_tokens);
    }
}
