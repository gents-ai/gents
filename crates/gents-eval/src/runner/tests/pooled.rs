use std::sync::atomic::AtomicUsize;

use super::*;
use crate::test_support::doubles::{GatedPooledExecutor, PooledScriptedExecutor};

fn mixed_definition(owner: &str) -> Value {
    json!({
        "definition_id": "pooled-mix-def",
        "node_did": owner,
        "comparability_version": 1,
        "subject": {"kind": "agent", "inference_slots": ["primary"]},
        "cases": [
            {
                "case_id": "strict-config",
                "split": "validation",
                "stages": [{
                    "stage_id": "check",
                    "prompt": "Configure pure agent.",
                    "deadline_secs": 600,
                    "checks": [{
                        "check": "captured_rows_count",
                        "params": {"name": "findings", "min": 1},
                        "tier": "acceptance",
                    }],
                }],
            },
            {
                "case_id": "public-orders",
                "split": "validation",
                "fixtures": {
                    "schemas": ["type Order { total: Int }"]
                },
                "stages": [{
                    "stage_id": "check",
                    "prompt": "Process Order records.",
                    "deadline_secs": 600,
                    "checks": [{
                        "check": "captured_rows_count",
                        "params": {"name": "findings", "min": 1},
                        "tier": "acceptance",
                    }],
                }],
            },
            {
                "case_id": "dedicated-server",
                "split": "validation",
                "fixtures": {
                    "documents": [{
                        "collection": "$fixture_server",
                        "document": {"routes": [{"path": "/health", "body": "ok"}]}
                    }]
                },
                "stages": [{
                    "stage_id": "check",
                    "prompt": "Call $fixture_url/health.",
                    "deadline_secs": 600,
                    "checks": [{
                        "check": "captured_rows_count",
                        "params": {"name": "findings", "min": 1},
                        "tier": "acceptance",
                    }],
                }],
            }
        ],
    })
}

async fn launching_mixed() -> (Launching, PathBuf) {
    let launching = Launching::new().await;
    launching
        .install(vec![(
            Collection::EvalDefinition,
            mixed_definition(launching.owner()),
        )])
        .await;
    let pack = launching.pack("pack", "Off");
    (launching, pack)
}

#[nuclei::test]
async fn auto_scope_pools_eligible_cases_in_conflict_free_waves_and_routes_ineligible_to_dedicated()
{
    let (launching, pack) = launching_mixed().await;
    let mut req = request(&launching, &pack, "run-auto-mix");
    req.definition_id = "pooled-mix-def".into();
    req.cells.truncate(1);
    req.trials_per_case = 2;
    req.concurrency = 4;

    let executor = PooledScriptedExecutor::new();
    let mut opts = options();
    opts.scope = ScopeSelection::Auto;

    let outcome = run(
        &launching.access,
        &req,
        &executor,
        &CheckRegistry::builtin(),
        CancellationToken::new(),
        &opts,
    )
    .await
    .unwrap();
    assert_eq!(outcome.completed, 6);

    // `public-orders` has 2 repetitions sharing `Order` -> 2 waves.
    // `strict-config` has 0 app collections -> packed into wave 0 alongside one `public-orders` trial.
    // `dedicated-server` uses `$fixture_server` -> routed to dedicated (2 trials).
    let started = executor.waves_started.lock().unwrap().clone();
    let finished = executor.waves_finished.lock().unwrap().clone();
    let dedicated = executor.dedicated_trials.lock().unwrap().clone();
    assert_eq!(
        started.len(),
        2,
        "2 waves for 2 repetitions of Order: {started:#?}"
    );
    assert_eq!(finished.len(), 2);
    assert!(finished.iter().all(|(_, run_oracle)| *run_oracle));
    assert_eq!(
        dedicated.len(),
        2,
        "2 trials of dedicated-server must stay dedicated"
    );

    let run_dir = launching.runs_dir().join("run-auto-mix");
    let view = read_run_view(&run_dir).expect("report.json written");
    let mut saw_strict = 0usize;
    let mut saw_public = 0usize;
    let mut saw_dedicated = 0usize;
    for (trial_id, record) in &view.trials {
        if dedicated.contains(trial_id) {
            assert!(record.pooled.is_none());
            saw_dedicated += 1;
        } else {
            let prov = record
                .pooled
                .as_ref()
                .expect("pooled trial must record PooledProvenance");
            assert!(prov.server_id.starts_with("srv-run-auto-mix-wave-"));
            assert!(!prov.co_tenants.is_empty());
            match prov.pooled_workload {
                PooledWorkload::StrictAcp => saw_strict += 1,
                PooledWorkload::DisjointPublicCollections => saw_public += 1,
            }
        }
    }
    assert_eq!((saw_strict, saw_public, saw_dedicated), (2, 2, 2));
}

