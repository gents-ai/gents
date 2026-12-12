use std::path::{Path, PathBuf};
use std::sync::Arc;

use gents::eval::{load_trials, load_verdicts, OutcomeKind};
use gents::DocumentRuntimeOptions;
use gents_documents::test_support::{AdmitAllProfiles, SignedHome};
use gents_documents::{
    apply_desired_state_plan, DesiredStateApplyDocument, DesiredStateApplyPlan, EvalCase, EvalSplit,
};
use gents_eval::checks::CheckRegistry;
use gents_eval::runner::embedded::{
    boot_dedicated_child_cluster, capture_on_cluster, BootClusterOptions, HostDrivenExecutor,
};
use gents_eval::runner::view::read_evidence_record;
use gents_eval::runner::{
    read_stage_bindings, resume, run, Capture, CaptureResult, CellRequest, CellSource,
    InferenceBinding, NodeTarget, Placement, PooledWorkload, RunLocation, RunOptions, RunRequest,
    StageSpec, TrialExecutor, TrialSpec,
};
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamPlan, StreamResponse,
};
use gents_pack::pack::{digest_declared_assets, PackManifest};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;
use gents_store::identity::{KeyIdentity, NodeIdentity};
use gents_store::node_extension::Extensions;
use gents_store::test_support::test_edge;
use nuclei::sync::{watch, CancellationToken};
use serde_json::{json, Value};

const MODEL: &str = "cluster-eval-model";

fn gents_binary() -> PathBuf {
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

fn write_minimal_subject_pack(pack_dir: &Path) -> String {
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

fn frozen_inference_binding(endpoint: &str) -> InferenceBinding {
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
        trial_dir,
        script_key: None,
        progress: Default::default(),
        review: Default::default(),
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
        trial_dir: dir.path().to_path_buf(),
        script_key: None,
        progress: Default::default(),
        review: Default::default(),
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
