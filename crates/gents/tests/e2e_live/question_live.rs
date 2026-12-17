use gents_documents::Tools;
use gents_protocol::operations::question::{QuestionListInput, QuestionListScope, QuestionView};
use gents_protocol::operations::request::{DeliveryChoice, MessageSendInput};
use gents_protocol::question::QuestionResponse;
use gents_protocol::request_input::RequestInput;
use gents_session::operations::question;
use serde_json::json;

use crate::support::agent_requests::{submit_user_request, RequestActors};
use crate::support::live_inference::{
    bind_target, boot_live_agent, live_target, terminal_assistant_answer, wait_for_request_terminal,
};
use crate::support::trial_store;
use gents_store::test_support::TestStore;

const SESSION: &str = "live-question-session";
const REQUEST: &str = "live-question-request";

async fn configure(db: &TestStore) -> RequestActors {
    let target = live_target().await;
    let actors = bind_target(db, &target).await;
    crate::support::fixtures::configure_agent_tools_as(
        &actors.fixture.access,
        actors.node_did(),
        actors.agent_did(),
        Some("Follow the user's requested tool call exactly. Once it succeeds, end your turn without calling it again. When a decision on your question arrives, acknowledge it briefly.".into()),
        Tools {
            node_did: actors.node_did().into(),
            tools_id: "live-question-tools".into(),
            ..Default::default()
        },
        Vec::new(),
    )
    .await;
    actors
}

async fn ask(actors: &RequestActors, title: &str, asked: serde_json::Value) -> QuestionView {
    let args = json!({"title": title, "question": asked});
    submit_user_request(
        actors.node_did(),
        &actors.fixture,
        SESSION,
        REQUEST,
        &format!("Call ask with exactly these arguments: {args}. Then end your turn."),
        Default::default(),
    )
    .await;
    assert_eq!(
        wait_for_request_terminal(&actors.fixture.access, REQUEST).await,
        "completed"
    );
    let listed = question::list(
        &actors.fixture.access,
        &QuestionListInput {
            node_did: actors.node_did().into(),
            scope: QuestionListScope::Open,
            limit: 10,
        },
    )
    .await
    .unwrap();
    let [asked] = listed.as_slice() else {
        panic!("expected the asked question: {listed:?}")
    };
    assert_eq!(asked.title, title);
    assert_eq!(asked.request_id.as_deref(), Some(REQUEST));
    asked.clone()
}

async fn answer(
    actors: &RequestActors,
    asked: &QuestionView,
    response: QuestionResponse,
    request_id: &str,
) -> String {
    let reply = question::prepare_reply(asked, response).unwrap();
    let sent = gents::operations::request::send(
        &actors.fixture.access,
        &actors.fixture.user,
        MessageSendInput {
            node_did: reply.node_did,
            session_id: Some(reply.session_id),
            agent_did: Some(reply.agent_did),
            request_id: Some(request_id.into()),
            content: reply.content,
            input: RequestInput {
                question_reply: Some(reply.question_reply),
                ..Default::default()
            },
            mailbox_item_id: Some(reply.question_doc_id),
            delivery: DeliveryChoice::Queue,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    sent.request_doc_id
}

#[nuclei::test(threads = 2)]
async fn an_optional_question_skip_reaches_the_asking_session() {
    let db = trial_store("live-question-skip").await;
    let actors = configure(&db).await;
    let runtime = boot_live_agent(&db, db.node_identity.clone())
        .await
        .unwrap();
    let asked = ask(
        &actors,
        "Release",
        json!({"prompt": "Ship the release?", "options": [
            {"id": "yes", "label": "yes"}, {"id": "no", "label": "no"}
        ], "allow_free_text": true, "optional": true}),
    )
    .await;
    let skip = QuestionResponse {
        skip: true,
        ..Default::default()
    };
    let reply = answer(&actors, &asked, skip, "live-question-reply").await;
    assert_eq!(
        wait_for_request_terminal(&actors.fixture.access, "live-question-reply").await,
        "completed"
    );
    let answered = question::get(&actors.fixture.access, &asked.doc_id)
        .await
        .unwrap();
    assert_eq!(answered.status, "answered");
    let recorded = answered.answer.expect("the skip is the question's answer");
    assert!(recorded.response.skip);
    assert_eq!(
        recorded.reply_request_doc_id.as_deref(),
        Some(reply.as_str())
    );
    assert!(
        !terminal_assistant_answer(&actors.fixture.access, "live-question-reply")
            .await
            .trim()
            .is_empty()
    );
    runtime.shutdown().await;
}

#[nuclei::test(threads = 2)]
async fn a_question_answered_while_its_session_is_busy_is_queued_behind_the_turn() {
    let db = trial_store("live-question-busy").await;
    let actors = configure(&db).await;
    let runtime = boot_live_agent(&db, db.node_identity.clone())
        .await
        .unwrap();
    let asked = ask(
        &actors,
        "Continue",
        json!({"prompt": "Continue?", "options": [
            {"id": "yes", "label": "yes"}, {"id": "no", "label": "no"}
        ], "optional": true}),
    )
    .await;
    runtime.shutdown().await;
    let target = live_target().await;
    let (runtime, held) = super::queued_user_messages::boot_held_turn(&db, &actors, &target).await;
    submit_user_request(
        actors.node_did(),
        &actors.fixture,
        SESSION,
        "live-question-busy-turn",
        "Call hold_turn now. After it returns, acknowledge briefly.",
        Default::default(),
    )
    .await;
    held.wait().await;
    let yes = QuestionResponse {
        option_ids: vec!["yes".into()],
        ..Default::default()
    };
    let reply = answer(&actors, &asked, yes, "live-question-busy-reply").await;
    let rows = actors.fixture.access.execute(r#"{ AgentRequest(filter: {request_id: {_eq: "live-question-busy-reply"}}) {_docID lifecycle_state} }"#).await.unwrap();
    assert_eq!(
        rows["data"]["AgentRequest"][0]["lifecycle_state"],
        "pending"
    );
    held.release();
    for id in ["live-question-busy-turn", "live-question-busy-reply"] {
        assert_eq!(
            wait_for_request_terminal(&actors.fixture.access, id).await,
            "completed"
        );
    }
    let answered = question::get(&actors.fixture.access, &asked.doc_id)
        .await
        .unwrap();
    assert_eq!(answered.status, "answered");
    assert_eq!(
        answered
            .answer
            .and_then(|recorded| recorded.reply_request_doc_id),
        Some(reply)
    );
    runtime.shutdown().await;
}
