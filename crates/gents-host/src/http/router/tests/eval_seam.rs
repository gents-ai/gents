use std::path::PathBuf;

use axum::http::StatusCode;
use axum::routing::{get, post};
use futures_util::StreamExt;
use gents::eval::{
    create_run, CellSpec, DefinitionRef, RunOrigin, SubjectRef, DENOMINATOR_POLICY_V1,
    TAXONOMY_VERSION,
};
use gents_documents::{
    apply_desired_state_plan, DesiredStateApplyDocument, DesiredStateApplyPlan, EvalSplit,
};
use gents_eval::checks::CHECK_REGISTRY_VERSION;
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
use crate::eval_supervisor::DEFAULT_MAX_EVAL_STREAMS;

struct EvalSeamHarness {
    home: crate::test_support::ClientHome,
    eval_home: tempfile::TempDir,
    state: super::RuntimeHttpState,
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
                advertised_graphql: None,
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
            home,
            eval_home,
            state: routers.scrape_state,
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

    fn runs_dir(&self) -> PathBuf {
        self.eval_home
            .path()
            .join(gents_store::local::home::EVAL_DIR_NAME)
            .join("runs")
    }

    fn launch_req(
        &self,
        run_id: &str,
        definition_id: &str,
        scope: EvalLaunchScope,
    ) -> EvalLaunchRequest {
        EvalLaunchRequest {
            node_did: self.node_did.clone(),
            run_id: Some(run_id.to_owned()),
            definition_id: definition_id.to_owned(),
            split: EvalSplitParam::Validation,
            case_ids: None,
            cells: vec![EvalLaunchCellRequest {
                cell_id: "primary".into(),
                label: Some("Scripted".into()),
                inference_profile_id: "scripted-profile".into(),
                agent_slot: None,
            }],
            scope,
            trials_per_case: 1,
            concurrency: 1,
            seed_base: 0,
            allow_node_oauth: false,
            allow_host_bash: false,
        }
    }

    async fn get_as(&self, endpoint: &GraphqlEndpoint, path: &str) -> net::http::Response {
        endpoint
            .authorize(self.client.get(self.url(path)))
            .unwrap()
            .send()
            .await
            .unwrap()
    }

    async fn post_as<T>(
        &self,
        endpoint: &GraphqlEndpoint,
        path: &str,
        body: &T,
    ) -> net::http::Response
    where
        T: serde::Serialize,
    {
        endpoint
            .authorize(self.client.post(self.url(path)).json(body))
            .unwrap()
            .send()
            .await
            .unwrap()
    }