#[nuclei::test]
async fn explicit_pooled_scope_refuses_ineligible_cases_before_starting_any_wave() {
    let (launching, pack) = launching_mixed().await;
    let mut req = request(&launching, &pack, "run-pooled-refuse");
    req.definition_id = "pooled-mix-def".into();
    req.cells.truncate(1);
    req.trials_per_case = 1;

    let executor = PooledScriptedExecutor::new();
    let mut opts = options();
    opts.scope = ScopeSelection::Pooled;

    let err = run(
        &launching.access,
        &req,
        &executor,
        &CheckRegistry::builtin(),
        CancellationToken::new(),
        &opts,
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string().contains("dedicated-server")
            && err.to_string().contains("ineligible for pooled"),
        "expected IneligibleForPooled error, got: {err:#}"
    );
    assert!(executor.waves_started.lock().unwrap().is_empty());
    assert!(executor.dedicated_trials.lock().unwrap().is_empty());
}

#[nuclei::test]
async fn after_wave_cross_tenant_leak_fails_the_run_immediately() {
    let (launching, pack) = launching_mixed().await;
    let mut req = request(&launching, &pack, "run-pooled-leak");
    req.definition_id = "pooled-mix-def".into();
    req.cells.truncate(1);
    req.case_ids = Some(vec!["strict-config".into()]);
    req.trials_per_case = 2;

    let executor = PooledScriptedExecutor::new().with_injected_leak("wave-000");
    let mut opts = options();
    opts.scope = ScopeSelection::Pooled;

    let err = run(
        &launching.access,
        &req,
        &executor,
        &CheckRegistry::builtin(),
        CancellationToken::new(),
        &opts,
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("after-wave cross-tenant isolation oracle detected 1 leak"),
        "expected CrossTenantLeak error, got: {err:#}"
    );

    // Reloading the run must show it is invalidated, and attempting to resume
    // must be refused so evidence from a leaking wave can never be accepted.
    let record = crate::load_run(&launching.access, launching.owner(), "run-pooled-leak")
        .await
        .unwrap()
        .expect("run record must exist");
    assert!(
        record.invalidated.is_some(),
        "failed pooled wave must invalidate the run so its evidence is never accepted"
    );
    let resume_err = crate::runner::resume(
        &launching.access,
        crate::runner::RunLocation {
            owner: launching.owner(),
            run_id: "run-pooled-leak",
            runs_dir: &req.runs_dir,
        },
        &executor,
        &CheckRegistry::builtin(),
        CancellationToken::new(),
        &opts,
    )
    .await
    .unwrap_err();
    assert!(
        format!("{resume_err:#}").contains("invalidated"),
        "resuming a run invalidated by a pooled wave leak must be refused: {resume_err:#}"
    );
}

