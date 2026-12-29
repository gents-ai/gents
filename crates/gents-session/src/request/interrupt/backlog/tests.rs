use gents_lean_vocab::families::request_backlog_stop_backlog_stop as family;
use gents_protocol::operations::request::{BacklogStopInput, RequestOperationError};
use gents_store::test_support::paused_transaction::PausedTransaction;

use super::*;
use crate::operations::request::stop_backlog as stop;
use crate::request::lifecycle::ClaimOutcome;
use crate::test_support::{AgentHome, ClaimedRequest, ScopedWatcherFixture, Stage};

#[test]
fn stop_step_matches_lean() {
    gents_lean_vocab::families::request_backlog_stop_step::replay(
        |input: &gents_lean_vocab::families::request_backlog_stop_step::Input<
            RequestLifecycleState,
        >| stop_step(input.request_state),
    );
}

fn trigger(id: u64) -> String {
    format!("trigger-{id}")
}

/// A refused row has no logical identity, which its stop cannot do without.
async fn seed(fixture: &ScopedWatcherFixture, rows: &[family::StoredRow<String>]) -> Vec<String> {
    let mut opened = std::collections::BTreeSet::new();
    let mut docs = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let session = format!("session-{}", row.session);
        let agent = usize::try_from(row.agent).unwrap() - 1;
        let mut input = fixture.request_input(&format!("request-{index}"), &session);
        input["lifecycle_state"] = row.state.as_str().into();
        input["created_at"] = format!("2026-03-12T00:00:{index:02}Z").into();
        if row.fired {
            input["execution_origin"] = if row.scheduled {
                "scheduled"
            } else {
                "interactive"
            }
            .into();
            input["caused_by_trigger_kind"] = "event".into();
            input["caused_by_trigger_id"] = trigger(row.trigger).into();
        }
        if row.refuses {
            input.as_object_mut().unwrap().remove("request_id");
        }
        if row.opened && opened.insert(row.session) {
            crate::test_support::create_agent_owned_session(
                &fixture.accesses[agent],
                &fixture.node_did,
                &session,
                None,
            )
            .await;
        }
        docs.push(fixture.create_request_for_index(agent, input).await);
    }
    docs
}

/// Each run is a separate call that carries nothing over from the last, as
/// after a cancel or a restart.
#[nuclei::test]
async fn a_backlog_stops_a_bounded_run_at_a_time_and_opens_no_session() {
    for case in family::cases::<String>() {
        let fixture = ScopedWatcherFixture::with_agent_count(2).await;
        let docs = seed(&fixture, &case.input.rows).await;
        let sessions_before = fixture
            .client_access
            .execute("{ AgentSession { _docID observation } }")
            .await
            .unwrap()["data"]["AgentSession"]
            .clone();
        let mut runs = Vec::new();
        for limit in &case.input.limits {
            let receipt = stop(
                &fixture.client_access,
                BacklogStopInput {
                    node_did: fixture.node_did.clone(),
                    trigger_id: case.input.trigger.map(trigger),
                    agent_did: case
                        .input
                        .agent
                        .map(|id| fixture.agents[id as usize - 1].did().to_owned()),
                    limit: *limit,
                },
            )
            .await
            .unwrap();
            let mut states = Vec::new();
            for (row, doc) in case.input.rows.iter().zip(&docs) {
                let stored = fixture
                    .request_row_for_index(row.agent as usize - 1, doc)
                    .await;
                states.push(stored["lifecycle_state"].as_str().unwrap().to_owned());
            }
            runs.push(family::Run {
                stopped: receipt.stopped,
                refused: receipt.refused.len() as u64,
                more: receipt.more,
                states,
            });
        }
        let sessions_after = fixture
            .client_access
            .execute("{ AgentSession { _docID observation } }")
            .await
            .unwrap()["data"]["AgentSession"]
            .clone();
        assert_eq!(sessions_after, sessions_before);
        let sessions = sessions_after.as_array().map_or(0, Vec::len) as u64;
        case.check(family::Output { runs, sessions });
        fixture.node.shutdown().await.unwrap();
    }
}

#[nuclei::test]
async fn a_stop_that_names_nothing_is_refused() {
    let fixture = ScopedWatcherFixture::new().await;
    let error = stop(
        &fixture.client_access,
        BacklogStopInput {
            node_did: fixture.node_did.clone(),
            trigger_id: Some(" ".to_owned()),
            agent_did: None,
            limit: 1,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(error, RequestOperationError::FieldRequired(_)));
    for limit in [0, u64::MAX] {
        let error = stop(
            &fixture.client_access,
            BacklogStopInput {
                node_did: fixture.node_did.clone(),
                trigger_id: Some(trigger(1)),
                agent_did: None,
                limit,
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(error, RequestOperationError::BacklogLimit(_)));
    }
    fixture.node.shutdown().await.unwrap();
}

/// The claim commits between the stop's read and its commit: the stop is
/// rebuilt from the claimed row and leaves the running request alone.
#[nuclei::test]
async fn a_request_claimed_while_it_is_stopped_keeps_running() {
    let home = AgentHome::start("backlog-stop-claim").await;
    let mut request = ClaimedRequest::client_signed(&home, &home.binding)
        .drive(Stage::Admitted)
        .await;
    let mut stopping = PausedTransaction::before_commit(stop_pending(
        &request.agent_access,
        &request.doc_id,
        home.node_did(),
    ));
    assert!(stopping.advance().await);
    assert_eq!(
        request.lifecycle.claim_with_identity().await.unwrap(),
        ClaimOutcome::Claimed
    );
    assert_eq!(stopping.finish().await.unwrap(), StopStep::Leave);
    let interrupted = super::super::request_interrupted_at_by_doc_id_with_access(
        &request.agent_access,
        &request.doc_id,
    )
    .await
    .unwrap();
    assert_eq!(interrupted, None);
    home.store.node.shutdown().await.unwrap();
}