    async fn read_sse_until_complete(&self, run_id: &str) -> Vec<(String, String)> {
        let response = self
            .get_as(&self.user_endpoint, &format!("/eval/runs/{run_id}/stream"))
            .await;
        assert_eq!(response.status(), StatusCode::OK);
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
                    let is_terminal = matches!(
                        event_name.as_str(),
                        "complete" | "error" | "revoked" | "expired"
                    );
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
    let suite_cluster_2 = json!({
        "definition_id": "suite-cluster-2",
        "node_did": node_did,
        "comparability_version": 1,
        "title": "Two-Node Cluster Suite",
        "subject": {
            "kind": "agent",
            "inference_slots": ["engineer"],
        },
        "tags": ["cluster_nodes:2"],
        "cases": [{
            "case_id": "case-cluster-2",
            "split": "validation",
            "stages": [{
                "stage_id": "sync",
                "prompt": "Reply OK",
                "checks": [{
                    "check": "final_message_matches",
                    "params": { "all": ["OK"] },
                    "tier": "acceptance",
                    "weight": 1,
                }],
            }],
        }],
    });
    let suite_cluster_5 = json!({
        "definition_id": "suite-cluster-5",
        "node_did": node_did,
        "comparability_version": 1,
        "title": "Oversized Cluster Suite",
        "subject": {
            "kind": "agent",
            "inference_slots": ["engineer"],
        },
        "tags": ["cluster_nodes:5"],
        "cases": [{
            "case_id": "case-cluster-5",
            "split": "validation",
            "stages": [{
                "stage_id": "sync",
                "prompt": "Reply OK",
                "checks": [{
                    "check": "final_message_matches",
                    "params": { "all": ["OK"] },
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
        (Collection::EvalDefinition, suite_cluster_2),
        (Collection::EvalDefinition, suite_cluster_5),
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

async fn assert_error_code(response: net::http::Response, status: StatusCode, expected_code: &str) {
    assert_eq!(response.status(), status);
    let body: EvalErrorBody = response.json().await.unwrap();
    assert_eq!(body.code, expected_code);
}

#[nuclei::test]
async fn eval_http_catalog_case_detail_and_guards() {
    let backend = ScriptedBackend::start_with_plans("scripted-model", vec![]).unwrap();
    let harness = EvalSeamHarness::start(backend.endpoint()).await;

    // 1. Unauthenticated (401) and foreign non-admin (403) both return structured EvalErrorBody.
    let unauth = harness
        .client
        .get(harness.url(EVAL_CATALOG_PATH))
        .send()
        .await
        .unwrap();
    assert_error_code(unauth, StatusCode::UNAUTHORIZED, "unauthorized").await;

    let foreign = harness
        .get_as(&harness.foreign_endpoint, EVAL_CATALOG_PATH)
        .await;
    assert_error_code(foreign, StatusCode::FORBIDDEN, "unauthorized").await;

    let foreign_launch = harness
        .post_as(
            &harness.foreign_endpoint,
            EVAL_LAUNCH_PATH,
            &harness.launch_req("run-unauth", "suite-alpha", EvalLaunchScope::Isolated),
        )
        .await;
    assert_error_code(foreign_launch, StatusCode::FORBIDDEN, "unauthorized").await;

    // 2. Admin GET /eval/catalog returns definitions (held_out omitted) + profiles (no secrets).
    let catalog_resp = harness
        .get_as(&harness.user_endpoint, EVAL_CATALOG_PATH)
        .await;
    assert_eq!(catalog_resp.status(), StatusCode::OK);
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
    assert_eq!(alpha.execution_class, EvalExecutionClass::Pooled);

    let bash_def = catalog
        .definitions
        .iter()
        .find(|def| def.definition_id == "suite-bash")
        .expect("suite-bash in catalog");
    assert!(bash_def.host_bash);
    assert_eq!(bash_def.execution_class, EvalExecutionClass::Isolated);

    let cluster2 = catalog
        .definitions
        .iter()
        .find(|def| def.definition_id == "suite-cluster-2")
        .expect("suite-cluster-2 in catalog");
    assert_eq!(
        cluster2.execution_class,
        EvalExecutionClass::MultiNode { nodes: 2 }
    );

    let oauth_profile = catalog
        .profiles
        .iter()
        .find(|p| p.profile_id == "oauth-profile")
        .expect("oauth-profile in catalog");
    assert!(oauth_profile.uses_node_oauth);
    assert_eq!(oauth_profile.oauth_accounts_ready, 0);

    // 3. GET /eval/definitions/suite-alpha/cases/case-pass returns readable criteria; held_out refused.
    let detail_resp = harness
        .get_as(
            &harness.user_endpoint,
            "/eval/definitions/suite-alpha/cases/case-pass",
        )
        .await;
    assert_eq!(detail_resp.status(), StatusCode::OK);
    let detail: EvalCaseDetailResponse = detail_resp.json().await.unwrap();
    assert_eq!(detail.case_id, "case-pass");
    assert_eq!(
        detail.stages[0].prompt.as_deref(),
        Some("Reply with ALPHA_OK")
    );
    assert_eq!(detail.stages[0].checks[0].check, "final_message_matches");

    assert_error_code(
        harness
            .get_as(
                &harness.user_endpoint,
                "/eval/definitions/suite-alpha/cases/case-secret",
            )
            .await,
        StatusCode::FORBIDDEN,
        "held_out_refused",
    )
    .await;

    // 4. Launch guards: allow_host_bash, definition.host_bash, node_oauth, held_out split & case_ids.
    let mut bash_flag =
        harness.launch_req("run-bash-flag", "suite-alpha", EvalLaunchScope::Isolated);
    bash_flag.allow_host_bash = true;
    assert_error_code(
        harness
            .post_as(&harness.user_endpoint, EVAL_LAUNCH_PATH, &bash_flag)
            .await,
        StatusCode::FORBIDDEN,
        "host_bash_refused",
    )
    .await;

    assert_error_code(
        harness
            .post_as(
                &harness.user_endpoint,
                EVAL_LAUNCH_PATH,
                &harness.launch_req("run-bash-def", "suite-bash", EvalLaunchScope::Isolated),
            )
            .await,
        StatusCode::FORBIDDEN,
        "host_bash_refused",
    )
    .await;

    for allow_node_oauth in [false, true] {
        let mut oauth_req = harness.launch_req(
            &format!("run-oauth-{allow_node_oauth}"),
            "suite-alpha",
            EvalLaunchScope::Isolated,
        );
        oauth_req.cells[0].inference_profile_id = "oauth-profile".into();
        oauth_req.allow_node_oauth = allow_node_oauth;
        assert_error_code(
            harness
                .post_as(&harness.user_endpoint, EVAL_LAUNCH_PATH, &oauth_req)
                .await,
            StatusCode::FORBIDDEN,
            "node_oauth_refused",
        )
        .await;
    }

    let mut held_split =
        harness.launch_req("run-held-split", "suite-alpha", EvalLaunchScope::Isolated);
    held_split.split = EvalSplitParam::HeldOut;
    assert_error_code(
        harness
            .post_as(&harness.user_endpoint, EVAL_LAUNCH_PATH, &held_split)
            .await,
        StatusCode::FORBIDDEN,
        "held_out_refused",
    )
    .await;

    // Naming a held_out case inside validation split must refuse with 403 held_out_refused.
    let mut held_case_req =
        harness.launch_req("run-held-case", "suite-alpha", EvalLaunchScope::Isolated);
    held_case_req.case_ids = Some(vec!["case-secret".into()]);
    assert_error_code(
        harness
            .post_as(&harness.user_endpoint, EVAL_LAUNCH_PATH, &held_case_req)
            .await,
        StatusCode::FORBIDDEN,
        "held_out_refused",
    )
    .await;

    // 5. Multi-node guardrails: > EMBEDDED_TRIAL_CEILING and MultiNode + Pooled refused.
    assert_error_code(
        harness
            .post_as(
                &harness.user_endpoint,
                EVAL_LAUNCH_PATH,
                &harness.launch_req(
                    "run-cluster-5",
                    "suite-cluster-5",
                    EvalLaunchScope::Isolated,
                ),
            )
            .await,
        StatusCode::BAD_REQUEST,
        "invalid_request",
    )
    .await;

    assert_error_code(
        harness
            .post_as(
                &harness.user_endpoint,
                EVAL_LAUNCH_PATH,
                &harness.launch_req(
                    "run-cluster-pool",
                    "suite-cluster-2",
                    EvalLaunchScope::Pooled,
                ),
            )
            .await,
        StatusCode::BAD_REQUEST,
        "invalid_request",
    )
    .await;

    // 6. Mixed-scope batch refused.
    assert_error_code(
        harness
            .post_as(
                &harness.user_endpoint,
                EVAL_LAUNCH_BATCH_PATH,
                &EvalBatchLaunchRequest {
                    batch_id: "mixed-scope-batch".into(),
                    runs: vec![
                        harness.launch_req("mixed-1", "suite-alpha", EvalLaunchScope::Isolated),
                        harness.launch_req("mixed-2", "suite-beta", EvalLaunchScope::Pooled),
                    ],
                },
            )
            .await,
        StatusCode::BAD_REQUEST,
        "invalid_request",
    )
    .await;

    // 7. Path traversal & reserved run_id / trial_id rejected with 400.
    assert_error_code(
        harness
            .get_as(&harness.user_endpoint, "/eval/runs/_pooled_waves")
            .await,
        StatusCode::BAD_REQUEST,
        "invalid_request",
    )
    .await;
    assert_error_code(
        harness
            .get_as(
                &harness.user_endpoint,
                "/eval/runs/some-run/trials/bad%5ctrial",
            )
            .await,
        StatusCode::BAD_REQUEST,
        "invalid_request",
    )
    .await;

    // 8. Persisted held_out run is hidden from /eval/runs and refused on detail/stream/trial/cancel,
    // and orphan disk directories never bypass DefraDB authorization.
    let held_out_origin = RunOrigin {
        definition: DefinitionRef {
            definition_id: "suite-alpha".into(),
            comparability_version: 1,
            digest: "sha256:heldout".into(),
        },
        split: EvalSplit::HeldOut,
        case_ids: vec!["case-secret".into()],
        cells: vec![CellSpec {
            cell_id: "primary".into(),
            label: "Primary".into(),
            subject: SubjectRef {
                pack_digest: "sha256:pack".into(),
                agent_slot: "engineer".into(),
            },
            inference_profile_id: "scripted-profile".into(),
        }],
        trials_per_case: 1,
        seed_base: 0,
        deadline_secs: None,
        concurrency: 1,
        denominator_policy: DENOMINATOR_POLICY_V1.to_owned(),
        taxonomy_version: TAXONOMY_VERSION.to_owned(),
        max_infra_retries: 0,
        check_registry_version: CHECK_REGISTRY_VERSION.to_owned(),
        source_commit: "test".into(),
        source_dirty: false,
        purpose: "eval".into(),
        breaker_threshold: 5,
    };
    create_run(
        &harness.home.access,
        "run-persisted-held-out",
        &harness.node_did,
        &harness.node_did,
        &held_out_origin,
    )
    .await
    .unwrap();
    let held_dir = harness.runs_dir().join("run-persisted-held-out");
    std::fs::create_dir_all(&held_dir).unwrap();
    std::fs::write(held_dir.join("report.json"), b"{}").unwrap();
    let orphan_dir = harness.runs_dir().join("orphan-disk-only");
    std::fs::create_dir_all(&orphan_dir).unwrap();
    std::fs::write(orphan_dir.join("report.json"), b"{}").unwrap();

    let runs_resp = harness.get_as(&harness.user_endpoint, EVAL_RUNS_PATH).await;
    assert_eq!(runs_resp.status(), StatusCode::OK);
    let runs: EvalRunsListResponse = runs_resp.json().await.unwrap();
    assert!(
        !runs
            .runs
            .iter()
            .any(|r| r.run_id == "run-persisted-held-out"),
        "held_out run must never appear in /eval/runs"
    );

    assert_error_code(
        harness
            .get_as(&harness.user_endpoint, "/eval/runs/run-persisted-held-out")
            .await,
        StatusCode::FORBIDDEN,
        "held_out_refused",
    )
    .await;
    assert_error_code(
        harness
            .get_as(
                &harness.user_endpoint,
                "/eval/runs/run-persisted-held-out/stream",
            )
            .await,
        StatusCode::FORBIDDEN,
        "held_out_refused",
    )
    .await;
    assert_error_code(
        harness
            .get_as(
                &harness.user_endpoint,
                "/eval/runs/run-persisted-held-out/trials/t1",
            )
            .await,
        StatusCode::FORBIDDEN,
        "held_out_refused",
    )
    .await;
    assert_error_code(
        harness
            .post_as(
                &harness.user_endpoint,
                EVAL_CANCEL_PATH,
                &EvalCancelRequest {
                    node_did: harness.node_did.clone(),
                    run_id: "run-persisted-held-out".into(),
                },
            )
            .await,
        StatusCode::FORBIDDEN,
        "held_out_refused",
    )
    .await;

    // Orphan disk directory without an authorized DefraDB EvalRun returns 404.
    assert_error_code(
        harness
            .get_as(&harness.user_endpoint, "/eval/runs/orphan-disk-only")
            .await,
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await;
    assert_error_code(
        harness
            .post_as(
                &harness.user_endpoint,
                EVAL_CANCEL_PATH,
                &EvalCancelRequest {
                    node_did: harness.node_did.clone(),
                    run_id: "orphan-disk-only".into(),
                },
            )
            .await,
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await;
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
                vec![
                    StreamResponse::completes("Reply with BETA_OK", ["BETA_OK"]),
                    StreamResponse::completes("Reply with BETA_OK", ["BETA_OK"]),
                ],
            ),
        ],
    )
    .unwrap();
    let harness = EvalSeamHarness::start(backend.endpoint()).await;

    // 1. Launch single-case run via POST /eval/launch with explicit case_ids and scope: Auto.
    let mut single_req = harness.launch_req("run-alpha-1", "suite-alpha", EvalLaunchScope::Auto);
    single_req.case_ids = Some(vec!["case-pass".into()]);
    let launch_resp = harness
        .post_as(&harness.user_endpoint, EVAL_LAUNCH_PATH, &single_req)
        .await;
    assert_eq!(launch_resp.status(), StatusCode::OK);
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
    let runs_resp = harness.get_as(&harness.user_endpoint, EVAL_RUNS_PATH).await;
    assert_eq!(runs_resp.status(), StatusCode::OK);
    let runs: EvalRunsListResponse = runs_resp.json().await.unwrap();
    let run_item = runs
        .runs
        .iter()
        .find(|item| item.run_id == "run-alpha-1")
        .expect("run-alpha-1 in /eval/runs");
    assert_eq!(run_item.status, EvalRunStatus::Completed);
    assert_eq!(run_item.slots.passed, 1);
    assert_eq!(run_item.headline_bp, Some(10_000));

    // Cancelling an already-completed run is a no-op and writes no cancel marker.
    let done_cancel = harness
        .post_as(
            &harness.user_endpoint,
            EVAL_CANCEL_PATH,
            &EvalCancelRequest {
                node_did: harness.node_did.clone(),
                run_id: "run-alpha-1".into(),
            },
        )
        .await;
    assert_eq!(done_cancel.status(), StatusCode::OK);
    let done_receipt: EvalCancelReceipt = done_cancel.json().await.unwrap();
    assert!(!done_receipt.cancelled);
    assert!(!done_receipt.was_active);
    assert!(
        !harness
            .runs_dir()
            .join("run-alpha-1")
            .join(gents_eval::runner::CANCEL_MARKER)
            .exists(),
        "cancelling a finished run must not write a cancel marker"
    );

    // 4. GET /eval/runs/run-alpha-1 returns RunView.
    let detail_resp = harness
        .get_as(&harness.user_endpoint, "/eval/runs/run-alpha-1")
        .await;
    assert_eq!(detail_resp.status(), StatusCode::OK);
    let detail: EvalRunDetailResponse = detail_resp.json().await.unwrap();
    assert_eq!(detail.status, EvalRunStatus::Completed);
    let view = detail.view.expect("RunView present");
    let trial_id = view["report"]["cells"][0]["slots"][0]["latest"]["trial_id"]
        .as_str()
        .expect("trial_id in RunView")
        .to_owned();

    // 5. GET /eval/runs/run-alpha-1/trials/{trial_id} returns canonical score + real TrialTranscript.
    let trial_resp = harness
        .get_as(
            &harness.user_endpoint,
            &format!("/eval/runs/run-alpha-1/trials/{trial_id}"),
        )
        .await;
    assert_eq!(trial_resp.status(), StatusCode::OK);
    let trial: EvalTrialDetailResponse = trial_resp.json().await.unwrap();
    assert_eq!(trial.trial_id, trial_id);
    assert_eq!(trial.outcome_kind.as_deref(), Some("pass"));
    assert_eq!(trial.score_bp, Some(10_000));
    assert_eq!(trial.verdicts.len(), 1);
    assert_eq!(trial.verdicts[0].check, "final_message_matches");
    assert_eq!(trial.verdicts[0].kind, "passed");
    let transcript = trial
        .transcript
        .as_ref()
        .expect("expected real TrialTranscript from export_retained_transcript");
    let serialized = serde_json::to_string(transcript).unwrap();
    assert!(
        serialized.contains("ALPHA_OK"),
        "expected assistant output ALPHA_OK in exported transcript: {serialized}"
    );
    assert!(!serialized.contains("access_token"));
    assert!(!serialized.contains("refresh_token"));

    // 6. Launch with explicit scope: Pooled on suite-beta.
    let pooled_resp = harness
        .post_as(
            &harness.user_endpoint,
            EVAL_LAUNCH_PATH,
            &harness.launch_req("run-beta-pooled", "suite-beta", EvalLaunchScope::Pooled),
        )
        .await;
    assert_eq!(pooled_resp.status(), StatusCode::OK);
    let pooled_events = harness.read_sse_until_complete("run-beta-pooled").await;
    assert_eq!(
        pooled_events.last().map(|(n, _)| n.as_str()),
        Some("complete")
    );
    let pooled_detail: EvalRunDetailResponse = harness
        .get_as(&harness.user_endpoint, "/eval/runs/run-beta-pooled")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(pooled_detail.status, EvalRunStatus::Completed);

    // 7. POST /eval/launch-batch launches 2 suites sharing the host's TrialBudget.
    let batch_resp = harness
        .post_as(
            &harness.user_endpoint,
            EVAL_LAUNCH_BATCH_PATH,
            &EvalBatchLaunchRequest {
                batch_id: "batch-1".into(),
                runs: vec![
                    harness.launch_req("batch-alpha", "suite-alpha", EvalLaunchScope::Isolated),
                    harness.launch_req("batch-beta", "suite-beta", EvalLaunchScope::Isolated),
                ],
            },
        )
        .await;
    assert_eq!(batch_resp.status(), StatusCode::OK);
    let batch_receipt: EvalBatchLaunchReceipt = batch_resp.json().await.unwrap();
    assert_eq!(batch_receipt.batch_id, "batch-1");
    assert_eq!(batch_receipt.runs.len(), 2);

    for run_id in ["batch-alpha", "batch-beta"] {
        let events = harness.read_sse_until_complete(run_id).await;
        assert_eq!(events.last().map(|(n, _)| n.as_str()), Some("complete"));
        let detail: EvalRunDetailResponse = harness
            .get_as(&harness.user_endpoint, &format!("/eval/runs/{run_id}"))
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(detail.status, EvalRunStatus::Completed);
    }
}

#[nuclei::test]
async fn eval_http_cancel_batch_partial_cancel_and_stream_cap() {
    let backend = ScriptedBackend::start_with_plans(
        "scripted-model",
        vec![
            StreamPlan::current_authored_user(
                "CANCEL_ME",
                vec![
                    StreamResponse::completes("CANCEL_ME", ["DONE"]),
                    StreamResponse::completes("CANCEL_ME", ["DONE"]),
                ],
            ),
            StreamPlan::current_authored_user(
                "Reply with BETA_OK",
                vec![StreamResponse::completes("Reply with BETA_OK", ["BETA_OK"])],
            ),
        ],
    )
    .unwrap();
    let held = backend.hold("CANCEL_ME");
    let harness = EvalSeamHarness::start(backend.endpoint()).await;

    // 1. Launch an active run and hold it at inference.
    let launch_resp = harness
        .post_as(
            &harness.user_endpoint,
            EVAL_LAUNCH_PATH,
            &harness.launch_req("run-cancel-1", "suite-cancel", EvalLaunchScope::Isolated),
        )
        .await;
    assert_eq!(launch_resp.status(), StatusCode::OK);
    held.entered().await;

    // Duplicate run_id while active returns 409 Conflict.
    assert_error_code(
        harness
            .post_as(
                &harness.user_endpoint,
                EVAL_LAUNCH_PATH,
                &harness.launch_req("run-cancel-1", "suite-cancel", EvalLaunchScope::Isolated),
            )
            .await,
        StatusCode::CONFLICT,
        "duplicate_run_id",
    )
    .await;

    // 2. Open DEFAULT_MAX_EVAL_STREAMS concurrent SSE streams; the next one must get 429.
    let mut open_streams = Vec::with_capacity(DEFAULT_MAX_EVAL_STREAMS);
    for _ in 0..DEFAULT_MAX_EVAL_STREAMS {
        let resp = harness
            .get_as(&harness.user_endpoint, "/eval/runs/run-cancel-1/stream")
            .await;
        assert_eq!(resp.status(), StatusCode::OK);
        open_streams.push(resp);
    }
    let overflow_stream = harness
        .get_as(&harness.user_endpoint, "/eval/runs/run-cancel-1/stream")
        .await;
    assert_error_code(
        overflow_stream,
        StatusCode::TOO_MANY_REQUESTS,
        "capacity_exceeded",
    )
    .await;
    drop(open_streams);

    // 3. Cancel the active run and release backend.
    let cancel_resp = harness
        .post_as(
            &harness.user_endpoint,
            EVAL_CANCEL_PATH,
            &EvalCancelRequest {
                node_did: harness.node_did.clone(),
                run_id: "run-cancel-1".into(),
            },
        )
        .await;
    assert_eq!(cancel_resp.status(), StatusCode::OK);
    let cancel_receipt: EvalCancelReceipt = cancel_resp.json().await.unwrap();
    assert!(cancel_receipt.cancelled);
    assert!(cancel_receipt.was_active);

    held.release();

    let events = harness.read_sse_until_complete("run-cancel-1").await;
    assert_eq!(events.last().map(|(n, _)| n.as_str()), Some("complete"));
    let detail: EvalRunDetailResponse = harness
        .get_as(&harness.user_endpoint, "/eval/runs/run-cancel-1")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(detail.status, EvalRunStatus::Cancelled);

    // 4. Batch partial cancel: cancel only one run in a 2-run batch; sibling still completes.
    let held_batch = backend.hold("CANCEL_ME");
    let batch_resp = harness
        .post_as(
            &harness.user_endpoint,
            EVAL_LAUNCH_BATCH_PATH,
            &EvalBatchLaunchRequest {
                batch_id: "batch-partial-cancel".into(),
                runs: vec![
                    harness.launch_req("batch-cancel-a", "suite-cancel", EvalLaunchScope::Isolated),
                    harness.launch_req("batch-keep-b", "suite-beta", EvalLaunchScope::Isolated),
                ],
            },
        )
        .await;
    assert_eq!(batch_resp.status(), StatusCode::OK);
    held_batch.entered().await;

    let cancel_a = harness
        .post_as(
            &harness.user_endpoint,
            EVAL_CANCEL_PATH,
            &EvalCancelRequest {
                node_did: harness.node_did.clone(),
                run_id: "batch-cancel-a".into(),
            },
        )
        .await;
    assert_eq!(cancel_a.status(), StatusCode::OK);
    let cancel_a_receipt: EvalCancelReceipt = cancel_a.json().await.unwrap();
    assert!(cancel_a_receipt.cancelled);
    assert!(cancel_a_receipt.was_active);

    held_batch.release();

    let events_a = harness.read_sse_until_complete("batch-cancel-a").await;
    assert_eq!(events_a.last().map(|(n, _)| n.as_str()), Some("complete"));
    let events_b = harness.read_sse_until_complete("batch-keep-b").await;
    assert_eq!(events_b.last().map(|(n, _)| n.as_str()), Some("complete"));

    let detail_a: EvalRunDetailResponse = harness
        .get_as(&harness.user_endpoint, "/eval/runs/batch-cancel-a")
        .await
        .json()
        .await
        .unwrap();
    let detail_b: EvalRunDetailResponse = harness
        .get_as(&harness.user_endpoint, "/eval/runs/batch-keep-b")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(detail_a.status, EvalRunStatus::Cancelled);
    assert_eq!(detail_b.status, EvalRunStatus::Completed);
}

#[nuclei::test]
async fn eval_launch_and_batch_are_refused_in_fenced_recovery_mode() {
    use gents_service::boot_sentinel::{BootPosture, RecoveryCause};

    let backend = ScriptedBackend::start_with_plans("scripted-model", vec![]).unwrap();
    let harness = EvalSeamHarness::start(backend.endpoint()).await;
    assert!(!harness.state.is_in_recovery_mode());

    harness
        .state
        .set_recovery_status(super::RecoveryRuntimeStatus {
            posture: BootPosture::Recovery {
                cause: RecoveryCause::Manual,
            },
            in_recovery_mode: true,
            fenced_subsystems: vec!["request_claiming".to_owned()],
            allow_p2p_in_recovery: false,
            unclean_streak: 2,
            latest_bundle: None,
        });
    assert!(harness.state.is_in_recovery_mode());

    let launch_req = harness.launch_req(
        "recovery-blocked-single",
        "suite-alpha",
        EvalLaunchScope::Isolated,
    );
    let single_resp = harness
        .post_as(&harness.user_endpoint, EVAL_LAUNCH_PATH, &launch_req)
        .await;
    assert_eq!(single_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let single_err: EvalErrorBody = single_resp.json().await.unwrap();
    assert!(
        single_err.error.contains("fenced Recovery Mode"),
        "unexpected single-launch error: {}",
        single_err.error
    );

    let batch_req = EvalBatchLaunchRequest {
        batch_id: "recovery-blocked-batch".into(),
        runs: vec![launch_req],
    };
    let batch_resp = harness
        .post_as(&harness.user_endpoint, EVAL_LAUNCH_BATCH_PATH, &batch_req)
        .await;
    assert_eq!(batch_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let batch_err: EvalErrorBody = batch_resp.json().await.unwrap();
    assert!(
        batch_err.error.contains("fenced Recovery Mode"),
        "unexpected batch-launch error: {}",
        batch_err.error
    );
}
