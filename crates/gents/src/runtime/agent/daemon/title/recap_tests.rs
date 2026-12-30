use gents_loop::test_support::scripted_provider::{Dispatch, Reply, ScriptedProvider};
use gents_protocol::request_admission::RequestPurpose;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::session::SessionRecap;
use gents_session::request::lifecycle::{ClaimOutcome, RequestLifecycle};
use gents_session::session::{self, RecapNeed};
use gents_store::test_support::read_when_changed;
use nuclei::sync::watch;
use std::time::Duration;

use super::owned_tests::TitleFixture;
use gents_protocol::row::AgentRequest;

const REPLY: &str = "The parser is fixed.";
const RECAP: &str = "Parser fixed. Next, say whether to ship.";
const OLD_RECAP: &str = "Parser work started.";

fn is_recap_call(dispatch: &Dispatch) -> bool {
    serde_json::to_string(&dispatch.request.chat_history)
        .unwrap()
        .contains("Write the new status.")
}

/// Answers the turn with [`REPLY`] and the recap call with `recap`.
fn provider(recap: impl Fn() -> Reply + Send + Sync + 'static) -> ScriptedProvider {
    ScriptedProvider::responding(move |dispatch| {
        if is_recap_call(dispatch) {
            recap()
        } else {
            Reply::text(REPLY)
        }
    })
    .capturing_openai("scripted")
}

async fn recap_need(fixture: &TitleFixture) -> RecapNeed {
    session::session_recap_need(&fixture.agent_access(), &fixture.parent)
        .await
        .unwrap()
}

async fn stored_recap(fixture: &TitleFixture) -> Option<SessionRecap> {
    match recap_need(fixture).await {
        RecapNeed::Needed { previous } => previous,
        other => panic!("the completed turn should still need its recap: {other:?}"),
    }
}

async fn recap_requests(fixture: &TitleFixture) -> Vec<serde_json::Value> {
    let session = gents_store::graphql::escape_graphql_string(&fixture.parent.session_id);
    let purpose = gents_store::graphql::escape_graphql_string(RequestPurpose::Recap.as_str());
    let response = fixture
        .agent_access()
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ session_id: {{ _eq: "{session}" }}, purpose: {{ _eq: "{purpose}" }} }}) {{ _docID lifecycle_state caused_by_parent_request_id }} }}"#
        ))
        .await
        .unwrap();
    response["data"]["AgentRequest"].as_array().unwrap().clone()
}

async fn turn_state(fixture: &TitleFixture) -> RequestLifecycleState {
    let doc = gents_store::graphql::escape_graphql_string(&fixture.parent.doc_id);
    let response = fixture
        .agent_access()
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{doc}" }} }}, limit: 1) {{ lifecycle_state }} }}"#
        ))
        .await
        .unwrap();
    serde_json::from_value(response["data"]["AgentRequest"][0]["lifecycle_state"].clone()).unwrap()
}

/// Runs the parent turn through the daemon, which queues its recap request.
async fn complete_turn_and_load_recap_request(
    fixture: &TitleFixture,
    provider: ScriptedProvider,
) -> AgentRequest {
    let (mut daemon, _dispatch, _receiver, _snapshot, _status, status_owner) =
        fixture.start_ready_daemon_parts(provider, false).await;
    let (_shutdown, rx) = watch::channel(false);
    daemon
        .process_request(fixture.parent.clone(), rx)
        .await
        .expect("the turn completes");
    assert_eq!(turn_state(fixture).await, RequestLifecycleState::Completed);
    assert_eq!(
        recap_need(fixture).await,
        RecapNeed::Needed { previous: None }
    );
    let doc_id = read_when_changed(
        &fixture.node,
        "AgentRequest",
        "the finished turn queues its recap",
        async || {
            recap_requests(fixture)
                .await
                .first()
                .map(|row| row["_docID"].as_str().unwrap().to_owned())
                .ok_or("no recap request yet")
        },
    )
    .await;
    status_owner.close().await.unwrap();
    gents_session::request::admission::load_request_for_admission_test_as(
        &fixture.node,
        &doc_id,
        &fixture.agent_config.agent_did,
    )
    .await
    .unwrap()
}