fn single_pooled_definition(
    owner: &str,
    def_id: &str,
    case_id: &str,
    schema: Option<&str>,
) -> Value {
    let mut case = json!({
        "case_id": case_id,
        "split": "validation",
        "stages": [{
            "stage_id": "check",
            "prompt": format!("Execute {case_id}."),
            "deadline_secs": 600,
            "checks": [{
                "check": "captured_rows_count",
                "params": {"name": "findings", "min": 1},
                "tier": "acceptance",
            }],
        }],
    });
    if let Some(sdl) = schema {
        case["fixtures"] = json!({ "schemas": [sdl] });
    }
    json!({
        "definition_id": def_id,
        "node_did": owner,
        "comparability_version": 1,
        "subject": {"kind": "agent", "inference_slots": ["primary"]},
        "cases": [case],
    })
}

#[test]
fn concurrent_wave_limit_saturates_high_concurrency_and_caps_embedded() {
    use crate::runner::batch::concurrent_wave_limit;
    assert_eq!(concurrent_wave_limit(128, 4, 128, Isolation::Process), 4);
    assert_eq!(concurrent_wave_limit(320, 10, 128, Isolation::Process), 4);
    assert_eq!(concurrent_wave_limit(8, 4, 8, Isolation::Process), 4);
    assert_eq!(concurrent_wave_limit(16, 1, 4, Isolation::Process), 1);
    assert_eq!(
        concurrent_wave_limit(16, 8, 8, Isolation::Embedded),
        EMBEDDED_TRIAL_CEILING
    );
}

#[nuclei::test]
async fn cross_suite_batch_packs_two_suites_into_one_wave_writes_separate_reports_and_resumes_cleanly(
) {
    let launching = Launching::new().await;
    launching
        .install(vec![
            (
                Collection::EvalDefinition,
                single_pooled_definition(launching.owner(), "suite-alpha", "alpha-case", None),
            ),
            (
                Collection::EvalDefinition,
                single_pooled_definition(
                    launching.owner(),
                    "suite-beta",
                    "beta-case",
                    Some("type BetaItem { label: String }"),
                ),
            ),
        ])
        .await;
    let pack = launching.pack("pack", "Off");

    let mut req_a = request(&launching, &pack, "run-alpha");
    req_a.definition_id = "suite-alpha".into();
    req_a.cells.truncate(1);
    req_a.trials_per_case = 1;
    req_a.concurrency = 1;

    let mut req_b = request(&launching, &pack, "run-beta");
    req_b.definition_id = "suite-beta".into();
    req_b.cells.truncate(1);
    req_b.trials_per_case = 1;
    req_b.concurrency = 1;

    let executor = PooledScriptedExecutor::new();
    let mut opts = options();
    opts.scope = ScopeSelection::Auto;

    let results = run_batch(
        &launching.access,
        &[req_a.clone(), req_b.clone()],
        &executor,
        &CheckRegistry::builtin(),
        CancellationToken::new(),
        4,
        &opts,
    )
    .await
    .unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].run_id, "run-alpha");
    assert_eq!(results[1].run_id, "run-beta");
    assert_eq!(results[0].outcome.as_ref().unwrap().completed, 1);
    assert_eq!(results[1].outcome.as_ref().unwrap().completed, 1);

    let started = executor.waves_started.lock().unwrap().clone();
    assert_eq!(
        started.len(),
        1,
        "two compatible 1-case suites must pack into ONE shared wave: {started:#?}"
    );
    assert_eq!(started[0].co_tenants.len(), 2, "{started:#?}");
    assert!(executor.dedicated_trials.lock().unwrap().is_empty());

    let view_a = read_run_view(&launching.runs_dir().join("run-alpha")).expect("alpha report.json");
    let view_b = read_run_view(&launching.runs_dir().join("run-beta")).expect("beta report.json");
    assert_eq!(view_a.report.run.run_id, "run-alpha");
    assert_eq!(view_b.report.run.run_id, "run-beta");
    assert_eq!(view_a.trials.len(), 1);
    assert_eq!(view_b.trials.len(), 1);
    assert_eq!(view_a.report.cells[0].counts.pass, 1);
    assert_eq!(view_b.report.cells[0].counts.pass, 1);

    let prov_a = view_a
        .trials
        .values()
        .next()
        .unwrap()
        .pooled
        .as_ref()
        .unwrap();
    let prov_b = view_b
        .trials
        .values()
        .next()
        .unwrap()
        .pooled
        .as_ref()
        .unwrap();
    assert_eq!(prov_a.server_id, prov_b.server_id);
    assert_eq!(prov_a.wave_id, prov_b.wave_id);
    assert_eq!(prov_a.pooled_workload, PooledWorkload::StrictAcp);
    assert_eq!(
        prov_b.pooled_workload,
        PooledWorkload::DisjointPublicCollections
    );

    // Re-running the same batch resumes cleanly with ZERO duplicate trials or waves.
    let resumed = run_batch(
        &launching.access,
        &[req_a, req_b],
        &executor,
        &CheckRegistry::builtin(),
        CancellationToken::new(),
        4,
        &opts,
    )
    .await
    .unwrap();
    assert_eq!(resumed[0].outcome.as_ref().unwrap().completed, 0);
    assert_eq!(resumed[1].outcome.as_ref().unwrap().completed, 0);
    assert_eq!(
        executor.waves_started.lock().unwrap().len(),
        1,
        "resuming a finished batch must not boot any additional wave"
    );
    assert_eq!(executor.executed_trials.lock().unwrap().len(), 2);
}

