use super::*;
use crate::test_support::doubles::{
    DelayedWaveStarvationExecutor, GatedPooledExecutor, PooledScriptedExecutor,
};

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
    assert_eq!(concurrent_wave_limit(&[32; 4], 128, Isolation::Process), 4);
    assert_eq!(concurrent_wave_limit(&[32; 10], 128, Isolation::Process), 4);
    assert_eq!(concurrent_wave_limit(&[2; 4], 8, Isolation::Process), 4);
    assert_eq!(concurrent_wave_limit(&[16], 4, Isolation::Process), 1);
    assert_eq!(
        concurrent_wave_limit(&[2; 8], 8, Isolation::Embedded),
        EMBEDDED_TRIAL_CEILING
    );

    assert_eq!(concurrent_wave_limit(&[8; 40], 128, Isolation::Process), 16);
    assert_eq!(concurrent_wave_limit(&[4; 80], 128, Isolation::Process), 32);
    let mut mixed = vec![8; 8];
    mixed.extend(std::iter::repeat_n(4, 32));
    assert_eq!(concurrent_wave_limit(&mixed, 128, Isolation::Process), 32);
    let mut with_tail = vec![8; 20];
    with_tail.push(1);
    assert_eq!(
        concurrent_wave_limit(&with_tail, 128, Isolation::Process),
        17
    );
    assert_eq!(concurrent_wave_limit(&[4; 5], 128, Isolation::Process), 5);
}

#[test]
fn pooled_wave_density_budget_uses_defaults_and_scales_explicit_override() {
    assert_eq!(
        pooled_wave_density_budget(None),
        WaveDensityBudget {
            max_tenants: Some(8),
            max_agents: Some(16),
        }
    );
    assert_eq!(
        pooled_wave_density_budget(Some(4)),
        WaveDensityBudget {
            max_tenants: Some(4),
            max_agents: Some(8),
        }
    );
    assert_eq!(
        pooled_wave_density_budget(Some(16)),
        WaveDensityBudget {
            max_tenants: Some(16),
            max_agents: Some(32),
        }
    );
    assert_eq!(
        pooled_wave_density_budget(Some(999)),
        WaveDensityBudget {
            max_tenants: Some(MAX_POOLED_WAVE_TENANTS),
            max_agents: Some(MAX_POOLED_WAVE_TENANTS * 2),
        }
    );
}

