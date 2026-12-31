use std::sync::Arc;

use defra_node::Node as EmbeddedNode;
use gents_loop::tool::{AdmittedClientContext, Tool as _, ToolCallEnvelope, ToolRequestContext};
use gents_protocol::row::QuestionRow;
use gents_protocol::schemas::QUESTION_NAME;
use gents_store::config_client::{ConfigAccess, NodePermission};
use gents_store::identity::NodeIdentity as _;
use gents_store::test_support::{fixture_agent, fixture_agent_access, fixture_root};
use serde_json::{json, Value};

use super::tool::{BLANK_TITLE, NOT_THE_ASKER, NO_ADDRESSEE, NO_REQUEST, WITHHELD};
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
        withhold_ask: false,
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

fn free_text(prompt: &str) -> gents_protocol::question::Question {
    gents_protocol::question::Question {
        prompt: prompt.into(),
        options: Vec::new(),
        multi_select: false,
        allow_free_text: true,
        optional: false,
        recommended_order: None,
    }
}

fn filing<'a>(
    addressee: &'a str,
    title: &'a str,
    question: &'a gents_protocol::question::Question,
) -> super::FileQuestion<'a> {
    static ROOT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    super::FileQuestion {
        node_did: ROOT.get_or_init(|| fixture_root().did().to_owned()),
        addressee_did: addressee,
        session_id: "ask-session",
        request_id: "ask-request",
        request_doc_id: "ask-request-doc",
        title,
        question,
        occasion: None,
    }
}

async fn status_of(access: &ConfigAccess, doc_id: &str) -> String {
    questions_as(access)
        .await
        .into_iter()
        .find(|row| row.doc_id == doc_id)
        .map(|row| row.status)
        .unwrap()
}

#[nuclei::test]
async fn a_question_filed_for_a_stored_request_reaches_its_signer() {
    use crate::test_support::{AgentHome, ClaimedRequest, Stage};
    let home = AgentHome::start("question-file-request-doc").await;
    let claimed = ClaimedRequest::client_signed(&home.home, &home.binding)
        .drive(Stage::Claimed)
        .await;
    let addressee = super::addressee_for_request_doc(
        &home.store.node,
        &home.agent_access,
        &claimed.doc_id,
        home.node_did(),
        home.agent_did(),
    )
    .await
    .unwrap()
    .expect("a client-signed request has an addressee");
    assert_eq!(addressee, home.user.did());

    let question = free_text("Approve the deploy?");
    let file = || super::FileQuestion {
        node_did: home.node_did(),
        addressee_did: &addressee,
        session_id: "mcp-session",
        request_id: "mcp-request",
        request_doc_id: &claimed.doc_id,
        title: "wrasse/deploy_release: input required",
        question: &question,
        occasion: Some(super::Occasion {
            scope: "tool-call",
            ordinal: 1,
        }),
    };
    let (outcome, row) = super::file(&home.agent_access, file()).await.unwrap();
    assert_eq!(outcome, super::Filing::Asked);
    assert_eq!(row.asker_did, home.agent_did());
    assert_eq!(row.reply_agent_did.as_deref(), Some(home.agent_did()));
    assert_eq!(row.addressee_did, home.user.did());
    assert_eq!(row.status, "open");
    let [seen] = questions_as(&home.user_access).await.try_into().unwrap();
    assert_eq!(seen.doc_id, row.doc_id);

    let (again, same) = super::file(&home.agent_access, file()).await.unwrap();
    assert_eq!(again, super::Filing::AlreadyAsked);
    assert_eq!(same.doc_id, row.doc_id);

    let (next, other) = super::file(
        &home.agent_access,
        super::FileQuestion {
            occasion: Some(super::Occasion {
                scope: "tool-call",
                ordinal: 2,
            }),
            ..file()
        },
    )
    .await
    .unwrap();
    assert_eq!(next, super::Filing::Asked);
    assert_ne!(other.doc_id, row.doc_id);
    home.store
        .node
        .shutdown()
        .await
        .expect("shut down test node");
}

