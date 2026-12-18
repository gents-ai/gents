use axum::routing::{get, post};
use futures_util::StreamExt;
use gents_documents::{apply_desired_state_plan, DesiredStateApplyDocument, DesiredStateApplyPlan};
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamPlan, StreamResponse,
};
use gents_protocol::operations::eval::{
    EvalBatchLaunchReceipt, EvalBatchLaunchRequest, EvalCancelReceipt, EvalCancelRequest,
    EvalCaseDetailResponse, EvalCatalogResponse, EvalErrorBody, EvalExecutionClass,
    EvalLaunchCellRequest, EvalLaunchReceipt, EvalLaunchRequest, EvalLaunchScope,
    EvalRunDetailResponse, EvalRunStatus, EvalRunsListResponse, EvalSplitParam,
    EvalTrialDetailResponse, EVAL_CANCEL_PATH, EVAL_CATALOG_PATH, EVAL_LAUNCH_BATCH_PATH,
    EVAL_LAUNCH_PATH, EVAL_RUNS_PATH,
};
use gents_store::collection::Collection;
use gents_store::config_client::GraphqlEndpoint;
use gents_store::local::document_acp::DocumentAcp;
use serde_json::json;

use super::{
    empty_activation_state, forward_explain, forward_graphql, runtime_contract_router,
    EnrollmentHandles, RouterIdentity, RuntimeActivation, ToolSurface,
};

struct EvalSeamHarness {
    _home: crate::test_support::ClientHome,
    _eval_home: tempfile::TempDir,
    _server: edge::Task<()>,
    base_url: String,
    node_did: String,
    user_endpoint: GraphqlEndpoint,
    foreign_endpoint: GraphqlEndpoint,
    _foreign_keys: tempfile::TempDir,
    client: net::http::Client,
}

