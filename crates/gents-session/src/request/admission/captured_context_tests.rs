use gents_protocol::request_admission::{
    AgentRequestAdmissionRecord, AgentRequestCreate, RequestPurpose, RequestScope,
};
use gents_protocol::request_input::RequestInput;
use gents_store::config_client::ConfigAccess;
use gents_store::identity::{KeyIdentity, NodeIdentity};

#[nuclei::test]
async fn generated_captures_use_signed_storage_and_fresh_admission() {
    let temp = tempfile::tempdir().unwrap();
    let user = KeyIdentity::load_or_create(temp.path().join("user.key"), None).unwrap();
    let node_db = gents_store::test_support::TestStore::start(
        "generated-captures-use-signed-storage-an",
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = node_db.node.clone();
    let identity = gents_store::test_support::held_runtime_identity(node_db.node_identity.did());
    let owner = gents_store::graphql::escape_graphql_string(identity.did());
    let binding = gents_store::identity::provision_agent_identity(&identity).unwrap();
    let agent_identity =
        gents_store::identity::resolve_agent_identity(&identity, &binding).unwrap();
    let agent = gents_store::graphql::escape_graphql_string(&binding.agent_did);
    let nonce = gents_store::graphql::escape_graphql_string(&binding.creation_nonce);
    // The runtime owns this fixture's Node, Agent and session setup; the
    // requester only appears as the session's user and signs nothing here.
    let access = ConfigAccess::local_as(node.clone(), identity::Did::new(identity.did()).unwrap());
    let node_response = access
        .write(
            "test.capture.node",
            &format!(
                r#"mutation {{ create_Node(input: {{ node_did: "{owner}" }}) {{ _docID }} }}"#
            ),
        )
        .await
        .unwrap();
    let node_doc = gents_store::graphql::created_doc_id(&node_response, "Node").unwrap();
    let mut agent_doc = None;
    let mut context_doc = None;
    for mutation in [
        format!(
            r#"mutation {{ create_AgentContext(input: {{ context_id: "context", node_did: "{owner}" }}) {{ _docID }} }}"#
        ),
        format!(
            r#"mutation {{ create_Agent(input: {{ agent_did: "{agent}", creation_nonce: "{nonce}", node_did: "{owner}", context_id: "context", inference_profile_id: "inference", enabled: true }}) {{ _docID }} }}"#
        ),
    ] {
        let response = access.write("test.capture.setup", &mutation).await.unwrap();
        if mutation.contains("create_Agent(input:") {
            agent_doc = Some(gents_store::graphql::created_doc_id(&response, "Agent").unwrap());
        } else {
            context_doc =
                Some(gents_store::graphql::created_doc_id(&response, "AgentContext").unwrap());
        }
    }
    let agent_doc = agent_doc.unwrap();
    let context_doc = context_doc.unwrap();
    access
        .add_actor_relationship(
            "Node",
            &node_doc,
            "runtime_reader",
            &identity::Did::new(identity.did()).unwrap(),
        )
        .await
        .unwrap();
    access
        .add_resource_relationship("Agent", &agent_doc, "parent", "nodes", &node_doc)
        .await
        .unwrap();
    access
        .add_actor_relationship(
            "Agent",
            &agent_doc,
            "executor",
            &identity::Did::new(&binding.agent_did).unwrap(),
        )
        .await
        .unwrap();
    // Desired-state publication grants an Agent's selected context to its
    // executor; admission reads that context as the Agent.
    access
        .transact_write("test.capture.context_selection", |txn| {
            let (context_doc, agent_doc) = (&context_doc, &agent_doc);
            Box::pin(async move {
                txn.add_entity_set_relationship(
                    "AgentContext",
                    context_doc,
                    "selected_by",
                    "agents",
                    agent_doc,
                    "executor",
                )
                .await
            })
        })
        .await
        .unwrap();
    access
        .transact_write("test.capture.session", |txn| {
            Box::pin(async {
                crate::session::ensure_session_in_txn(
                    txn,
                    crate::session::NewAgentSession {
                        session_id: "capture-session",
                        node_did: identity.did(),
                        agent_did: &binding.agent_did,
                        requester_did: Some(user.did()),
                        title: None,
                        provenance: None,
                        created_at: "2026-10-20T00:00:00Z",
                    },
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();
    let session_doc = access
        .transact_readonly("test.capture.session_document", |txn| {
            Box::pin(async {
                gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
                    txn,
                    identity.did(),
                    "capture-session",
                )
                .await
            })
        })
        .await
        .unwrap()
        .unwrap()
        .doc_id;
    crate::session::grant_created_session_relationships(
        &access,
        &session_doc,
        &agent_doc,
        &binding.agent_did,
    )
    .await
    .unwrap();
    for (index, case) in
        gents_lean_vocab::families::request_input_contracts_admitted_capture::cases()
            .into_iter()
            .enumerate()
    {
        let input: RequestInput = gents_lean_vocab::production_request_input(&case.input.input);
        let name = &case.input.name;
        let mut create = AgentRequestCreate::base(
            RequestPurpose::Normal,
            format!("capture-{index}"),
            RequestScope::new(
                identity.did(),
                &binding.agent_did,
                &binding.agent_did,
                "capture-session",
            ),
            "Captured source",
            "interactive",
            "2026-10-20T00:00:00Z",
            AgentRequestAdmissionRecord::local_self(&binding.agent_did),
        );
        create.session_doc_id = Some(session_doc.clone());
        create.agent_doc_id = Some(agent_doc.clone());
        create.input = input;
        crate::request::admission::sign_agent_request_create(agent_identity.as_ref(), &mut create)
            .await
            .unwrap();
        let response = access
            .write(
                "test.capture.request",
                &gents_store::test_support::filed_rows_as(
                    &access,
                    &create.graphql_mutation().unwrap(),
                )
                .await,
            )
            .await
            .unwrap();
        let documents = gents_store::graphql::mutation_documents(&response, "create_AgentRequest")
            .unwrap()
            .unwrap();
        assert_eq!(documents.len(), 1);
        let doc = documents[0]["_docID"].as_str().unwrap().to_owned();
        access
            .add_resource_relationship("AgentRequest", &doc, "parent", "agents", &agent_doc)
            .await
            .unwrap();
        access
            .add_resource_relationship("AgentRequest", &doc, "session", "sessions", &session_doc)
            .await
            .unwrap();
        access
            .add_actor_relationship(
                "AgentRequest",
                &doc,
                "working_agent",
                &identity::Did::new(&binding.agent_did).unwrap(),
            )
            .await
            .unwrap();
        access.write("test.capture.request_relationships", &format!(
            r#"mutation {{ update_AgentRequest(docID: "{}", input: {{ relationships_pending: false }}) {{ _docID }} }}"#,
            gents_store::graphql::escape_graphql_string(&doc),
        )).await.unwrap();
        let request = super::load_request_for_admission_test(&node, &doc)
            .await
            .unwrap();
        let result = super::verify_fresh_local_self_request(
            &node,
            &identity,
            &request,
            &binding.agent_did,
            None,
        )
        .await;
        let accepted = result.is_ok();
        let stored = access
            .execute(&format!(
                r#"{{ AgentRequest(filter: {{_docID: {{_eq: "{}"}}}}) {{ {} }} }}"#,
                gents_store::graphql::escape_graphql_string(&doc),
                gents_protocol::request_admission::SIGNED_REQUEST_FIELDS,
            ))
            .await
            .unwrap();
        let mut row: gents_protocol::row::AgentRequestRow =
            serde_json::from_value(stored["data"]["AgentRequest"][0].clone()).unwrap();
        gents_store::identity::request_receipt::verify_request_receipt_signature(&row).unwrap();
        row.input.as_mut().unwrap().captured_context[0]
            .content
            .push('!');
        assert!(
            gents_store::identity::request_receipt::verify_request_receipt_signature(&row).is_err(),
            "{name}"
        );
        case.check(
            gents_lean_vocab::families::request_input_contracts_admitted_capture::Admission {
                accepted,
            },
        );
    }
    node.shutdown().await.expect("shut down test node");
}
