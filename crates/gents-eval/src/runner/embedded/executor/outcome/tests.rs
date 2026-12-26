use super::*;
use crate::runner::embedded::executor::tests::{assert_failure_class, seed_trigger};
use crate::runner::embedded::home::EmbeddedHome;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use std::time::Duration;

#[test]
fn provider_reason_from_failure_maps_the_table() {
    assert_eq!(
        provider_reason_from_failure("HTTP 503")
            .map(|stated| (stated.reason, stated.ended_by_backend)),
        Some((ProviderReason::Unavailable, false))
    );
    assert_eq!(
        provider_reason_from_failure("HTTP 429 rate limited")
            .map(|stated| (stated.reason, stated.ended_by_backend)),
        Some((ProviderReason::Unavailable, false))
    );
    assert_eq!(
        provider_reason_from_failure("HTTP 408 request timeout")
            .map(|stated| (stated.reason, stated.ended_by_backend)),
        Some((ProviderReason::Unavailable, false))
    );
    assert_eq!(
        provider_reason_from_failure("HTTP 400 context length")
            .map(|stated| (stated.reason, stated.ended_by_backend)),
        Some((ProviderReason::Rejected, false))
    );
    assert_eq!(
        provider_reason_from_failure("content policy")
            .map(|stated| (stated.reason, stated.ended_by_backend)),
        Some((ProviderReason::Rejected, false))
    );
    assert_eq!(
        provider_reason_from_failure("BackendGone")
            .map(|stated| (stated.reason, stated.ended_by_backend)),
        Some((ProviderReason::Unavailable, true))
    );
    assert_eq!(
        provider_reason_from_failure(
            "provider usage limit reached (HTTP 402): account policy context quota"
        )
        .map(|stated| (stated.reason, stated.ended_by_backend)),
        Some((ProviderReason::Unavailable, false))
    );
    assert_eq!(
        provider_reason_from_failure(
            "ProviderError: invalid_prompt: your prompt was flagged as potentially violating our usage policy"
        )
        .map(|stated| (stated.reason, stated.ended_by_backend)),
        Some((ProviderReason::Rejected, false))
    );
    assert_eq!(provider_reason_from_failure("weird"), None);
    assert_eq!(provider_reason_from_failure("model gpt-4o-500k"), None);

    let mut typed_limit = failed_call(Some("b"), Some("p"), "HTTP 402 content policy");
    typed_limit.provider_limit =
        Some(gents_protocol::provider_limit::ProviderLimitVerdict::UsageLimited);
    assert_eq!(
        stated_provider_reason_of_calls(&[typed_limit]),
        Some(StatedReason {
            reason: ProviderReason::Unavailable,
            ended_by_backend: false,
        })
    );
    let mut typed_throttle = failed_call(Some("b"), Some("p"), "");
    typed_throttle.failure_reason = None;
    typed_throttle.provider_limit =
        Some(gents_protocol::provider_limit::ProviderLimitVerdict::Throttled);
    assert_eq!(
        stated_provider_reason_of_calls(&[typed_throttle]),
        Some(StatedReason {
            reason: ProviderReason::Unavailable,
            ended_by_backend: false,
        })
    );
}

#[test]
fn an_observation_that_failed_is_infrastructure() {
    let evidence = RequestEvidence::default();

    assert_eq!(
        stage_failure_kind(None, true, false, &evidence),
        Some(OutcomeKind::Infrastructure),
        "an observation that never returned says nothing about the subject"
    );
    assert_eq!(
        stage_outcome(
            true,
            false,
            Some(OutcomeKind::Infrastructure),
            stated_provider_reason(&evidence).map(|stated| stated.reason),
            Some(&[])
        ),
        Some((OutcomeKind::Infrastructure, None))
    );
    assert_eq!(
        stage_failure_kind(None, false, false, &evidence),
        Some(OutcomeKind::Infrastructure),
        "evidence that could not be collected is infrastructure too"
    );
    assert_eq!(
        stage_failure_kind(None, true, true, &evidence),
        Some(OutcomeKind::Runtime),
        "a cancelled stage is the request not finishing"
    );
}