#[nuclei::test]
async fn cross_suite_batch_isolates_per_run_ineligibility_and_infra_retry_across_rounds() {
    let launching = Launching::new().await;
    launching
        .install(vec![
            (
                Collection::EvalDefinition,
                mixed_definition(launching.owner()),
            ),
            (
                Collection::EvalDefinition,
                single_pooled_definition(launching.owner(), "suite-retry", "retry-case", None),
            ),
            (
                Collection::EvalDefinition,
                single_pooled_definition(launching.owner(), "suite-clean", "clean-case", None),
            ),
        ])
        .await;
    let pack = launching.pack("pack", "Off");

    // Run 0: ineligible under explicit `ScopeSelection::Pooled` -> must fail alone.
    let mut req_ineligible = request(&launching, &pack, "run-ineligible");
    req_ineligible.definition_id = "pooled-mix-def".into();
    req_ineligible.cells.truncate(1);
    req_ineligible.case_ids = Some(vec!["dedicated-server".into()]);
    req_ineligible.trials_per_case = 1;

    // Run 1: produces not_evidence on attempt 1, succeeds on retry attempt 2.
    let mut req_retry = request(&launching, &pack, "run-retry");
    req_retry.definition_id = "suite-retry".into();
    req_retry.cells.truncate(1);
    req_retry.trials_per_case = 1;
    req_retry.max_infra_retries = 1;

    // Run 2: succeeds immediately on round 0 alongside Run 1's attempt 1.
    let mut req_clean = request(&launching, &pack, "run-clean");
    req_clean.definition_id = "suite-clean".into();
    req_clean.cells.truncate(1);
    req_clean.trials_per_case = 1;

    let executor = PooledScriptedExecutor::new().with_first_attempt_not_evidence("retry-case");
    let mut opts = options();
    opts.scope = ScopeSelection::Pooled;

    let results = run_batch(
        &launching.access,
        &[req_ineligible, req_retry, req_clean],
        &executor,
        &CheckRegistry::builtin(),
        CancellationToken::new(),
        4,
        &opts,
    )
    .await
    .unwrap();

    assert!(
        results[0].outcome.is_err(),
        "ineligible run must fail under ScopeSelection::Pooled"
    );
    let err_text = format!("{:#}", results[0].outcome.as_ref().unwrap_err());
    assert!(err_text.contains("ineligible for pooled"), "{err_text}");

    let retry_outcome = results[1].outcome.as_ref().unwrap();
    assert_eq!(retry_outcome.completed, 2, "{retry_outcome:#?}");
    assert_eq!(retry_outcome.not_evidence, 0, "{retry_outcome:#?}");

    let clean_outcome = results[2].outcome.as_ref().unwrap();
    assert_eq!(clean_outcome.completed, 1, "{clean_outcome:#?}");
    assert_eq!(clean_outcome.not_evidence, 0, "{clean_outcome:#?}");

    // Round 0 packed run-retry#1 + run-clean#1 into 1 wave (2 co-tenants);
    // Round 1 ran run-retry#2 in 1 wave (1 co-tenant).
    let waves = executor.waves_started.lock().unwrap().clone();
    assert_eq!(waves.len(), 2, "{waves:#?}");
    assert_eq!(waves[0].co_tenants.len(), 2);
    assert_eq!(waves[1].co_tenants.len(), 1);
    assert_ne!(waves[0].wave_id, waves[1].wave_id);
}

