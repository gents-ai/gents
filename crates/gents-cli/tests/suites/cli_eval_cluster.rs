use std::path::{Path, PathBuf};
use std::sync::Arc;

use gents::eval::{load_trials, load_verdicts, OutcomeKind};
use gents::DocumentRuntimeOptions;
use gents_documents::test_support::{AdmitAllProfiles, SignedHome};
use gents_documents::{
    apply_desired_state_plan, DesiredStateApplyDocument, DesiredStateApplyPlan, EvalCase,
    EvalDefinition, EvalSplit,
};
use gents_eval::checks::CheckRegistry;
use gents_eval::runner::embedded::{
    boot_dedicated_child_cluster, capture_on_cluster, BootClusterOptions, HostDrivenExecutor,
};
use gents_eval::runner::spec::{fixtures, stage_specs};
use gents_eval::runner::view::read_evidence_record;
use gents_eval::runner::{
    read_stage_bindings, resume, run, Capture, CaptureResult, CellRequest, CellSource,
    InferenceBinding, NodeTarget, Placement, PooledWorkload, RunLocation, RunOptions, RunRequest,
    ScopeSelection, StageEvidence, StageSpec, TrialExecutor, TrialSpec,
};
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamPlan, StreamResponse,
};
use gents_pack::pack::{declared_paths, digest_declared_assets, PackManifest};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;
use gents_store::identity::{KeyIdentity, NodeIdentity};
use gents_store::node_extension::Extensions;
use gents_store::test_support::{test_edge, UNREACHED_DEADLINE};
use nuclei::sync::{watch, CancellationToken};
use serde_json::{json, Value};

pub(super) const MODEL: &str = "cluster-eval-model";

pub(super) fn gents_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_gents"))
}

fn desired_doc(collection: Collection, value: Value) -> DesiredStateApplyDocument {
    DesiredStateApplyDocument {
        collection,
        add: value.clone(),
        update: value,
    }
}

async fn apply_docs(
    access: &ConfigAccess,
    operation: &'static str,
    docs: Vec<DesiredStateApplyDocument>,
) {
    let plan = DesiredStateApplyPlan::new(docs).unwrap();
    access
        .transact_write(operation, |txn| {
            let plan = &plan;
            Box::pin(async move {
                apply_desired_state_plan(txn, plan, &AdmitAllProfiles)
                    .await
                    .map(|_| ())
            })
        })
        .await
        .unwrap();
}

