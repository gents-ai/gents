use std::path::Path;
use std::sync::Arc;

use gents::eval::{load_trials, load_verdicts, OutcomeKind};
use gents::support;
use gents::DocumentRuntimeOptions;
use gents_documents::{
    apply_desired_state_plan, DesiredStateApplyDocument, DesiredStateApplyPlan, EvalSplit,
};
use gents_eval::checks::CheckRegistry;
use gents_eval::runner::embedded::{EmbeddedHome, HostDrivenExecutor};
use gents_eval::runner::{
    read_evidence_record, run, Capture, CellRequest, CellSource, Placement, RunOptions, RunRequest,
    ScopeSelection,
};
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamChunk, StreamPlan, StreamResponse,
};
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;
use gents_store::identity::{GrantSet, KeyIdentity, NodeIdentity};
use nuclei::sync::CancellationToken;
use serde_json::{json, Value};

const MODEL: &str = "pooled-eng-model";
const CASE_A_MARKER: &str = "pooled-tenant-a-marker";
const CASE_B_MARKER: &str = "pooled-tenant-b-marker";

fn write_tenant_engineer_pack(dir: &Path) {
    let prompt_dir = dir.join("agents/engineer");
    std::fs::create_dir_all(&prompt_dir).unwrap();
    std::fs::write(
        prompt_dir.join("system_prompt.md"),
        "You are a pure-DB TenantEngineer managing your own tenant.",
    )
    .unwrap();
    std::fs::write(
        dir.join("README.md"),
        "# Pooled TenantEngineer E2E Subject Pack\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("manifest.json"),
        serde_json::to_vec_pretty(&json!({
            "manifest_version": 1,
            "name": "pooled_engineer_e2e",
            "version": "1.0.0",
            "description": "Pure-DB TenantEngineer subject pack for pooled E2E verification.",
            "authors": ["gents-ai contributors"],
            "tags": ["eval"],
            "assets": [
                "README.md",
                "agents/engineer/system_prompt.md",
                "pack_config.json"
            ],
            "config": "pack_config.json",
            "inference_slots": [
                {
                    "name": "primary",
                    "description": "Runs the TenantEngineer.",
                    "agents": ["engineer"]
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        dir.join("pack_config.json"),
        serde_json::to_vec_pretty(&json!({
            "agents": [
                {
                    "display_name": "Tenant Engineer",
                    "context_id": "eng-context",
                    "inference_profile_id": "gents:inference-slot:primary",
                    "agent_slot": "engineer",
                    "tags": ["gents:engineer"]
                }
            ],
            "contexts": [
                {
                    "context_id": "eng-context",
                    "display_name": "Tenant Engineer Context",
                    "system_prompt": "./agents/engineer/system_prompt.md",
                    "tools_id": "eng-tools"
                }
            ],
            "tools": [
                {
                    "tools_id": "eng-tools",
                    "display_name": "Tenant Engineer Tools",
                    "datastore": {
                        "enable_defra_query": true
                    },
                    "self_config": {
                        "enable_self_config": true,
                        "self_config_categories": ["agent", "tools"]
                    }
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();
}

/// Real end-to-end pooled wave test exercising:
/// 1. `MultiTenantProvisioner` installing a pure-DB `TenantEngineer` subject
///    pack AND applying a tenant-scoped `Tools` configuration fixture as
///    `TenantUser` (`schedules-and-callbacks` regression).
/// 2. Live `TenantEngineer` calling `config tools get`, `config tools update`,
///    `config agent create`, and exact-ID `config tools create` / `context
///    create` WITHOUT `category node` (`organization-policy` +
///    `untrusted-records` regressions).
/// 3. The 20-collection `AfterWaveIsolationOracle` verifying 0 cross-tenant
///    leaks across both co-tenants on the shared pooled server.
#[nuclei::test]
async fn pooled_wave_tenant_engineer_fixtures_self_config_and_oracle_pass() {
    support::init_test_tracing();

    let plans = vec![
        StreamPlan::new(
            CASE_A_MARKER,
            vec![
                StreamResponse::streams(
                    CASE_A_MARKER,
                    vec![StreamChunk::tool_call(
                        "call-a-get",
                        "config",
                        json!({"argv": ["tools", "get"]}).to_string(),
                    )],
                ),
                StreamResponse::streams(
                    CASE_A_MARKER,
                    vec![StreamChunk::tool_call(
                        "call-a-update",
                        "config",
                        json!({
                            "argv": ["tools", "update"],
                            "set": {
                                "display_name": "Tenant A Updated Tools",
                                "built_ins": {
                                    "enable_goal_tools": true,
                                    "enable_goal_creation": true
                                }
                            }
                        })
                        .to_string(),
                    )],
                ),
                StreamResponse::streams(
                    CASE_A_MARKER,
                    vec![StreamChunk::tool_call(
                        "call-a-agent-create",
                        "config",
                        json!({
                            "argv": ["agent", "create"],
                            "options": {
                                "display-name": "Tenant A Clerk",
                                "system-prompt": "Specialist for Tenant A.",
                                "profile": "pooled-eng"
                            }
                        })
                        .to_string(),
                    )],
                ),
                StreamResponse::streams(
                    CASE_A_MARKER,
                    vec![StreamChunk::tool_call(
                        "call-a-tools-create",
                        "config",
                        json!({
                            "argv": ["tools", "create", "clerk-a-tools"],
                            "set": {
                                "display_name": "Clerk A Custom Tools"
                            }
                        })
                        .to_string(),
                    )],
                ),
                StreamResponse::streams(
                    CASE_A_MARKER,
                    vec![StreamChunk::tool_call(
                        "call-a-ctx-create",
                        "config",
                        json!({
                            "argv": ["context", "create", "clerk-a-ctx"],
                            "set": {
                                "display_name": "Clerk A Custom Context",
                                "system_prompt": "Custom context for Clerk A.",
                                "tools_id": "clerk-a-tools"
                            }
                        })
                        .to_string(),
                    )],
                ),
                StreamResponse::streams(
                    CASE_A_MARKER,
                    vec![StreamChunk::text("tenant-a-complete")],
                ),
            ],
        ),
        StreamPlan::new(
            CASE_B_MARKER,
            vec![
                StreamResponse::streams(
                    CASE_B_MARKER,
                    vec![StreamChunk::tool_call(
                        "call-b-get",
                        "config",
                        json!({"argv": ["tools", "get"]}).to_string(),
                    )],
                ),
                StreamResponse::streams(
                    CASE_B_MARKER,
                    vec![StreamChunk::tool_call(
                        "call-b-update",
                        "config",
                        json!({
                            "argv": ["tools", "update"],
                            "set": {
                                "display_name": "Tenant B Updated Tools",
                                "built_ins": {
                                    "enable_goal_tools": true,
                                    "enable_goal_creation": true
                                }
                            }
                        })
                        .to_string(),
                    )],
                ),
                StreamResponse::streams(
                    CASE_B_MARKER,
                    vec![StreamChunk::text("tenant-b-complete")],
                ),
            ],
        ),
    ];
    let backend = ScriptedBackend::start_with_plans(MODEL, plans).unwrap();

    let mut home = EmbeddedHome::create_temp("eval-pooled-eng").await.unwrap();
    let dirs = tempfile::tempdir().unwrap();
    let pack_dir = dirs.path().join("pack");
    write_tenant_engineer_pack(&pack_dir);

    let evaluator_path = dirs.path().join("evaluator.key");
    let evaluator = Arc::new(
        nuclei::task::spawn_blocking(move || KeyIdentity::load_or_create(evaluator_path, None))
            .await
            .unwrap(),
    );
    let evaluator_did = evaluator.did().to_owned();
    let capability = evaluator.client_signing_capability().unwrap();
    home.set_evaluator(evaluator.clone(), capability.clone());

    let admin =
        ConfigAccess::local_as(home.node.clone(), ::identity::Did::new(home.did()).unwrap());
    GrantSet::OperatorUser
        .grant(&admin, &::identity::Did::new(&evaluator_did).unwrap())
        .await
        .unwrap();
    let access = home.client_access(&evaluator_did).unwrap();
    let owner = home.did().to_owned();

    // EvalDefinition with a tenant-scoped `Tools` configuration fixture (the
    // exact `install_tenant_fixtures` pattern that crashed `schedules-and-callbacks`)
    // and two cases scheduled onto ONE shared pooled server generation.
    let definition = json!({
        "definition_id": "pooled-eng-e2e",
        "node_did": owner,
        "comparability_version": 1,
        "title": "Pooled TenantEngineer E2E",
        "subject": {
            "kind": "agent",
            "inference_slots": ["primary"]
        },
        "fixtures": {
            "documents": [
                {
                    "collection": "Tools",
                    "document": {
                        "tools_id": "eng-tools",
                        "node_did": "$trial",
                        "display_name": "Fixture-Updated Tenant Engineer Tools",
                        "datastore": {
                            "enable_defra_query": true
                        },
                        "built_ins": {
                            "enable_goal_tools": true,
                            "enable_goal_creation": true
                        },
                        "self_config": {
                            "enable_self_config": true,
                            "self_config_categories": ["agent", "tools", "automation", "policy"]
                        }
                    }
                }
            ]
        },
        "cases": [
            {
                "case_id": "tenant-a",
                "split": "validation",
                "stages": [{
                    "stage_id": "configure",
                    "prompt": CASE_A_MARKER,
                    "checks": [
                        {
                            "check": "captured_rows_count",
                            "params": { "name": "agents", "min": 2, "max": 2 },
                            "tier": "acceptance"
                        }
                    ]
                }]
            },
            {
                "case_id": "tenant-b",
                "split": "validation",
                "stages": [{
                    "stage_id": "configure",
                    "prompt": CASE_B_MARKER,
                    "checks": [
                        {
                            "check": "captured_rows_count",
                            "params": { "name": "agents", "min": 1, "max": 1 },
                            "tier": "acceptance"
                        }
                    ]
                }]
            }
        ]
    });

    let seed_plan = DesiredStateApplyPlan::new(
        vec![
            (Collection::Node, json!({"node_did": owner})),
            (Collection::EvalDefinition, definition),
            (
                Collection::InferenceBackend,
                json!({
                    "node_did": owner,
                    "backend_id": "pooled-eng-backend",
                    "name": "Scripted",
                    "provider_kind": "OpenAiCompatible",
                    "endpoint": backend.endpoint(),
                    "auth": { "kind": "unauthenticated" },
                    "max_concurrent": 4,
                    "max_queue_depth": 16,
                }),
            ),
            (
                Collection::InferenceSampling,
                json!({
                    "node_did": owner,
                    "sampling_id": "pooled-eng-sampling",
                    "temperature": 0.2,
                }),
            ),
            (
                Collection::InferenceProfile,
                json!({
                    "node_did": owner,
                    "profile_id": "pooled-eng",
                    "backend_id": "pooled-eng-backend",
                    "model_name": MODEL,
                    "sampling_id": "pooled-eng-sampling",
                }),
            ),
        ]
        .into_iter()
        .map(|(collection, value)| DesiredStateApplyDocument {
            collection,
            add: value.clone(),
            update: value,
        })
        .collect(),
    )
    .unwrap();
    access
        .transact_write("test.pooled_e2e.seed", |txn| {
            let plan = &seed_plan;
            Box::pin(async move {
                apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .unwrap();

    let runs_dir = dirs.path().join("runs");
    let executor = HostDrivenExecutor::in_process(
        DocumentRuntimeOptions::default(),
        Placement::pooled_single(),
        runs_dir.clone(),
        gents_store::test_support::test_edge(),
    )
    .unwrap()
    .with_evaluator_identity(evaluator, capability);

    let request = RunRequest {
        run_id: "run-pooled-eng".into(),
        evaluator_did,
        owner: owner.clone(),
        definition_id: "pooled-eng-e2e".into(),
        split: EvalSplit::Validation,
        case_ids: None,
        cells: vec![CellRequest {
            cell_id: "baseline".into(),
            label: "baseline".into(),
            source: CellSource::Directory(pack_dir),
            agent_slot: "engineer".into(),
            inference_profile_id: "pooled-eng".into(),
        }],
        trials_per_case: 1,
        seed_base: 1000,
        deadline_secs: None,
        concurrency: 2,
        max_infra_retries: 0,
        breaker_threshold: 10,
        purpose: "eval".into(),
        source_commit: "pooled-e2e".into(),
        source_dirty: false,
        captures: vec![
            Capture::Documents {
                name: "agents".into(),
                collection: "Agent".into(),
                filter: json!({}),
                fields: vec!["agent_did".into(), "display_name".into()],
                signer: false,
                signed_by: None,
                node: None,
            },
            Capture::Documents {
                name: "custom_tools".into(),
                collection: "Tools".into(),
                filter: json!({ "tools_id": { "_eq": "clerk-a-tools" } }),
                fields: vec!["tools_id".into(), "display_name".into()],
                signer: false,
                signed_by: None,
                node: None,
            },
            Capture::Documents {
                name: "custom_contexts".into(),
                collection: "AgentContext".into(),
                filter: json!({ "context_id": { "_eq": "clerk-a-ctx" } }),
                fields: vec!["context_id".into(), "display_name".into()],
                signer: false,
                signed_by: None,
                node: None,
            },
        ],
        runs_dir: runs_dir.clone(),
        divergences: None,
    };

    let options = RunOptions {
        scope: ScopeSelection::Pooled,
        ..RunOptions::default()
    };
    let outcome = run(
        &access,
        &request,
        &executor,
        &CheckRegistry::builtin(),
        CancellationToken::new(),
        &options,
    )
    .await
    .unwrap();

    let trials = load_trials(&access, &owner, &request.run_id).await.unwrap();
    assert_eq!(
        (
            outcome.completed,
            outcome.not_evidence,
            outcome.breaker_tripped
        ),
        (2, 0, false),
        "both pooled co-tenants must complete and pass AfterWaveIsolationOracle: {trials:#?}"
    );
    let pooled_waves: Vec<String> = trials
        .iter()
        .map(|trial| {
            let trial_dir = runs_dir
                .join(&request.run_id)
                .join("trials")
                .join(&trial.identity.trial_id);
            let evidence = read_evidence_record(&trial_dir)
                .unwrap_or_else(|| panic!("missing evidence.json at {}", trial_dir.display()));
            evidence
                .pooled
                .as_ref()
                .unwrap_or_else(|| panic!("expected pooled provenance in {evidence:#?}"))
                .wave_id
                .clone()
        })
        .collect();
    assert_eq!(
        pooled_waves[0], pooled_waves[1],
        "both co-tenants must share one pooled wave server generation: {pooled_waves:?}"
    );

    let verdicts = load_verdicts(&access, &owner, &request.run_id)
        .await
        .unwrap();
    assert_eq!(verdicts.len(), 2, "{verdicts:#?}");
    assert!(
        verdicts.iter().all(|v| v.kind == OutcomeKind::Passed),
        "all acceptance verdicts (2 agents in tenant-a; 1 agent in tenant-b) must pass: {verdicts:#?}"
    );

    // Confirm every scripted config tool call returned structured JSON with zero
    // errors across both co-tenants, and verify every expected operation ran.
    let recorded = backend.recorded_requests();
    let mut tool_payloads: Vec<Value> = Vec::new();
    for req in &recorded {
        let Ok(body) = serde_json::from_str::<Value>(&req.body) else {
            continue;
        };
        if let Some(messages) = body.get("messages").and_then(Value::as_array) {
            for message in messages {
                if message.get("role").and_then(Value::as_str) == Some("tool") {
                    let content = message.get("content").and_then(Value::as_str).unwrap_or("");
                    let parsed: Value = serde_json::from_str(content).unwrap_or_else(|err| {
                        panic!("expected JSON tool output, got error {err}: {content}")
                    });
                    assert!(
                        parsed.get("error").is_none(),
                        "unexpected tool error in pooled TenantEngineer turn: {parsed}"
                    );
                    tool_payloads.push(parsed);
                }
            }
        }
    }
    assert!(
        tool_payloads.iter().any(|v| {
            v.pointer("/document/tools_id") == Some(&json!("eng-tools"))
                && v.pointer("/document/tenant_id").is_none()
        }),
        "expected structured `tools get` payload with tenant_id stripped"
    );
    assert!(
        tool_payloads
            .iter()
            .any(|v| v.pointer("/agent/display_name") == Some(&json!("Tenant A Clerk"))),
        "expected structured `agent create` receipt for Tenant A Clerk"
    );
    assert!(
        tool_payloads
            .iter()
            .any(|v| v.to_string().contains("clerk-a-tools")),
        "expected exact-ID clerk-a-tools create receipt in tool transcript"
    );
    assert!(
        tool_payloads
            .iter()
            .any(|v| v.to_string().contains("clerk-a-ctx")),
        "expected exact-ID clerk-a-ctx create receipt in tool transcript"
    );
    assert!(
        tool_payloads
            .iter()
            .any(|v| v.to_string().contains("Tenant A Updated Tools")),
        "expected Tenant A Tools update receipt in tool transcript"
    );
    assert!(
        tool_payloads
            .iter()
            .any(|v| v.to_string().contains("Tenant B Updated Tools")),
        "expected Tenant B Tools update receipt in tool transcript"
    );
}

/// Regression for pooled wave bootstrap close-and-reopen when a tenant fixture
/// updates `Tools` with new NAC-projected capabilities (`schedules-and-callbacks`
/// `clerk-tools` pattern): `prepare_wave_home` converges the new `DocumentDelete`
/// permission BEFORE closing the bootstrap home, AND reopening the wave DB
/// preserves converged permissions with zero DDL permissions.
#[nuclei::test]
async fn pooled_wave_tenant_tools_fixture_survives_bootstrap_close_and_reopen() {
    use gents_eval::runner::cluster::{
        PooledTenantProvisioner, PooledWaveSpec, WaveBootstrapContext,
    };
    use gents_eval::runner::embedded::executor::MultiTenantProvisioner;
    use gents_eval::runner::executor::{
        FixtureDocument, InferenceBinding, TrialFixtures, TrialSpec,
    };
    use gents_pack::pack::{declared_paths, digest_declared_assets, PackManifest};
    use gents_store::local::tool_permission_projection::TENANT_FORBIDDEN_SCHEMA_PERMISSIONS;

    support::init_test_tracing();

    let dirs = tempfile::tempdir().unwrap();
    let pack_dir = dirs.path().join("pack");
    // Base pack grants NO `DocumentDelete` (`datastore` read-only, no `self_config`
    // or `enable_goal_creation`), so only the tenant `Tools` fixture can grant it.
    let prompt_dir = pack_dir.join("agents/clerk");
    std::fs::create_dir_all(&prompt_dir).unwrap();
    std::fs::write(
        prompt_dir.join("system_prompt.md"),
        "You are a tenant clerk.",
    )
    .unwrap();
    std::fs::write(pack_dir.join("README.md"), "# Pooled Clerk Pack\n").unwrap();
    std::fs::write(
        pack_dir.join("manifest.json"),
        serde_json::to_vec_pretty(&json!({
            "manifest_version": 1,
            "name": "pooled_clerk_reopen",
            "version": "1.0.0",
            "description": "Base pack without DocumentDelete for reopen convergence test.",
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
                    "display_name": "Clerk Initial Tools",
                    "datastore": { "enable_defra_query": true }
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    let manifest: PackManifest =
        serde_json::from_slice(&std::fs::read(pack_dir.join("manifest.json")).unwrap()).unwrap();
    let mut assets: rapidhash::RapidHashMap<String, Vec<u8>> = rapidhash::RapidHashMap::default();
    for path in declared_paths(&manifest) {
        assets.insert(path.clone(), std::fs::read(pack_dir.join(&path)).unwrap());
    }
    let pack_digest = digest_declared_assets(&manifest, |path| {
        assets
            .get(path)
            .map(Vec::as_slice)
            .ok_or_else(|| anyhow::anyhow!("missing asset {path}"))
    })
    .unwrap();

    let mut home = EmbeddedHome::create_temp("eval-pooled-reopen")
        .await
        .unwrap();
    let operator_path = dirs.path().join("operator.key");
    let operator: Arc<dyn NodeIdentity> = Arc::new(
        nuclei::task::spawn_blocking(move || KeyIdentity::load_or_create(operator_path, None))
            .await
            .unwrap(),
    );
    let operator_cap = operator.client_signing_capability().unwrap();
    home.set_evaluator(operator.clone(), operator_cap.clone());
    let admin =
        ConfigAccess::local_as(home.node.clone(), ::identity::Did::new(home.did()).unwrap());
    GrantSet::OperatorUser
        .grant(&admin, &::identity::Did::new(operator.did()).unwrap())
        .await
        .unwrap();
    let operator_access = home.client_access(operator.did()).unwrap();
    let node_plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
        collection: Collection::Node,
        add: json!({ "node_did": home.did() }),
        update: json!({ "node_did": home.did() }),
    }])
    .unwrap();
    operator_access
        .transact_write("test.pooled_reopen.node", |txn| {
            let plan = &node_plan;
            Box::pin(async move {
                apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .unwrap();
    drop(admin);
    drop(operator_access);

    let make_trial = |trial_id: &str| TrialSpec {
        trial_id: trial_id.to_owned(),
        pack_dir: pack_dir.clone(),
        pack_digest: pack_digest.clone(),
        agent_slot: "clerk".to_owned(),
        evaluator_did: operator.did().to_owned(),
        inference: InferenceBinding {
            profile: json!({
                "profile_id": "pooled-reopen-prof",
                "node_did": "$trial",
                "backend_id": "pooled-reopen-backend",
                "model_name": MODEL,
                "sampling_id": "pooled-reopen-sampling",
            }),
            backend: json!({
                "backend_id": "pooled-reopen-backend",
                "node_did": "$trial",
                "name": "Scripted",
                "provider_kind": "OpenAiCompatible",
                "endpoint": "http://127.0.0.1:1/v1",
                "auth": { "kind": "unauthenticated" },
                "max_concurrent": 2,
                "max_queue_depth": 8,
            }),
            sampling: Some(json!({
                "sampling_id": "pooled-reopen-sampling",
                "node_did": "$trial",
                "temperature": 0.2,
            })),
            execution: None,
            retry_policy: None,
            seed: 1,
        },
        fixtures: TrialFixtures {
            schemas: Vec::new(),
            seed_schemas: Vec::new(),
            documents: vec![FixtureDocument {
                collection: "Tools".to_owned(),
                document: json!({
                    "tools_id": "clerk-tools",
                    "node_did": "$trial",
                    "display_name": "Fixture Adding Goal Creation",
                    "datastore": { "enable_defra_query": true },
                    "built_ins": {
                        "enable_goal_tools": true,
                        "enable_goal_creation": true
                    },
                    "self_config": {
                        "enable_self_config": true,
                        "self_config_categories": ["agent", "tools", "automation"]
                    }
                }),
                session_readers: Vec::new(),
                session_agent_owned: false,
                expired_client_request: false,
            }],
            files: Vec::new(),
        },
        host_bash: false,
        core_packs: Vec::new(),
        enabled_core_packs: Vec::new(),
        inference_slots: vec!["primary".to_owned()],
        stages: Vec::new(),
        trial_dir: dirs.path().join(trial_id),
        script_key: None,
        progress: Default::default(),
        review: Default::default(),
        partial_evidence: Default::default(),
    };

    let spec = PooledWaveSpec {
        wave_id: "wave-reopen-0".to_owned(),
        co_tenants: vec!["trial-a".to_owned(), "trial-b".to_owned()],
        trials: vec![make_trial("trial-a"), make_trial("trial-b")],
        workloads: Default::default(),
        core_packs: Vec::new(),
        enabled_core_packs: Vec::new(),
        trial_concurrency: 2,
    };

    let provisioner = MultiTenantProvisioner::new();
    let node_did = home.did().to_owned();
    provisioner
        .prepare_wave_home(&WaveBootstrapContext {
            server_id: "srv-reopen",
            wave_id: &spec.wave_id,
            home: &home,
            node_did: &node_did,
            operator_identity: &operator,
            operator_capability: &operator_cap,
            spec: &spec,
            core_pack_archives: gents_core_packs::archives(),
        })
        .await
        .expect("prepare_wave_home with tenant Tools fixtures must succeed");

    // Verify `prepare_wave_home` ALREADY converged the newly added `DocumentDelete`
    // permission BEFORE closing the bootstrap home, while forbidding all DDL.
    let pre_reopen_runtime =
        ConfigAccess::local_as(home.node.clone(), ::identity::Did::new(home.did()).unwrap());
    let pre_rows = pre_reopen_runtime
        .execute(r#"{ Agent { agent_did tenant_id } }"#)
        .await
        .expect("query provisioned tenant agents before reopen");
    let pre_agents = pre_rows["data"]["Agent"].as_array().expect("Agent rows");
    assert_eq!(
        pre_agents.len(),
        2,
        "expected 2 pooled tenant agents: {pre_rows}"
    );
    for agent in pre_agents {
        let did = ::identity::Did::new(agent["agent_did"].as_str().unwrap()).unwrap();
        assert!(
            home.node
                .nac_manager()
                .check_permission(&did, gents_store::config_client::NodePermission::DocumentDelete)
                .await
                .unwrap(),
            "prepare_wave_home must converge DocumentDelete for {did} before closing bootstrap home"
        );
        for &forbidden in TENANT_FORBIDDEN_SCHEMA_PERMISSIONS {
            assert!(
                !home
                    .node
                    .nac_manager()
                    .check_permission(&did, forbidden)
                    .await
                    .unwrap(),
                "pooled tenant agent {did} must never hold {forbidden:?}"
            );
        }
    }
    drop(pre_reopen_runtime);

    // Closing and reopening the wave home (as `ChildProcessNodeControl` does
    // before spawning `gents runtime server`) must succeed cleanly.
    home.reopen()
        .await
        .expect("reopening pooled wave home after prepare_wave_home must succeed");

    let node_admin = home.client_access(operator.did()).unwrap();
    let operator_rows = node_admin
        .execute(r#"{ Agent { agent_did tenant_id } }"#)
        .await
        .expect("query Agent as operator");
    assert_eq!(
        operator_rows["data"]["Agent"].as_array().unwrap().len(),
        0,
        "operator must not read tenant-scoped Agent rows: {operator_rows}"
    );
    let runtime_access =
        ConfigAccess::local_as(home.node.clone(), ::identity::Did::new(home.did()).unwrap());
    let rows = runtime_access
        .execute(r#"{ Agent { agent_did tenant_id } }"#)
        .await
        .expect("query provisioned tenant agents after reopen");
    let agents = rows["data"]["Agent"].as_array().expect("Agent rows");
    assert_eq!(agents.len(), 2, "expected 2 pooled tenant agents: {rows}");
    for agent in agents {
        let did = ::identity::Did::new(agent["agent_did"].as_str().unwrap()).unwrap();
        assert!(
            home.node
                .nac_manager()
                .check_permission(
                    &did,
                    gents_store::config_client::NodePermission::DocumentDelete
                )
                .await
                .unwrap(),
            "pooled tenant agent {did} must hold converged DocumentDelete after reopen"
        );
        for &forbidden in TENANT_FORBIDDEN_SCHEMA_PERMISSIONS {
            assert!(
                !home
                    .node
                    .nac_manager()
                    .check_permission(&did, forbidden)
                    .await
                    .unwrap(),
                "pooled tenant agent {did} must never hold {forbidden:?} after reopen"
            );
        }
    }

    home.node.shutdown().await.unwrap();
}