#[nuclei::test]
async fn a_completed_turn_gets_a_recap_stored_against_its_request() {
    let fixture = TitleFixture::new().await;
    let provider = provider(|| Reply::text(format!("  {RECAP}\n")));
    let calls = provider.clone();
    let recap_request = complete_turn_and_load_recap_request(&fixture, provider.clone()).await;
    assert_eq!(recap_request.purpose, RequestPurpose::Recap);
    assert_eq!(
        recap_request.caused_by_parent_request_id.as_deref(),
        Some(fixture.parent.request_id.as_str())
    );
    assert_eq!(
        stored_recap(&fixture).await,
        None,
        "no recap before it runs"
    );

    let (_shutdown, rx) = watch::channel(false);
    fixture
        .task(provider, true)
        .run(recap_request, rx)
        .await
        .expect("the recap request runs");

    let recap = stored_recap(&fixture).await.expect("the recap is stored");
    assert_eq!(recap.text, RECAP);
    assert_eq!(recap.request_id, fixture.parent.request_id);
    chrono::DateTime::parse_from_rfc3339(&recap.at).expect("an RFC3339 timestamp");
    let call = calls
        .records()
        .into_iter()
        .map(|record| record.dispatch)
        .find(is_recap_call)
        .expect("the model was asked for a recap");
    let seen = serde_json::to_string(&call.request.chat_history).unwrap();
    assert!(
        seen.contains(REPLY) && seen.contains("explain the request"),
        "{seen}"
    );
    assert!(seen.contains("Previous status:\\nnone"), "{seen}");
}

#[nuclei::test]
async fn a_failed_recap_call_keeps_the_old_recap_and_the_turn() {
    let fixture = TitleFixture::new().await;
    let provider = provider(|| Reply::provider_error("recap backend is down"));
    let recap_request = complete_turn_and_load_recap_request(&fixture, provider.clone()).await;
    let at = "2030-01-01T00:00:00Z";
    assert!(session::update_session_recap_with_source(
        &fixture.agent_access(),
        &fixture.parent,
        OLD_RECAP,
        at,
    )
    .await
    .unwrap());

    let (_shutdown, rx) = watch::channel(false);
    let outcome = fixture.task(provider, true).run(recap_request, rx).await;

    assert!(outcome.is_err(), "the failed recap call is reported");
    let kept = stored_recap(&fixture).await.expect("the old recap stays");
    assert_eq!((kept.text.as_str(), kept.at.as_str()), (OLD_RECAP, at));
    assert_eq!(turn_state(&fixture).await, RequestLifecycleState::Completed);
}

#[nuclei::test]
async fn a_turn_without_a_visible_reply_queues_no_recap() {
    let fixture = TitleFixture::new().await;
    let mut lifecycle = RequestLifecycle::new_with_execution_binding(
        fixture.node.clone(),
        fixture.parent.clone(),
        fixture.agent_config.deadline_duration.as_secs(),
        gents_session::request::lifecycle::ExecutionOrigin::Interactive,
        fixture.agent_config.backend_id.clone().unwrap_or_default(),
    );
    lifecycle
        .bind_managed_agent(fixture.agent_config.agent_identity.as_ref())
        .unwrap();
    assert_eq!(
        lifecycle.claim_with_identity().await.unwrap(),
        ClaimOutcome::Claimed
    );
    let writer = gents_session::request::streaming::DefraStreamWriter::new_managed(
        fixture.node.clone(),
        fixture.agent_config.agent_identity.as_ref(),
        Duration::ZERO,
    )
    .unwrap();
    lifecycle.begin_owned_execution(&writer).await.unwrap();
    assert_eq!(
        lifecycle
            .terminalize_owned(
                gents_session::request::lifecycle::RequestTerminalOutcome::Completed,
                gents_protocol::output::TerminalOutput::NoMessage,
                None,
            )
            .await
            .unwrap(),
        gents_session::request::lifecycle::TerminalizeResult::Won
    );
    assert_eq!(turn_state(&fixture).await, RequestLifecycleState::Completed);
    assert_eq!(recap_need(&fixture).await, RecapNeed::NoVisibleReply);

    let queued = super::recap::request_recap(
        &fixture.node,
        fixture.agent_config.agent_identity.as_ref(),
        &fixture.parent,
    )
    .await
    .unwrap();

    assert!(!queued);
    assert_eq!(
        recap_requests(&fixture).await,
        Vec::<serde_json::Value>::new()
    );
}