pub(super) fn write_minimal_subject_pack(pack_dir: &Path) -> String {
    std::fs::create_dir_all(pack_dir).unwrap();
    let manifest_json = json!({
        "manifest_version": 1,
        "name": "eval_cluster_subject",
        "version": "0.1.0",
        "description": "Minimal subject pack for cluster equivalence and crash tests",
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
    let config_json = json!({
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
    let manifest_bytes = serde_json::to_vec_pretty(&manifest_json).unwrap();
    let config_bytes = serde_json::to_vec_pretty(&config_json).unwrap();
    let readme_bytes = b"# Eval Cluster Subject\n".as_slice();
    std::fs::write(pack_dir.join("manifest.json"), &manifest_bytes).unwrap();
    std::fs::write(pack_dir.join("README.md"), readme_bytes).unwrap();
    std::fs::write(pack_dir.join("pack_config.json"), &config_bytes).unwrap();
    let manifest: PackManifest = serde_json::from_value(manifest_json).unwrap();
    digest_declared_assets(&manifest, |path| match path {
        "manifest.json" => Ok(manifest_bytes.as_slice()),
        "README.md" => Ok(readme_bytes),
        "pack_config.json" => Ok(config_bytes.as_slice()),
        other => anyhow::bail!("unexpected asset {other}"),
    })
    .unwrap()
}

pub(super) fn frozen_inference_binding(endpoint: &str) -> InferenceBinding {
    InferenceBinding {
        profile: json!({
            "profile_id": "cluster-profile",
            "display_name": "Cluster Profile",
            "backend_id": "cluster-backend",
            "model_name": MODEL,
            "sampling_id": "cluster-sampling"
        }),
        backend: json!({
            "backend_id": "cluster-backend",
            "name": "Cluster Backend",
            "provider_kind": "OpenAiCompatible",
            "openai_wire_api": "chat_completions",
            "endpoint": endpoint,
            "auth": { "kind": "unauthenticated" }
        }),
        sampling: Some(json!({
            "sampling_id": "cluster-sampling",
            "display_name": "Cluster Sampling"
        })),
        execution: None,
        retry_policy: None,
        seed: 1000,
    }
}

#[cfg(unix)]
fn process_is_dead(pid: u32) -> bool {
    // SAFETY: kill(pid, 0) checks process existence without delivering a signal.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return false;
    }
    let err = std::io::Error::last_os_error();
    err.raw_os_error() == Some(libc::ESRCH)
}

#[nuclei::test]
async fn in_process_and_child_process_executors_produce_identical_stage_evidence_and_grade() {
    let marker = "cluster-equivalence-prompt";
    let reply = "Equivalence confirmed: 42";
    let backend = ScriptedBackend::start_with_plans(
        MODEL,
        vec![StreamPlan::new(
            marker,
            vec![StreamResponse::text(reply), StreamResponse::text(reply)],
        )],
    )
    .unwrap();

    let dir = tempfile::tempdir().unwrap();
    let pack_dir = dir.path().join("pack");
    let pack_digest = write_minimal_subject_pack(&pack_dir);
    let evaluator =
        Arc::new(KeyIdentity::load_or_create(dir.path().join("evaluator.key"), None).unwrap());
    let capability = evaluator.client_signing_capability().unwrap();

    let stage = StageSpec {
        stage_id: "verify".to_owned(),
        prompt: marker.to_owned(),
        seed: None,
        expect_fire: true,
        deadline_secs: Some(60),
        settle: false,
        continuation: None,
        review_previous: false,
        node: Some(NodeTarget::Primary),
        captures: vec![Capture::Documents {
            name: "messages".to_owned(),
            collection: "AgentMessage".to_owned(),
            filter: json!({ "session_id": { "_eq": "$session" } }),
            fields: vec!["sequence".to_owned(), "outcome".to_owned()],
            signer: false,
            signed_by: None,
            node: Some(NodeTarget::Primary),
        }],
    };
    let case: EvalCase = serde_json::from_value(json!({
        "case_id": "equivalence-case",
        "split": "train",
        "stages": [{
            "stage_id": "verify",
            "prompt": marker,
            "deadline_secs": 60,
            "checks": [{
                "check": "captured_rows_count",
                "tier": "acceptance",
                "params": { "name": "messages", "min": 3, "max": 3 },
                "weight": 1
            }]
        }]
    }))
    .unwrap();

    let make_spec = |trial_id: &str, trial_dir: PathBuf| TrialSpec {
        trial_id: trial_id.to_owned(),
        evaluator_did: evaluator.did().to_owned(),
        pack_dir: pack_dir.clone(),
        pack_digest: pack_digest.clone(),
        agent_slot: "subject".to_owned(),
        inference: frozen_inference_binding(backend.endpoint()),
        inference_slots: Default::default(),
        core_packs: Vec::new(),
        enabled_core_packs: Vec::new(),
        host_bash: false,
        fixtures: Default::default(),
        stages: vec![stage.clone()],
        node_count: 1,
        trial_dir,
        oauth_broker_file: None,
        script_key: None,
        progress: Default::default(),
        review: Default::default(),
        partial_evidence: Default::default(),
    };

    let edge = test_edge();
    let in_proc_runs = dir.path().join("in-proc-runs");
    let child_runs = dir.path().join("child-runs");
    std::fs::create_dir_all(&in_proc_runs).unwrap();
    std::fs::create_dir_all(&child_runs).unwrap();

    let in_proc_exec = HostDrivenExecutor::in_process(
        DocumentRuntimeOptions::default(),
        Placement::dedicated_single(),
        in_proc_runs.clone(),
        edge.clone(),
    )
    .unwrap()
    .with_core_pack_archives(&[])
    .with_evaluator_identity(evaluator.clone(), capability.clone());

    let child_exec = HostDrivenExecutor::child_process(
        gents_binary(),
        Placement::dedicated_single(),
        child_runs.clone(),
        edge,
    )
    .unwrap()
    .with_core_pack_archives(&[])
    .with_evaluator_identity(evaluator.clone(), capability);

    let in_proc_spec = make_spec("trial-in-process", in_proc_runs.join("trial-in-process"));
    let child_spec = make_spec(
        "trial-child-process",
        child_runs.join("trial-child-process"),
    );

    let _in_proc_locator = in_proc_exec.provision(&in_proc_spec).await;
    let in_proc_evidence = in_proc_exec
        .execute(&in_proc_spec, CancellationToken::new())
        .await;

    let _child_locator = child_exec.provision(&child_spec).await;
    let child_evidence = child_exec
        .execute(&child_spec, CancellationToken::new())
        .await;

    assert_eq!(in_proc_evidence.stages.len(), 1);
    assert_eq!(child_evidence.stages.len(), 1);

    let s_in = &in_proc_evidence.stages[0];
    let s_ch = &child_evidence.stages[0];
    assert_eq!(s_in.stage_id, s_ch.stage_id);
    assert_eq!(s_in.terminal_state, Some(RequestLifecycleState::Completed));
    assert_eq!(s_in.terminal_state, s_ch.terminal_state);
    assert_eq!(s_in.failure_kind, None);
    assert_eq!(s_in.failure_kind, s_ch.failure_kind);
    let in_msg_contents: Vec<_> = s_in
        .messages
        .iter()
        .map(|msg| (msg.role.as_str(), msg.content.as_str()))
        .collect();
    let ch_msg_contents: Vec<_> = s_ch
        .messages
        .iter()
        .map(|msg| (msg.role.as_str(), msg.content.as_str()))
        .collect();
    assert_eq!(in_msg_contents, ch_msg_contents);
    assert!(
        in_msg_contents
            .iter()
            .any(|(role, content)| *role == "assistant" && *content == reply),
        "{in_msg_contents:?}"
    );
    assert_eq!(s_in.tool_calls.len(), s_ch.tool_calls.len());
    assert_eq!(s_in.inference_calls.len(), s_ch.inference_calls.len());
    assert_eq!(s_in.captures.len(), s_ch.captures.len());
    let strip_doc_id = |capture: Option<&CaptureResult>| match capture {
        Some(CaptureResult::Documents { rows }) => rows
            .iter()
            .map(|row| (row["sequence"].clone(), row["outcome"].clone()))
            .collect::<Vec<_>>(),
        other => panic!("expected Documents capture, got {other:?}"),
    };
    assert_eq!(
        strip_doc_id(s_in.captures.get("messages")),
        strip_doc_id(s_ch.captures.get("messages"))
    );

    let registry = CheckRegistry::builtin();
    let v_in = gents_eval::runner::grade(&case, &in_proc_evidence, &registry);
    let v_ch = gents_eval::runner::grade(&case, &child_evidence, &registry);
    assert_eq!(v_in, v_ch);
    assert_eq!(v_in.len(), 1);
    assert_eq!(v_in[0].kind, OutcomeKind::Passed);
    assert_eq!(v_in[0].score_bp, Some(10_000));

    let in_bindings = read_stage_bindings(&in_proc_spec.trial_dir).unwrap();
    let ch_bindings = read_stage_bindings(&child_spec.trial_dir).unwrap();
    assert!(in_bindings.stages["verify"].request_id.is_some());
    assert!(ch_bindings.stages["verify"].request_id.is_some());
}

#[cfg(unix)]
#[nuclei::test]
async fn mid_stage_sigkill_records_one_host_result_persists_bindings_resumes_cleanly_and_leaves_no_orphans(
) {
    let marker = "cluster-sigkill-crash-prompt";
    let reply = "Recovered cleanly on resume";
    let backend = ScriptedBackend::start_with_plans(
        MODEL,
        vec![StreamPlan::new(
            marker,
            vec![
                StreamResponse::text("held before kill"),
                StreamResponse::text(reply),
            ],
        )],
    )
    .unwrap();
    let held = backend.hold(marker);

    let home = SignedHome::start("eval-sigkill-resume", Extensions::none()).await;
    let dir = tempfile::tempdir().unwrap();
    let pack_dir = dir.path().join("pack");
    write_minimal_subject_pack(&pack_dir);

    let owner = home.store.node_identity.did().to_owned();
    let user_identity: Arc<dyn NodeIdentity> = Arc::new(home.user.clone());
    let user_capability = home.user.client_signing_capability().unwrap();
    let definition_id = "crash-resume-def";
    let case_json = json!({
        "case_id": "crash-case",
        "split": "train",
        "stages": [{
            "stage_id": "only",
            "prompt": marker,
            "deadline_secs": 60,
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
        }]
    });
    apply_docs(
        &home.user_access,
        "eval.test.crash_setup",
        vec![
            desired_doc(
                Collection::InferenceBackend,
                json!({
                    "backend_id": "crash-backend",
                    "node_did": owner,
                    "name": "Crash Backend",
                    "provider_kind": "OpenAiCompatible",
                    "openai_wire_api": "chat_completions",
                    "endpoint": backend.endpoint(),
                    "auth": { "kind": "unauthenticated" }
                }),
            ),
            desired_doc(
                Collection::InferenceProfile,
                json!({
                    "profile_id": "crash-profile",
                    "node_did": owner,
                    "display_name": "Crash Profile",
                    "backend_id": "crash-backend",
                    "model_name": MODEL
                }),
            ),
            desired_doc(
                Collection::EvalDefinition,
                json!({
                    "definition_id": definition_id,
                    "node_did": owner,
                    "title": "Crash Resume Definition",
                    "comparability_version": 1,
                    "subject": {
                        "kind": "agent",
                        "inference_slots": ["primary"],
                        "core_packs": [],
                        "host_bash": false
                    },
                    "cases": [case_json]
                }),
            ),
        ],
    )
    .await;

    let runs_dir = dir.path().join("runs");
    std::fs::create_dir_all(&runs_dir).unwrap();
    let run_id = "run-sigkill-resume";
    let request = RunRequest {
        run_id: run_id.to_owned(),
        owner: owner.clone(),
        evaluator_did: home.user.did().to_owned(),
        definition_id: definition_id.to_owned(),
        split: EvalSplit::Train,
        case_ids: None,
        cells: vec![CellRequest {
            cell_id: "subject".to_owned(),
            label: "subject".to_owned(),
            source: CellSource::Directory(pack_dir),
            agent_slot: "subject".to_owned(),
            inference_profile_id: "crash-profile".to_owned(),
        }],
        trials_per_case: 1,
        seed_base: 1000,
        deadline_secs: None,
        concurrency: 1,
        max_infra_retries: 1,
        breaker_threshold: 1,
        purpose: "eval".to_owned(),
        source_commit: "test".to_owned(),
        source_dirty: false,
        captures: Vec::new(),
        runs_dir: runs_dir.clone(),
        divergences: Some(Vec::new()),
    };

    let (pid_tx, mut pid_rx) = watch::channel(None::<u32>);
    let edge = test_edge();
    let first_exec = HostDrivenExecutor::child_process(
        gents_binary(),
        Placement::dedicated_single(),
        runs_dir.clone(),
        edge.clone(),
    )
    .unwrap()
    .with_core_pack_archives(&[])
    .with_evaluator_identity(user_identity.clone(), user_capability.clone())
    .with_on_cluster_ready(Arc::new(move |_trial_id, cluster| {
        let _ = pid_tx.send(cluster.primary().control().pid());
    }));

    let cancel = CancellationToken::new();
    let registry = CheckRegistry::builtin();
    let run_options = RunOptions::default();
    let (first_result, killed_pid) = nuclei::join!(
        async {
            run(
                &home.user_access,
                &request,
                &first_exec,
                &registry,
                cancel,
                &run_options,
            )
            .await
        },
        async {
            held.entered().await;
            let pid = pid_rx
                .wait_for(Option::is_some)
                .await
                .expect("child pid published")
                .unwrap();
            // SAFETY: pid belongs to our spawned child runtime server.
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGKILL);
            }
            pid
        }
    );

    assert!(
        process_is_dead(killed_pid),
        "killed child runtime server pid {killed_pid} must not remain alive"
    );
    let first_error = first_result
        .expect_err("mid-stage SIGKILL with breaker_threshold=1 must stop the run as not_evidence");
    let down = gents_eval::runner::provider_down(&first_error)
        .unwrap_or_else(|| panic!("expected ProviderDown after SIGKILL: {first_error:#}"));
    assert_eq!(
        down.cause,
        gents_eval::runner::ProviderDownCause::NoEvidence { consecutive: 1 }
    );
    assert!(down.outcome.breaker_tripped, "{:#?}", down.outcome);
    assert_eq!(down.outcome.completed, 1, "{:#?}", down.outcome);
    assert_eq!(down.outcome.abandoned, 0, "{:#?}", down.outcome);
    assert!(!down.outcome.cancelled, "{:#?}", down.outcome);

    let trials_after_crash = load_trials(&home.user_access, &owner, run_id)
        .await
        .unwrap();
    assert_eq!(
        trials_after_crash.len(),
        1,
        "mid-stage SIGKILL must record exactly one host-written trial attempt: {trials_after_crash:#?}"
    );
    assert!(
        trials_after_crash[0].completion.is_some(),
        "host must finalize the crashed attempt as not_evidence: {trials_after_crash:#?}"
    );

    let first_trial_dir = runs_dir
        .join(run_id)
        .join("trials")
        .join(&trials_after_crash[0].identity.trial_id);
    let persisted = read_stage_bindings(&first_trial_dir).unwrap();
    assert!(
        persisted
            .stages
            .get("only")
            .and_then(|entry| entry.request_id.as_deref())
            .is_some(),
        "stage request_id must be persisted incrementally before crash: {persisted:#?}"
    );

    backend.release(marker);
    let (resume_pid_tx, resume_pid_rx) = watch::channel(None::<u32>);
    let resume_exec = HostDrivenExecutor::child_process(
        gents_binary(),
        Placement::dedicated_single(),
        runs_dir.clone(),
        edge,
    )
    .unwrap()
    .with_core_pack_archives(&[])
    .with_evaluator_identity(user_identity, user_capability)
    .with_on_cluster_ready(Arc::new(move |_trial_id, cluster| {
        let _ = resume_pid_tx.send(cluster.primary().control().pid());
    }));

    let resumed = resume(
        &home.user_access,
        RunLocation {
            owner: &owner,
            run_id,
            runs_dir: &runs_dir,
        },
        &resume_exec,
        &CheckRegistry::builtin(),
        CancellationToken::new(),
        &RunOptions::default(),
    )
    .await
    .unwrap();

    assert_eq!(resumed.completed, 1, "{resumed:#?}");
    let verdicts = load_verdicts(&home.user_access, &owner, run_id)
        .await
        .unwrap();
    assert!(
        verdicts
            .iter()
            .any(|v| v.kind == OutcomeKind::Passed && v.score_bp == Some(10_000)),
        "resumed attempt must pass: {verdicts:#?}"
    );
    if let Some(resumed_pid) = *resume_pid_rx.borrow() {
        assert!(
            process_is_dead(resumed_pid),
            "resumed child runtime server pid {resumed_pid} must exit cleanly on teardown"
        );
    }
}

#[cfg(unix)]
#[nuclei::test]
async fn dedicated_multinode_pinc_cluster_survives_peer_kill_restart_and_captures_across_peers() {
    let dir = tempfile::tempdir().unwrap();
    let pack_dir = dir.path().join("pack");
    let pack_digest = write_minimal_subject_pack(&pack_dir);
    let backend = ScriptedBackend::start_with_plans(MODEL, Vec::new()).unwrap();
    let evaluator =
        Arc::new(KeyIdentity::load_or_create(dir.path().join("evaluator.key"), None).unwrap());
    let capability = evaluator.client_signing_capability().unwrap();
    let edge = test_edge();
    let spec = TrialSpec {
        trial_id: "multinode-pinc-trial".to_owned(),
        evaluator_did: evaluator.did().to_owned(),
        pack_dir,
        pack_digest,
        agent_slot: "subject".to_owned(),
        inference: frozen_inference_binding(backend.endpoint()),
        inference_slots: Default::default(),
        core_packs: Vec::new(),
        enabled_core_packs: Vec::new(),
        host_bash: false,
        fixtures: Default::default(),
        stages: Vec::new(),
        node_count: 1,
        trial_dir: dir.path().to_path_buf(),
        oauth_broker_file: None,
        script_key: None,
        progress: Default::default(),
        review: Default::default(),
        partial_evidence: Default::default(),
    };

    let gents_bin = gents_binary();
    let (cluster, mut tenant, locator) = boot_dedicated_child_cluster(BootClusterOptions {
        binary: &gents_bin,
        base_dir: dir.path(),
        node_count: 2,
        spec: &spec,
        core_pack_archives: &[],
        evaluator,
        capability,
        edge: &edge,
    })
    .await
    .unwrap();

    assert_eq!(cluster.len(), 2);
    assert_eq!(locator.peer_node_dids.len(), 1);
    assert_ne!(cluster.primary().did(), cluster.node(1).unwrap().did());

    for index in 0..2 {
        let node = cluster.node(index).unwrap();
        let peer_id = node.control().p2p_peer_id();
        let addrs = node.control().p2p_listen_addresses();
        assert!(
            peer_id.as_deref().is_some_and(|id| !id.is_empty()),
            "node {index} must boot with a live PINC peer id"
        );
        assert!(
            addrs.iter().any(|addr| addr.contains("127.0.0.1:")),
            "node {index} must bind loopback PINC listen address: {addrs:?}"
        );

        let node_did = node.did().to_owned();
        apply_docs(
            tenant.access(index).unwrap(),
            "eval.test.seed_peer_sampling",
            vec![
                desired_doc(Collection::Node, json!({ "node_did": node_did })),
                desired_doc(
                    Collection::InferenceSampling,
                    json!({
                        "sampling_id": format!("peer-{index}-sampling"),
                        "node_did": node_did,
                        "display_name": format!("Peer {index} Sampling")
                    }),
                ),
            ],
        )
        .await;
    }

    let pid_node_0 = cluster.node(0).unwrap().control().pid().unwrap();
    let pid_before = cluster.node(1).unwrap().control().pid().unwrap();
    let did_before = cluster.node(1).unwrap().did().to_owned();

    cluster.kill_node(1).await.unwrap();
    assert!(!cluster.node(1).unwrap().control().is_running());
    assert!(
        process_is_dead(pid_before),
        "peer 1 pid {pid_before} must be dead after kill_node"
    );

    cluster.restart_node(1, &mut tenant).await.unwrap();

    let restarted = cluster.node(1).unwrap();
    assert!(restarted.control().is_running());
    assert_eq!(
        restarted.did(),
        did_before,
        "restarted peer must preserve its DID identity"
    );
    let pid_after = restarted.control().pid().unwrap();
    assert_ne!(pid_after, pid_before);
    assert!(restarted.control().p2p_peer_id().is_some());

    let captures = capture_on_cluster(
        &cluster,
        &tenant,
        "multinode-session",
        &[
            Capture::Documents {
                name: "primary_only".to_owned(),
                collection: "InferenceSampling".to_owned(),
                filter: json!({}),
                fields: vec!["sampling_id".to_owned(), "display_name".to_owned()],
                signer: false,
                signed_by: None,
                node: Some(NodeTarget::Primary),
            },
            Capture::Documents {
                name: "peer_one_only".to_owned(),
                collection: "InferenceSampling".to_owned(),
                filter: json!({}),
                fields: vec!["sampling_id".to_owned(), "display_name".to_owned()],
                signer: false,
                signed_by: None,
                node: Some(NodeTarget::Index(1)),
            },
            Capture::Documents {
                name: "all_peers".to_owned(),
                collection: "InferenceSampling".to_owned(),
                filter: json!({}),
                fields: vec!["sampling_id".to_owned(), "display_name".to_owned()],
                signer: false,
                signed_by: None,
                node: Some(NodeTarget::All),
            },
        ],
    )
    .await;

    let Some(CaptureResult::Documents { rows: primary_rows }) = captures.get("primary_only") else {
        panic!("missing primary_only capture: {captures:#?}");
    };
    assert!(
        primary_rows
            .iter()
            .any(|row| row["sampling_id"] == "peer-0-sampling"),
        "{primary_rows:#?}"
    );

    let Some(CaptureResult::Documents { rows: peer_rows }) = captures.get("peer_one_only") else {
        panic!("missing peer_one_only capture: {captures:#?}");
    };
    assert!(
        peer_rows
            .iter()
            .any(|row| row["sampling_id"] == "peer-1-sampling"),
        "peer 1 committed document must survive SIGKILL + restart: {peer_rows:#?}"
    );

    let Some(CaptureResult::Documents { rows: all_rows }) = captures.get("all_peers") else {
        panic!("missing all_peers capture: {captures:#?}");
    };
    assert!(
        all_rows
            .iter()
            .any(|row| row["sampling_id"] == "peer-0-sampling" && row["_node_index"] == 0),
        "{all_rows:#?}"
    );
    assert!(
        all_rows
            .iter()
            .any(|row| row["sampling_id"] == "peer-1-sampling" && row["_node_index"] == 1),
        "{all_rows:#?}"
    );

    cluster.shutdown().await;
    assert!(process_is_dead(pid_node_0));
    assert!(process_is_dead(pid_after));
}

const SEED_ITEM_SDL: &str = "type SeedItem {\n  label: String\n}\n";
const PART_SDL: &str = "type Part {\n  sku: String\n}\n";

fn trigger_pack_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../gents/tests/fixtures/eval_runner/trigger_pack")
}