#[nuclei::test]
async fn single_run_runs_multiple_pooled_waves_concurrently_up_to_concurrency() {
    let launching = Launching::new().await;
    let cases: Vec<Value> = (0..4)
        .map(|i| {
            json!({
                "case_id": format!("c-{i}"),
                "split": "validation",
                "stages": [{
                    "stage_id": "check",
                    "prompt": format!("Execute {i}."),
                    "deadline_secs": 600,
                    "checks": [{
                        "check": "captured_rows_count",
                        "params": {"name": "findings", "min": 1},
                        "tier": "acceptance",
                    }],
                }],
            })
        })
        .collect();
    launching
        .install(vec![(
            Collection::EvalDefinition,
            json!({
                "definition_id": "single-run-parallel-waves",
                "node_did": launching.owner(),
                "comparability_version": 1,
                "subject": {"kind": "agent", "inference_slots": ["primary"]},
                "cases": cases,
            }),
        )])
        .await;
    let pack = launching.pack("pack", "Off");

    let mut req = request(&launching, &pack, "run-parallel-waves");
    req.definition_id = "single-run-parallel-waves".into();
    req.cells.truncate(1);
    req.trials_per_case = 1;
    req.concurrency = 4;

    let (tx, mut rx) = nuclei::sync::mpsc::unbounded_channel();
    let executor = GatedPooledExecutor::new(tx);
    let mut opts = options();
    opts.scope = ScopeSelection::Auto;
    opts.max_wave_size = Some(2);

    let done = CancellationToken::new();
    let run_fut = async {
        let outcome = run(
            &launching.access,
            &req,
            &executor,
            &CheckRegistry::builtin(),
            CancellationToken::new(),
            &opts,
        )
        .await;
        done.cancel();
        outcome
    };

    let driver = async {
        let mut held = Vec::new();
        loop {
            nuclei::select! {
                biased;
                () = done.cancelled() => break,
                item = nuclei::time::timeout(gents_store::test_support::STALL_CEILING, rx.recv()) => match item {
                    Ok(Some((_trial_id, release))) => {
                        held.push(release);
                        if held.len() == 4 {
                            for tx in held.drain(..) {
                                let _ = tx.send(());
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(_) => panic!(
                        "single_run_runs_multiple_pooled_waves_concurrently_up_to_concurrency stalled: held={}, peak={}, waves_started={}",
                        held.len(),
                        executor.peak.load(Ordering::SeqCst),
                        executor.waves_started.lock().unwrap().len(),
                    ),
                }
            }
        }
    };

    let (outcome, ()) = nuclei::join!(run_fut, driver);
    let outcome = outcome.unwrap();
    assert_eq!(outcome.completed, 4);
    assert_eq!(executor.waves_started.lock().unwrap().len(), 2);
    assert_eq!(
        executor.peak.load(Ordering::SeqCst),
        4,
        "single run must execute multiple pooled waves concurrently up to its configured concurrency"
    );
    assert_eq!(executor.peak_provisioned_tenants.load(Ordering::SeqCst), 4);
}

#[nuclei::test]
async fn skewed_batch_waves_bound_provisioned_tenants_while_saturating_concurrency() {
    let launching = Launching::new().await;
    let dense_cases: Vec<Value> = (0..8)
        .map(|i| {
            json!({
                "case_id": format!("dense-{i}"),
                "split": "validation",
                "stages": [{
                    "stage_id": "check",
                    "prompt": format!("Dense {i}."),
                    "deadline_secs": 600,
                    "checks": [{
                        "check": "captured_rows_count",
                        "params": {"name": "findings", "min": 1},
                        "tier": "acceptance",
                    }],
                }],
            })
        })
        .collect();
    let singleton_case = json!({
        "case_id": "heavy-singleton",
        "split": "validation",
        "goal": {"Agent": 4},
        "stages": [{
            "stage_id": "check",
            "prompt": "Singleton.",
            "deadline_secs": 600,
            "checks": [{
                "check": "captured_rows_count",
                "params": {"name": "findings", "min": 1},
                "tier": "acceptance",
            }],
        }],
    });
    launching
        .install(vec![
            (
                Collection::EvalDefinition,
                json!({
                    "definition_id": "skew-dense-def",
                    "node_did": launching.owner(),
                    "comparability_version": 1,
                    "subject": {"kind": "agent", "inference_slots": ["primary"]},
                    "cases": dense_cases,
                }),
            ),
            (
                Collection::EvalDefinition,
                json!({
                    "definition_id": "skew-singleton-def",
                    "node_did": launching.owner(),
                    "comparability_version": 1,
                    "subject": {"kind": "agent", "inference_slots": ["primary"]},
                    "cases": [singleton_case],
                }),
            ),
        ])
        .await;
    let pack = launching.pack("pack", "Off");

    let mut req_dense = request(&launching, &pack, "run-skew-dense");
    req_dense.definition_id = "skew-dense-def".into();
    req_dense.cells.truncate(1);
    req_dense.trials_per_case = 1;
    req_dense.concurrency = 4;

    let mut req_single = request(&launching, &pack, "run-skew-single");
    req_single.definition_id = "skew-singleton-def".into();
    req_single.cells.truncate(1);
    req_single.trials_per_case = 4;
    req_single.concurrency = 4;

    let (tx, mut rx) = nuclei::sync::mpsc::unbounded_channel();
    let executor = GatedPooledExecutor::new(tx);
    let mut opts = options();
    opts.scope = ScopeSelection::Auto;
    opts.max_wave_size = Some(2);

    let done = CancellationToken::new();
    let batch_fut = async {
        let results = run_batch(
            &launching.access,
            &[req_dense, req_single],
            &executor,
            &CheckRegistry::builtin(),
            CancellationToken::new(),
            4,
            &opts,
        )
        .await;
        done.cancel();
        results
    };

    let driver = async {
        let mut held = Vec::new();
        loop {
            nuclei::select! {
                biased;
                () = done.cancelled() => break,
                item = nuclei::time::timeout(gents_store::test_support::STALL_CEILING, rx.recv()) => match item {
                    Ok(Some((_trial_id, release))) => {
                        held.push(release);
                        if held.len() == 4 {
                            for tx in held.drain(..) {
                                let _ = tx.send(());
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(_) => panic!(
                        "skewed_batch_waves_bound_provisioned_tenants_while_saturating_concurrency stalled: held={}, peak={}, peak_provisioned_tenants={}, waves_started={}",
                        held.len(),
                        executor.peak.load(Ordering::SeqCst),
                        executor.peak_provisioned_tenants.load(Ordering::SeqCst),
                        executor.waves_started.lock().unwrap().len(),
                    ),
                }
            }
        }
    };

    let (results, ()) = nuclei::join!(batch_fut, driver);
    let results = results.unwrap();
    assert_eq!(results[0].outcome.as_ref().unwrap().completed, 8);
    assert_eq!(results[1].outcome.as_ref().unwrap().completed, 4);
    let mut wave_sizes: Vec<usize> = executor
        .waves_started
        .lock()
        .unwrap()
        .iter()
        .map(|wave| wave.co_tenants.len())
        .collect();
    wave_sizes.sort_unstable();
    assert_eq!(
        wave_sizes,
        vec![1, 1, 1, 1, 2, 2, 2, 2],
        "expected genuinely skewed waves (four 1-tenant + four 2-tenant)"
    );
    assert_eq!(
        executor.peak.load(Ordering::SeqCst),
        4,
        "skewed batch must saturate all 4 concurrency slots"
    );
    assert!(
        executor.peak_provisioned_tenants.load(Ordering::SeqCst) <= 4,
        "wave slot budget must never over-provision beyond concurrency=4, observed peak provisioned tenants {}",
        executor.peak_provisioned_tenants.load(Ordering::SeqCst)
    );
}

#[nuclei::test]
async fn batch_respects_agent_weight_budget_and_max_wave_size_override() {
    let launching = Launching::new().await;
    let heavy_cases: Vec<Value> = (0..6)
        .map(|i| {
            json!({
                "case_id": format!("heavy-{i}"),
                "split": "validation",
                "fixtures": {
                    "documents": [
                        {"collection": "Agent", "document": {"agent_did": format!("did:key:w-{i}-a")}},
                        {"collection": "Agent", "document": {"agent_did": format!("did:key:w-{i}-b")}},
                        {"collection": "Agent", "document": {"agent_did": format!("did:key:w-{i}-c")}}
                    ]
                },
                "stages": [{
                    "stage_id": "check",
                    "prompt": format!("Triage {i}."),
                    "deadline_secs": 600,
                    "checks": [{
                        "check": "captured_rows_count",
                        "params": {"name": "findings", "min": 1},
                        "tier": "acceptance",
                    }],
                }],
            })
        })
        .collect();
    launching
        .install(vec![(
            Collection::EvalDefinition,
            json!({
                "definition_id": "heavy-multi-agent-def",
                "node_did": launching.owner(),
                "comparability_version": 1,
                "subject": {"kind": "agent", "inference_slots": ["primary"]},
                "cases": heavy_cases,
            }),
        )])
        .await;
    let pack = launching.pack("pack", "Off");

    let mut req_default = request(&launching, &pack, "run-heavy-default");
    req_default.definition_id = "heavy-multi-agent-def".into();
    req_default.cells.truncate(1);
    req_default.trials_per_case = 1;
    req_default.concurrency = 6;

    let executor_default = PooledScriptedExecutor::new();
    let mut opts_default = options();
    opts_default.scope = ScopeSelection::Auto;

    let res = run_batch(
        &launching.access,
        &[req_default],
        &executor_default,
        &CheckRegistry::builtin(),
        CancellationToken::new(),
        6,
        &opts_default,
    )
    .await
    .unwrap();
    assert_eq!(res[0].outcome.as_ref().unwrap().completed, 6);
    let default_waves = executor_default.waves_started.lock().unwrap().clone();
    assert_eq!(
        default_waves.len(),
        2,
        "6 heavy 4-agent trials must split into 4+2 waves under default 16-agent budget: {default_waves:#?}"
    );
    let mut default_sizes: Vec<usize> = default_waves.iter().map(|w| w.co_tenants.len()).collect();
    default_sizes.sort_unstable();
    assert_eq!(default_sizes, vec![2, 4]);

    let mut req_override = request(&launching, &pack, "run-heavy-override");
    req_override.definition_id = "heavy-multi-agent-def".into();
    req_override.cells.truncate(1);
    req_override.trials_per_case = 1;
    req_override.concurrency = 6;

    let executor_override = PooledScriptedExecutor::new();
    let mut opts_override = options();
    opts_override.scope = ScopeSelection::Auto;
    opts_override.max_wave_size = Some(4);

    let res_override = run_batch(
        &launching.access,
        &[req_override],
        &executor_override,
        &CheckRegistry::builtin(),
        CancellationToken::new(),
        6,
        &opts_override,
    )
    .await
    .unwrap();
    assert_eq!(res_override[0].outcome.as_ref().unwrap().completed, 6);
    let override_waves = executor_override.waves_started.lock().unwrap().clone();
    assert_eq!(
        override_waves.len(),
        3,
        "max_wave_size=4 (max_agents=8) must split 6 heavy 4-agent trials into 2+2+2 waves: {override_waves:#?}"
    );
    assert!(override_waves.iter().all(|w| w.co_tenants.len() == 2));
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
    let executor = GatedPooledExecutor::new(tx);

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

#[nuclei::test]
async fn pooled_wave_is_not_starved_behind_full_dedicated_queue() {
    let (launching, pack) = launching_mixed().await;
    let mut req_dedicated_a = request(&launching, &pack, "run-starve-ded-a");
    req_dedicated_a.definition_id = "pooled-mix-def".into();
    req_dedicated_a.cells.truncate(1);
    req_dedicated_a.case_ids = Some(vec!["dedicated-server".into()]);
    req_dedicated_a.trials_per_case = 3;
    req_dedicated_a.concurrency = 2;

    let mut req_dedicated_b = request(&launching, &pack, "run-starve-ded-b");
    req_dedicated_b.definition_id = "pooled-mix-def".into();
    req_dedicated_b.cells.truncate(1);
    req_dedicated_b.case_ids = Some(vec!["dedicated-server".into()]);
    req_dedicated_b.trials_per_case = 3;
    req_dedicated_b.concurrency = 2;

    let mut req_pooled = request(&launching, &pack, "run-starve-pool");
    req_pooled.definition_id = "pooled-mix-def".into();
    req_pooled.cells.truncate(1);
    req_pooled.case_ids = Some(vec!["strict-config".into()]);
    req_pooled.trials_per_case = 2;
    req_pooled.concurrency = 2;

    let budget = TrialBudget::new(2).unwrap();
    let (boot_tx, boot_rx) = nuclei::sync::oneshot::channel();
    let (booted_tx, booted_rx) = nuclei::sync::oneshot::channel();
    let (started_tx, mut started_rx) = nuclei::sync::mpsc::unbounded_channel();
    let executor = DelayedWaveStarvationExecutor::new(boot_rx, booted_tx, started_tx);
    let mut opts = options();
    opts.scope = ScopeSelection::Auto;
    opts.trial_budget = Some(budget.clone());

    let requests = [req_dedicated_a, req_dedicated_b, req_pooled];
    let registry = CheckRegistry::builtin();
    let batch_fut = run_batch(
        &launching.access,
        &requests,
        &executor,
        &registry,
        CancellationToken::new(),
        2,
        &opts,
    );

    let driver = async {
        let mut active = Vec::new();
        for _ in 0..2 {
            let (id, is_pooled, release) =
                nuclei::time::timeout(gents_store::test_support::STALL_CEILING, started_rx.recv())
                    .await
                    .expect("first two dedicated trials must start")
                    .unwrap();
            assert!(
                !is_pooled,
                "dedicated trial should start while wave boots: {id}"
            );
            active.push(release);
        }
        nuclei::time::timeout(
            gents_store::test_support::STALL_CEILING,
            budget.wait_until_queued(2, 0),
        )
        .await
        .expect("two dedicated trials must be queued on global trial_budget");

        boot_tx.send(()).unwrap();
        nuclei::time::timeout(gents_store::test_support::STALL_CEILING, booted_rx)
            .await
            .expect("pooled wave must finish booting")
            .unwrap();
        nuclei::time::timeout(
            gents_store::test_support::STALL_CEILING,
            budget.wait_until_queued(2, 2),
        )
        .await
        .expect(
            "both pooled co-tenants must queue on global trial_budget behind dedicated waiters",
        );

        let mut next_order = Vec::new();
        let mut next_active = Vec::new();
        for release in active.drain(..) {
            release.send(()).unwrap();
            let (_id, is_pooled, next_release) =
                nuclei::time::timeout(gents_store::test_support::STALL_CEILING, started_rx.recv())
                    .await
                    .expect("next trial must acquire freed slot")
                    .unwrap();
            next_order.push(is_pooled);
            next_active.push(next_release);
        }
        assert_eq!(
            next_order,
            vec![true, true],
            "booted pooled co-tenants must take the very next freed slots ahead of dedicated trials queued on trial_budget"
        );
        for release in next_active {
            release.send(()).unwrap();
        }
        for _ in 0..4 {
            let (_id, is_pooled, release) =
                nuclei::time::timeout(gents_store::test_support::STALL_CEILING, started_rx.recv())
                    .await
                    .expect("remaining dedicated trials must drain")
                    .unwrap();
            assert!(!is_pooled);
            release.send(()).unwrap();
        }
    };

    let (results, ()) = nuclei::join!(batch_fut, driver);
    let results = results.unwrap();
    assert_eq!(results[0].outcome.as_ref().unwrap().completed, 3);
    assert_eq!(results[1].outcome.as_ref().unwrap().completed, 3);
    assert_eq!(results[2].outcome.as_ref().unwrap().completed, 2);
    assert_eq!(budget.available_permits(), 2);
}