impl EvalSeamHarness {
    async fn start(backend_endpoint: &str) -> Self {
        let eval_home = tempfile::tempdir().unwrap();
        let home = crate::test_support::ClientHome::owned_by_user().await;
        let owner = home.home.node_identity.clone();
        let node_did = owner.did().to_owned();
        let binding = home.agent("eval-host").await;
        home.mark_backend_healthy(&binding).await;

        let foreign_keys = tempfile::tempdir().unwrap();
        let foreign = gents_store::identity::KeyIdentity::load_or_create(
            foreign_keys.path().join("foreign.key"),
            None,
        )
        .unwrap();

        seed_eval_documents(&home, &node_did, backend_endpoint).await;

        let runtime = gents::Gents::builder()
            .node(home.node().clone())
            .backend_admission(home.home.backend_admission())
            .identity(owner.clone())
            .tool_ceiling(gents_tools::surface::ToolCeiling::meta_only())
            .agent("eval-host")
            .identity_binding(binding.clone())
            .backend_id(format!("{}:backend", binding.agent_did))
            .model_name("scripted-model")
            .done()
            .plugin_home(eval_home.path())
            .build()
            .await
            .unwrap();
        let (activation_runtime, activation_observation) = empty_activation_state();
        assert!(activation_runtime.set(runtime).is_ok());

        let (listener, addr) = gents_store::http_server::bind_loopback().await.unwrap();
        let base_url = format!("http://{addr}");
        let graphql = format!("{base_url}/api/v0/graphql");

        let routers = runtime_contract_router(
            RouterIdentity {
                graphql: graphql.clone(),
                p2p_graphql: GraphqlEndpoint::anonymous(graphql.clone()),
                node_name: "eval-seam-host".into(),
                node_did: node_did.clone(),
                node_identity: Some(owner),
                document_acp: DocumentAcp::Local,
            },
            ToolSurface {
                tool_ceiling: "readwrite".into(),
                tool_root: Ok(None),
                cli_tools: Vec::new(),
                home: Some(eval_home.path().display().to_string()),
                store_dir: None,
                mcp: None,
            },
            EnrollmentHandles {
                offer_issuer: crate::http::enrollment::empty_issuer_handle(),
                decisions: crate::http::enrollment::empty_decision_service_handle(),
                p2p_admission: None,
            },
            RuntimeActivation {
                runtime: activation_runtime,
                observation: activation_observation,
                replicated_schema: Default::default(),
                serve_lifecycle: Default::default(),
            },
            None,
            16,
        );
        routers
            .scrape_state
            .eval_supervisor
            .set_edge(gents_store::test_support::test_edge());

        let app = routers
            .contract
            .route(
                "/api/v0/graphql",
                post(forward_graphql(home.home.graphql_endpoint().to_owned())),
            )
            .route(
                "/api/v0/acp/node/explain",
                get(forward_explain(
                    home.home
                        .graphql_endpoint()
                        .replace("/api/v0/graphql", "/api/v0/acp/node/explain"),
                )),
            );

        let server = gents_store::test_support::test_edge().spawn(async move {
            let _ = gents_store::http_server::serve_router(listener, app).await;
        });

        let user_endpoint = crate::test_support::user_endpoint(&graphql, &home.user);
        let foreign_endpoint = crate::test_support::user_endpoint(&graphql, &foreign);
        let client = net::http::Client::new(gents_store::test_support::test_edge());

        Self {
            _home: home,
            _eval_home: eval_home,
            _server: server,
            base_url,
            node_did,
            user_endpoint,
            foreign_endpoint,
            _foreign_keys: foreign_keys,
            client,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    async fn read_sse_until_complete(&self, run_id: &str) -> Vec<(String, String)> {
        let url = self.url(&format!("/eval/runs/{run_id}/stream"));
        let response = self
            .user_endpoint
            .authorize(self.client.get(&url))
            .unwrap()
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let mut events = Vec::new();
        let mut buffer = String::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let bytes = chunk.unwrap();
            buffer.push_str(&String::from_utf8_lossy(&bytes));
            while let Some(idx) = buffer.find("\n\n") {
                let block = buffer[..idx].to_owned();
                buffer.drain(..idx + 2);
                let mut event_name = String::new();
                let mut data = String::new();
                for line in block.lines() {
                    if let Some(ev) = line.strip_prefix("event:") {
                        event_name = ev.trim().to_owned();
                    } else if let Some(payload) = line.strip_prefix("data:") {
                        if !data.is_empty() {
                            data.push('\n');
                        }
                        data.push_str(payload.trim());
                    }
                }
                if !event_name.is_empty() {
                    let is_terminal = event_name == "complete" || event_name == "error";
                    events.push((event_name, data));
                    if is_terminal {
                        return events;
                    }
                }
            }
        }
        events
    }
}

async fn seed_eval_documents(
    home: &crate::test_support::ClientHome,
    node_did: &str,
    backend_endpoint: &str,
) {
    let scripted_backend = json!({
        "backend_id": "scripted-backend",
        "node_did": node_did,
        "name": "Scripted Eval Backend",
        "provider_kind": "OpenAiCompatible",
        "endpoint": backend_endpoint,
        "auth": { "kind": "unauthenticated" },
        "enabled": true,
    });
    let scripted_profile = json!({
        "profile_id": "scripted-profile",
        "node_did": node_did,
        "display_name": "Scripted Model",
        "backend_id": "scripted-backend",
        "model_name": "scripted-model",
    });
    let oauth_backend = json!({
        "backend_id": "oauth-backend",
        "node_did": node_did,
        "name": "Claude Subscription",
        "provider_kind": "ClaudeCliSubscription",
        "endpoint": "https://api.anthropic.com",
        "auth": { "kind": "node_oauth" },
        "enabled": true,
    });
    let oauth_profile = json!({
        "profile_id": "oauth-profile",
        "node_did": node_did,
        "display_name": "Claude OAuth",
        "backend_id": "oauth-backend",
        "model_name": "claude-sonnet-4-6",
    });
    let suite_alpha = json!({
        "definition_id": "suite-alpha",
        "node_did": node_did,
        "comparability_version": 1,
        "title": "Alpha Suite",
        "subject": {
            "kind": "agent",
            "inference_slots": ["engineer"],
        },
        "tags": ["val28", "suite:alpha"],
        "cases": [
            {
                "case_id": "case-pass",
                "split": "validation",
                "stages": [{
                    "stage_id": "answer",
                    "prompt": "Reply with ALPHA_OK",
                    "checks": [{
                        "check": "final_message_matches",
                        "params": { "all": ["ALPHA_OK"] },
                        "tier": "acceptance",
                        "weight": 1,
                    }],
                }],
            },
            {
                "case_id": "case-secret",
                "split": "held_out",
                "stages": [{
                    "stage_id": "secret",
                    "prompt": "Secret held-out prompt",
                    "checks": [{
                        "check": "final_message_matches",
                        "params": { "all": ["SECRET"] },
                        "tier": "acceptance",
                        "weight": 1,
                    }],
                }],
            },
        ],
    });
    let suite_beta = json!({
        "definition_id": "suite-beta",
        "node_did": node_did,
        "comparability_version": 1,
        "title": "Beta Suite",
        "subject": {
            "kind": "agent",
            "inference_slots": ["engineer"],
        },
        "tags": ["val28", "suite:beta"],
        "cases": [{
            "case_id": "case-beta",
            "split": "validation",
            "stages": [{
                "stage_id": "answer",
                "prompt": "Reply with BETA_OK",
                "checks": [{
                    "check": "final_message_matches",
                    "params": { "all": ["BETA_OK"] },
                    "tier": "acceptance",
                    "weight": 1,
                }],
            }],
        }],
    });
    let suite_bash = json!({
        "definition_id": "suite-bash",
        "node_did": node_did,
        "comparability_version": 1,
        "title": "Host Bash Suite",
        "subject": {
            "kind": "agent",
            "inference_slots": ["engineer"],
            "host_bash": true,
        },
        "cases": [{
            "case_id": "case-bash",
            "split": "validation",
            "stages": [{
                "stage_id": "run",
                "prompt": "Run bash",
                "checks": [{
                    "check": "final_message_matches",
                    "params": { "all": ["DONE"] },
                    "tier": "acceptance",
                    "weight": 1,
                }],
            }],
        }],
    });
    let suite_cancel = json!({
        "definition_id": "suite-cancel",
        "node_did": node_did,
        "comparability_version": 1,
        "title": "Cancel Suite",
        "subject": {
            "kind": "agent",
            "inference_slots": ["engineer"],
        },
        "cases": [{
            "case_id": "case-cancel",
            "split": "validation",
            "stages": [{
                "stage_id": "hold",
                "prompt": "CANCEL_ME",
                "checks": [{
                    "check": "final_message_matches",
                    "params": { "all": ["DONE"] },
                    "tier": "acceptance",
                    "weight": 1,
                }],
            }],
        }],
    });

    let docs = vec![
        (Collection::InferenceBackend, scripted_backend),
        (Collection::InferenceProfile, scripted_profile),
        (Collection::InferenceBackend, oauth_backend),
        (Collection::InferenceProfile, oauth_profile),
        (Collection::EvalDefinition, suite_alpha),
        (Collection::EvalDefinition, suite_beta),
        (Collection::EvalDefinition, suite_bash),
        (Collection::EvalDefinition, suite_cancel),
    ];
    let plan = DesiredStateApplyPlan::new(
        docs.into_iter()
            .map(|(collection, value)| DesiredStateApplyDocument {
                collection,
                add: value.clone(),
                update: value,
            })
            .collect(),
    )
    .unwrap();
    home.access
        .transact_write("test.eval_seam.seed", |txn| {
            let plan = &plan;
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
}

#[nuclei::test]
async fn eval_http_catalog_case_detail_and_guards() {
    let backend = ScriptedBackend::start_with_plans("scripted-model", vec![]).unwrap();
    let harness = EvalSeamHarness::start(backend.endpoint()).await;

    // 1. Unauthenticated caller gets 401.
    let unauth = harness
        .client
        .get(harness.url(EVAL_CATALOG_PATH))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), axum::http::StatusCode::UNAUTHORIZED);

    // 2. Non-admin / foreign caller gets 403.
    let foreign = harness
        .foreign_endpoint
        .authorize(harness.client.get(harness.url(EVAL_CATALOG_PATH)))
        .unwrap()
        .send()
        .await
        .unwrap();
    assert_eq!(foreign.status(), axum::http::StatusCode::FORBIDDEN);

    let foreign_launch =
        harness
            .foreign_endpoint
            .authorize(harness.client.post(harness.url(EVAL_LAUNCH_PATH)).json(
                &EvalLaunchRequest {
                    node_did: harness.node_did.clone(),
                    run_id: Some("run-unauth".into()),
                    definition_id: "suite-alpha".into(),
                    split: EvalSplitParam::Validation,
                    case_ids: None,
                    cells: vec![EvalLaunchCellRequest {
                        cell_id: "c1".into(),
                        label: None,
                        inference_profile_id: "scripted-profile".into(),
                        agent_slot: None,
                    }],
                    scope: EvalLaunchScope::Isolated,
                    trials_per_case: 1,
                    concurrency: 1,
                    seed_base: 0,
                    allow_node_oauth: false,
                    allow_host_bash: false,
                },
            ))
            .unwrap()
            .send()
            .await
            .unwrap();
    assert_eq!(foreign_launch.status(), axum::http::StatusCode::FORBIDDEN);

    // 3. Admin User GET /eval/catalog returns definitions (held_out omitted) + profiles (no secrets).
    let catalog_resp = harness
        .user_endpoint
        .authorize(harness.client.get(harness.url(EVAL_CATALOG_PATH)))
        .unwrap()
        .send()
        .await
        .unwrap();
    assert_eq!(catalog_resp.status(), axum::http::StatusCode::OK);
    let catalog: EvalCatalogResponse = catalog_resp.json().await.unwrap();
    assert_eq!(catalog.node_did, harness.node_did);
    let alpha = catalog
        .definitions
        .iter()
        .find(|def| def.definition_id == "suite-alpha")
        .expect("suite-alpha in catalog");
    assert_eq!(alpha.case_count, 1);
    assert_eq!(alpha.held_out_case_count, 1);
    assert_eq!(alpha.cases.len(), 1);
    assert_eq!(alpha.cases[0].case_id, "case-pass");
    assert_eq!(alpha.cases[0].acceptance_check_count, 1);
    assert_eq!(alpha.execution_class, EvalExecutionClass::Pooled);

    let bash_def = catalog
        .definitions
        .iter()
        .find(|def| def.definition_id == "suite-bash")
        .expect("suite-bash in catalog");
    assert!(bash_def.host_bash);
    assert_eq!(bash_def.execution_class, EvalExecutionClass::Isolated);

    let oauth_profile = catalog
        .profiles
        .iter()
        .find(|p| p.profile_id == "oauth-profile")
        .expect("oauth-profile in catalog");
    assert!(oauth_profile.uses_node_oauth);
    assert_eq!(oauth_profile.oauth_accounts_ready, 0);

    let scripted_profile = catalog
        .profiles
        .iter()
        .find(|p| p.profile_id == "scripted-profile")
        .expect("scripted-profile in catalog");
    assert!(!scripted_profile.uses_node_oauth);

    // 4. GET /eval/definitions/suite-alpha/cases/case-pass returns readable criteria.
    let detail_resp = harness
        .user_endpoint
        .authorize(
            harness
                .client
                .get(harness.url("/eval/definitions/suite-alpha/cases/case-pass")),
        )
        .unwrap()
        .send()
        .await
        .unwrap();
    assert_eq!(detail_resp.status(), axum::http::StatusCode::OK);
    let detail: EvalCaseDetailResponse = detail_resp.json().await.unwrap();
    assert_eq!(detail.case_id, "case-pass");
    assert_eq!(detail.stages.len(), 1);
    assert_eq!(
        detail.stages[0].prompt.as_deref(),
        Some("Reply with ALPHA_OK")
    );
    assert_eq!(detail.stages[0].checks[0].check, "final_message_matches");

    // 5. GET /eval/definitions/suite-alpha/cases/case-secret refuses held_out.
    let held_out_resp = harness
        .user_endpoint
        .authorize(
            harness
                .client
                .get(harness.url("/eval/definitions/suite-alpha/cases/case-secret")),
        )
        .unwrap()
        .send()
        .await
        .unwrap();
    assert_eq!(held_out_resp.status(), axum::http::StatusCode::FORBIDDEN);
    let held_out_err: EvalErrorBody = held_out_resp.json().await.unwrap();
    assert_eq!(held_out_err.code, "held_out_refused");

    // 6. POST /eval/launch refuses allow_host_bash: true unconditionally.
    let bash_flag_resp =
        harness
            .user_endpoint
            .authorize(harness.client.post(harness.url(EVAL_LAUNCH_PATH)).json(
                &EvalLaunchRequest {
                    node_did: harness.node_did.clone(),
                    run_id: Some("run-bash-flag".into()),
                    definition_id: "suite-alpha".into(),
                    split: EvalSplitParam::Validation,
                    case_ids: None,
                    cells: vec![EvalLaunchCellRequest {
                        cell_id: "c1".into(),
                        label: None,
                        inference_profile_id: "scripted-profile".into(),
                        agent_slot: None,
                    }],
                    scope: EvalLaunchScope::Isolated,
                    trials_per_case: 1,
                    concurrency: 1,
                    seed_base: 0,
                    allow_node_oauth: false,
                    allow_host_bash: true,
                },
            ))
            .unwrap()
            .send()
            .await
            .unwrap();
    assert_eq!(bash_flag_resp.status(), axum::http::StatusCode::FORBIDDEN);
    let bash_flag_err: EvalErrorBody = bash_flag_resp.json().await.unwrap();
    assert_eq!(bash_flag_err.code, "host_bash_refused");

    // 7. POST /eval/launch refuses definitions with subject.host_bash = true.
    let bash_def_resp =
        harness
            .user_endpoint
            .authorize(harness.client.post(harness.url(EVAL_LAUNCH_PATH)).json(
                &EvalLaunchRequest {
                    node_did: harness.node_did.clone(),
                    run_id: Some("run-bash-def".into()),
                    definition_id: "suite-bash".into(),
                    split: EvalSplitParam::Validation,
                    case_ids: None,
                    cells: vec![EvalLaunchCellRequest {
                        cell_id: "c1".into(),
                        label: None,
                        inference_profile_id: "scripted-profile".into(),
                        agent_slot: None,
                    }],
                    scope: EvalLaunchScope::Isolated,
                    trials_per_case: 1,
                    concurrency: 1,
                    seed_base: 0,
                    allow_node_oauth: false,
                    allow_host_bash: false,
                },
            ))
            .unwrap()
            .send()
            .await
            .unwrap();
    assert_eq!(bash_def_resp.status(), axum::http::StatusCode::FORBIDDEN);
    let bash_def_err: EvalErrorBody = bash_def_resp.json().await.unwrap();
    assert_eq!(bash_def_err.code, "host_bash_refused");

    // 8. POST /eval/launch refuses node_oauth cleanly with typed error.
    for allow_node_oauth in [false, true] {
        let oauth_resp = harness
            .user_endpoint
            .authorize(harness.client.post(harness.url(EVAL_LAUNCH_PATH)).json(
                &EvalLaunchRequest {
                    node_did: harness.node_did.clone(),
                    run_id: Some(format!("run-oauth-{allow_node_oauth}")),
                    definition_id: "suite-alpha".into(),
                    split: EvalSplitParam::Validation,
                    case_ids: None,
                    cells: vec![EvalLaunchCellRequest {
                        cell_id: "c1".into(),
                        label: None,
                        inference_profile_id: "oauth-profile".into(),
                        agent_slot: None,
                    }],
                    scope: EvalLaunchScope::Isolated,
                    trials_per_case: 1,
                    concurrency: 1,
                    seed_base: 0,
                    allow_node_oauth,
                    allow_host_bash: false,
                },
            ))
            .unwrap()
            .send()
            .await
            .unwrap();
        assert_eq!(oauth_resp.status(), axum::http::StatusCode::FORBIDDEN);
        let oauth_err: EvalErrorBody = oauth_resp.json().await.unwrap();
        assert_eq!(oauth_err.code, "node_oauth_refused");
    }

    // 9. POST /eval/launch refuses held_out split over HTTP.
    let held_out_launch =
        harness
            .user_endpoint
            .authorize(harness.client.post(harness.url(EVAL_LAUNCH_PATH)).json(
                &EvalLaunchRequest {
                    node_did: harness.node_did.clone(),
                    run_id: Some("run-held-out".into()),
                    definition_id: "suite-alpha".into(),
                    split: EvalSplitParam::HeldOut,
                    case_ids: None,
                    cells: vec![EvalLaunchCellRequest {
                        cell_id: "c1".into(),
                        label: None,
                        inference_profile_id: "scripted-profile".into(),
                        agent_slot: None,
                    }],
                    scope: EvalLaunchScope::Isolated,
                    trials_per_case: 1,
                    concurrency: 1,
                    seed_base: 0,
                    allow_node_oauth: false,
                    allow_host_bash: false,
                },
            ))
            .unwrap()
            .send()
            .await
            .unwrap();
    assert_eq!(held_out_launch.status(), axum::http::StatusCode::FORBIDDEN);
    let held_out_launch_err: EvalErrorBody = held_out_launch.json().await.unwrap();
    assert_eq!(held_out_launch_err.code, "held_out_refused");

    // 10. POST /eval/launch-batch refuses mixed scopes.
    let mixed_batch = harness
        .user_endpoint
        .authorize(
            harness
                .client
                .post(harness.url(EVAL_LAUNCH_BATCH_PATH))
                .json(&EvalBatchLaunchRequest {
                    batch_id: "mixed-scope-batch".into(),
                    runs: vec![
                        EvalLaunchRequest {
                            node_did: harness.node_did.clone(),
                            run_id: Some("mixed-1".into()),
                            definition_id: "suite-alpha".into(),
                            split: EvalSplitParam::Validation,
                            case_ids: None,
                            cells: vec![EvalLaunchCellRequest {
                                cell_id: "c1".into(),
                                label: None,
                                inference_profile_id: "scripted-profile".into(),
                                agent_slot: None,
                            }],
                            scope: EvalLaunchScope::Isolated,
                            trials_per_case: 1,
                            concurrency: 1,
                            seed_base: 0,
                            allow_node_oauth: false,
                            allow_host_bash: false,
                        },
                        EvalLaunchRequest {
                            node_did: harness.node_did.clone(),
                            run_id: Some("mixed-2".into()),
                            definition_id: "suite-beta".into(),
                            split: EvalSplitParam::Validation,
                            case_ids: None,
                            cells: vec![EvalLaunchCellRequest {
                                cell_id: "c1".into(),
                                label: None,
                                inference_profile_id: "scripted-profile".into(),
                                agent_slot: None,
                            }],
                            scope: EvalLaunchScope::Pooled,
                            trials_per_case: 1,
                            concurrency: 1,
                            seed_base: 0,
                            allow_node_oauth: false,
                            allow_host_bash: false,
                        },
                    ],
                }),
        )
        .unwrap()
        .send()
        .await
        .unwrap();
    assert_eq!(mixed_batch.status(), axum::http::StatusCode::BAD_REQUEST);
    let mixed_err: EvalErrorBody = mixed_batch.json().await.unwrap();
    assert_eq!(mixed_err.code, "invalid_request");

    // 11. POST /eval/cancel on unknown run returns 404.
    let missing_cancel =
        harness
            .user_endpoint
            .authorize(harness.client.post(harness.url(EVAL_CANCEL_PATH)).json(
                &EvalCancelRequest {
                    node_did: harness.node_did.clone(),
                    run_id: "does-not-exist".into(),
                },
            ))
            .unwrap()
            .send()
            .await
            .unwrap();
    assert_eq!(missing_cancel.status(), axum::http::StatusCode::NOT_FOUND);
    let missing_err: EvalErrorBody = missing_cancel.json().await.unwrap();
    assert_eq!(missing_err.code, "not_found");
}

#[nuclei::test]
async fn eval_http_launch_stream_trial_detail_and_batch() {
    let backend = ScriptedBackend::start_with_plans(
        "scripted-model",
        vec![
            StreamPlan::current_authored_user(
                "Reply with ALPHA_OK",
                vec![
                    StreamResponse::completes("Reply with ALPHA_OK", ["ALPHA_OK"]),
                    StreamResponse::completes("Reply with ALPHA_OK", ["ALPHA_OK"]),
                ],
            ),
            StreamPlan::current_authored_user(
                "Reply with BETA_OK",
                vec![StreamResponse::completes("Reply with BETA_OK", ["BETA_OK"])],
            ),
        ],
    )
    .unwrap();
    let harness = EvalSeamHarness::start(backend.endpoint()).await;

    // 1. Launch single run via POST /eval/launch.
    let launch_resp =
        harness
            .user_endpoint
            .authorize(harness.client.post(harness.url(EVAL_LAUNCH_PATH)).json(
                &EvalLaunchRequest {
                    node_did: harness.node_did.clone(),
                    run_id: Some("run-alpha-1".into()),
                    definition_id: "suite-alpha".into(),
                    split: EvalSplitParam::Validation,
                    case_ids: None,
                    cells: vec![EvalLaunchCellRequest {
                        cell_id: "primary".into(),
                        label: Some("Scripted".into()),
                        inference_profile_id: "scripted-profile".into(),
                        agent_slot: None,
                    }],
                    scope: EvalLaunchScope::Isolated,
                    trials_per_case: 1,
                    concurrency: 1,
                    seed_base: 0,
                    allow_node_oauth: false,
                    allow_host_bash: false,
                },
            ))
            .unwrap()
            .send()
            .await
            .unwrap();
    assert_eq!(launch_resp.status(), axum::http::StatusCode::OK);
    let receipt: EvalLaunchReceipt = launch_resp.json().await.unwrap();
    assert_eq!(receipt.run_id, "run-alpha-1");
    assert_eq!(receipt.planned_slots, 1);

    // 2. Follow SSE stream until completion.
    let events = harness.read_sse_until_complete("run-alpha-1").await;
    assert!(
        events.iter().any(|(name, _)| name == "snapshot"),
        "expected snapshot event in {events:?}"
    );
    assert_eq!(
        events.last().map(|(name, _)| name.as_str()),
        Some("complete"),
        "expected clean SSE complete event: {events:?}"
    );

    // 3. GET /eval/runs lists the completed run.
    let runs_resp = harness
        .user_endpoint
        .authorize(harness.client.get(harness.url(EVAL_RUNS_PATH)))
        .unwrap()
        .send()
        .await
        .unwrap();
    assert_eq!(runs_resp.status(), axum::http::StatusCode::OK);
    let runs: EvalRunsListResponse = runs_resp.json().await.unwrap();
    let run_item = runs
        .runs
        .iter()
        .find(|item| item.run_id == "run-alpha-1")
        .expect("run-alpha-1 in /eval/runs");
    assert_eq!(run_item.status, EvalRunStatus::Completed);
    assert_eq!(run_item.slots.passed, 1);
    assert_eq!(run_item.headline_bp, Some(10_000));

    // 4. GET /eval/runs/run-alpha-1 returns RunView.
    let detail_resp = harness
        .user_endpoint
        .authorize(harness.client.get(harness.url("/eval/runs/run-alpha-1")))
        .unwrap()
        .send()
        .await
        .unwrap();
    assert_eq!(detail_resp.status(), axum::http::StatusCode::OK);
    let detail: EvalRunDetailResponse = detail_resp.json().await.unwrap();
    assert_eq!(detail.status, EvalRunStatus::Completed);
    let view = detail.view.expect("RunView present");
    let trial_id = view["report"]["cells"][0]["slots"][0]["latest"]["trial_id"]
        .as_str()
        .expect("trial_id in RunView")
        .to_owned();

    // 5. GET /eval/runs/run-alpha-1/trials/{trial_id} returns verdicts + retained transcript.
    let trial_resp = harness
        .user_endpoint
        .authorize(
            harness
                .client
                .get(harness.url(&format!("/eval/runs/run-alpha-1/trials/{trial_id}"))),
        )
        .unwrap()
        .send()
        .await
        .unwrap();
    assert_eq!(trial_resp.status(), axum::http::StatusCode::OK);
    let trial: EvalTrialDetailResponse = trial_resp.json().await.unwrap();
    assert_eq!(trial.trial_id, trial_id);
    assert_eq!(trial.score_bp, Some(10_000));
    assert_eq!(trial.verdicts.len(), 1);
    assert_eq!(trial.verdicts[0].check, "final_message_matches");
    assert_eq!(trial.verdicts[0].kind, "passed");
    assert!(
        !trial.transcript.is_empty(),
        "expected retained request transcript"
    );
    let serialized = serde_json::to_string(&trial).unwrap();
    assert!(!serialized.contains("access_token"));
    assert!(!serialized.contains("refresh_token"));

    // 6. POST /eval/launch-batch launches 2 suites sharing the host's TrialBudget.
    let batch_resp = harness
        .user_endpoint
        .authorize(
            harness
                .client
                .post(harness.url(EVAL_LAUNCH_BATCH_PATH))
                .json(&EvalBatchLaunchRequest {
                    batch_id: "batch-1".into(),
                    runs: vec![
                        EvalLaunchRequest {
                            node_did: harness.node_did.clone(),
                            run_id: Some("batch-alpha".into()),
                            definition_id: "suite-alpha".into(),
                            split: EvalSplitParam::Validation,
                            case_ids: None,
                            cells: vec![EvalLaunchCellRequest {
                                cell_id: "primary".into(),
                                label: None,
                                inference_profile_id: "scripted-profile".into(),
                                agent_slot: None,
                            }],
                            scope: EvalLaunchScope::Isolated,
                            trials_per_case: 1,
                            concurrency: 1,
                            seed_base: 0,
                            allow_node_oauth: false,
                            allow_host_bash: false,
                        },
                        EvalLaunchRequest {
                            node_did: harness.node_did.clone(),
                            run_id: Some("batch-beta".into()),
                            definition_id: "suite-beta".into(),
                            split: EvalSplitParam::Validation,
                            case_ids: None,
                            cells: vec![EvalLaunchCellRequest {
                                cell_id: "primary".into(),
                                label: None,
                                inference_profile_id: "scripted-profile".into(),
                                agent_slot: None,
                            }],
                            scope: EvalLaunchScope::Isolated,
                            trials_per_case: 1,
                            concurrency: 1,
                            seed_base: 0,
                            allow_node_oauth: false,
                            allow_host_bash: false,
                        },
                    ],
                }),
        )
        .unwrap()
        .send()
        .await
        .unwrap();
    assert_eq!(batch_resp.status(), axum::http::StatusCode::OK);
    let batch_receipt: EvalBatchLaunchReceipt = batch_resp.json().await.unwrap();
    assert_eq!(batch_receipt.batch_id, "batch-1");
    assert_eq!(batch_receipt.runs.len(), 2);

    for run_id in ["batch-alpha", "batch-beta"] {
        let events = harness.read_sse_until_complete(run_id).await;
        assert_eq!(events.last().map(|(n, _)| n.as_str()), Some("complete"));
        let detail_resp = harness
            .user_endpoint
            .authorize(
                harness
                    .client
                    .get(harness.url(&format!("/eval/runs/{run_id}"))),
            )
            .unwrap()
            .send()
            .await
            .unwrap();
        let detail: EvalRunDetailResponse = detail_resp.json().await.unwrap();
        assert_eq!(detail.status, EvalRunStatus::Completed);
    }
}

#[nuclei::test]
async fn eval_http_cancel_stops_active_run() {
    let backend = ScriptedBackend::start_with_plans(
        "scripted-model",
        vec![StreamPlan::current_authored_user(
            "CANCEL_ME",
            vec![StreamResponse::completes("CANCEL_ME", ["DONE"])],
        )],
    )
    .unwrap();
    let held = backend.hold("CANCEL_ME");
    let harness = EvalSeamHarness::start(backend.endpoint()).await;

    let launch_resp =
        harness
            .user_endpoint
            .authorize(harness.client.post(harness.url(EVAL_LAUNCH_PATH)).json(
                &EvalLaunchRequest {
                    node_did: harness.node_did.clone(),
                    run_id: Some("run-cancel-1".into()),
                    definition_id: "suite-cancel".into(),
                    split: EvalSplitParam::Validation,
                    case_ids: None,
                    cells: vec![EvalLaunchCellRequest {
                        cell_id: "primary".into(),
                        label: None,
                        inference_profile_id: "scripted-profile".into(),
                        agent_slot: None,
                    }],
                    scope: EvalLaunchScope::Isolated,
                    trials_per_case: 1,
                    concurrency: 1,
                    seed_base: 0,
                    allow_node_oauth: false,
                    allow_host_bash: false,
                },
            ))
            .unwrap()
            .send()
            .await
            .unwrap();
    assert_eq!(launch_resp.status(), axum::http::StatusCode::OK);

    // Wait deterministically for the trial's inference request to hit the backend.
    held.entered().await;

    // Duplicate run_id while active returns 409 Conflict.
    let dup_resp =
        harness
            .user_endpoint
            .authorize(harness.client.post(harness.url(EVAL_LAUNCH_PATH)).json(
                &EvalLaunchRequest {
                    node_did: harness.node_did.clone(),
                    run_id: Some("run-cancel-1".into()),
                    definition_id: "suite-cancel".into(),
                    split: EvalSplitParam::Validation,
                    case_ids: None,
                    cells: vec![EvalLaunchCellRequest {
                        cell_id: "primary".into(),
                        label: None,
                        inference_profile_id: "scripted-profile".into(),
                        agent_slot: None,
                    }],
                    scope: EvalLaunchScope::Isolated,
                    trials_per_case: 1,
                    concurrency: 1,
                    seed_base: 0,
                    allow_node_oauth: false,
                    allow_host_bash: false,
                },
            ))
            .unwrap()
            .send()
            .await
            .unwrap();
    assert_eq!(dup_resp.status(), axum::http::StatusCode::CONFLICT);
    let dup_err: EvalErrorBody = dup_resp.json().await.unwrap();
    assert_eq!(dup_err.code, "duplicate_run_id");

    // Cancel the active run.
    let cancel_resp =
        harness
            .user_endpoint
            .authorize(harness.client.post(harness.url(EVAL_CANCEL_PATH)).json(
                &EvalCancelRequest {
                    node_did: harness.node_did.clone(),
                    run_id: "run-cancel-1".into(),
                },
            ))
            .unwrap()
            .send()
            .await
            .unwrap();
    assert_eq!(cancel_resp.status(), axum::http::StatusCode::OK);
    let cancel_receipt: EvalCancelReceipt = cancel_resp.json().await.unwrap();
    assert!(cancel_receipt.cancelled);
    assert!(cancel_receipt.was_active);

    held.release();

    let events = harness.read_sse_until_complete("run-cancel-1").await;
    assert_eq!(events.last().map(|(n, _)| n.as_str()), Some("complete"));
    let detail_resp = harness
        .user_endpoint
        .authorize(harness.client.get(harness.url("/eval/runs/run-cancel-1")))
        .unwrap()
        .send()
        .await
        .unwrap();
    assert_eq!(detail_resp.status(), axum::http::StatusCode::OK);
    let detail: EvalRunDetailResponse = detail_resp.json().await.unwrap();
    assert_eq!(detail.status, EvalRunStatus::Cancelled);
}