fn directory_pack_digest(pack_dir: &Path) -> String {
    let manifest: PackManifest =
        serde_json::from_slice(&std::fs::read(pack_dir.join("manifest.json")).unwrap()).unwrap();
    let files: std::collections::BTreeMap<String, Vec<u8>> = declared_paths(&manifest)
        .into_iter()
        .map(|path| {
            let bytes = std::fs::read(pack_dir.join(&path)).unwrap();
            (path, bytes)
        })
        .collect();
    digest_declared_assets(&manifest, |path| match files.get(path) {
        Some(bytes) => Ok(bytes.as_slice()),
        None => anyhow::bail!("unexpected asset {path}"),
    })
    .unwrap()
}

pub(super) fn rows_between(name: &str, min: u64, max: u64) -> Value {
    json!({
        "check": "captured_rows_count",
        "tier": "acceptance",
        "params": { "name": name, "min": min, "max": max },
        "weight": 1
    })
}

fn captured_rows(stage: &StageEvidence, name: &str) -> Vec<Value> {
    match stage.captures.get(name) {
        Some(CaptureResult::Documents { rows }) => rows.clone(),
        other => panic!("stage {} capture {name}: {other:?}", stage.stage_id),
    }
}

fn captured_field(rows: &[Value], field: &str) -> Vec<String> {
    let mut values: Vec<String> = rows
        .iter()
        .map(|row| row[field].as_str().unwrap_or_default().to_owned())
        .collect();
    values.sort();
    values.dedup();
    values
}

#[nuclei::test]
async fn a_declared_two_node_case_runs_each_stage_capture_and_fixture_on_the_node_it_names() {
    let peer_marker = "peer-stage-marker";
    let backend = ScriptedBackend::start_with_plans(
        MODEL,
        vec![
            StreamPlan::new("Seeded item: wh-1", vec![StreamResponse::text("seen wh-1")]),
            StreamPlan::new(peer_marker, vec![StreamResponse::text("peer ack")]),
        ],
    )
    .unwrap();

    let definition: EvalDefinition = serde_json::from_value(json!({
        "definition_id": "two-node",
        "node_did": "did:key:zTwoNodeDefinitionOwner",
        "comparability_version": 1,
        "subject": { "kind": "agent", "inference_slots": ["primary"] },
        "cases": [{
            "case_id": "peered",
            "split": "train",
            "nodes": 2,
            "fixtures": {
                "schemas": [SEED_ITEM_SDL, PART_SDL],
                "documents": [
                    { "collection": "Part", "document": { "sku": "on-zero" }, "node": 0 },
                    { "collection": "Part", "document": { "sku": "on-one" }, "node": 1 },
                    { "collection": "Part", "document": { "sku": "on-both" } }
                ]
            },
            "stages": [
                {
                    "stage_id": "fire",
                    "seed": { "collection": "SeedItem", "document": { "label": "wh-1" } },
                    "deadline_secs": 240,
                    "capture": [
                        { "kind": "runs", "name": "fired", "trigger_id": "seed-trigger" }
                    ],
                    "checks": [rows_between("fired", 1, 1)]
                },
                {
                    "stage_id": "peer",
                    "node": 1,
                    "prompt": format!("{peer_marker} on $trial of $node_0_did and $node_1_did"),
                    "deadline_secs": 240,
                    "settle": true,
                    "continuation": { "prompt": "Carry on.", "max": 2, "until": "zero_only" },
                    "capture": [
                        { "kind": "documents", "name": "zero_only", "collection": "Part",
                            "filter": { "sku": { "_eq": "on-zero" } }, "fields": ["sku"],
                            "node": 0 },
                        { "kind": "runs", "name": "fired_on_zero", "node": 0 },
                        { "kind": "runs", "name": "fired_here" },
                        { "kind": "documents", "name": "parts_on_zero", "collection": "Part",
                            "filter": {}, "fields": ["sku"], "node": 0 },
                        { "kind": "documents", "name": "parts_here", "collection": "Part",
                            "filter": {}, "fields": ["sku"] },
                        { "kind": "documents", "name": "requests_of_zero",
                            "collection": "AgentRequest",
                            "filter": { "node_did": { "_eq": "$node_0_did" } },
                            "fields": ["node_did", "agent_did"], "node": 0 },
                        { "kind": "documents", "name": "requests_here",
                            "collection": "AgentRequest",
                            "filter": { "node_did": { "_eq": "$node_1_did" } },
                            "fields": ["node_did", "agent_did"] }
                    ],
                    "checks": [
                        rows_between("fired_on_zero", 0, 0),
                        {
                            "check": "captured_fields_match",
                            "tier": "acceptance",
                            "params": {
                                "name": "parts_here",
                                "min_rows": 2,
                                "max_rows": 2,
                                "expect": [{ "field": "sku", "matches": "^on-(one|both)$" }]
                            },
                            "weight": 1
                        }
                    ]
                }
            ]
        }]
    }))
    .unwrap();
    definition.validate().unwrap();
    let case = &definition.cases[0];
    assert_eq!(
        gents_eval::runner::harness::case_problems(case, definition.fixtures.as_ref()),
        Vec::<String>::new()
    );

    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("runs");
    std::fs::create_dir_all(&runs).unwrap();
    let evaluator =
        Arc::new(KeyIdentity::load_or_create(dir.path().join("evaluator.key"), None).unwrap());
    let capability = evaluator.client_signing_capability().unwrap();
    let pack_dir = trigger_pack_dir();
    let spec = TrialSpec {
        trial_id: "two-node-trial".to_owned(),
        evaluator_did: evaluator.did().to_owned(),
        pack_digest: directory_pack_digest(&pack_dir),
        agent_slot: "seeded".to_owned(),
        inference: frozen_inference_binding(backend.endpoint()),
        inference_slots: Default::default(),
        core_packs: Vec::new(),
        enabled_core_packs: Vec::new(),
        host_bash: false,
        fixtures: fixtures(
            &pack_dir,
            definition.fixtures.as_ref(),
            case.fixtures.as_ref(),
        )
        .unwrap(),
        stages: stage_specs(case, &[]),
        node_count: case.node_count(),
        trial_dir: runs.join("two-node-trial"),
        pack_dir,
        oauth_broker_file: None,
        script_key: None,
        progress: Default::default(),
        review: Default::default(),
        partial_evidence: Default::default(),
    };
    let executor = HostDrivenExecutor::child_process(
        gents_binary(),
        Placement::dedicated_single(),
        runs,
        test_edge(),
    )
    .unwrap()
    .with_core_pack_archives(&[])
    .with_evaluator_identity(evaluator, capability);

    let locator = executor.provision(&spec).await;
    assert_eq!(locator.peer_node_dids.len(), 1, "{locator:#?}");
    let (node_0, node_1) = (&locator.trial_node_did, &locator.peer_node_dids[0]);
    assert_ne!(node_0, node_1);
    let evidence = executor.execute(&spec, CancellationToken::new()).await;

    let [fire, peer] = &evidence.stages[..] else {
        panic!("both stages run: {evidence:#?}");
    };
    for stage in [fire, peer] {
        assert_eq!(
            (stage.failure_kind, stage.terminal_state),
            (None, Some(RequestLifecycleState::Completed)),
            "{stage:#?}"
        );
    }
    let bindings = read_stage_bindings(&spec.trial_dir).unwrap();
    assert_eq!(
        (
            &bindings.stages["fire"].node_did,
            &bindings.stages["peer"].node_did
        ),
        (node_0, node_1)
    );
    let subject = |stage: &StageEvidence| stage.subject_agent.as_ref().unwrap().agent_did.clone();
    assert_ne!(
        subject(fire),
        subject(peer),
        "each node installs a subject of its own"
    );

    let prompted = format!("{peer_marker} on {node_1} of {node_0} and {node_1}");
    assert!(
        peer.messages
            .iter()
            .any(|message| message.content == "peer ack"),
        "{:#?}",
        peer.messages
    );
    let bodies = backend.observed_completion_bodies();
    assert!(
        !bodies
            .iter()
            .any(|body| body.to_string().contains("Carry on.")),
        "no continuation prod reaches a provider: {bodies:#?}"
    );
    assert!(bodies
        .iter()
        .any(|body| body.to_string().contains(&prompted)));

    assert_eq!(captured_rows(fire, "fired").len(), 1);
    assert_eq!(
        (peer.prods, captured_rows(peer, "zero_only").len()),
        (0, 1),
        "the continuation reads its until capture on node 0, which already holds the row"
    );
    assert_eq!(
        captured_rows(peer, "fired_on_zero"),
        Vec::<Value>::new(),
        "the run node 0 fired before this stage is not one of this stage's"
    );
    assert_eq!(captured_rows(peer, "fired_here"), Vec::<Value>::new());
    assert_eq!(
        captured_field(&captured_rows(peer, "parts_on_zero"), "sku"),
        ["on-both", "on-zero"]
    );
    assert_eq!(
        captured_field(&captured_rows(peer, "parts_here"), "sku"),
        ["on-both", "on-one"]
    );
    let of_zero = captured_rows(peer, "requests_of_zero");
    assert_eq!(
        captured_field(&of_zero, "node_did"),
        std::slice::from_ref(node_0)
    );
    assert_eq!(captured_field(&of_zero, "agent_did"), [subject(fire)]);
    let here = captured_rows(peer, "requests_here");
    assert_eq!(
        captured_field(&here, "node_did"),
        std::slice::from_ref(node_1)
    );
    assert_eq!(captured_field(&here, "agent_did"), [subject(peer)]);

    let verdicts = gents_eval::runner::grade(case, &evidence, &CheckRegistry::builtin());
    assert!(
        !verdicts.is_empty()
            && verdicts
                .iter()
                .all(|verdict| verdict.kind == OutcomeKind::Passed
                    && verdict.score_bp == Some(10_000)),
        "{verdicts:#?}"
    );

    let usage = evidence
        .subject_usage
        .as_ref()
        .expect("the subject's usage is read from both nodes");
    assert_eq!(
        (usage.requests, usage.turns.calls),
        (2, 2),
        "node 0 ran the fired request and node 1 the prompt: {usage:#?}"
    );
    assert!(
        evidence.usage.input_tokens.is_some_and(|tokens| tokens > 0),
        "{:#?}",
        evidence.usage
    );
}

