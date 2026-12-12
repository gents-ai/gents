use super::*;
use crate::test_support::doubles::PooledScriptedExecutor;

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
