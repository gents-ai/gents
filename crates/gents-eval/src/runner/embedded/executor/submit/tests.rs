use super::*;
use crate::runner::cluster::in_process::EventSourcesReadyObserver;
use crate::runner::cluster::{InProcessNodeControl, NodeControl as _, NodeHandle};
use crate::runner::embedded::executor::close;
use crate::runner::embedded::executor::install::create_document;
use crate::runner::embedded::executor::install::install_schema;
use crate::runner::embedded::executor::tests::seed_trigger;
use crate::runner::embedded::executor::SETTLE_QUIET;
use crate::runner::embedded::home::{EmbeddedHome, RunningRuntime};
use crate::runner::executor::{FixtureDocument, TrialLocator};
use gents_automation::triggers::snapshot_observer::RuntimeSnapshotObserver;
use gents_store::config_client::GraphqlEndpoint;
use nuclei::sync::watch;
use serde_json::json;

#[nuclei::test]
async fn a_seed_wait_resolves_as_soon_as_reconciliation_reports_an_error() {
    let home = EmbeddedHome::create_temp("seed-reconcile-error")
        .await
        .unwrap();
    let (sender, ready) = watch::channel(None);
    let observer = EventSourcesReadyObserver(sender);
    let seed = FixtureDocument {
        collection: "MissingSeedCollection".into(),
        document: json!({"label": "not submitted"}),
        session_readers: Vec::new(),
        session_agent_owned: false,
        expired_client_request: false,
        node: None,
    };
    let stage = StageSpec {
        stage_id: "stage".into(),
        prompt: String::new(),
        seed: Some(seed),
        expect_fire: true,
        deadline_secs: Some(2),
        settle: false,
        continuation: None,
        review_previous: false,
        node: None,
        captures: Vec::new(),
    };
    let access = ConfigAccess::local(home.node.clone());
    let scope = TrialScopeHandle::new(TrialScope::new(home.did(), "seed-session"));
    let control = InProcessNodeControl::from_booted(home, running_runtime(), ready, None);
    let node = NodeHandle::new(
        GraphqlEndpoint::anonymous(control.graphql_url()),
        Box::new(control),
    );
    let error = {
        let waiting =
            seed_and_await_fire(&node, &access, "did:test:unselected", &scope, &stage, None);
        let mut waiting = std::pin::pin!(waiting);
        assert!(futures::poll!(waiting.as_mut()).is_pending());
        observer.on_event_sources_reconciled(1, "fixture", Err("missing seed collection"));
        let std::task::Poll::Ready(result) = futures::poll!(waiting.as_mut()) else {
            panic!("the reported reconciliation error did not end the seed wait");
        };
        result.unwrap_err()
    };
    assert!(
        error.to_string().contains("missing seed collection"),
        "{error:#}"
    );
    let _ = node.kill().await;
}