#[nuclei::test]
async fn pooled_multi_tenant_waves_isolate_concurrent_trials_and_route_dedicated_cases() {
    let prompt_a = "pooled-wave1-strict-a";
    let prompt_b = "pooled-wave1-public-b";
    let prompt_b2 = "pooled-wave2-public-b-conflict";
    let prompt_d_needle = "dedicated-only-case";
    let prompt_d = format!(
        "{prompt_d_needle} {}",
        gents_eval::runner::harness::URL_TOKEN
    );

    let backend = ScriptedBackend::start_with_plans(
        MODEL,
        vec![
            StreamPlan::new(prompt_a, vec![StreamResponse::text("reply-a")]),
            StreamPlan::new(prompt_b, vec![StreamResponse::text("reply-b")]),
            StreamPlan::new(prompt_b2, vec![StreamResponse::text("reply-b2")]),
            StreamPlan::new(
                prompt_d_needle,
                vec![StreamResponse::text("reply-dedicated")],
            ),
        ],
    )
    .unwrap();

    let home = SignedHome::start("eval-pooled-mt", Extensions::none()).await;
    let dir = tempfile::tempdir().unwrap();
    let pack_dir = dir.path().join("pack");
    write_minimal_subject_pack(&pack_dir);

    let owner = home.store.node_identity.did().to_owned();
    let user_identity: Arc<dyn NodeIdentity> = Arc::new(home.user.clone());
    let user_capability = home.user.client_signing_capability().unwrap();
    let definition_id = "pooled-mt-def";
    let note_sdl = "type TenantNoteB { label: String }";

    let make_message_stage = |prompt: &str| {
        json!({
            "stage_id": "only",
            "prompt": prompt,
            "deadline_secs": 60,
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

    let cases_json = json!([
        {
            "case_id": "pooled-strict-a",
            "split": "train",
            "stages": [make_message_stage(prompt_a)]
        },
        {
            "case_id": "pooled-public-b",
            "split": "train",
            "fixtures": {
                "schemas": [note_sdl],
                "documents": [{
                    "collection": "TenantNoteB",
                    "document": { "label": "wave-1-note" }
                }]
            },
            "stages": [make_message_stage(prompt_b)]
        },
        {
            "case_id": "pooled-public-b-wave2",
            "split": "train",
            "fixtures": {
                "schemas": [note_sdl],
                "documents": [{
                    "collection": "TenantNoteB",
                    "document": { "label": "wave-2-note" }
                }]
            },
            "stages": [{
                "stage_id": "only",
                "prompt": prompt_b2,
                "deadline_secs": 60,
                "capture": [
                    {
                        "kind": "documents",
                        "name": "messages",
                        "collection": "AgentMessage",
                        "filter": { "session_id": { "_eq": "$session" } },
                        "fields": ["sequence", "outcome"]
                    },
                    {
                        "kind": "documents",
                        "name": "notes",
                        "collection": "TenantNoteB",
                        "filter": {},
                        "fields": ["label"]
                    }
                ],
                "checks": [
                    {
                        "check": "captured_rows_count",
                        "tier": "acceptance",
                        "params": { "name": "notes", "min": 1, "max": 1 },
                        "weight": 1
                    },
                    {
                        "check": "captured_fields_match",
                        "tier": "acceptance",
                        "params": {
                            "name": "notes",
                            "expect": [{ "field": "label", "equals": "wave-2-note" }]
                        },
                        "weight": 1
                    }
                ]
            }]
        },
        {
            "case_id": "dedicated-c",
            "split": "train",
            "fixtures": {
                "documents": [{
                    "collection": "$fixture_server",
                    "document": {
                        "routes": [{ "path": "/ping", "body": "ok" }]
                    }
                }]
            },
            "stages": [make_message_stage(&prompt_d)]
        }
    ]);

    apply_docs(
        &home.user_access,
        "eval.test.pooled_mt_setup",
        vec![
            desired_doc(
                Collection::InferenceBackend,
                json!({
                    "backend_id": "pooled-backend",
                    "node_did": owner,
                    "name": "Pooled Backend",
                    "provider_kind": "OpenAiCompatible",
                    "openai_wire_api": "chat_completions",
                    "endpoint": backend.endpoint(),
                    "auth": { "kind": "unauthenticated" }
                }),
            ),
            desired_doc(
                Collection::InferenceProfile,
                json!({
                    "profile_id": "pooled-profile",
                    "node_did": owner,
                    "display_name": "Pooled Profile",
                    "backend_id": "pooled-backend",
                    "model_name": MODEL
                }),
            ),
            desired_doc(
                Collection::EvalDefinition,
                json!({
                    "definition_id": definition_id,
                    "node_did": owner,
                    "title": "Pooled Multi-Tenant E2E Definition",
                    "comparability_version": 1,
                    "subject": {
                        "kind": "agent",
                        "inference_slots": ["primary"],
                        "core_packs": [],
                        "host_bash": false
                    },
                    "cases": cases_json
                }),
            ),
        ],
    )
    .await;

    let runs_dir = dir.path().join("runs");
    std::fs::create_dir_all(&runs_dir).unwrap();
    let run_id = "run-pooled-mt-e2e";
    let request = RunRequest {
        run_id: run_id.to_owned(),
        owner: owner.clone(),
        evaluator_did: home.user.did().to_owned(),
        definition_id: definition_id.to_owned(),
        split: EvalSplit::Train,
        case_ids: None,
        cells: vec![CellRequest {
            cell_id: "subject".to_owned(),
            label: "subject".to_owned(),
            source: CellSource::Directory(pack_dir),
            agent_slot: "subject".to_owned(),
            inference_profile_id: "pooled-profile".to_owned(),
        }],
        trials_per_case: 1,
        seed_base: 1000,
        deadline_secs: None,
        concurrency: 2,
        max_infra_retries: 0,
        breaker_threshold: 1,
        purpose: "eval".to_owned(),
        source_commit: "test".to_owned(),
        source_dirty: false,
        captures: Vec::new(),
        runs_dir: runs_dir.clone(),
        divergences: Some(Vec::new()),
    };

    let pids_by_trial: Arc<std::sync::Mutex<std::collections::BTreeMap<String, u32>>> =
        Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::new()));
    let pids_hook = pids_by_trial.clone();

    let edge = test_edge();
    let executor = HostDrivenExecutor::child_process(
        gents_binary(),
        Placement::dedicated_single(),
        runs_dir.clone(),
        edge,
    )
    .unwrap()
    .with_core_pack_archives(&[])
    .with_evaluator_identity(user_identity, user_capability)
    .with_on_cluster_ready(Arc::new(move |trial_id, cluster| {
        if let Some(pid) = cluster.primary().control().pid() {
            pids_hook.lock().unwrap().insert(trial_id.to_owned(), pid);
        }
    }));

    let cancel = CancellationToken::new();
    let registry = CheckRegistry::builtin();
    let outcome = match run(
        &home.user_access,
        &request,
        &executor,
        &registry,
        cancel,
        &RunOptions::default(),
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(error) => {
            let trials = load_trials(&home.user_access, &owner, run_id)
                .await
                .unwrap_or_default();
            let verdicts = load_verdicts(&home.user_access, &owner, run_id)
                .await
                .unwrap_or_default();
            panic!(
                "pooled + dedicated mixed eval run failed: {error:#}\ntrials={trials:#?}\nverdicts={verdicts:#?}"
            );
        }
    };

    assert_eq!(outcome.completed, 4, "{outcome:#?}");
    assert_eq!(outcome.abandoned, 0, "{outcome:#?}");
    assert_eq!(outcome.not_evidence, 0, "{outcome:#?}");
    assert!(!outcome.breaker_tripped, "{outcome:#?}");

    let trials = load_trials(&home.user_access, &owner, run_id)
        .await
        .unwrap();
    assert_eq!(trials.len(), 4);
    for trial in &trials {
        let completion = trial.completion.as_ref().expect("completed trial");
        assert!(
            completion.stages.iter().all(|stage| {
                stage.terminal_state == Some(RequestLifecycleState::Completed)
                    && stage.failure_kind.is_none()
            }),
            "trial {} ({}) failed: {completion:#?}\nverdicts={:#?}",
            trial.identity.trial_id,
            trial.identity.case_id,
            load_verdicts(&home.user_access, &owner, run_id)
                .await
                .unwrap_or_default()
        );
    }

    let verdicts = load_verdicts(&home.user_access, &owner, run_id)
        .await
        .unwrap();
    assert!(
        !verdicts.is_empty()
            && verdicts
                .iter()
                .all(|v| v.kind == OutcomeKind::Passed && v.score_bp == Some(10_000)),
        "all verdicts must pass: {verdicts:#?}"
    );

    let trial_by_case = |case_id: &str| {
        trials
            .iter()
            .find(|t| t.identity.case_id == case_id)
            .unwrap_or_else(|| panic!("missing trial for {case_id}"))
    };
    let t_a = trial_by_case("pooled-strict-a");
    let t_b = trial_by_case("pooled-public-b");
    let t_b2 = trial_by_case("pooled-public-b-wave2");
    let t_d = trial_by_case("dedicated-c");

    let read_sidecar = |trial_id: &str| {
        let trial_dir = runs_dir.join(run_id).join("trials").join(trial_id);
        read_evidence_record(&trial_dir)
            .unwrap_or_else(|| panic!("missing evidence.json for {trial_id}"))
    };
    let ev_a = read_sidecar(&t_a.identity.trial_id);
    let ev_b = read_sidecar(&t_b.identity.trial_id);
    let ev_b2 = read_sidecar(&t_b2.identity.trial_id);
    let ev_d = read_sidecar(&t_d.identity.trial_id);

    let prov_a = ev_a
        .pooled
        .as_ref()
        .expect("pooled-strict-a must run in Pooled mode");
    let prov_b = ev_b
        .pooled
        .as_ref()
        .expect("pooled-public-b must run in Pooled mode");
    let prov_b2 = ev_b2
        .pooled
        .as_ref()
        .expect("pooled-public-b-wave2 must run in Pooled mode");
    assert!(
        ev_d.pooled.is_none(),
        "dedicated-c must automatically route to Dedicated placement: {:?}",
        ev_d.pooled
    );

    assert_eq!(prov_a.pooled_workload, PooledWorkload::StrictAcp);
    assert_eq!(
        prov_b.pooled_workload,
        PooledWorkload::DisjointPublicCollections
    );
    assert_eq!(
        prov_b2.pooled_workload,
        PooledWorkload::DisjointPublicCollections
    );

    // Wave 1 runs two trials concurrently on ONE shared gents server generation;
    // the conflicting TenantNoteB trial runs in Wave 2 on a fresh generation!
    assert_ne!(
        prov_b.wave_id, prov_b2.wave_id,
        "conflicting TenantNoteB cases must separate into distinct waves"
    );
    assert_ne!(
        prov_b.server_id, prov_b2.server_id,
        "wave boundary must boot a fresh shared server generation"
    );
    let shared_with_a = if prov_a.wave_id == prov_b.wave_id {
        (t_b, prov_b)
    } else {
        assert_eq!(
            prov_a.wave_id, prov_b2.wave_id,
            "zero-collection pooled-strict-a must share a wave with one of the TenantNoteB trials"
        );
        (t_b2, prov_b2)
    };
    assert_eq!(prov_a.server_id, shared_with_a.1.server_id);
    assert!(prov_a.co_tenants.contains(&t_a.identity.trial_id));
    assert!(prov_a
        .co_tenants
        .contains(&shared_with_a.0.identity.trial_id));

    // Verify OS-level process sharing & isolation across Wave 1, Wave 2, Dedicated.
    let pids = pids_by_trial.lock().unwrap().clone();
    let pid_a = pids[&t_a.identity.trial_id];
    let pid_shared = pids[&shared_with_a.0.identity.trial_id];
    let pid_other_wave = if shared_with_a.0.identity.trial_id == t_b.identity.trial_id {
        pids[&t_b2.identity.trial_id]
    } else {
        pids[&t_b.identity.trial_id]
    };
    let pid_dedicated = pids[&t_d.identity.trial_id];
    assert_eq!(
        pid_a, pid_shared,
        "co-tenants in the same pooled wave must share ONE gents runtime server OS process"
    );
    assert_ne!(
        pid_a, pid_other_wave,
        "distinct pooled waves must run on fresh server OS processes"
    );
    assert_ne!(pid_a, pid_dedicated);
    assert_ne!(pid_other_wave, pid_dedicated);

    // Verify TrialScope isolation between co-tenants (distinct agent DIDs, sessions, requests).
    let scope_a = ev_a.trial_scope.as_ref().expect("trial_scope for a");
    let scope_b = ev_b.trial_scope.as_ref().expect("trial_scope for b");
    assert!(
        scope_a
            .agent_dids
            .iter()
            .all(|did| !scope_b.agent_dids.contains(did)),
        "co-tenant agent DIDs must be disjoint: {scope_a:?} vs {scope_b:?}"
    );
    assert!(
        scope_a
            .session_ids
            .iter()
            .all(|sid| !scope_b.session_ids.contains(sid)),
        "co-tenant session IDs must be disjoint: {scope_a:?} vs {scope_b:?}"
    );
    assert!(
        scope_a
            .stage_request_ids
            .iter()
            .all(|rid| !scope_b.stage_request_ids.contains(rid)),
        "co-tenant request IDs must be disjoint: {scope_a:?} vs {scope_b:?}"
    );

    // Zero orphan child processes after wave teardown and dedicated shutdown.
    for pid in pids.values().copied() {
        assert!(
            process_is_dead(pid),
            "child gents runtime server pid {pid} must be reaped after teardown"
        );
    }

    // Wave store directories must be wiped cleanly between/after waves.
    let waves_root = runs_dir.join("_pooled_waves");
    if waves_root.exists() {
        let remaining: Vec<_> = std::fs::read_dir(&waves_root)
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(
            remaining.is_empty(),
            "all pooled wave store directories must be wiped on wave finish, found {remaining:?}"
        );
    }

    // Even AFTER the shared wave store directories are wiped, retained request
    // inspection, transcript export, and recollection must succeed for pooled trials.
    let inspect_edge = test_edge();
    for pooled_trial in [t_a, t_b, t_b2] {
        let locator = gents_eval::runner::TrialLocator {
            trial_node_did: pooled_trial.identity.trial_node_did.clone(),
            peer_node_dids: Vec::new(),
            session_id: pooled_trial.identity.session_id.clone(),
            home_hint: pooled_trial.identity.home_hint.clone(),
        };
        let stage_request_ids: Vec<String> = pooled_trial
            .completion
            .as_ref()
            .unwrap()
            .stages
            .iter()
            .filter_map(|s| s.request_id.clone())
            .collect();
        let retained_requests = gents_eval::runner::embedded::inspect_retained_requests(
            &inspect_edge,
            &runs_dir,
            &locator,
            &home.user,
        )
        .await
        .expect("pooled trial retained requests must remain inspectable after wave teardown");
        assert!(
            !retained_requests.is_empty(),
            "pooled trial {} must retain at least one request",
            pooled_trial.identity.case_id
        );
        let transcript = gents_eval::runner::embedded::export_retained_transcript(
            &inspect_edge,
            &runs_dir,
            &locator,
            &home.user,
            stage_request_ids,
            gents_eval::runner::embedded::TranscriptOptions {
                calls: gents_eval::runner::embedded::TranscriptCalls::Final,
                redaction:
                    gents_observe::observe::adapter_projection::ProjectionRedactionMode::Full,
            },
        )
        .await
        .expect("pooled trial transcript must remain exportable after wave teardown");
        assert_eq!(
            transcript.stages.len(),
            1,
            "pooled trial {} must export its stage transcript",
            pooled_trial.identity.case_id
        );
        let recollected = executor.recollect(&locator, &[]).await;
        assert!(
            recollected.is_some(),
            "pooled trial {} must remain recollectable after wave teardown",
            pooled_trial.identity.case_id
        );
    }

    home.store.node.shutdown().await.unwrap();
}

fn write_engineer_subject_pack_for_core_packs(pack_dir: &Path) -> String {
    std::fs::create_dir_all(pack_dir).unwrap();
    let manifest_json = json!({
        "manifest_version": 1,
        "name": "engineer_core_pack_subject",
        "version": "0.1.0",
        "description": "Engineer subject pack for pooled shared core-packs E2E parity proof",
        "authors": ["gents-ai contributors"],
        "tags": ["engineer"],
        "assets": ["README.md", "pack_config.json"],
        "config": "pack_config.json",
        "inference_slots": [{
            "name": "engineer",
            "agents": ["engineer"],
            "description": "Engineer model slot"
        }]
    });
    let config_json = json!({
        "tools": [{
            "tools_id": "engineer-tools",
            "display_name": "Engineer Tools",
            "datastore": { "enable_defra_query": true },
            "built_ins": {
                "enable_goal_tools": true,
                "enable_session_history_tool": true,
                "enable_memory_tool": true,
                "enable_schema_tool": true,
                "enable_p2p_tool": true
            },
            "self_config": {
                "enable_self_config": true,
                "self_config_categories": [
                    "node", "agent", "tools", "profile", "backend", "mcp_service", "automation", "policy"
                ],
                "self_config_no_lockout": true,
                "self_config_preview": true,
                "enable_pack_install": true,
                "enable_pack_authority": true
            }
        }],
        "contexts": [{
            "context_id": "engineer-context",
            "display_name": "Engineer Context",
            "system_prompt": "You are the Engineer. Answer concisely.",
            "tools_id": "engineer-tools"
        }],
        "agents": [{
            "agent_slot": "engineer",
            "display_name": "Engineer",
            "inference_profile_id": "gents:inference-slot:engineer",
            "context_id": "engineer-context",
            "enabled": true,
            "tags": ["gents:engineer"]
        }]
    });
    let manifest_bytes = serde_json::to_vec_pretty(&manifest_json).unwrap();
    let config_bytes = serde_json::to_vec_pretty(&config_json).unwrap();
    let readme_bytes = b"# Engineer Core Pack Subject\n".as_slice();
    std::fs::write(pack_dir.join("manifest.json"), &manifest_bytes).unwrap();
    std::fs::write(pack_dir.join("README.md"), readme_bytes).unwrap();
    std::fs::write(pack_dir.join("pack_config.json"), &config_bytes).unwrap();
    let manifest: PackManifest = serde_json::from_value(manifest_json).unwrap();
    digest_declared_assets(&manifest, |path| match path {
        "manifest.json" => Ok(manifest_bytes.as_slice()),
        "README.md" => Ok(readme_bytes),
        "pack_config.json" => Ok(config_bytes.as_slice()),
        other => anyhow::bail!("unexpected asset {other}"),
    })
    .unwrap()
}

fn build_pack_builder_test_archive(dir: &Path) -> Vec<u8> {
    let root = dir.join("pack_builder");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("README.md"), "# pack_builder test core pack\n").unwrap();
    std::fs::write(
        root.join("manifest.json"),
        serde_json::to_vec(&json!({
            "manifest_version": 1,
            "name": "pack_builder",
            "namespace": "gents",
            "version": "1.0.0",
            "description": "Test starter pack_builder carrying gents::* skills",
            "authors": ["gents-ai contributors"],
            "tags": [],
            "assets": ["README.md", "pack_config.json"],
            "dependencies": [],
            "config": "pack_config.json"
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        root.join("pack_config.json"),
        serde_json::to_vec(&json!({
            "skills": [{
                "skill_id": "gents::pack_authoring",
                "node_did": "${GENTS_PACK_NODE_DID}",
                "name": "pack_authoring",
                "description": "Guide for packaging Gents apps",
                "instructions": "Keep manifests explicit and pin plugin digests."
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let mut bytes = Vec::new();
    gents_pack::pack::archive::write_pack(&root, &mut bytes).unwrap();
    bytes
}

fn build_script_test_archive(dir: &Path) -> (Vec<u8>, String) {
    use gents_pack::plugin::store::content_digest_hex;
    use gents_pack::plugin::test_fixtures::{build_plugin_afb, constant_output_wat};

    let root = dir.join("script");
    std::fs::create_dir_all(root.join("plugins")).unwrap();
    std::fs::write(root.join("README.md"), "# script test core pack\n").unwrap();
    let afb = build_plugin_afb(&constant_output_wat(br#"{"script_ok":true}"#));
    let expected_digest = format!("sha256:{}", content_digest_hex(&afb));
    std::fs::write(root.join("plugins/script.afb"), &afb).unwrap();
    std::fs::write(
        root.join("manifest.json"),
        serde_json::to_vec(&json!({
            "manifest_version": 1,
            "name": "script",
            "namespace": "gents",
            "version": "1.0.0",
            "description": "Test starter script WASM plugin",
            "authors": ["gents-ai contributors"],
            "tags": [],
            "assets": ["README.md", "plugins/script.afb"],
            "dependencies": [],
            "plugins": [{
                "name": "script",
                "description": "Runs a sealed test script.",
                "artifact": "plugins/script.afb",
                "language": "rust",
                "input_schema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                },
                "limits": { "memory_mib": 64, "wall_clock_secs": 30 }
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let mut bytes = Vec::new();
    gents_pack::pack::archive::write_pack(&root, &mut bytes).unwrap();
    (bytes, expected_digest)
}

#[nuclei::test]
async fn pooled_engineer_trials_with_shared_core_packs_share_one_server_and_match_dedicated_grade()
{
    let prompt_a = "engineer-core-packs-trial-a";
    let prompt_b = "engineer-core-packs-trial-b";
    let final_reply = "Core pack script ran ok";

    let backend = ScriptedBackend::start_with_plans(
        MODEL,
        vec![
            StreamPlan::new(
                prompt_a,
                vec![
                    // Pooled run
                    StreamResponse::tool_call("call-script-a-pooled", "script", "{}"),
                    StreamResponse::text(final_reply),
                    // Dedicated parity run
                    StreamResponse::tool_call("call-script-a-dedicated", "script", "{}"),
                    StreamResponse::text(final_reply),
                ],
            ),
            StreamPlan::new(
                prompt_b,
                vec![
                    // Pooled run
                    StreamResponse::tool_call("call-script-b-pooled", "script", "{}"),
                    StreamResponse::text(final_reply),
                    // Dedicated parity run
                    StreamResponse::tool_call("call-script-b-dedicated", "script", "{}"),
                    StreamResponse::text(final_reply),
                ],
            ),
        ],
    )
    .unwrap();

    let home = SignedHome::start("eval-pooled-core-packs", Extensions::none()).await;
    let dir = tempfile::tempdir().unwrap();
    let pack_dir = dir.path().join("engineer-pack");
    write_engineer_subject_pack_for_core_packs(&pack_dir);

    let archive_dir = dir.path().join("core-archives");
    let pack_builder_bytes: &'static [u8] =
        Box::leak(build_pack_builder_test_archive(&archive_dir).into_boxed_slice());
    let (script_vec, expected_script_digest) = build_script_test_archive(&archive_dir);
    let script_bytes: &'static [u8] = Box::leak(script_vec.into_boxed_slice());
    let core_archives: &'static [(&'static str, &'static [u8])] = Box::leak(
        vec![
            ("gents/pack_builder", pack_builder_bytes),
            ("gents/script", script_bytes),
        ]
        .into_boxed_slice(),
    );

    let owner = home.store.node_identity.did().to_owned();
    let user_identity: Arc<dyn NodeIdentity> = Arc::new(home.user.clone());
    let user_capability = home.user.client_signing_capability().unwrap();
    let definition_id = "pooled-core-packs-def";

    let make_case = |case_id: &str, prompt: &str| {
        json!({
            "case_id": case_id,
            "split": "train",
            "stages": [{
                "stage_id": "run",
                "prompt": prompt,
                "deadline_secs": UNREACHED_DEADLINE.as_secs(),
                "capture": [
                    {
                        "kind": "documents",
                        "name": "skills",
                        "collection": "Skill",
                        "filter": { "node_did": { "_eq": "$trial" } },
                        "fields": ["skill_id"]
                    },
                    {
                        "kind": "documents",
                        "name": "contexts",
                        "collection": "AgentContext",
                        "filter": { "node_did": { "_eq": "$trial" }, "context_id": { "_eq": "engineer-context" } },
                        "fields": ["context_id", "skill_ids"]
                    },
                    {
                        "kind": "documents",
                        "name": "tool_calls",
                        "collection": "AgentToolCall",
                        "filter": { "session_id": { "_eq": "$session" } },
                        "fields": ["tool_name", "status", "lifecycle_state", "tool_failure_class"]
                    },
                    {
                        "kind": "documents",
                        "name": "output_segments",
                        "collection": "AgentOutputSegment",
                        "filter": { "session_id": { "_eq": "$session" } },
                        "fields": ["payload"]
                    },
                    {
                        "kind": "documents",
                        "name": "tools",
                        "collection": "Tools",
                        "filter": { "node_did": { "_eq": "$trial" }, "tools_id": { "_eq": "engineer-tools" } },
                        "fields": ["tools_id", "integrations", "hidden_tool_names"]
                    }
                ],
                "checks": [
                    {
                        "check": "captured_rows_count",
                        "tier": "acceptance",
                        "params": { "name": "skills", "min": 1, "max": 1 },
                        "weight": 1
                    },
                    {
                        "check": "captured_fields_match",
                        "tier": "acceptance",
                        "params": {
                            "name": "tool_calls",
                            "expect": [
                                { "field": "tool_name", "equals": "script" },
                                { "field": "status", "equals": "completed" },
                                { "field": "lifecycle_state", "equals": "completed" }
                            ]
                        },
                        "weight": 1
                    },
                    {
                        "check": "final_message_matches",
                        "tier": "acceptance",
                        "params": { "all": [{ "matches": final_reply }] },
                        "weight": 1
                    }
                ]
            }]
        })
    };

    apply_docs(
        &home.user_access,
        "eval.test.pooled_core_packs_setup",
        vec![
            desired_doc(
                Collection::InferenceBackend,
                json!({
                    "backend_id": "core-packs-backend",
                    "node_did": owner,
                    "name": "Core Packs Backend",
                    "provider_kind": "OpenAiCompatible",
                    "openai_wire_api": "chat_completions",
                    "endpoint": backend.endpoint(),
                    "max_concurrent": 1,
                    "auth": { "kind": "unauthenticated" }
                }),
            ),
            desired_doc(
                Collection::InferenceProfile,
                json!({
                    "profile_id": "core-packs-profile",
                    "node_did": owner,
                    "display_name": "Core Packs Profile",
                    "backend_id": "core-packs-backend",
                    "model_name": MODEL
                }),
            ),
            desired_doc(
                Collection::EvalDefinition,
                json!({
                    "definition_id": definition_id,
                    "node_did": owner,
                    "title": "Pooled Shared Core Packs Parity Definition",
                    "comparability_version": 1,
                    "subject": {
                        "kind": "agent",
                        "inference_slots": ["engineer"],
                        "core_packs": ["gents/pack_builder", "gents/script"],
                        "host_bash": false
                    },
                    "cases": [
                        make_case("eng-core-a", prompt_a),
                        make_case("eng-core-b", prompt_b)
                    ]
                }),
            ),
        ],
    )
    .await;

    let runs_dir = dir.path().join("runs");
    std::fs::create_dir_all(&runs_dir).unwrap();
    let make_request = |run_id: &str| RunRequest {
        run_id: run_id.to_owned(),
        owner: owner.clone(),
        evaluator_did: home.user.did().to_owned(),
        definition_id: definition_id.to_owned(),
        split: EvalSplit::Train,
        case_ids: None,
        cells: vec![CellRequest {
            cell_id: "engineer".to_owned(),
            label: "engineer".to_owned(),
            source: CellSource::Directory(pack_dir.clone()),
            agent_slot: "engineer".to_owned(),
            inference_profile_id: "core-packs-profile".to_owned(),
        }],
        trials_per_case: 1,
        seed_base: 2000,
        deadline_secs: None,
        concurrency: 2,
        max_infra_retries: 0,
        breaker_threshold: 1,
        purpose: "eval".to_owned(),
        source_commit: "test".to_owned(),
        source_dirty: false,
        captures: Vec::new(),
        runs_dir: runs_dir.clone(),
        divergences: Some(Vec::new()),
    };

    let pooled_pids: Arc<std::sync::Mutex<std::collections::BTreeMap<String, u32>>> =
        Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::new()));
    let pooled_pids_hook = pooled_pids.clone();

    let edge = test_edge();
    let pooled_executor = HostDrivenExecutor::child_process(
        gents_binary(),
        Placement::dedicated_single(),
        runs_dir.clone(),
        edge.clone(),
    )
    .unwrap()
    .with_core_pack_archives(core_archives)
    .with_evaluator_identity(user_identity.clone(), user_capability.clone())
    .with_on_cluster_ready(Arc::new(move |trial_id, cluster| {
        if let Some(pid) = cluster.primary().control().pid() {
            pooled_pids_hook
                .lock()
                .unwrap()
                .insert(trial_id.to_owned(), pid);
        }
    }));

    let registry = CheckRegistry::builtin();
    let pooled_run_id = "run-core-packs-pooled";
    let hold_a = backend.hold(prompt_a);
    let hold_b = backend.hold(prompt_b);
    let pooled_req = make_request(pooled_run_id);
    let pooled_options = RunOptions {
        scope: ScopeSelection::Auto,
        ..Default::default()
    };
    let (pooled_outcome, ()) = nuclei::join!(
        run(
            &home.user_access,
            &pooled_req,
            &pooled_executor,
            &registry,
            CancellationToken::new(),
            &pooled_options,
        ),
        async {
            hold_a.entered().await;
            hold_b.entered().await;
            assert!(
                backend.peak_in_flight() >= 2,
                "shared backend with per-trial max_concurrent=1 must scale to admit both concurrent pooled trials at once (peak_in_flight={})",
                backend.peak_in_flight()
            );
            hold_a.release();
            hold_b.release();
        }
    );
    let pooled_outcome = pooled_outcome
        .expect("pooled Engineer run with core_packs must succeed and pass after-wave ACP oracle");
    drop(hold_a);
    drop(hold_b);
    assert_eq!(pooled_outcome.completed, 2, "{pooled_outcome:#?}");
    assert_eq!(pooled_outcome.not_evidence, 0, "{pooled_outcome:#?}");

    let pooled_trials = load_trials(&home.user_access, &owner, pooled_run_id)
        .await
        .unwrap();
    let pooled_verdicts = load_verdicts(&home.user_access, &owner, pooled_run_id)
        .await
        .unwrap();
    assert_eq!(pooled_trials.len(), 2);
    assert!(
        !pooled_verdicts.is_empty()
            && pooled_verdicts
                .iter()
                .all(|v| v.kind == OutcomeKind::Passed && v.score_bp == Some(10_000)),
        "all pooled core-pack verdicts must pass: {pooled_verdicts:#?}"
    );

    let ev_a = read_evidence_record(
        &runs_dir
            .join(pooled_run_id)
            .join("trials")
            .join(&pooled_trials[0].identity.trial_id),
    )
    .expect("evidence sidecar 0");
    let ev_b = read_evidence_record(
        &runs_dir
            .join(pooled_run_id)
            .join("trials")
            .join(&pooled_trials[1].identity.trial_id),
    )
    .expect("evidence sidecar 1");
    let prov_a = ev_a
        .pooled
        .as_ref()
        .expect("Engineer trial with starter core_packs must run Pooled");
    let prov_b = ev_b
        .pooled
        .as_ref()
        .expect("Engineer trial with starter core_packs must run Pooled");
    assert_eq!(prov_a.pooled_workload, PooledWorkload::StrictAcp);
    assert_eq!(prov_b.pooled_workload, PooledWorkload::StrictAcp);
    assert_eq!(prov_a.wave_id, prov_b.wave_id);
    assert_eq!(prov_a.server_id, prov_b.server_id);

    // Verify both concurrent trials shared ONE gents runtime server PID!
    let pids = pooled_pids.lock().unwrap().clone();
    assert_eq!(pids.len(), 2, "{pids:?}");
    let unique_pids: std::collections::BTreeSet<u32> = pids.values().copied().collect();
    assert_eq!(
        unique_pids.len(),
        1,
        "concurrent pooled Engineer core-pack trials must share ONE server PID: {pids:?}"
    );
    for pid in unique_pids {
        assert!(
            process_is_dead(pid),
            "shared server pid {pid} must be reaped after wave teardown"
        );
    }

    // Verify pinned digest, tool_calls=true, AgentContext.skill_ids, successful script
    // execution output, and hidden_tool_names presentation on every pooled tenant.
    let mut pooled_hidden_names: Vec<Vec<String>> = Vec::new();
    for trial in &pooled_trials {
        let locator = gents_eval::runner::TrialLocator {
            trial_node_did: trial.identity.trial_node_did.clone(),
            peer_node_dids: Vec::new(),
            session_id: trial.identity.session_id.clone(),
            home_hint: trial.identity.home_hint.clone(),
        };
        let trial_ev = pooled_executor
            .recollect(&locator, &[])
            .await
            .expect("pooled trial evidence must be recollectable");
        let Some(CaptureResult::Documents { rows }) = trial_ev.stages[0].captures.get("tools")
        else {
            panic!("missing tools capture: {trial_ev:#?}");
        };
        let integrations = &rows[0]["integrations"];
        let plugins = integrations["plugins"]
            .as_array()
            .expect("pinned plugins array");
        let script_ref = plugins
            .iter()
            .find(|p| p["plugin"] == "gents/script")
            .expect("gents/script plugin ref");
        assert_eq!(script_ref["digest"], json!(expected_script_digest));
        assert_eq!(script_ref["tool_calls"], json!(true));
        let mut hidden: Vec<String> = rows[0]["hidden_tool_names"]
            .as_array()
            .expect("hidden_tool_names array")
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        hidden.sort();
        assert!(
            hidden.iter().any(|name| name == "db"),
            "gents/script must hide db tool on pooled tenant just like dedicated: {hidden:?}"
        );
        pooled_hidden_names.push(hidden);

        let Some(CaptureResult::Documents { rows: skill_rows }) =
            trial_ev.stages[0].captures.get("skills")
        else {
            panic!("missing skills capture: {trial_ev:#?}");
        };
        assert_eq!(skill_rows.len(), 1, "{skill_rows:#?}");
        assert_eq!(skill_rows[0]["skill_id"], json!("gents::pack_authoring"));

        let Some(CaptureResult::Documents { rows: ctx_rows }) =
            trial_ev.stages[0].captures.get("contexts")
        else {
            panic!("missing contexts capture: {trial_ev:#?}");
        };
        let skill_ids = ctx_rows[0]["skill_ids"]
            .as_array()
            .expect("AgentContext.skill_ids array");
        assert!(
            skill_ids.iter().any(|id| id == "gents::pack_authoring"),
            "core-pack skill must be attached to tenant AgentContext.skill_ids: {ctx_rows:#?}"
        );

        let Some(CaptureResult::Documents { rows: call_rows }) =
            trial_ev.stages[0].captures.get("tool_calls")
        else {
            panic!("missing tool_calls capture: {trial_ev:#?}");
        };
        assert_eq!(call_rows.len(), 1, "{call_rows:#?}");
        assert_eq!(call_rows[0]["lifecycle_state"], json!("completed"));
        assert!(
            call_rows[0]["tool_failure_class"].is_null(),
            "script plugin call must succeed without failure_class: {call_rows:#?}"
        );
        let Some(CaptureResult::Documents { rows: output_rows }) =
            trial_ev.stages[0].captures.get("output_segments")
        else {
            panic!("missing output_segments capture: {trial_ev:#?}");
        };
        assert!(
            output_rows.iter().any(|row| {
                row["payload"]
                    .as_str()
                    .is_some_and(|payload| payload.contains("script_ok"))
            }),
            "script WASM plugin must return its real payload in AgentOutputSegment: {output_rows:#?}"
        );
    }

    // Run the EXACT same definition under Dedicated to prove 100% grade parity!
    let dedicated_pids: Arc<std::sync::Mutex<std::collections::BTreeMap<String, u32>>> =
        Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::new()));
    let dedicated_pids_hook = dedicated_pids.clone();
    let dedicated_executor = HostDrivenExecutor::child_process(
        gents_binary(),
        Placement::dedicated_single(),
        runs_dir.clone(),
        edge,
    )
    .unwrap()
    .with_core_pack_archives(core_archives)
    .with_evaluator_identity(user_identity, user_capability)
    .with_on_cluster_ready(Arc::new(move |trial_id, cluster| {
        if let Some(pid) = cluster.primary().control().pid() {
            dedicated_pids_hook
                .lock()
                .unwrap()
                .insert(trial_id.to_owned(), pid);
        }
    }));

    let dedicated_run_id = "run-core-packs-dedicated";
    let dedicated_outcome = run(
        &home.user_access,
        &make_request(dedicated_run_id),
        &dedicated_executor,
        &registry,
        CancellationToken::new(),
        &RunOptions {
            scope: ScopeSelection::Dedicated,
            ..Default::default()
        },
    )
    .await
    .expect("dedicated Engineer run with core_packs must succeed");
    assert_eq!(dedicated_outcome.completed, 2, "{dedicated_outcome:#?}");

    let dedicated_trials = load_trials(&home.user_access, &owner, dedicated_run_id)
        .await
        .unwrap();
    let dedicated_verdicts = load_verdicts(&home.user_access, &owner, dedicated_run_id)
        .await
        .unwrap();
    let summarize = |trials: &[gents::eval::TrialRecord],
                     verdicts: &[gents::eval::VerdictRecord]| {
        let case_by_trial: std::collections::BTreeMap<&str, &str> = trials
            .iter()
            .map(|t| (t.identity.trial_id.as_str(), t.identity.case_id.as_str()))
            .collect();
        let mut rows: Vec<_> = verdicts
            .iter()
            .map(|v| {
                (
                    case_by_trial[v.trial_id.as_str()].to_owned(),
                    v.check.clone(),
                    v.kind,
                    v.score_bp,
                )
            })
            .collect();
        rows.sort_by(|left, right| (&left.0, &left.1).cmp(&(&right.0, &right.1)));
        rows
    };
    assert_eq!(
        summarize(&pooled_trials, &pooled_verdicts),
        summarize(&dedicated_trials, &dedicated_verdicts),
        "Pooled and Dedicated Engineer runs with core_packs must achieve 100% grade parity"
    );

    // Verify Dedicated tool presentation (`hidden_tool_names`) and script result match Pooled.
    let tools_capture = vec![Capture::Documents {
        name: "tools".to_owned(),
        collection: "Tools".to_owned(),
        filter: json!({ "node_did": { "_eq": "$trial" }, "tools_id": { "_eq": "engineer-tools" } }),
        fields: vec![
            "tools_id".to_owned(),
            "integrations".to_owned(),
            "hidden_tool_names".to_owned(),
        ],
        signer: false,
        signed_by: None,
        node: None,
    }];
    let mut dedicated_hidden_names: Vec<Vec<String>> = Vec::new();
    for trial in &dedicated_trials {
        let locator = gents_eval::runner::TrialLocator {
            trial_node_did: trial.identity.trial_node_did.clone(),
            peer_node_dids: Vec::new(),
            session_id: trial.identity.session_id.clone(),
            home_hint: trial.identity.home_hint.clone(),
        };
        let trial_ev = dedicated_executor
            .recollect(&locator, &tools_capture)
            .await
            .expect("dedicated trial evidence must be recollectable");
        assert_eq!(
            trial_ev.stages[0].tool_calls[0].result,
            json!("{\"script_ok\":true}")
        );
        let Some(CaptureResult::Documents { rows }) = trial_ev.stages[0].captures.get("tools")
        else {
            panic!("missing dedicated tools capture: {trial_ev:#?}");
        };
        let mut hidden: Vec<String> = rows[0]["hidden_tool_names"]
            .as_array()
            .expect("dedicated hidden_tool_names array")
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        hidden.sort();
        dedicated_hidden_names.push(hidden);
    }
    assert_eq!(
        pooled_hidden_names, dedicated_hidden_names,
        "Pooled and Dedicated gents/script wiring must produce identical hidden_tool_names presentation"
    );

    let ded_pids: std::collections::BTreeSet<u32> =
        dedicated_pids.lock().unwrap().values().copied().collect();
    assert_eq!(
        ded_pids.len(),
        2,
        "Dedicated trials must run on distinct server PIDs"
    );
    for pid in ded_pids {
        assert!(process_is_dead(pid));
    }

    home.store.node.shutdown().await.unwrap();
}

/// Regression for the live `ws2` crash where a `ChildProcessNodeControl` pooled
/// wave with a tenant-scoped `Tools` fixture (changing NAC-projected tool
/// capabilities, e.g. `schedules-and-callbacks` `clerk-tools`) closed the
/// bootstrap store and failed `gents runtime server` startup inside `open_database`
/// with `source projection requires an authorized actor`.
#[nuclei::test]
async fn pooled_child_process_tenant_tools_fixture_boots_and_passes_isolation_oracle() {
    use gents_inference::test_support::scripted_backend::{
        ScriptedBackend, StreamChunk, StreamPlan, StreamResponse,
    };
    use gents_store::node_extension::Extensions;
    use gents_store::test_support::test_edge;

    const MODEL: &str = "pooled-child-tools-fixture-model";
    let prompt_a = "pooled-child-tools-fixture-a";
    let prompt_b = "pooled-child-tools-fixture-b";
    let backend = ScriptedBackend::start_with_plans(
        MODEL,
        vec![
            StreamPlan::new(
                prompt_a,
                vec![StreamResponse::streams(
                    prompt_a,
                    vec![StreamChunk::text("fixture-tenant-a-ok")],
                )],
            ),
            StreamPlan::new(
                prompt_b,
                vec![StreamResponse::streams(
                    prompt_b,
                    vec![StreamChunk::text("fixture-tenant-b-ok")],
                )],
            ),
        ],
    )
    .unwrap();

    let dir = tempfile::tempdir().unwrap();
    let pack_dir = dir.path().join("pack");
    std::fs::create_dir_all(pack_dir.join("agents/clerk")).unwrap();
    std::fs::write(
        pack_dir.join("agents/clerk/system_prompt.md"),
        "You are a tenant clerk.",
    )
    .unwrap();
    std::fs::write(pack_dir.join("README.md"), "# Pooled Tools Fixture Pack\n").unwrap();
    std::fs::write(
        pack_dir.join("manifest.json"),
        serde_json::to_vec_pretty(&json!({
            "manifest_version": 1,
            "name": "pooled_tools_fixture_pack",
            "version": "1.0.0",
            "description": "Subject pack whose Tools doc is updated by a tenant fixture.",
            "authors": ["gents-ai contributors"],
            "tags": ["eval"],
            "assets": [
                "README.md",
                "agents/clerk/system_prompt.md",
                "pack_config.json"
            ],
            "config": "pack_config.json",
            "inference_slots": [
                {
                    "name": "primary",
                    "description": "Runs the clerk.",
                    "agents": ["clerk"]
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        pack_dir.join("pack_config.json"),
        serde_json::to_vec_pretty(&json!({
            "agents": [
                {
                    "display_name": "Clerk",
                    "context_id": "clerk-context",
                    "inference_profile_id": "gents:inference-slot:primary",
                    "agent_slot": "clerk"
                }
            ],
            "contexts": [
                {
                    "context_id": "clerk-context",
                    "display_name": "Clerk Context",
                    "system_prompt": "./agents/clerk/system_prompt.md",
                    "tools_id": "clerk-tools"
                }
            ],
            "tools": [
                {
                    "tools_id": "clerk-tools",
                    "display_name": "Clerk Base Tools",
                    "datastore": { "enable_defra_query": true }
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let home = SignedHome::start("eval-pooled-child-tools-fixture", Extensions::none()).await;
    let owner = home.node_did().to_owned();
    let user_identity: Arc<dyn NodeIdentity> = Arc::new(home.user.clone());
    let user_capability = home.user.client_signing_capability().unwrap();

    let definition_id = "pooled-child-tools-fixture-def";
    apply_docs(
        &home.user_access,
        "eval.test.pooled_child_tools_fixture_setup",
        vec![
            desired_doc(
                Collection::InferenceBackend,
                json!({
                    "backend_id": "fixture-backend",
                    "node_did": owner,
                    "name": "Fixture Backend",
                    "provider_kind": "OpenAiCompatible",
                    "openai_wire_api": "chat_completions",
                    "endpoint": backend.endpoint(),
                    "max_concurrent": 2,
                    "auth": { "kind": "unauthenticated" }
                }),
            ),
            desired_doc(
                Collection::InferenceProfile,
                json!({
                    "profile_id": "fixture-profile",
                    "node_did": owner,
                    "display_name": "Fixture Profile",
                    "backend_id": "fixture-backend",
                    "model_name": MODEL
                }),
            ),
            desired_doc(
                Collection::EvalDefinition,
                json!({
                    "definition_id": definition_id,
                    "node_did": owner,
                    "title": "Pooled ChildProcess Tools Fixture Definition",
                    "comparability_version": 1,
                    "subject": {
                        "kind": "agent",
                        "inference_slots": ["primary"],
                        "host_bash": false
                    },
                    "fixtures": {
                        "documents": [
                            {
                                "collection": "Tools",
                                "document": {
                                    "tools_id": "clerk-tools",
                                    "node_did": "$trial",
                                    "display_name": "Clerk Fixture Tools",
                                    "datastore": { "enable_defra_query": true },
                                    "built_ins": {
                                        "enable_goal_tools": true,
                                        "enable_goal_creation": true
                                    },
                                    "self_config": {
                                        "enable_self_config": true,
                                        "self_config_categories": ["agent", "tools", "automation"]
                                    }
                                }
                            }
                        ]
                    },
                    "cases": [
                        {
                            "case_id": "fixture-a",
                            "split": "train",
                            "stages": [{
                                "stage_id": "s1",
                                "prompt": prompt_a,
                                "checks": [{
                                    "check": "final_message_matches",
                                    "tier": "acceptance",
                                    "params": { "all": [{ "matches": "fixture-tenant-a-ok" }] },
                                    "weight": 1
                                }]
                            }]
                        },
                        {
                            "case_id": "fixture-b",
                            "split": "train",
                            "stages": [{
                                "stage_id": "s1",
                                "prompt": prompt_b,
                                "checks": [{
                                    "check": "final_message_matches",
                                    "tier": "acceptance",
                                    "params": { "all": [{ "matches": "fixture-tenant-b-ok" }] },
                                    "weight": 1
                                }]
                            }]
                        }
                    ]
                }),
            ),
        ],
    )
    .await;

    let runs_dir = dir.path().join("runs");
    std::fs::create_dir_all(&runs_dir).unwrap();
    let pooled_pids: Arc<std::sync::Mutex<std::collections::BTreeMap<String, u32>>> =
        Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::new()));
    let pooled_pids_hook = pooled_pids.clone();

    let executor = HostDrivenExecutor::child_process(
        gents_binary(),
        Placement::pooled_single(),
        runs_dir.clone(),
        test_edge(),
    )
    .unwrap()
    .with_evaluator_identity(user_identity, user_capability)
    .with_on_cluster_ready(Arc::new(move |trial_id, cluster| {
        if let Some(pid) = cluster.primary().control().pid() {
            pooled_pids_hook
                .lock()
                .unwrap()
                .insert(trial_id.to_owned(), pid);
        }
    }));

    let run_id = "run-pooled-child-tools-fixture";
    let request = RunRequest {
        run_id: run_id.to_owned(),
        owner: owner.clone(),
        evaluator_did: home.user.did().to_owned(),
        definition_id: definition_id.to_owned(),
        split: EvalSplit::Train,
        case_ids: None,
        cells: vec![CellRequest {
            cell_id: "clerk".to_owned(),
            label: "clerk".to_owned(),
            source: CellSource::Directory(pack_dir),
            agent_slot: "clerk".to_owned(),
            inference_profile_id: "fixture-profile".to_owned(),
        }],
        trials_per_case: 1,
        seed_base: 3000,
        deadline_secs: None,
        concurrency: 2,
        max_infra_retries: 0,
        breaker_threshold: 1,
        purpose: "eval".to_owned(),
        source_commit: "test".to_owned(),
        source_dirty: false,
        captures: Vec::new(),
        runs_dir: runs_dir.clone(),
        divergences: Some(Vec::new()),
    };

    let outcome = run(
        &home.user_access,
        &request,
        &executor,
        &CheckRegistry::builtin(),
        CancellationToken::new(),
        &RunOptions {
            scope: ScopeSelection::Pooled,
            ..Default::default()
        },
    )
    .await
    .expect("ChildProcess pooled wave with tenant Tools fixture must boot and pass AfterWaveIsolationOracle");
    assert_eq!(
        (
            outcome.completed,
            outcome.not_evidence,
            outcome.breaker_tripped
        ),
        (2, 0, false),
        "{outcome:#?}"
    );
    let verdicts = load_verdicts(&home.user_access, &owner, run_id)
        .await
        .unwrap();
    assert_eq!(verdicts.len(), 2, "{verdicts:#?}");
    assert!(
        verdicts
            .iter()
            .all(|v| v.kind == OutcomeKind::Passed && v.score_bp == Some(10_000)),
        "all verdicts must pass: {verdicts:#?}"
    );
    let pids: std::collections::BTreeSet<u32> =
        pooled_pids.lock().unwrap().values().copied().collect();
    assert_eq!(
        pids.len(),
        1,
        "both pooled trials must share one ChildProcess gents runtime server PID: {pids:?}"
    );
    for pid in pids {
        assert!(process_is_dead(pid));
    }

    home.store.node.shutdown().await.unwrap();
}