#[test]
fn a_lease_failure_uses_the_existing_infrastructure_outcome() {
    let cases: Vec<Value> = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../gents/tests/fixtures/eval_request_outcome.json"
    )))
    .unwrap();
    let case = cases
        .iter()
        .find(|case| {
            case["state"] == "failed"
                && case["deadline"] == false
                && case["request_reason"] == "execution lease expired"
                && case["inference_reason"].is_null()
                && case["inference_failed"] == false
                && case["tool_failed"] == false
        })
        .unwrap();
    let expected = OutcomeKind::parse(case["outcome"].as_str().unwrap()).unwrap();
    let evidence = RequestEvidence {
        failure_reason: Some(case["request_reason"].as_str().unwrap().into()),
        ..Default::default()
    };
    let terminal = TerminalObservation {
        terminal_state: Some(RequestLifecycleState::Failed),
        session_id: Some("session".into()),
        interrupted_on_deadline: false,
        parked_for_backend: false,
        elapsed: Duration::ZERO,
    };
    let outcome = stage_failure_kind(Some(&terminal), true, false, &evidence);
    assert_eq!(outcome, Some(expected));
    assert_eq!(
        stage_outcome(
            true,
            false,
            outcome,
            stated_provider_reason(&evidence).map(|stated| stated.reason),
            Some(&[])
        ),
        Some((expected, None))
    );
    assert_failure_class(outcome, expected, crate::EvidenceClass::NotEvidence);
}

#[test]
fn a_deadline_without_terminal_evidence_keeps_its_deadline_outcome() {
    let cases: Vec<Value> = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../gents/tests/fixtures/eval_request_outcome.json"
    )))
    .unwrap();
    let cases: Vec<_> = cases
        .iter()
        .filter(|case| {
            case["state"].is_null()
                && case["request_reason"].is_null()
                && case["inference_reason"].is_null()
                && case["inference_failed"] == false
                && case["tool_failed"] == false
        })
        .collect();
    assert_eq!(cases.len(), 2);
    for case in cases {
        let observed = TerminalObservation {
            terminal_state: None,
            session_id: Some("session".into()),
            interrupted_on_deadline: case["deadline"].as_bool().unwrap(),
            parked_for_backend: false,
            elapsed: Duration::ZERO,
        };
        let expected = OutcomeKind::parse(case["outcome"].as_str().unwrap()).unwrap();
        assert_eq!(
            stage_failure_kind(Some(&observed), true, false, &RequestEvidence::default()),
            Some(expected),
            "{case}"
        );
    }
}

async fn fires(
    home: &EmbeddedHome,
    node_did: &str,
    trigger_ids: &[&str],
    since: &str,
    source: Option<&str>,
) -> FailedFires {
    let access = ConfigAccess::local(home.node.clone());
    let mut scope = TrialScope::new(node_did, "trial-session");
    scope
        .trigger_ids
        .extend(trigger_ids.iter().map(|id| (*id).to_owned()));
    failed_fires(&access, &scope, since, source).await.unwrap()
}

#[nuclei::test]
async fn failed_fires_reads_this_nodes_failed_triggers_with_their_errors() {
    let home = EmbeddedHome::create_temp("trigger-error").await.unwrap();
    let since = "2026-06-01T00:00:00Z";
    let owned = ["healthy", "broken"];
    assert_eq!(
        fires(&home, home.did(), &owned, since, None).await.failures,
        []
    );

    seed_trigger(&home, "healthy", "fired", None, since).await;
    let healthy = fires(&home, home.did(), &owned, since, None).await;
    assert_eq!((healthy.failures, healthy.detail), (vec![], None));

    seed_trigger(
        &home,
        "broken",
        "error",
        Some("template did not render"),
        since,
    )
    .await;
    seed_trigger(
        &home,
        "foreign-broken",
        "error",
        Some("foreign tenant failure"),
        since,
    )
    .await;
    let broken = fires(&home, home.did(), &owned, since, None).await;
    assert_eq!(broken.failures, [FireFailure::Error]);
    assert_eq!(
        broken.detail.as_deref(),
        Some("trigger broken error: template did not render"),
        "the verdict carries only this trial's trigger error and ignores foreign triggers"
    );
    assert_eq!(
        fires(&home, "did:key:zSomeoneElse", &owned, since, None)
            .await
            .failures,
        [],
        "another node's trigger is not this trial's"
    );
    home.node.shutdown().await.expect("shutdown node");
}