#[nuclei::test]
async fn a_seed_observation_reads_its_fired_request_beside_a_failed_fire() {
    let home = EmbeddedHome::create_temp("seed-observation-race")
        .await
        .unwrap();
    let access = ConfigAccess::local(home.node.clone());
    install_schema(&access, "type RaceSeed { label: String }")
        .await
        .unwrap();
    let doc_id = create_document(
        &access,
        "eval.test.seed_race",
        "RaceSeed",
        &json!({"label": "race"}),
        None,
    )
    .await
    .unwrap();
    let since = "2026-06-01T00:00:00Z";
    let mut scope = TrialScope::new(home.did(), "s-1");
    scope.trigger_ids.insert("seed-trigger".into());
    scope.seed_doc_ids.insert(doc_id.clone());
    let mut quiet = Quiet::default();
    let unfired = observe_seed(
        &access,
        &scope,
        since,
        &doc_id,
        false,
        &mut quiet,
        SETTLE_QUIET,
    )
    .await
    .unwrap();
    assert_eq!((unfired.fired, unfired.fires.failures), (None, vec![]));

    create_document(
        &access,
        "eval.test.seed_race_lineage",
        "AgentRequest",
        &gents_store::test_support::filed_input_as(
            &access,
            "AgentRequest",
            json!({
                "request_id": "fired",
                "node_did": home.did(),
                "requester_did": home.did(),
                "agent_did": "did:test:new-agent",
                "session_id": "s-1",
                "content": "x",
                "execution_origin": "event",
                "lifecycle_state": "completed",
                "created_at": "2026-01-01T00:00:00Z",
                "caused_by_trigger_id": "seed-trigger",
                "caused_by_source_doc_id": doc_id,
            }),
        )
        .await,
        None,
    )
    .await
    .unwrap();
    seed_trigger(
        &home,
        "seed-trigger",
        "error",
        Some("earlier attempt"),
        since,
    )
    .await;
    gents_automation::test_support::update_trigger_runtime_fields(
        &home.node,
        home.did(),
        "seed-trigger",
        gents_automation::test_support::TriggerRuntimeUpdate {
            last_fired_source_doc_id: Some(doc_id.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let seen = observe_seed(
        &access,
        &scope,
        since,
        &doc_id,
        true,
        &mut quiet,
        SETTLE_QUIET,
    )
    .await
    .unwrap();
    home.node.shutdown().await.expect("shutdown node");
    assert_eq!(
        seen.fired,
        Some(("fired".to_owned(), Some("seed-trigger".to_owned())))
    );
    assert_eq!(seen.fires.failures, [FireFailure::Error]);
    assert_eq!(
        seen.fires.detail.as_deref(),
        Some("trigger seed-trigger error: earlier attempt")
    );
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum SeedAction {
    Wait,
    Observe,
    Pass,
    Fail,
}

#[test]
fn generated_seed_steps_match_lean() {
    gents_lean_vocab::families::eval_seed_steps::replay::<FireFailure, OutcomeKind, SeedAction>(
        |input| {
            let (action, kind) = match seed_step(&SeedObservation {
                expect_fire: input.expect_fire,
                observable: input.observable,
                fired: input.fired,
                failures: input.failures.clone(),
                quiet: input.quiet,
                window_ended: input.window_ended,
            }) {
                SeedStep::Wait => (SeedAction::Wait, None),
                SeedStep::Observe => (SeedAction::Observe, None),
                SeedStep::Pass => (SeedAction::Pass, None),
                SeedStep::Fail(kind) => (SeedAction::Fail, Some(kind)),
            };
            gents_lean_vocab::families::eval_seed_steps::SeedStep { action, kind }
        },
    );
}

fn running_runtime() -> RunningRuntime {
    RunningRuntime {
        shutdown: watch::channel(false).0,
        handle: nuclei::spawn(std::future::pending::<anyhow::Result<()>>()),
        node_did: String::new(),
    }
}

#[nuclei::test]
async fn a_followup_stage_submission_binds_goal_assignment_from_the_verified_observation() {
    let dir = tempfile::tempdir().unwrap();
    let (home, spec, agent_did) =
        crate::runner::embedded::executor::tests::configured_trial(dir.path(), "submit-goal-bind")
            .await;
    let locator = TrialLocator {
        trial_node_did: home.did().to_owned(),
        peer_node_dids: Vec::new(),
        session_id: "goal-stage-session".into(),
        home_hint: None,
    };
    let stage = StageSpec {
        stage_id: "stage".into(),
        prompt: "work on the goal".into(),
        seed: None,
        expect_fire: true,
        deadline_secs: None,
        settle: false,
        continuation: None,
        review_previous: false,
        node: None,
        captures: Vec::new(),
    };
    let client = home.client_access(&spec.evaluator_did).unwrap();
    let evaluator = home.evaluator(&spec.evaluator_did).unwrap();
    submit_stage(
        &client,
        evaluator,
        &locator.trial_node_did,
        &locator.session_id,
        &agent_did,
        &stage,
        "stage-1",
    )
    .await
    .unwrap();
    let agents = client
        .execute("{ Agent { agent_did creation_nonce } }")
        .await
        .unwrap();
    let binding: gents_protocol::agent_identity::AgentIdentityBinding = serde_json::from_value(
        agents["data"]["Agent"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["agent_did"] == agent_did)
            .unwrap()
            .clone(),
    )
    .unwrap();
    let agent =
        gents_store::identity::resolve_agent_identity(home.node_identity.as_ref(), &binding)
            .unwrap();
    let agent_access = ConfigAccess::local_managed_agent(
        home.node.clone(),
        ::identity::Did::new(&agent_did).unwrap(),
        agent.as_ref(),
    )
    .unwrap();
    let req1_response = agent_access
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "stage-1" }} }}) {{ {} }} }}"#,
            gents_protocol::row::AGENT_REQUEST_FIELDS,
        ))
        .await
        .unwrap();
    let req1_row: gents_protocol::row::AgentRequestRow =
        serde_json::from_value(req1_response["data"]["AgentRequest"][0].clone()).unwrap();
    let req1_doc_id = req1_row.doc_id.clone().unwrap();

    let created = gents_observe::goal::create_goal_for_request_from_access(
        &home.node,
        Some(&agent_access),
        &req1_row,
        "finish the staged goal",
        Some(100_000),
    )
    .await
    .unwrap();
    let goal = created.goal();
    assert_eq!(
        goal.assignment_root_request_doc_id.as_deref(),
        Some(req1_doc_id.as_str())
    );

    submit_stage(
        &client,
        evaluator,
        &locator.trial_node_did,
        &locator.session_id,
        &agent_did,
        &stage,
        "stage-2",
    )
    .await
    .unwrap();

    let req2_response = client
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "stage-2" }} }}) {{ {} }} }}"#,
            gents_protocol::row::AGENT_REQUEST_FIELDS,
        ))
        .await
        .unwrap();
    let req2_row: gents_protocol::row::AgentRequestRow =
        serde_json::from_value(req2_response["data"]["AgentRequest"][0].clone()).unwrap();
    let assignment = req2_row
        .input
        .as_ref()
        .and_then(|input| input.goal_assignment.as_ref())
        .expect("stage-2 must carry input.goal_assignment");
    assert_eq!(assignment.goal_id, goal.goal_id);
    assert_eq!(
        assignment.root_request_doc_id.as_deref(),
        Some(req1_doc_id.as_str())
    );

    close(home).await;
}