#[nuclei::test]
async fn cross_suite_batch_isolates_per_run_cancel_marker_and_enforces_mixed_trial_budget() {
    let (launching, pack) = launching_mixed().await;

    // Run A: 1 pooled case + 1 dedicated case with per-run concurrency=1 so
    // writing its cancel marker while holding the first trial deterministically
    // cancels Run A before its second trial can start.
    let mut req_a = request(&launching, &pack, "run-mixed-a");
    req_a.definition_id = "pooled-mix-def".into();
    req_a.cells.truncate(1);
    req_a.case_ids = Some(vec!["strict-config".into(), "dedicated-server".into()]);
    req_a.trials_per_case = 1;
    req_a.concurrency = 1;

    // Run B: 1 pooled case (disjoint collection) + 1 dedicated case.
    let mut req_b = request(&launching, &pack, "run-mixed-b");
    req_b.definition_id = "pooled-mix-def".into();
    req_b.cells.truncate(1);
    req_b.case_ids = Some(vec!["public-orders".into(), "dedicated-server".into()]);
    req_b.trials_per_case = 1;
    req_b.concurrency = 2;

    let (tx, mut rx) = nuclei::sync::mpsc::unbounded_channel();
    let executor = GatedPooledExecutor {
        waves_started: Mutex::new(Vec::new()),
        dedicated_trials: Mutex::new(Vec::new()),
        active: AtomicUsize::new(0),
        peak: AtomicUsize::new(0),
        active_wave_by_trial: Mutex::new(rapidhash::HashMapExt::new()),
        started: tx,
    };

    let concurrency_limit = 2;
    let mut opts = options();
    opts.scope = ScopeSelection::Auto;

    let runs_dir = launching.runs_dir();
    let done = CancellationToken::new();
    let batch_fut = async {
        let results = run_batch(
            &launching.access,
            &[req_a, req_b],
            &executor,
            &CheckRegistry::builtin(),
            CancellationToken::new(),
            concurrency_limit,
            &opts,
        )
        .await;
        done.cancel();
        results
    };

    let driver = async {
        let mut released = 0usize;
        loop {
            nuclei::select! {
                biased;
                () = done.cancelled() => break,
                item = rx.recv() => match item {
                    Some((_trial_id, release)) => {
                        if released == 0 {
                            request_cancel(&runs_dir, "run-mixed-a").unwrap();
                        }
                        let _ = release.send(());
                        released += 1;
                    }
                    None => break,
                }
            }
        }
    };

    let (results, ()) = nuclei::join!(batch_fut, driver);
    let results = results.unwrap();

    assert!(
        executor.peak.load(Ordering::SeqCst) <= concurrency_limit,
        "mixed pooled + dedicated batch must never exceed concurrency {concurrency_limit}, observed peak {}",
        executor.peak.load(Ordering::SeqCst)
    );
    let waves = executor.waves_started.lock().unwrap().clone();
    assert_eq!(waves.len(), 1, "both pooled cases must pack into 1 wave");
    assert_eq!(waves[0].co_tenants.len(), 2);

    // Run B must complete BOTH its pooled and dedicated trials unaffected by Run A's cancel marker!
    let outcome_b = results[1].outcome.as_ref().unwrap();
    assert!(!outcome_b.cancelled, "{outcome_b:#?}");
    assert_eq!(outcome_b.completed, 2, "{outcome_b:#?}");
    assert_eq!(outcome_b.abandoned, 0, "{outcome_b:#?}");

    // Run A must observe its own cancellation without affecting Run B.
    let outcome_a = results[0].outcome.as_ref().unwrap();
    assert!(
        outcome_a.cancelled || outcome_a.abandoned > 0,
        "marked run-mixed-a must stop as cancelled/abandoned: {outcome_a:#?}"
    );
}