#[nuclei::test]
async fn a_seed_ignores_unrelated_and_stale_trigger_failures() {
    let home = EmbeddedHome::create_temp("seed-trigger-scope")
        .await
        .unwrap();
    let since = "2026-06-01T00:00:00Z";
    let source = "seed-\"current";
    let unacknowledged = gents_automation::triggers::UNACKNOWLEDGED_STATUS;
    let owned = [
        "unrelated",
        "stale",
        "unrelated-unacknowledged",
        "stale-unacknowledged",
    ];
    for (trigger_id, status, doc_id, attempted) in [
        ("unrelated", "error", "another-seed", since),
        ("stale", "error", source, "2026-01-01T00:00:00Z"),
        (
            "unrelated-unacknowledged",
            unacknowledged,
            "another-seed",
            since,
        ),
        (
            "stale-unacknowledged",
            unacknowledged,
            source,
            "2026-01-01T00:00:00Z",
        ),
    ] {
        seed_trigger(
            &home,
            trigger_id,
            status,
            Some("unrelated failure"),
            attempted,
        )
        .await;
        gents_automation::test_support::update_trigger_runtime_fields(
            &home.node,
            home.did(),
            trigger_id,
            gents_automation::test_support::TriggerRuntimeUpdate {
                last_fired_source_doc_id: Some(doc_id.into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    assert_eq!(
        fires(&home, home.did(), &owned, since, Some(source))
            .await
            .failures,
        [],
        "another document's fire, and one attempted before the stage, is not this stage's"
    );
    gents_automation::test_support::update_trigger_runtime_fields(
        &home.node,
        home.did(),
        "stale",
        gents_automation::test_support::TriggerRuntimeUpdate {
            last_attempt_at: Some(since.into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        fires(&home, home.did(), &owned, since, Some(source))
            .await
            .failures,
        [FireFailure::Error]
    );
    home.node.shutdown().await.expect("shutdown node");
}

#[nuclei::test]
async fn an_unreadable_trigger_status_is_an_error() {
    let node = std::sync::Arc::new(gents::defra_node::Node::builder().build().await.unwrap());
    let access = ConfigAccess::local(node.clone());
    let scope = TrialScope::new("did:key:trial", "trial-session");
    let read = failed_fires(&access, &scope, "2026-06-01T00:00:00Z", Some("seed")).await;
    drop(access);
    node.shutdown().await.expect("shutdown node");
    assert!(read.is_err(), "{read:?}");
}

#[nuclei::test]
async fn an_unacknowledged_fire_reads_as_the_runtime_losing_it() {
    let home = EmbeddedHome::create_temp("seed-trigger-unacknowledged")
        .await
        .unwrap();
    let since = "2026-06-01T00:00:00Z";
    let source = "seed-current";
    let owned = ["lost", "spent"];
    for (trigger_id, status) in [
        ("lost", gents_automation::triggers::UNACKNOWLEDGED_STATUS),
        ("spent", gents_documents::BUDGET_EXHAUSTED_STATUS),
    ] {
        seed_trigger(&home, trigger_id, status, Some("recorded"), since).await;
        gents_automation::test_support::update_trigger_runtime_fields(
            &home.node,
            home.did(),
            trigger_id,
            gents_automation::test_support::TriggerRuntimeUpdate {
                last_fired_source_doc_id: Some(source.into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    let mut failures = fires(&home, home.did(), &owned, since, Some(source))
        .await
        .failures;
    failures.sort_by_key(|failure| format!("{failure:?}"));
    assert_eq!(
        failures,
        [FireFailure::BudgetExhausted, FireFailure::Unacknowledged]
    );
    home.node.shutdown().await.expect("shutdown node");
}

#[nuclei::test]
async fn a_trigger_error_from_before_the_stage_is_not_read() {
    let home = EmbeddedHome::create_temp("trigger-stale").await.unwrap();
    seed_trigger(&home, "stale", "error", Some("old"), "2026-01-01T00:00:00Z").await;
    assert_eq!(
        fires(&home, home.did(), &["stale"], "2026-06-01T00:00:00Z", None)
            .await
            .failures,
        []
    );
    home.node.shutdown().await.expect("shutdown node");
}

#[nuclei::test]
async fn a_same_second_trigger_failure_before_stage_start_is_not_read() {
    let home = EmbeddedHome::create_temp("trigger-subsecond")
        .await
        .unwrap();
    let owned = [
        "prior-whole-second",
        "prior-same-second",
        "current-same-second",
    ];
    seed_trigger(
        &home,
        "prior-whole-second",
        "error",
        Some("from earlier whole-second timestamp"),
        "2026-06-01T00:00:00Z",
    )
    .await;
    seed_trigger(
        &home,
        "prior-same-second",
        "error",
        Some("from earlier stage"),
        "2026-06-01T00:00:00.200000000Z",
    )
    .await;
    let since = "2026-06-01T00:00:00.500000000Z";
    assert_eq!(
        fires(&home, home.did(), &owned, since, None).await.failures,
        [],
        "failures at T.000s (whole-second) and T.200s must not leak into a stage starting at T.500s"
    );
    seed_trigger(
        &home,
        "current-same-second",
        "error",
        Some("from current stage"),
        "2026-06-01T00:00:00.800000000Z",
    )
    .await;
    let seen = fires(&home, home.did(), &owned, since, None).await;
    assert_eq!(seen.failures, [FireFailure::Error]);
    assert!(
        seen.detail
            .as_deref()
            .is_some_and(|detail| detail.contains("current-same-second")),
        "{seen:?}"
    );
    home.node.shutdown().await.expect("shutdown node");
}

#[test]
fn stage_outcomes_match_the_lean_model() {
    gents_lean_vocab::families::eval_stage_outcome::replay::<
        FireFailure,
        OutcomeKind,
        ProviderReason,
    >(|input| {
        stage_outcome(
            input.harness_backend,
            input.ended_by_backend,
            input.request,
            input.stated,
            input.triggers_read.then_some(input.failures.as_slice()),
        )
        .map(|(kind, provider_reason)| {
            gents_lean_vocab::families::eval_stage_outcome::StageFailure {
                kind,
                provider_reason,
            }
        })
    });
}

fn failed_call(
    backend_id: Option<&str>,
    profile_id: Option<&str>,
    failure_reason: &str,
) -> InferenceCallEvidence {
    InferenceCallEvidence {
        call_seq: 1,
        backend_id: backend_id.map(str::to_owned),
        profile_id: profile_id.map(str::to_owned),
        call_state: Some("failed".into()),
        failure_reason: Some(failure_reason.into()),
        provider_limit: None,
        prompt_tokens: None,
        completion_tokens: None,
        queued_at: None,
        started_at: None,
        ended_at: None,
    }
}

#[nuclei::test]
async fn subject_broken_or_mutated_inference_chain_grades_as_subject_failure_not_not_evidence() {
    use crate::runner::embedded::executor::tests::configured_trial;
    use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};

    let dir = tempfile::tempdir().unwrap();
    let (home, spec, _) = configured_trial(dir.path(), "backend-sabotage").await;
    let access = home.client_access(&spec.evaluator_did).unwrap();
    let frozen_backend_id = spec.inference.backend["backend_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let frozen_profile_id = spec.inference.profile["profile_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 1. Untouched frozen harness chain keeps Provider(Unavailable) -> NotEvidence.
    let harness_outage = StageInferenceSnapshot {
        backend_id: Some(frozen_backend_id.clone()),
        profile_id: Some(frozen_profile_id.clone()),
        inference_calls: vec![failed_call(
            Some(&frozen_backend_id),
            Some(&frozen_profile_id),
            "connect refused",
        )],
    };
    assert!(is_untouched_harness_inference(
        &access,
        home.did(),
        None,
        None,
        &spec.inference,
        &harness_outage
    )
    .await
    .unwrap());
    assert_eq!(
        stage_outcome(
            true,
            false,
            Some(OutcomeKind::Provider),
            Some(ProviderReason::Unavailable),
            Some(&[]),
        ),
        Some((OutcomeKind::Provider, Some(ProviderReason::Unavailable)))
    );

    // 2. Request targeting a subject-created broken backend -> Runtime (Fail, score 0).
    let sabotage_backend = StageInferenceSnapshot {
        backend_id: Some("sabotage-backend".into()),
        profile_id: Some("sabotage-profile".into()),
        inference_calls: vec![failed_call(
            Some("sabotage-backend"),
            Some("sabotage-profile"),
            "connect error http://127.0.0.1:1/v1",
        )],
    };
    assert!(!is_untouched_harness_inference(
        &access,
        home.did(),
        None,
        None,
        &spec.inference,
        &sabotage_backend
    )
    .await
    .unwrap());
    let (kind, reason) = stage_outcome(
        false,
        true,
        Some(OutcomeKind::Provider),
        Some(ProviderReason::Unavailable),
        Some(&[]),
    )
    .unwrap();
    assert_eq!((kind, reason), (OutcomeKind::Runtime, None));
    assert_eq!(crate::classify(kind, reason), crate::EvidenceClass::Fail);

    // 3. Request targeting a subject-created profile on the frozen backend -> subject failure.
    let sabotage_profile = StageInferenceSnapshot {
        backend_id: Some(frozen_backend_id.clone()),
        profile_id: Some("sabotage-profile".into()),
        inference_calls: vec![failed_call(
            Some(&frozen_backend_id),
            Some("sabotage-profile"),
            "timeout",
        )],
    };
    assert!(!is_untouched_harness_inference(
        &access,
        home.did(),
        None,
        None,
        &spec.inference,
        &sabotage_profile
    )
    .await
    .unwrap());

    // 4. Unattributed empty snapshot fails closed (false).
    assert!(!targets_harness_inference(
        &frozen_backend_id,
        Some(&frozen_profile_id),
        &StageInferenceSnapshot::default()
    ));

    let mut mutated_profile = spec.inference.profile.clone();
    mutated_profile["node_did"] = serde_json::json!(home.did());
    mutated_profile["sampling_id"] = serde_json::json!(format!("{}:default-sampling", home.did()));
    mutated_profile["replay_plaintext_reasoning"] = serde_json::json!(true);
    super::super::install::apply(
        &access,
        "eval.test.mutate_profile_replay_reasoning",
        &DesiredStateApplyPlan::new(vec![super::super::install::desired(
            Collection::InferenceProfile,
            mutated_profile,
        )])
        .unwrap(),
    )
    .await
    .unwrap();
    assert!(!is_untouched_harness_inference(
        &access,
        home.did(),
        None,
        None,
        &spec.inference,
        &harness_outage
    )
    .await
    .unwrap());

    // 5. Mutating the frozen InferenceProfile (e.g. pointing to a short-timeout
    //    InferenceExecution) -> subject failure, not NotEvidence.
    let mut mutated_profile = spec.inference.profile.clone();
    mutated_profile["node_did"] = serde_json::json!(home.did());
    mutated_profile["sampling_id"] = serde_json::json!(format!("{}:default-sampling", home.did()));
    mutated_profile["execution_id"] = serde_json::json!("sabotage-exec");
    let sabotage_exec = serde_json::json!({
        "node_did": home.did(),
        "execution_id": "sabotage-exec",
        "provider_idle_timeout_secs": 1,
    });
    let plan = DesiredStateApplyPlan::new(vec![
        DesiredStateApplyDocument {
            collection: Collection::InferenceExecution,
            add: sabotage_exec.clone(),
            update: sabotage_exec,
        },
        DesiredStateApplyDocument {
            collection: Collection::InferenceProfile,
            add: mutated_profile.clone(),
            update: mutated_profile,
        },
    ])
    .unwrap();
    access
        .transact_write("eval.test.mutate_profile", |txn| {
            let plan = &plan;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
                .map(|_| ())
            })
        })
        .await
        .unwrap();
    assert!(!is_untouched_harness_inference(
        &access,
        home.did(),
        None,
        None,
        &spec.inference,
        &harness_outage
    )
    .await
    .unwrap());

    // 6. Restoring profile and mutating the frozen InferenceBackend endpoint -> subject failure.
    let mut restored_profile = spec.inference.profile.clone();
    restored_profile["node_did"] = serde_json::json!(home.did());
    restored_profile["sampling_id"] = serde_json::json!(format!("{}:default-sampling", home.did()));
    let mut mutated_backend = spec.inference.backend.clone();
    mutated_backend["node_did"] = serde_json::json!(home.did());
    mutated_backend["endpoint"] = serde_json::json!("http://127.0.0.1:9999/v1");
    assert_ne!(
        mutated_backend["endpoint"],
        spec.inference.backend["endpoint"]
    );
    let plan = DesiredStateApplyPlan::new(vec![
        DesiredStateApplyDocument {
            collection: Collection::InferenceProfile,
            add: restored_profile.clone(),
            update: restored_profile,
        },
        DesiredStateApplyDocument {
            collection: Collection::InferenceBackend,
            add: mutated_backend.clone(),
            update: mutated_backend,
        },
    ])
    .unwrap();
    access
        .transact_write("eval.test.mutate_backend", |txn| {
            let plan = &plan;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
                .map(|_| ())
            })
        })
        .await
        .unwrap();
    assert!(!is_untouched_harness_inference(
        &access,
        home.did(),
        None,
        None,
        &spec.inference,
        &harness_outage
    )
    .await
    .unwrap());

    home.node.shutdown().await.expect("shutdown node");
}

#[nuclei::test]
async fn pooled_scaled_oauth_harness_inference_verifies_untouched_and_catches_subject_mutations() {
    use crate::runner::cluster::{
        authenticated_graphql_access, PooledTenantProvisioner, PooledWaveSpec, PooledWorkload,
        WaveBootstrapContext,
    };
    use crate::runner::embedded::executor::install::{apply, desired};
    use crate::runner::embedded::executor::pooled_provisioner::MultiTenantProvisioner;
    use crate::runner::embedded::executor::tests::{materialized_digest, write_slot_pack};
    use crate::runner::embedded::home::bind_test_evaluator;
    use crate::runner::executor::TrialSpec;
    use gents_documents::DesiredStateApplyPlan;
    use gents_store::identity::{GrantSet, KeyIdentity, NodeIdentity};
    use std::collections::BTreeMap;
    use std::sync::Arc;

    let dir = tempfile::tempdir().unwrap();
    let pack_dir = dir.path().join("pack");
    write_slot_pack(&pack_dir, "gents:inference-slot:primary");
    let pack_digest = materialized_digest(&pack_dir);

    let mut home = EmbeddedHome::create_temp("pooled-oauth-verify")
        .await
        .unwrap();
    let operator_key = bind_test_evaluator(&mut home);
    let operator_cap = operator_key.client_signing_capability().unwrap();
    let operator: Arc<dyn NodeIdentity> = operator_key;
    let admin =
        ConfigAccess::local_as(home.node.clone(), ::identity::Did::new(home.did()).unwrap());
    GrantSet::OperatorUser
        .grant(&admin, &::identity::Did::new(operator.did()).unwrap())
        .await
        .unwrap();
    let operator_access = home.client_access(operator.did()).unwrap();
    apply(
        &operator_access,
        "eval.test.pooled_oauth_node",
        &DesiredStateApplyPlan::new(vec![desired(
            Collection::Node,
            serde_json::json!({ "node_did": home.did() }),
        )])
        .unwrap(),
    )
    .await
    .unwrap();
    drop((admin, operator_access));

    let make_trial = |trial_id: &str| {
        let mut spec = TrialSpec::empty_for_tests(trial_id);
        spec.pack_dir = pack_dir.clone();
        spec.pack_digest = pack_digest.clone();
        spec.agent_slot = "subject".into();
        spec.evaluator_did = operator.did().to_owned();
        spec.trial_dir = dir.path().join(trial_id);
        spec.host_bash = false;
        spec.inference_slots = vec!["primary".to_owned()];
        spec.inference.backend = serde_json::json!({
            "node_did": "$trial",
            "backend_id": "codex-oauth-pooled",
            "name": "Pooled Codex OAuth",
            "provider_kind": "ChatGptCodex",
            "endpoint": "https://chatgpt.com/backend-api/codex",
            "auth": { "kind": "node_oauth" },
        });
        spec.inference.profile = serde_json::json!({
            "node_did": "$trial",
            "profile_id": "profile-codex-oauth",
            "backend_id": "codex-oauth-pooled",
            "model_name": "gpt-5.3-codex",
            "execution_id": "exec-pooled",
        });
        spec.inference.sampling = None;
        spec.inference.execution = Some(serde_json::json!({
            "node_did": "$trial",
            "execution_id": "exec-pooled",
            "retry_policy_id": "retry-pooled",
        }));
        spec.inference.retry_policy = Some(serde_json::json!({
            "node_did": "$trial",
            "retry_policy_id": "retry-pooled",
            "max_transport_retries": 0,
            "backoff_ms": [1],
            "max_rate_limit_wait_ms": 10,
        }));
        spec
    };

    let trial_a = make_trial("trial-a");
    let wave_spec = PooledWaveSpec {
        wave_id: "wave-oauth-verify".to_owned(),
        co_tenants: vec!["trial-a".to_owned(), "trial-b".to_owned()],
        workloads: BTreeMap::from([
            (
                "trial-a".to_owned(),
                PooledWorkload::DisjointPublicCollections,
            ),
            (
                "trial-b".to_owned(),
                PooledWorkload::DisjointPublicCollections,
            ),
        ]),
        trials: vec![trial_a.clone(), make_trial("trial-b")],
        core_packs: Vec::new(),
        enabled_core_packs: Vec::new(),
        trial_concurrency: 2,
    };
    let wave_concurrency = wave_spec.effective_concurrency();
    assert_eq!(wave_concurrency, 2);

    let provisioner = MultiTenantProvisioner::new();
    let node_did = home.did().to_owned();
    provisioner
        .prepare_wave_home(&WaveBootstrapContext {
            server_id: "srv-oauth-verify",
            wave_id: &wave_spec.wave_id,
            home: &home,
            node_did: &node_did,
            operator_identity: &operator,
            operator_capability: &operator_cap,
            spec: &wave_spec,
            core_pack_archives: &[],
        })
        .await
        .unwrap();

    let tenant_key =
        KeyIdentity::load_or_create(trial_a.trial_dir.join("tenant_user.key"), None).unwrap();
    let tenant_cap = tenant_key.client_signing_capability().unwrap();
    let access =
        authenticated_graphql_access(home.graphql_endpoint(), tenant_key.did(), &tenant_cap)
            .unwrap();
    let tid = "tenant-trial-a";
    let tenant_id = Some(tid);

    let rate_limit_snapshot = StageInferenceSnapshot {
        backend_id: None,
        profile_id: None,
        inference_calls: vec![failed_call(
            Some("codex-oauth-pooled"),
            Some("profile-codex-oauth"),
            r#"HttpError: Invalid status code 429 Too Many Requests with message: {"detail":"Rate limit exceeded"}"#,
        )],
    };

    assert!(!is_untouched_harness_inference(
        &access,
        &node_did,
        tenant_id,
        None,
        &trial_a.inference,
        &rate_limit_snapshot,
    )
    .await
    .unwrap());

    assert!(is_untouched_harness_inference(
        &access,
        &node_did,
        tenant_id,
        Some(wave_concurrency),
        &trial_a.inference,
        &rate_limit_snapshot,
    )
    .await
    .unwrap());

    let subject_profile_snapshot = StageInferenceSnapshot {
        backend_id: Some("codex-oauth-pooled".into()),
        profile_id: Some("subject-sabotage-profile".into()),
        inference_calls: vec![failed_call(
            Some("codex-oauth-pooled"),
            Some("subject-sabotage-profile"),
            "HTTP 429",
        )],
    };
    assert!(!is_untouched_harness_inference(
        &access,
        &node_did,
        tenant_id,
        Some(wave_concurrency),
        &trial_a.inference,
        &subject_profile_snapshot,
    )
    .await
    .unwrap());

    let mutated_profile = serde_json::json!({
        "node_did": &node_did,
        "tenant_id": tid,
        "profile_id": "profile-codex-oauth",
        "backend_id": "codex-oauth-pooled",
        "model_name": "gpt-5.3-codex",
        "sampling_id": format!("{node_did}:default-sampling"),
        "execution_id": "exec-pooled",
        "max_output_tokens": 128,
    });
    apply(
        &access,
        "eval.test.pooled_mutate_profile",
        &DesiredStateApplyPlan::new(vec![desired(Collection::InferenceProfile, mutated_profile)])
            .unwrap(),
    )
    .await
    .unwrap();
    assert!(!is_untouched_harness_inference(
        &access,
        &node_did,
        tenant_id,
        Some(wave_concurrency),
        &trial_a.inference,
        &rate_limit_snapshot,
    )
    .await
    .unwrap());

    home.node.shutdown().await.expect("shutdown node");
}
