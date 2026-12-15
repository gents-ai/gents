use std::path::Path;
use std::sync::Arc;

use gents::eval::{load_trials, load_verdicts, OutcomeKind};
use gents::DocumentRuntimeOptions;
use gents_documents::{
    apply_desired_state_plan, DesiredStateApplyDocument, DesiredStateApplyPlan, EvalSplit,
};
use gents_eval::checks::CheckRegistry;
use gents_eval::report::load_report;
use gents_eval::runner::embedded::{
    EmbeddedHome, HostDrivenExecutor, POOLED_EVIDENCE_FILE, POOLED_REQUESTS_FILE,
    POOLED_TRANSCRIPT_FILE,
};
use gents_eval::runner::view::{read_evidence_record, read_run_view};
use gents_eval::runner::{
    read_stage_bindings, run_batch, CellRequest, CellSource, Placement, PooledWorkload, RunOptions,
    RunRequest, ScopeSelection,
};
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamPlan, StreamResponse,
};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;
use gents_store::identity::{GrantSet, KeyIdentity, NodeIdentity};
use gents_store::test_support::{test_edge, UNREACHED_DEADLINE};
use nuclei::sync::CancellationToken;
use serde_json::{json, Value};

const MODEL: &str = "cross-suite-pooled-model";

fn write_minimal_subject_pack(pack_dir: &Path) {
    std::fs::create_dir_all(pack_dir).unwrap();
    let manifest = json!({
        "manifest_version": 1,
        "name": "cross_suite_subject",
        "version": "0.1.0",
        "description": "Minimal pure-DB subject pack for cross-suite pooled wave E2E test",
        "authors": ["gents-ai contributors"],
        "tags": [],
        "assets": ["README.md", "pack_config.json"],
        "config": "pack_config.json",
        "inference_slots": [{
            "name": "primary",
            "agents": ["subject"],
            "description": "Primary model slot"
        }]
    });
    let config = json!({
        "tools": [{
            "tools_id": "subject-tools",
            "display_name": "Subject Tools"
        }],
        "contexts": [{
            "context_id": "subject-context",
            "display_name": "Subject Context",
            "system_prompt": "Answer concisely.",
            "tools_id": "subject-tools"
        }],
        "agents": [{
            "agent_slot": "subject",
            "display_name": "Subject",
            "inference_profile_id": "gents:inference-slot:primary",
            "context_id": "subject-context",
            "enabled": true
        }]
    });
    std::fs::write(
        pack_dir.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(pack_dir.join("README.md"), b"# Cross-Suite Subject\n").unwrap();
    std::fs::write(
        pack_dir.join("pack_config.json"),
        serde_json::to_vec_pretty(&config).unwrap(),
    )
    .unwrap();
}

fn desired_doc(collection: Collection, value: Value) -> DesiredStateApplyDocument {
    DesiredStateApplyDocument {
        collection,
        add: value.clone(),
        update: value,
    }
}

#[nuclei::test]
async fn cross_suite_batch_runs_two_suites_on_one_real_pooled_server_passes_acp_oracle_and_separates_reports(
) {
    gents::support::init_test_tracing();

    let prompt_alpha = "cross-suite-alpha-policy-prompt";
    let prompt_beta = "cross-suite-beta-orders-prompt";
    let backend = ScriptedBackend::start_with_plans(
        MODEL,
        vec![
            StreamPlan::new(prompt_alpha, vec![StreamResponse::text("alpha-ok")]),
            StreamPlan::new(prompt_beta, vec![StreamResponse::text("beta-ok")]),
        ],
    )
    .unwrap();

    let mut home = EmbeddedHome::create_temp("eval-cross-suite-pooled")
        .await
        .unwrap();
    let dirs = tempfile::tempdir().unwrap();
    let evaluator_path = dirs.path().join("evaluator.key");
    let evaluator = Arc::new(
        nuclei::task::spawn_blocking(move || KeyIdentity::load_or_create(evaluator_path, None))
            .await
            .unwrap(),
    );
    let evaluator_did = evaluator.did().to_owned();
    let capability = evaluator.client_signing_capability().unwrap();
    let evaluator_identity: Arc<dyn NodeIdentity> = evaluator.clone();
    home.set_evaluator(evaluator_identity.clone(), capability.clone());

    let admin =
        ConfigAccess::local_as(home.node.clone(), ::identity::Did::new(home.did()).unwrap());
    GrantSet::OperatorUser
        .grant(&admin, &::identity::Did::new(&evaluator_did).unwrap())
        .await
        .unwrap();
    let access = home.client_access(&evaluator_did).unwrap();
    let owner = home.did().to_owned();

    let make_stage = |prompt: &str| {
        json!({
            "stage_id": "only",
            "prompt": prompt,
            "deadline_secs": UNREACHED_DEADLINE.as_secs(),
            "capture": [{
                "kind": "documents",
                "name": "messages",
                "collection": "AgentMessage",
                "filter": { "session_id": { "_eq": "$session" } },
                "fields": ["sequence", "outcome"]
            }],
            "checks": [{
                "check": "captured_rows_count",
                "tier": "acceptance",
                "params": { "name": "messages", "min": 3, "max": 3 },
                "weight": 1
            }]
        })
    };

    let def_alpha = json!({
        "definition_id": "suite-alpha-policy",
        "node_did": owner,
        "title": "Suite Alpha (Strict ACP)",
        "comparability_version": 1,
        "subject": {
            "kind": "agent",
            "inference_slots": ["primary"],
            "core_packs": [],
            "host_bash": false
        },
        "cases": [{
            "case_id": "alpha-strict",
            "split": "train",
            "stages": [make_stage(prompt_alpha)]
        }]
    });
    let def_beta = json!({
        "definition_id": "suite-beta-orders",
        "node_did": owner,
        "title": "Suite Beta (Disjoint App Collection)",
        "comparability_version": 1,
        "subject": {
            "kind": "agent",
            "inference_slots": ["primary"],
            "core_packs": [],
            "host_bash": false
        },
        "cases": [{
            "case_id": "beta-orders",
            "split": "validation",
            "fixtures": {
                "schemas": ["type CrossSuiteOrder { label: String }"],
                "documents": [{
                    "collection": "CrossSuiteOrder",
                    "document": { "label": "order-1" }
                }]
            },
            "stages": [make_stage(prompt_beta)]
        }]
    });

    let plan = DesiredStateApplyPlan::new(vec![
        desired_doc(Collection::Node, json!({ "node_did": owner })),
        desired_doc(
            Collection::InferenceBackend,
            json!({
                "backend_id": "shared-vllm",
                "node_did": owner,
                "name": "Shared Backend",
                "provider_kind": "OpenAiCompatible",
                "openai_wire_api": "chat_completions",
                "endpoint": backend.endpoint(),
                "auth": { "kind": "unauthenticated" }
            }),
        ),
        desired_doc(
            Collection::InferenceProfile,
            json!({
                "profile_id": "shared-profile",
                "node_did": owner,
                "display_name": "Shared Profile",
                "backend_id": "shared-vllm",
                "model_name": MODEL
            }),
        ),
        desired_doc(Collection::EvalDefinition, def_alpha),
        desired_doc(Collection::EvalDefinition, def_beta),
    ])
    .unwrap();
    access
        .transact_write("eval.test.cross_suite_setup", |txn| {
            let plan = &plan;
            Box::pin(async move {
                apply_desired_state_plan(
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

    let pack_dir = dirs.path().join("pack");
    write_minimal_subject_pack(&pack_dir);
    let runs_dir = dirs.path().join("eval").join("runs");
    std::fs::create_dir_all(&runs_dir).unwrap();

    let make_req = |run_id: &str, definition_id: &str, split: EvalSplit| RunRequest {
        run_id: run_id.to_owned(),
        owner: owner.clone(),
        evaluator_did: evaluator_did.clone(),
        definition_id: definition_id.to_owned(),
        split,
        case_ids: None,
        cells: vec![CellRequest {
            cell_id: "subject".to_owned(),
            label: "subject".to_owned(),
            source: CellSource::Directory(pack_dir.clone()),
            agent_slot: "subject".to_owned(),
            inference_profile_id: "shared-profile".to_owned(),
        }],
        trials_per_case: 1,
        seed_base: 1000,
        deadline_secs: None,
        concurrency: 1,
        max_infra_retries: 0,
        breaker_threshold: 1,
        purpose: "eval".to_owned(),
        source_commit: "test".to_owned(),
        source_dirty: false,
        captures: Vec::new(),
        runs_dir: runs_dir.clone(),
        divergences: Some(Vec::new()),
    };

    let req_alpha = make_req("run-suite-alpha", "suite-alpha-policy", EvalSplit::Train);
    let req_beta = make_req("run-suite-beta", "suite-beta-orders", EvalSplit::Validation);

    let executor = HostDrivenExecutor::in_process(
        DocumentRuntimeOptions::default(),
        Placement::dedicated_single(),
        runs_dir.clone(),
        test_edge(),
    )
    .unwrap()
    .with_core_pack_archives(&[])
    .with_evaluator_identity(evaluator_identity, capability);

    let run_options = RunOptions {
        scope: ScopeSelection::Pooled,
        ..RunOptions::default()
    };

    let results = run_batch(
        &access,
        &[req_alpha.clone(), req_beta.clone()],
        &executor,
        &CheckRegistry::builtin(),
        CancellationToken::new(),
        2,
        &run_options,
    )
    .await
    .unwrap();

    assert_eq!(results.len(), 2);
    let out_alpha = results[0]
        .outcome
        .as_ref()
        .unwrap_or_else(|e| panic!("run-suite-alpha failed: {e:#}"));
    let out_beta = results[1]
        .outcome
        .as_ref()
        .unwrap_or_else(|e| panic!("run-suite-beta failed: {e:#}"));
    assert_eq!((out_alpha.completed, out_alpha.not_evidence), (1, 0));
    assert_eq!((out_beta.completed, out_beta.not_evidence), (1, 0));

    let trials_alpha = load_trials(&access, &owner, "run-suite-alpha")
        .await
        .unwrap();
    let trials_beta = load_trials(&access, &owner, "run-suite-beta")
        .await
        .unwrap();
    assert_eq!(trials_alpha.len(), 1);
    assert_eq!(trials_beta.len(), 1);
    let t_alpha = &trials_alpha[0];
    let t_beta = &trials_beta[0];
    assert_eq!(
        t_alpha.identity.trial_node_did, t_beta.identity.trial_node_did,
        "both runs must execute on the SAME shared gents server generation"
    );
    for (run_id, trial) in [("run-suite-alpha", t_alpha), ("run-suite-beta", t_beta)] {
        let completion = trial.completion.as_ref().expect("completed trial");
        let stages = completion
            .stages
            .iter()
            .enumerate()
            .map(|(index, s)| {
                format!(
                    "{run_id} stage {index} ({}): terminal_state={:?} failure_kind={:?}",
                    s.stage_id, s.terminal_state, s.failure_kind
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            completion.stages.iter().all(|s| {
                s.terminal_state == Some(RequestLifecycleState::Completed)
                    && s.failure_kind.is_none()
            }),
            "not every stage completed cleanly:\n{stages}"
        );
        let verdicts = load_verdicts(&access, &owner, run_id).await.unwrap();
        assert_eq!(verdicts.len(), 1);
        assert_eq!(verdicts[0].kind, OutcomeKind::Passed);
        assert_eq!(verdicts[0].score_bp, Some(10_000));
    }

    // Verify per-run trial sidecars live under EACH run's own `trials/<trial_id>/`
    // and contain only that trial's own session/request lineage.
    let dir_alpha = runs_dir
        .join("run-suite-alpha")
        .join("trials")
        .join(&t_alpha.identity.trial_id);
    let dir_beta = runs_dir
        .join("run-suite-beta")
        .join("trials")
        .join(&t_beta.identity.trial_id);
    for (trial_dir, trial) in [(&dir_alpha, t_alpha), (&dir_beta, t_beta)] {
        let pooled_ev: gents_eval::runner::TrialEvidence =
            serde_json::from_slice(&std::fs::read(trial_dir.join(POOLED_EVIDENCE_FILE)).unwrap())
                .unwrap();
        assert_eq!(pooled_ev.locator.session_id, trial.identity.session_id);
        assert_eq!(pooled_ev.stages.len(), 1);

        let pooled_reqs: Value =
            serde_json::from_slice(&std::fs::read(trial_dir.join(POOLED_REQUESTS_FILE)).unwrap())
                .unwrap();
        let req_rows = pooled_reqs.as_array().expect("requests array");
        assert!(!req_rows.is_empty());
        assert!(
            req_rows
                .iter()
                .all(|row| row["session_id"].as_str() == Some(trial.identity.session_id.as_str())),
            "pooled_requests.json must contain only this tenant's session rows: {req_rows:#?}"
        );

        let pooled_transcript: gents_eval::runner::embedded::TrialTranscript =
            serde_json::from_slice(&std::fs::read(trial_dir.join(POOLED_TRANSCRIPT_FILE)).unwrap())
                .unwrap();
        assert_eq!(pooled_transcript.stages.len(), 1);
        assert_eq!(
            pooled_transcript.stages[0].session_id.as_deref(),
            Some(trial.identity.session_id.as_str())
        );

        let bindings = read_stage_bindings(trial_dir).expect("stage_bindings.json");
        assert_eq!(bindings.trial_id, trial.identity.trial_id);
        assert_eq!(bindings.session_id, trial.identity.session_id);
    }

    let ev_alpha = read_evidence_record(&dir_alpha).expect("alpha evidence.json");
    let ev_beta = read_evidence_record(&dir_beta).expect("beta evidence.json");
    let prov_alpha = ev_alpha.pooled.as_ref().expect("alpha pooled provenance");
    let prov_beta = ev_beta.pooled.as_ref().expect("beta pooled provenance");
    assert_eq!(
        prov_alpha.server_id, prov_beta.server_id,
        "two distinct suites must share ONE server generation"
    );
    assert_eq!(prov_alpha.wave_id, prov_beta.wave_id);
    assert_eq!(prov_alpha.co_tenants.len(), 2);
    assert!(prov_alpha.co_tenants.contains(&t_alpha.identity.trial_id));
    assert!(prov_alpha.co_tenants.contains(&t_beta.identity.trial_id));
    assert_eq!(prov_alpha.pooled_workload, PooledWorkload::StrictAcp);
    assert_eq!(
        prov_beta.pooled_workload,
        PooledWorkload::DisjointPublicCollections
    );

    let scope_alpha = ev_alpha.trial_scope.as_ref().expect("alpha trial_scope");
    let scope_beta = ev_beta.trial_scope.as_ref().expect("beta trial_scope");
    assert!(scope_alpha
        .agent_dids
        .iter()
        .all(|did| !scope_beta.agent_dids.contains(did)));
    assert!(scope_alpha
        .session_ids
        .iter()
        .all(|sid| !scope_beta.session_ids.contains(sid)));
    assert!(scope_alpha
        .stage_request_ids
        .iter()
        .all(|rid| !scope_beta.stage_request_ids.contains(rid)));

    // Verify separate valid reports exist for both runs.
    let report_alpha = load_report(&access, &owner, &runs_dir, "run-suite-alpha")
        .await
        .unwrap();
    let report_beta = load_report(&access, &owner, &runs_dir, "run-suite-beta")
        .await
        .unwrap();
    assert_eq!(report_alpha.run.run_id, "run-suite-alpha");
    assert_eq!(report_beta.run.run_id, "run-suite-beta");
    assert_eq!(report_alpha.cells[0].counts.pass, 1);
    assert_eq!(report_beta.cells[0].counts.pass, 1);

    let view_alpha = read_run_view(&runs_dir.join("run-suite-alpha")).expect("alpha report.json");
    let view_beta = read_run_view(&runs_dir.join("run-suite-beta")).expect("beta report.json");
    assert_eq!(view_alpha.report.cells[0].counts.pass, 1);
    assert_eq!(view_beta.report.cells[0].counts.pass, 1);

    // Resuming the finished batch runs 0 duplicate trials.
    let resumed = run_batch(
        &access,
        &[req_alpha, req_beta],
        &executor,
        &CheckRegistry::builtin(),
        CancellationToken::new(),
        2,
        &run_options,
    )
    .await
    .unwrap();
    assert_eq!(resumed[0].outcome.as_ref().unwrap().completed, 0);
    assert_eq!(resumed[1].outcome.as_ref().unwrap().completed, 0);
    assert_eq!(
        load_trials(&access, &owner, "run-suite-alpha")
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        load_trials(&access, &owner, "run-suite-beta")
            .await
            .unwrap()
            .len(),
        1
    );
}