#[nuclei::test]
async fn cross_suite_wave_leak_invalidates_only_participating_runs_and_preserves_unrelated_run() {
    let launching = Launching::new().await;
    launching
        .install(vec![
            (
                Collection::EvalDefinition,
                single_pooled_definition(launching.owner(), "suite-leak-a", "leak-a", None),
            ),
            (
                Collection::EvalDefinition,
                single_pooled_definition(launching.owner(), "suite-leak-b", "leak-b", None),
            ),
            (
                Collection::EvalDefinition,
                mixed_definition(launching.owner()),
            ),
        ])
        .await;
    let pack = launching.pack("pack", "Off");

    let mut req_a = request(&launching, &pack, "run-leak-a");
    req_a.definition_id = "suite-leak-a".into();
    req_a.cells.truncate(1);
    req_a.trials_per_case = 1;

    let mut req_b = request(&launching, &pack, "run-leak-b");
    req_b.definition_id = "suite-leak-b".into();
    req_b.cells.truncate(1);
    req_b.trials_per_case = 1;

    // Dedicated run in the same batch does NOT participate in the leaking pooled wave.
    let mut req_c = request(&launching, &pack, "run-dedicated-c");
    req_c.definition_id = "pooled-mix-def".into();
    req_c.cells.truncate(1);
    req_c.case_ids = Some(vec!["dedicated-server".into()]);
    req_c.trials_per_case = 1;

    let executor = PooledScriptedExecutor::new().with_injected_leak("wave-000");
    let mut opts = options();
    opts.scope = ScopeSelection::Auto;

    let results = run_batch(
        &launching.access,
        &[req_a, req_b, req_c],
        &executor,
        &CheckRegistry::builtin(),
        CancellationToken::new(),
        4,
        &opts,
    )
    .await
    .unwrap();

    assert!(results[0].outcome.is_err());
    assert!(results[1].outcome.is_err());
    assert!(format!("{:#}", results[0].outcome.as_ref().unwrap_err())
        .contains("after-wave cross-tenant isolation oracle detected 1 leak"));
    assert!(format!("{:#}", results[1].outcome.as_ref().unwrap_err())
        .contains("after-wave cross-tenant isolation oracle detected 1 leak"));
    assert_eq!(
        results[2].outcome.as_ref().unwrap().completed,
        1,
        "unrelated dedicated run must succeed cleanly"
    );

    for leaked_id in ["run-leak-a", "run-leak-b"] {
        let record = load_run(&launching.access, launching.owner(), leaked_id)
            .await
            .unwrap()
            .expect("run record must exist");
        assert!(
            record.invalidated.is_some(),
            "participating run {leaked_id} must be durably invalidated after wave leak"
        );
    }
    let clean_record = load_run(&launching.access, launching.owner(), "run-dedicated-c")
        .await
        .unwrap()
        .expect("dedicated run record must exist");
    assert!(
        clean_record.invalidated.is_none(),
        "unrelated run must not be invalidated"
    );
}

#[test]
fn reserved_pooled_waves_run_id_is_refused() {
    let err = run_dir(Path::new("/tmp/runs"), "_pooled_waves").unwrap_err();
    assert!(
        err.to_string().contains("reserved"),
        "expected reserved run_id error, got: {err:#}"
    );
    let nl_err = run_dir(Path::new("/tmp/runs"), "bad\nrun").unwrap_err();
    assert!(
        nl_err.to_string().contains("ordinary path component"),
        "expected newline run_id error, got: {nl_err:#}"
    );
}
