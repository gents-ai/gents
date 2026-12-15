use std::sync::Arc;

use defra_node::Node as EmbeddedNode;
use gents_loop::tool::{AdmittedClientContext, Tool as _, ToolCallEnvelope, ToolRequestContext};
use gents_protocol::row::QuestionRow;
use gents_protocol::schemas::QUESTION_NAME;
use gents_store::config_client::{ConfigAccess, NodePermission};
use gents_store::identity::NodeIdentity as _;
use gents_store::test_support::{fixture_agent, fixture_agent_access, fixture_root};
use serde_json::{json, Value};

use super::tool::{BLANK_TITLE, NOT_THE_ASKER, NO_ADDRESSEE, NO_REQUEST};
use super::{AskParams, AskTool, AskToolError};

pub(crate) const AGENT_NONCE: &str =
    "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

pub(crate) async fn test_node() -> Arc<EmbeddedNode> {
    let root = fixture_root();
    let db = gents_store::test_support::TestStore::start_as(
        "question",
        root.did(),
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = db.node.clone();
    let root_access = ConfigAccess::local_as(node.clone(), identity::Did::new(root.did()).unwrap());
    let agent = identity::Did::new(fixture_agent(AGENT_NONCE).did()).unwrap();
    for permission in [
        NodePermission::DocumentRead,
        NodePermission::DocumentUpdate,
        NodePermission::CollectionGet,
        NodePermission::DacRelationAdd,
    ] {
        root_access
            .grant_node_permission(&agent, permission)
            .await
            .unwrap();
    }
    node
}

pub(crate) fn agent_access(node: &Arc<EmbeddedNode>) -> ConfigAccess {
    fixture_agent_access(node, AGENT_NONCE)
}

pub(crate) async fn person(node: &Arc<EmbeddedNode>) -> String {
    let did = gents_store::identity::KeyIdentity::generate()
        .unwrap()
        .did()
        .to_owned();
    let root = ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(fixture_root().did()).unwrap(),
    );
    for permission in [NodePermission::DocumentRead, NodePermission::CollectionGet] {
        root.grant_node_permission(&identity::Did::new(&did).unwrap(), permission)
            .await
            .unwrap();
    }
    did
}

pub(crate) fn client_request(signer: &str) -> ToolRequestContext {
    ToolRequestContext {
        request_id: "ask-request".into(),
        request_doc_id: "ask-request-doc".into(),
        node_did: fixture_root().did().to_owned(),
        agent_did: fixture_agent(AGENT_NONCE).did().to_owned(),
        session_id: "ask-session".into(),
        caused_by_source_doc_id: None,
        admitted_client: Some(AdmittedClientContext {
            signer_did: signer.to_owned(),
            request_doc_id: "ask-request-doc".into(),
            session_doc_id: "ask-session-doc".into(),
            agent_doc_id: "ask-agent-doc".into(),
        }),
    }
}

pub(crate) fn choice() -> AskParams {
    serde_json::from_value(json!({
        "title": "Release channel",
        "question": {
            "prompt": "Which channel ships first?",
            "options": [
                {"id": "beta", "label": "Beta"},
                {"id": "stable", "label": "Stable"}
            ]
        }
    }))
    .unwrap()
}

pub(crate) async fn questions_as(access: &ConfigAccess) -> Vec<QuestionRow> {
    let query = {
        use gents_protocol::document_query::{fields::question as fields, Query, Selection};
        Query::select(Selection::all().field(fields::DOC_ID)).render()
    };
    let response = access.read(&query).await.unwrap();
    serde_json::from_value(response["data"][QUESTION_NAME].clone()).unwrap()
}

#[nuclei::test]
async fn ask_files_a_question_and_stamps_the_recipient() {
    let node = test_node().await;
    let tool = AskTool::new(node.clone(), agent_access(&node));
    let signer = person(&node).await;
    let request = client_request(&signer);

    let receipt: Value = serde_json::from_str(
        &tool
            .call_with_request(choice(), &ToolCallEnvelope::default(), &request)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(receipt["outcome"], "asked");
    let doc_id = receipt["question"]["doc_id"].as_str().unwrap().to_owned();

    let addressee = ConfigAccess::local_as(node.clone(), identity::Did::new(&signer).unwrap());
    let [row] = questions_as(&addressee).await.try_into().unwrap();
    assert_eq!(row.doc_id, doc_id);
    assert_eq!(row.addressee_did, signer);
    assert_eq!(row.asker_did, request.agent_did);
    assert_eq!(
        row.reply_agent_did.as_deref(),
        Some(request.agent_did.as_str())
    );
    assert_eq!(row.node_did, request.node_did);
    assert_eq!(row.session_id.as_deref(), Some("ask-session"));
    assert_eq!(row.request_id.as_deref(), Some("ask-request"));
    assert_eq!(row.status, "open");
    assert_eq!(row.title, "Release channel");

    let outsider = ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(person(&node).await).unwrap(),
    );
    assert!(questions_as(&outsider).await.is_empty());

    let again: Value = serde_json::from_str(
        &tool
            .call_with_request(choice(), &ToolCallEnvelope::default(), &request)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(again["outcome"], "already_asked");
    assert_eq!(again["question"]["doc_id"], doc_id.as_str());
    assert_eq!(questions_as(&agent_access(&node)).await.len(), 1);
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn ask_without_anyone_to_ask_files_nothing() {
    let node = test_node().await;
    let tool = AskTool::new(node.clone(), agent_access(&node));
    let mut request = client_request(&person(&node).await);
    request.admitted_client = None;
    let error = tool
        .call_with_request(choice(), &ToolCallEnvelope::default(), &request)
        .await
        .unwrap_err();
    assert_refused(&error, NO_ADDRESSEE);
    assert!(questions_as(&agent_access(&node)).await.is_empty());
    node.shutdown().await.expect("shut down test node");
}

fn assert_refused(error: &AskToolError, reason: &str) {
    assert!(
        matches!(error, AskToolError::Refused(refused) if refused == reason),
        "{error:?}"
    );
}

#[nuclei::test]
async fn ask_refuses_a_blank_title() {
    let node = test_node().await;
    let tool = AskTool::new(node.clone(), agent_access(&node));
    let request = client_request(&person(&node).await);
    let mut params = choice();
    params.title = " \t".into();
    let error = tool
        .call_with_request(params, &ToolCallEnvelope::default(), &request)
        .await
        .unwrap_err();
    assert_refused(&error, BLANK_TITLE);
    assert!(questions_as(&agent_access(&node)).await.is_empty());
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn ask_refuses_to_file_as_anyone_but_the_requests_agent() {
    let node = test_node().await;
    let signer = person(&node).await;
    let other = ConfigAccess::local_as(node.clone(), identity::Did::new(&signer).unwrap());
    let tool = AskTool::new(node.clone(), other);
    let error = tool
        .call_with_request(
            choice(),
            &ToolCallEnvelope::default(),
            &client_request(&signer),
        )
        .await
        .unwrap_err();
    assert_refused(&error, NOT_THE_ASKER);
    assert!(questions_as(&agent_access(&node)).await.is_empty());
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn ask_refuses_a_call_outside_an_admitted_request() {
    let node = test_node().await;
    let tool = AskTool::new(node.clone(), agent_access(&node));
    let error = tool
        .call(choice(), &ToolCallEnvelope::default())
        .await
        .unwrap_err();
    assert_refused(&error, NO_REQUEST);
    assert!(questions_as(&agent_access(&node)).await.is_empty());
    node.shutdown().await.expect("shut down test node");
}