#[nuclei::test]
async fn the_asker_withdraws_an_open_question_once() {
    let node = test_node().await;
    let asker = agent_access(&node);
    let signer = person(&node).await;
    let question = free_text("Approve?");
    let (_, row) = super::file(&asker, filing(&signer, "Approval", &question))
        .await
        .unwrap();

    assert_eq!(
        super::withdraw(&asker, &row.doc_id).await.unwrap(),
        super::Withdrawal::Withdrawn
    );
    assert_eq!(status_of(&asker, &row.doc_id).await, "withdrawn");
    assert_eq!(
        super::withdraw(&asker, &row.doc_id).await.unwrap(),
        super::Withdrawal::Closed
    );
    assert_eq!(status_of(&asker, &row.doc_id).await, "withdrawn");
    node.shutdown().await.expect("shut down test node");
}

/// An MCP task that needs input files its question for the turn's own request,
/// so the open question holds that request's Goal like any required question,
/// and withdrawing it when the task moves on lets the Goal continue.
#[nuclei::test]
async fn an_open_mcp_input_question_holds_its_requests_goal_until_withdrawn() {
    use gents_protocol::request_lifecycle::RequestLifecycleState;
    use gents_protocol::row::AgentRequestRow;
    let node = test_node().await;
    let asker = agent_access(&node);
    let signer = person(&node).await;
    let question = free_text("Approve the deploy?");
    let (_, row) = super::file(
        &asker,
        super::FileQuestion {
            occasion: Some(super::Occasion {
                scope: "tool-call",
                ordinal: 1,
            }),
            ..filing(&signer, "wrasse/deploy_release: input required", &question)
        },
    )
    .await
    .unwrap();
    let parent = AgentRequestRow {
        doc_id: Some("parent-doc".into()),
        request_id: "ask-request".into(),
        node_did: Some(row.node_did.clone()),
        requester_did: Some(signer.clone()),
        agent_did: row.reply_agent_did.clone(),
        session_id: Some("ask-session".into()),
        lifecycle_state: Some(RequestLifecycleState::Completed),
        ..Default::default()
    };

    let held = super::awaiting_question_ids(&questions_as(&asker).await, &parent);
    assert_eq!(held, vec![row.doc_id.clone()]);

    super::withdraw(&asker, &row.doc_id).await.unwrap();
    let held = super::awaiting_question_ids(&questions_as(&asker).await, &parent);
    assert!(held.is_empty(), "{held:?}");
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn an_answered_question_is_left_answered() {
    let node = test_node().await;
    let asker = agent_access(&node);
    let signer = person(&node).await;
    let question = free_text("Approve?");
    let (_, row) = super::file(&asker, filing(&signer, "Approval", &question))
        .await
        .unwrap();
    let escaped = gents_store::graphql::escape_graphql_string(&row.doc_id);
    asker
        .write(
            "test.question.answered",
            &format!(
                r#"mutation {{ update_{QUESTION_NAME}(docID: "{escaped}", input: {{ status: "answered" }}) {{ _docID }} }}"#
            ),
        )
        .await
        .unwrap();

    assert_eq!(
        super::withdraw(&asker, &row.doc_id).await.unwrap(),
        super::Withdrawal::Closed
    );
    assert_eq!(status_of(&asker, &row.doc_id).await, "answered");
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn only_the_asker_withdraws() {
    let node = test_node().await;
    let asker = agent_access(&node);
    let signer = person(&node).await;
    let question = free_text("Approve?");
    let (_, row) = super::file(&asker, filing(&signer, "Approval", &question))
        .await
        .unwrap();

    let addressee = ConfigAccess::local_as(node.clone(), identity::Did::new(&signer).unwrap());
    let outsider = ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(person(&node).await).unwrap(),
    );
    for other in [&addressee, &outsider] {
        assert!(super::withdraw(other, &row.doc_id).await.is_err());
    }
    assert_eq!(status_of(&asker, &row.doc_id).await, "open");
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn withdrawing_one_scope_leaves_a_sibling_with_the_same_title_open() {
    let node = test_node().await;
    let asker = agent_access(&node);
    let signer = person(&node).await;
    let question = free_text("Approve the deploy?");
    let title = "wrasse/deploy: input required";
    let filed_by = |scope: &'static str| super::FileQuestion {
        occasion: Some(super::Occasion { scope, ordinal: 1 }),
        ..filing(&signer, title, &question)
    };
    let (_, recovered) = super::file(&asker, filed_by("call-1")).await.unwrap();
    let (_, sibling) = super::file(&asker, filed_by("call-2")).await.unwrap();
    let (_, asked) = super::file(&asker, filing(&signer, title, &question))
        .await
        .unwrap();

    assert_eq!(
        super::withdraw_open(&asker, "ask-request", "call-1")
            .await
            .unwrap(),
        1
    );
    assert_eq!(status_of(&asker, &recovered.doc_id).await, "withdrawn");
    assert_eq!(status_of(&asker, &sibling.doc_id).await, "open");
    assert_eq!(status_of(&asker, &asked.doc_id).await, "open");
    assert_eq!(
        super::withdraw_open(&asker, "ask-request", "call-1")
            .await
            .unwrap(),
        0
    );
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn ask_refuses_when_withheld() {
    let node = test_node().await;
    let tool = AskTool::new(node.clone(), agent_access(&node));
    let mut request = client_request(&person(&node).await);
    request.withhold_ask = true;
    let error = tool
        .call_with_request(choice(), &ToolCallEnvelope::default(), &request)
        .await
        .unwrap_err();
    assert_refused(&error, WITHHELD);
    assert!(questions_as(&agent_access(&node)).await.is_empty());
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn question_key_scopes_by_session_and_request_doc() {
    let node = test_node().await;
    let asker = agent_access(&node);
    let signer = person(&node).await;
    let question = free_text("Approve the deploy?");
    let first = super::FileQuestion {
        session_id: "session-a",
        request_id: "shared-client-id",
        request_doc_id: "req-doc-a",
        ..filing(&signer, "Approval", &question)
    };
    let second = super::FileQuestion {
        session_id: "session-b",
        request_id: "shared-client-id",
        request_doc_id: "req-doc-b",
        ..filing(&signer, "Approval", &question)
    };
    let (outcome_a, row_a) = super::file(&asker, first).await.unwrap();
    let (outcome_b, row_b) = super::file(&asker, second).await.unwrap();
    assert_eq!(outcome_a, super::Filing::Asked);
    assert_eq!(outcome_b, super::Filing::Asked);
    assert_ne!(row_a.doc_id, row_b.doc_id);
    assert_ne!(row_a.question_key, row_b.question_key);
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn addressee_for_request_doc_returns_none_for_unclaimed_client_request() {
    use crate::test_support::{AgentHome, ClaimedRequest, Stage};
    let home = AgentHome::start("question-unclaimed-request-doc").await;
    let admitted = ClaimedRequest::client_signed(&home.home, &home.binding)
        .drive(Stage::Admitted)
        .await;
    let addressee = super::addressee_for_request_doc(
        &home.store.node,
        &home.agent_access,
        &admitted.doc_id,
        home.node_did(),
        home.agent_did(),
    )
    .await
    .unwrap();
    assert_eq!(addressee, None);
    home.store
        .node
        .shutdown()
        .await
        .expect("shut down test node");
}

#[nuclei::test]
async fn addressee_for_request_doc_returns_none_when_ask_is_withheld() {
    use crate::test_support::{AgentHome, ClaimedRequest, Stage};
    let home = AgentHome::start("question-withheld-request-doc").await;
    let claimed = ClaimedRequest::client_signed(&home.home, &home.binding)
        .input(gents_protocol::request_input::RequestInput {
            withhold_ask: true,
            ..Default::default()
        })
        .drive(Stage::Claimed)
        .await;
    let addressee = super::addressee_for_request_doc(
        &home.store.node,
        &home.agent_access,
        &claimed.doc_id,
        home.node_did(),
        home.agent_did(),
    )
    .await
    .unwrap();
    assert_eq!(addressee, None);
    home.store
        .node
        .shutdown()
        .await
        .expect("shut down test node");
}
