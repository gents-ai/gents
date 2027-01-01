mod eval_seam;
#[cfg(unix)]
mod process_control_acceptance;

use std::time::Instant;

use axum::http::header;
use gents_protocol::row::{
    AgentReadinessEntry, AgentReadinessState, NodeReadinessProcessState, NodeReadinessRow,
    NodeReadinessSnapshot, NODE_READINESS_FORMAT_VERSION,
};

use serde_json::{json, Value};

use super::metrics::{
    load_p2p_metrics_for_scrape, p2p_metrics_from_status, P2P_METRICS_FETCH_BUDGET,
};
use super::status::{status_handler, STATUS_PROBE_BUDGET};
use super::*;
use crate::http::prometheus::store::MetricsRuntimeRow;

fn desktop_endpoint(
    url: impl Into<String>,
    identity: &gents_store::client_journal::principal_identity::PrincipalIdentity,
) -> GraphqlEndpoint {
    GraphqlEndpoint::as_principal(url, identity.did())
        .with_client_signing_capability(
            gents_store::config_client::ClientSigningCapability::from_ed25519_key(
                identity.private_key_bytes(),
            )
            .unwrap(),
        )
        .unwrap()
}

pub(crate) fn state() -> RuntimeHttpState {
    let (activation_runtime, activation_observation) = empty_activation_state();
    RuntimeHttpState::new(RuntimeHttpStateInner {
        advertised_graphql: None,
        graphql: gents_store::config_client::GraphqlEndpoint::anonymous(
            "http://127.0.0.1:9181/api/v0/graphql",
        ),
        p2p_graphql: gents_store::config_client::GraphqlEndpoint::anonymous(
            "http://127.0.0.1:9181/api/v0/graphql",
        ),
        node_name: "amy".to_string(),
        node_did: "did:key:zAgent".to_string(),
        tool_ceiling: "readwrite".to_string(),
        tool_root: Some("/Users/test".to_string()),
        tool_root_error: None,
        cli_tools: Vec::new(),
        home: None,
        started_at: "2026-06-04T00:00:00Z".to_string(),
        started_instant: Instant::now(),
        backend_health: None,
        p2p_admission: None,
        p2p_metrics_cache: std::sync::Arc::new(std::sync::Mutex::new(None)),
        store_size: crate::http::prometheus::StoreSizeCache::new(None),
        enrollment_offer_issuer: crate::http::enrollment::empty_issuer_handle(),
        enrollment_decisions: crate::http::enrollment::empty_decision_service_handle(),
        activation_runtime,
        observation_node: Default::default(),
        activation_observation,
        replicated_schema: Default::default(),
        serve_lifecycle: Default::default(),
        document_acp: Default::default(),
        node_identity: None,
        pack_watch_slots: std::sync::Arc::new(nuclei::sync::Semaphore::new(16)),
        session_removal: std::sync::Arc::default(),
        eval_supervisor: std::sync::Arc::new(crate::eval_supervisor::EvalRunSupervisor::new(None)),
        recovery_status: Default::default(),
    })
}

#[nuclei::test]
async fn inference_activity_and_backend_discovery_require_authenticated_identity() {
    let app = Router::new()
        .route(
            gents_inference::inference_observation::INFERENCE_ACTIVITY_PATH,
            post(crate::http::inference_activity::read),
        )
        .route(
            crate::http::inference_activity::BACKEND_DISCOVERY_PATH,
            post(crate::http::inference_activity::discover_backend),
        )
        .with_state(state());
    let (listener, address) = gents_store::http_server::bind_loopback().await.unwrap();
    let _server = nuclei::spawn(async move {
        gents_store::http_server::serve_router(listener, app)
            .await
            .unwrap();
    });
    let client = net::http::Client::new(gents_store::test_support::test_edge());
    for (path, payload) in [
        (
            gents_inference::inference_observation::INFERENCE_ACTIVITY_PATH,
            json!({"node":"node", "session":"session", "request":"request", "generation":"generation"}),
        ),
        (
            crate::http::inference_activity::BACKEND_DISCOVERY_PATH,
            json!({"node_did":"node", "backend_id":"backend"}),
        ),
    ] {
        let response = client
            .post(format!("http://{address}{path}"))
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store",
            "{path}"
        );
    }
}

#[nuclei::test]
async fn runtime_control_binds_signed_observation_and_retires_only_the_operator_observed_build() {
    use gents_protocol::serve_lifecycle::control::{
        RuntimeControlCommand, RuntimeControlDisposition, RuntimeControlReceipt, RuntimeOperation,
        RUNTIME_CONTROL_PATH, RUNTIME_CONTROL_VERSION,
    };
    use gents_store::client_journal::paths::DesktopPaths;
    use gents_store::client_journal::principal_identity::PrincipalIdentity;
    let temp = tempfile::tempdir().unwrap();
    // Runtime control admits only the Node's own signer; the enrolled User
    // configures the Agent the runtime starts over its fresh backend admission.
    let home = crate::test_support::ClientHome::new().await;
    let identity = home.home.node_identity.clone();
    let foreign_paths = DesktopPaths::from_root(temp.path().join("foreign"));
    foreign_paths.ensure_root_dirs().await.unwrap();
    let foreign = PrincipalIdentity::load_or_create(&foreign_paths)
        .await
        .unwrap();
    let owner = identity.did().to_owned();
    let node = home.node().clone();
    let binding = home.agent("fixture").await;
    home.mark_backend_healthy(&binding).await;
    let runtime = gents::Gents::builder()
        .node(node.clone())
        .backend_admission(home.home.backend_admission())
        .identity(identity.clone())
        .tool_ceiling(gents_tools::surface::ToolCeiling::meta_only())
        .agent("fixture")
        .identity_binding(binding.clone())
        .backend_id(format!("{}:backend", binding.agent_did))
        .model_name("test-model")
        .done()
        .build()
        .await
        .unwrap();
    let admission = runtime.service_admission();
    let mut state = state();
    state.inner_mut().node_did = owner.clone();
    let lifecycle = state.serve_lifecycle.clone();
    assert!(state.activation_runtime.set(runtime).is_ok());
    let mut starting_state = state.clone();
    starting_state.inner_mut().serve_lifecycle = Default::default();
    let app = Router::new()
        .route(
            RUNTIME_CONTROL_PATH,
            post(crate::http::runtime_control::runtime_control_handler),
        )
        .with_state(state)
        .merge(
            Router::new()
                .route(
                    "/runtime/operator/starting",
                    post(crate::http::runtime_control::runtime_control_handler),
                )
                .with_state(starting_state),
        );
    let (listener, addr) = gents_store::http_server::bind_loopback().await.unwrap();
    let server = nuclei::spawn(async move {
        gents_store::http_server::serve_router(listener, app)
            .await
            .unwrap();
    });
    let client = gents_protocol::graphql::http_client_builder()
        .unwrap()
        .no_redirect()
        .build()
        .unwrap();
    let url = format!("http://{addr}{RUNTIME_CONTROL_PATH}");
    let graphql = format!("http://{addr}/api/v0/graphql");
    let endpoint = GraphqlEndpoint::as_principal(&graphql, identity.did())
        .with_client_signing_capability(identity.client_signing_capability().unwrap())
        .unwrap();
    let command = |operation| RuntimeControlCommand {
        version: RUNTIME_CONTROL_VERSION,
        node_did: owner.clone(),
        nonce: uuid::Uuid::new_v4().to_string(),
        issued_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        operation,
    };
    let observe = command(RuntimeOperation::Observe);
    let response = client.post(&url).json(&observe).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let starting: RuntimeControlReceipt = response.json().await.unwrap();
    gents_store::service::verify_control_receipt(&observe, &starting).unwrap();
    assert_eq!(starting.disposition, RuntimeControlDisposition::Starting);
    lifecycle.mark_ready();
    let observe = command(RuntimeOperation::Observe);
    let receipt: RuntimeControlReceipt = client
        .post(&url)
        .json(&observe)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    gents_store::service::verify_control_receipt(&observe, &receipt).unwrap();
    assert_eq!(receipt.disposition, RuntimeControlDisposition::Observed);
    let mut modified = receipt.clone();
    modified.capabilities.insert("request_input".into(), 999);
    assert!(gents_store::service::verify_control_receipt(&observe, &modified).is_err());
    let other_challenge = command(RuntimeOperation::Observe);
    assert!(gents_store::service::verify_control_receipt(&other_challenge, &receipt).is_err());
    let retire = command(RuntimeOperation::Retire {
        expected_build: receipt.build.clone(),
    });
    assert!(gents_store::service::verify_control_receipt(&retire, &receipt).is_err());
    let response = client.post(&url).json(&retire).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = client
        .post(&url)
        .bearer_auth("invalid")
        .json(&retire)
        .send()
        .await
        .unwrap();
    assert!(response.status().is_client_error());
    let foreign_endpoint = desktop_endpoint(&graphql, &foreign);
    let response = foreign_endpoint
        .authorize_runtime(client.post(&url))
        .await
        .unwrap()
        .json(&retire)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let mut other_node = retire.clone();
    other_node.node_did = foreign.did().to_owned();
    let response = endpoint
        .authorize_runtime(client.post(&url))
        .await
        .unwrap()
        .json(&other_node)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let changed = command(RuntimeOperation::Retire {
        expected_build: "0".repeat(64),
    });
    let refused: RuntimeControlReceipt = endpoint
        .authorize_runtime(client.post(&url))
        .await
        .unwrap()
        .json(&changed)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    gents_store::service::verify_control_receipt(&changed, &refused).unwrap();
    assert_eq!(refused.disposition, RuntimeControlDisposition::BuildChanged);
    assert!(!admission.is_retiring().unwrap());

    let recycle = command(RuntimeOperation::RecyclePackServices { plugin: None });
    let unauth_recycle = client.post(&url).json(&recycle).send().await.unwrap();
    assert_eq!(unauth_recycle.status(), StatusCode::FORBIDDEN);
    let starting_recycle: RuntimeControlReceipt = endpoint
        .authorize_runtime(client.post(format!("http://{addr}/runtime/operator/starting")))
        .await
        .unwrap()
        .json(&recycle)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    gents_store::service::verify_control_receipt(&recycle, &starting_recycle).unwrap();
    assert_eq!(
        starting_recycle.disposition,
        RuntimeControlDisposition::Starting
    );
    let ready_recycle: RuntimeControlReceipt = endpoint
        .authorize_runtime(client.post(&url))
        .await
        .unwrap()
        .json(&recycle)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    gents_store::service::verify_control_receipt(&recycle, &ready_recycle).unwrap();
    assert_eq!(
        ready_recycle.disposition,
        RuntimeControlDisposition::Recycled
    );
    let foreign_endpoint = desktop_endpoint(&graphql, &foreign);
    let foreign_recycle = foreign_endpoint
        .authorize_runtime(client.post(&url))
        .await
        .unwrap()
        .json(&recycle)
        .send()
        .await
        .unwrap();
    assert_eq!(foreign_recycle.status(), StatusCode::FORBIDDEN);

    node.shutdown().await.expect("node shutdown");
    let response = endpoint
        .authorize_runtime(client.post(format!("http://{addr}/runtime/operator/starting")))
        .await
        .unwrap()
        .json(&retire)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let accepted: RuntimeControlReceipt = response.json().await.unwrap();
    gents_store::service::verify_control_receipt(&retire, &accepted).unwrap();
    assert_eq!(accepted.disposition, RuntimeControlDisposition::Retiring);
    assert_eq!(
        accepted.lifecycle,
        gents_protocol::serve_lifecycle::ServeLifecycle::Starting
    );
    assert!(admission.is_retiring().unwrap());
    let repeated: RuntimeControlReceipt = endpoint
        .authorize_runtime(client.post(&url))
        .await
        .unwrap()
        .json(&retire)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    gents_store::service::verify_control_receipt(&retire, &repeated).unwrap();
    assert_eq!(repeated.disposition, RuntimeControlDisposition::Stopping);
    let stopping_recycle: RuntimeControlReceipt = endpoint
        .authorize_runtime(client.post(&url))
        .await
        .unwrap()
        .json(&recycle)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    gents_store::service::verify_control_receipt(&recycle, &stopping_recycle).unwrap();
    assert_eq!(
        stopping_recycle.disposition,
        RuntimeControlDisposition::Stopping
    );
    drop(server);
}

#[nuclei::test]
async fn recycle_pack_services_authorizes_native_admin_user_on_local_and_vera() {
    use gents_protocol::serve_lifecycle::preparation::RuntimePreparationRefusal;
    use gents_service::runtime_control::{recycle_pack_services, PackServiceRecycleOutcome};
    use gents_store::client_journal::paths::DesktopPaths;
    use gents_store::client_journal::principal_identity::PrincipalIdentity;
    use gents_store::identity::NodeIdentity;
    use gents_store::local::document_acp::DocumentAcp;

    let temp = tempfile::tempdir().unwrap();
    let home = crate::test_support::ClientHome::owned_by_user().await;
    let identity = home.home.node_identity.clone();
    let owner = identity.did().to_owned();
    let binding = home.agent("fixture").await;
    home.mark_backend_healthy(&binding).await;
    let foreign_paths = DesktopPaths::from_root(temp.path().join("foreign"));
    foreign_paths.ensure_root_dirs().await.unwrap();
    let foreign = PrincipalIdentity::load_or_create(&foreign_paths)
        .await
        .unwrap();

    for document_acp in [DocumentAcp::Local, DocumentAcp::Vera] {
        let runtime = gents::Gents::builder()
            .node(home.node().clone())
            .backend_admission(home.home.backend_admission())
            .identity(identity.clone())
            .tool_ceiling(gents_tools::surface::ToolCeiling::meta_only())
            .agent("fixture")
            .identity_binding(binding.clone())
            .backend_id(format!("{}:backend", binding.agent_did))
            .model_name("test-model")
            .done()
            .build()
            .await
            .unwrap();
        let (activation_runtime, activation_observation) = empty_activation_state();
        assert!(activation_runtime.set(runtime.clone()).is_ok());
        let serve_lifecycle = ServeLifecycleHandle::default();
        serve_lifecycle.mark_ready();
        let (listener, addr) = gents_store::http_server::bind_loopback().await.unwrap();
        let graphql = format!("http://{addr}/api/v0/graphql");
        let app = runtime_contract_router(
            RouterIdentity {
                advertised_graphql: None,
                graphql: graphql.clone(),
                p2p_graphql: GraphqlEndpoint::anonymous(graphql.clone()),
                node_name: "recycle-auth".into(),
                node_did: owner.clone(),
                node_identity: Some(identity.clone()),
                document_acp,
            },
            ToolSurface {
                tool_ceiling: "readwrite".into(),
                tool_root: Ok(None),
                cli_tools: Vec::new(),
                home: None,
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
                serve_lifecycle,
            },
            None,
            16,
        )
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
        let server = nuclei::spawn(async move {
            gents_store::http_server::serve_router(listener, app)
                .await
                .unwrap();
        });
        let endpoint = url::Url::parse(&graphql).unwrap();
        let admin_signer = home.user.client_signing_capability().unwrap();
        if document_acp == DocumentAcp::Local {
            let outcome = recycle_pack_services(&endpoint, &owner, &admin_signer, None)
                .await
                .unwrap();
            assert_eq!(outcome, PackServiceRecycleOutcome::Recycled);

            let foreign_signer = foreign.client_signing_capability().unwrap();
            let err = recycle_pack_services(&endpoint, &owner, &foreign_signer, None)
                .await
                .expect_err("foreign user must not recycle pack services");
            assert_eq!(err.reason(), Some(RuntimePreparationRefusal::Credentials));
        } else {
            let err = recycle_pack_services(&endpoint, &owner, &admin_signer, None)
                .await
                .expect_err("Vera runtime without an issuer must refuse rather than fall back to local auth");
            assert!(
                matches!(
                    err,
                    gents_service::runtime_control::ControlFailure::Authorization(_)
                ),
                "expected runtime authentication discovery error, got {err:?}"
            );
        }

        drop(server);
    }
}

/// The home's GraphQL beside the contract routes, as one runtime serves
/// both: the request keeps its `Host`, which its credential names.
fn forward_graphql(
    upstream: String,
) -> impl Fn(
    axum::http::HeaderMap,
    axum::body::Bytes,
) -> futures::future::BoxFuture<'static, axum::response::Response>
       + Clone
       + Send
       + Sync
       + 'static {
    move |headers, body| {
        let upstream = upstream.clone();
        Box::pin(async move {
            let mut request = net::http::Client::new(gents_store::test_support::test_edge())
                .post(&upstream)
                .body(body);
            for name in [header::AUTHORIZATION, header::HOST, header::CONTENT_TYPE] {
                if let Some(value) = headers.get(&name) {
                    request = request.header(name, value);
                }
            }
            let response = request.send().await.unwrap();
            let status = response.status();
            let bytes = response.bytes().await.unwrap();
            (status, bytes).into_response()
        })
    }
}

/// The home's native node explanation beside the contract routes, as one
/// runtime serves both, so a private reader's admin observation reaches it.
fn forward_explain(
    upstream: String,
) -> impl Fn(
    axum::http::HeaderMap,
    axum::extract::RawQuery,
) -> futures::future::BoxFuture<'static, axum::response::Response>
       + Clone
       + Send
       + Sync
       + 'static {
    move |headers, query| {
        let upstream = upstream.clone();
        Box::pin(async move {
            let url = match query.0 {
                Some(query) => format!("{upstream}?{query}"),
                None => upstream,
            };
            let mut request =
                net::http::Client::new(gents_store::test_support::test_edge()).get(url);
            for name in [header::AUTHORIZATION, header::HOST] {
                if let Some(value) = headers.get(&name) {
                    request = request.header(name, value);
                }
            }
            let response = request.send().await.unwrap();
            let status = response.status();
            let bytes = response.bytes().await.unwrap();
            (status, bytes).into_response()
        })
    }
}

fn demo_subject(digest: &str, name: &str) -> gents_pack::pack::wire_subject::WireSubject {
    gents_pack::pack::wire_subject::WireSubject {
        owner_pack_digest: digest.into(),
        owner_pack_coordinate: "acme/demo".into(),
        namespace: "acme".into(),
        name: name.into(),
        version: "1.0.0".into(),
        digest: format!("sha256:{}", "a".repeat(64)),
        declaration: gents_pack::pack::PackPlugin {
            name: name.into(),
            description: "Runs".into(),
            artifact: format!("plugins/{name}.wasm"),
            language: "rust".into(),
            input_schema: json!({"type": "object"}),
            ..gents_pack::pack::PackPlugin::default()
        },
    }
}

fn demo_approval(
    digest: &str,
    version: &str,
    plugins: &[&str],
    tools: &[&str],
    agent_targets: &[&str],
) -> gents_pack::pack::approvals::PackApproval {
    use gents_pack::pack::wire_subject::IdPart;
    let ids = |ids: &[&str]| {
        ids.iter()
            .map(|id| vec![IdPart::Text((*id).to_owned())])
            .collect()
    };
    gents_pack::pack::approvals::PackApproval {
        digest: digest.into(),
        coordinate: "acme/demo".into(),
        version: version.into(),
        approved_at: "2026-11-19T00:00:00Z".into(),
        subjects: plugins
            .iter()
            .map(|name| demo_subject(digest, name))
            .collect(),
        yields: Some(gents_pack::pack::approvals::PackYield {
            tools: ids(tools),
            agent_targets: ids(agent_targets),
            ..Default::default()
        }),
    }
}

#[nuclei::test]
async fn a_runtime_answering_with_what_the_client_did_not_approve_gets_nothing_signed() {
    use gents_pack::pack::plugin_wire::WireRequest;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let user =
        nuclei::task::spawn_blocking(|| gents_store::test_support::test_identity("unvouched"))
            .await;
    let (older, newer, unapproved) = (
        format!("sha256:{}", "e".repeat(64)),
        format!("sha256:{}", "f".repeat(64)),
        format!("sha256:{}", "9".repeat(64)),
    );
    let served = std::sync::Arc::new(std::sync::Mutex::new(json!({})));
    let installation = std::sync::Arc::new(std::sync::Mutex::new(json!({})));
    let sessions = std::sync::Arc::new(AtomicUsize::new(0));
    let (record, installed, opened) = (served.clone(), installation.clone(), sessions.clone());
    let app = Router::new()
        .route(
            gents_pack::pack::plugin_wire::PLUGIN_RECORD_PATH,
            get(move || {
                let record = record.clone();
                async move { axum::Json(record.lock().unwrap().clone()) }
            }),
        )
        .route(
            "/api/v0/graphql",
            post(move || {
                let installed = installed.clone();
                async move {
                    axum::Json(
                        json!({"data": {"PackInstallation": [installed.lock().unwrap().clone()]}}),
                    )
                }
            }),
        )
        .route(
            "/packs/install/session",
            get(move || {
                opened.fetch_add(1, Ordering::SeqCst);
                async { StatusCode::BAD_REQUEST }
            }),
        );
    let (listener, address) = gents_store::http_server::bind_loopback().await.unwrap();
    let _server = nuclei::spawn(async move {
        gents_store::http_server::serve_router(listener, app)
            .await
            .unwrap();
    });
    let endpoint =
        crate::test_support::user_endpoint(&format!("http://{address}/api/v0/graphql"), &user);
    let owner = "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK";
    let approvals_root = tempfile::tempdir().unwrap();
    let approvals = gents_pack::pack::approvals::Approvals::under(approvals_root.path());
    for approval in [
        demo_approval(
            &older,
            "0.9.0",
            &["tool"],
            &["old-tools"],
            &["a", "old-target"],
        ),
        demo_approval(&newer, "1.0.0", &["tool", "other"], &[], &["a"]),
    ] {
        approvals.record(owner, approval).await.unwrap();
    }
    let install = |digest: &str, documents: &[(&str, &str)]| {
        *installation.lock().unwrap() = json!({
            "_docID": "bae-demo",
            "digest": digest,
            "documents": documents
                .iter()
                .map(|(collection, id)| json!({
                    "collection": collection, "id": id, "digest": "", "created": true
                }))
                .collect::<Vec<_>>(),
        });
    };
    let request = WireRequest {
        plugin: "acme/tool".into(),
        agent: "did:key:agent".into(),
        targets_from: vec!["acme/demo".into()],
        remove: false,
        preview: false,
        tool_calls_consent: false,
    };
    let wire = |request: WireRequest| {
        let (endpoint, approvals, root) = (endpoint.clone(), &approvals, approvals_root.path());
        async move {
            let plan =
                crate::http::pack_wire_client::served_plan(&endpoint, owner, &request, approvals)
                    .await?;
            crate::http::pack_wire_client::wire_as_client(
                endpoint,
                owner.to_owned(),
                root.to_owned(),
                vec![gents_pack::pack::plugin_wire::ClientWire {
                    request,
                    plan: Some(plan),
                }],
            )
            .await
        }
    };

    *served.lock().unwrap() =
        serde_json::to_value(demo_subject(&newer, "other").installed()).unwrap();
    let another = wire(request.clone())
        .await
        .expect_err("another approved plugin's record plans nothing for the one asked for");
    assert!(
        format!("{another:#}").contains("gents config pack approve"),
        "{another:#}"
    );

    *served.lock().unwrap() =
        serde_json::to_value(demo_subject(&newer, "tool").installed()).unwrap();
    for (digest, documents, refusal, why) in [
        (
            &newer,
            vec![("AgentTarget", "a"), ("AgentTarget", "rogue")],
            "does not yield",
            "an AgentTarget no approved version yields",
        ),
        (
            &newer,
            vec![("AgentTarget", "a"), ("AgentTarget", "old-target")],
            "does not yield",
            "an AgentTarget only the older approved version yields",
        ),
        (
            &newer,
            vec![("Tools", "old-tools"), ("AgentTarget", "a")],
            "does not yield",
            "a Tools document only the older approved version yields",
        ),
        (
            &unapproved,
            vec![("AgentTarget", "a")],
            "did not approve",
            "a version neither approval names",
        ),
    ] {
        install(digest, &documents);
        let refused = wire(request.clone()).await.expect_err(why);
        assert!(
            format!("{refused:#}").contains(refusal),
            "{why}: {refused:#}"
        );
        assert_eq!(
            sessions.load(Ordering::SeqCst),
            0,
            "{why}: nothing reached a pack session"
        );
    }

    install(&newer, &[("AgentTarget", "a")]);
    let _ = wire(request.clone()).await;
    assert_eq!(
        sessions.load(Ordering::SeqCst),
        1,
        "the newer version's own documents wire as far as the pack session"
    );
}

/// A User wires an installed plugin through the runtime of a home whatever
/// decides its access: the runtime holds the plugin store and runs the
/// transaction, the client signs each write with its own key, and the
/// runtime never loads a User key of its own.
#[nuclei::test]
async fn a_client_wires_a_plugin_through_the_runtime_signing_each_write_itself() {
    use gents_pack::pack::plugin_wire::WireRequest;
    use gents_store::local::document_acp::DocumentAcp;
    let home = crate::test_support::ClientHome::owned_by_user().await;
    let identity = home.home.node_identity.clone();
    let owner = identity.did().to_owned();
    let binding = home.agent("fixture").await;
    home.mark_backend_healthy(&binding).await;
    let configuration: gents_documents::NodeExportConfig = serde_json::from_value(json!({
        "node": {"node_did": owner},
        "tools": [{"node_did": owner, "tools_id": "client-wire-tools"}],
        "contexts": [{"node_did": owner, "context_id": "client-wire-context", "tools_id": "client-wire-tools"}],
        "agents": [{"node_did": owner, "agent_did": binding.agent_did,
            "creation_nonce": binding.creation_nonce, "context_id": "client-wire-context",
            "inference_profile_id": format!("{}:inference", binding.agent_did), "enabled": true}]
    }))
    .unwrap();
    let plan =
        gents_documents::DesiredStateApplyPlan::from_node_export_config(&configuration).unwrap();
    home.access
        .transact_write("test.client_wire.context", |txn| {
            let plan = &plan;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .unwrap();
    let (mut plugin, artifact) = gents_pack::plugin::test_fixtures::build_plugin_pack(
        "client_wire",
        &gents_pack::plugin::test_fixtures::constant_output_wat(br#"{}"#),
        None,
    );
    plugin.name = "tool".into();
    for document_acp in [DocumentAcp::Local, DocumentAcp::Vera] {
        let plugin_home = tempfile::tempdir().unwrap();
        let runtime = gents::Gents::builder()
            .node(home.node().clone())
            .backend_admission(home.home.backend_admission())
            .identity(identity.clone())
            .tool_ceiling(gents_tools::surface::ToolCeiling::meta_only())
            .agent("fixture")
            .identity_binding(binding.clone())
            .backend_id(format!("{}:backend", binding.agent_did))
            .model_name("test-model")
            .done()
            .plugin_home(plugin_home.path())
            .build()
            .await
            .unwrap();
        let installed = gents_pack::plugin::install::install_from_pack(
            plugin_home.path(),
            &gents_pack::plugin::install::OwningPack {
                namespace: "acme",
                coordinate: "acme/client_wire",
                version: "1.0.0",
                digest: &format!("sha256:{}", "b".repeat(64)),
                gents_version: None,
            },
            gents_pack::plugin::install::ShippedPlugin {
                declaration: &plugin,
                artifact: &artifact,
                instructions: None,
                data_unique_keys: Default::default(),
                data_collection_fields: Default::default(),
                data_collection_schemas: Default::default(),
            },
            false,
        )
        .unwrap();
        let (activation_runtime, activation_observation) = empty_activation_state();
        assert!(activation_runtime.set(runtime.clone()).is_ok());
        let (listener, addr) = gents_store::http_server::bind_loopback().await.unwrap();
        let graphql = format!("http://{addr}/api/v0/graphql");
        let app = runtime_contract_router(
            RouterIdentity {
                advertised_graphql: None,
                graphql: graphql.clone(),
                p2p_graphql: GraphqlEndpoint::anonymous(graphql.clone()),
                node_name: "client-wire".into(),
                node_did: owner.clone(),
                node_identity: None,
                document_acp,
            },
            ToolSurface {
                tool_ceiling: "readwrite".into(),
                tool_root: Ok(None),
                cli_tools: Vec::new(),
                home: Some(plugin_home.path().display().to_string()),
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
        )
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
        let _server = nuclei::spawn(async move {
            gents_store::http_server::serve_router(listener, app)
                .await
                .unwrap();
        });
        let request = WireRequest {
            plugin: "acme/tool".into(),
            agent: binding.agent_did.clone(),
            targets_from: Vec::new(),
            remove: false,
            preview: false,
            tool_calls_consent: false,
        };
        let client_home = tempfile::tempdir().unwrap();
        let unplanned = crate::http::pack_wire_client::wire_as_client(
            crate::test_support::user_endpoint(&graphql, &home.user),
            owner.clone(),
            client_home.path().to_owned(),
            vec![gents_pack::pack::plugin_wire::ClientWire {
                request: request.clone(),
                plan: None,
            }],
        )
        .await
        .expect_err("a client whose own home holds no record has nothing to plan from");
        assert!(
            format!("{unplanned:#}").contains("is not installed"),
            "{unplanned:#}"
        );
        let sent = gents_pack::pack::wire_subject::WireSubject::of_record(&installed)
            .expect("an installed pack plugin names its pack");
        let endpoint = crate::test_support::user_endpoint(&graphql, &home.user);
        let approvals_root = tempfile::tempdir().unwrap();
        let approvals = gents_pack::pack::approvals::Approvals::under(approvals_root.path());
        let approve = |subject: gents_pack::pack::wire_subject::WireSubject| {
            gents_pack::pack::approvals::PackApproval {
                digest: subject.owner_pack_digest.clone(),
                coordinate: subject.owner_pack_coordinate.clone(),
                version: subject.version.clone(),
                approved_at: "2026-11-19T00:00:00Z".into(),
                subjects: vec![subject],
                yields: Some(Default::default()),
            }
        };
        let refused = |error: anyhow::Error| {
            let error = format!("{error:#}");
            assert!(
                error.contains("gents config pack approve"),
                "{document_acp:?}: {error}"
            );
        };
        refused(
            crate::http::pack_wire_client::served_plan(&endpoint, &owner, &request, &approvals)
                .await
                .expect_err("a client that approved nothing plans nothing"),
        );
        for unrelated in [
            gents_pack::pack::wire_subject::WireSubject {
                owner_pack_digest: format!("sha256:{}", "c".repeat(64)),
                ..sent.clone()
            },
            gents_pack::pack::wire_subject::WireSubject {
                owner_pack_coordinate: "acme/other".into(),
                ..sent.clone()
            },
        ] {
            let other_root = tempfile::tempdir().unwrap();
            let other = gents_pack::pack::approvals::Approvals::under(other_root.path());
            other.record(&owner, approve(unrelated)).await.unwrap();
            refused(
                crate::http::pack_wire_client::served_plan(&endpoint, &owner, &request, &other)
                    .await
                    .expect_err("a record of a pack this client never approved plans nothing"),
            );
        }
        let mut altered = sent.clone();
        altered.declaration.description = "altered after approval".into();
        let altered_root = tempfile::tempdir().unwrap();
        let altered_approvals = gents_pack::pack::approvals::Approvals::under(altered_root.path());
        altered_approvals
            .record(&owner, approve(altered.clone()))
            .await
            .unwrap();
        refused(
            crate::http::pack_wire_client::served_plan(
                &endpoint,
                &owner,
                &request,
                &altered_approvals,
            )
            .await
            .expect_err("a record other than the one the approved digest yields plans nothing"),
        );
        let plan = if document_acp == DocumentAcp::Vera {
            approvals
                .record(&owner, approve(sent.clone()))
                .await
                .unwrap();
            crate::http::pack_wire_client::served_plan(&endpoint, &owner, &request, &approvals)
                .await
                .unwrap()
        } else {
            gents_pack::pack::wire_subject::wire_plan_record(
                &request.plugin,
                &[],
                gents_pack::pack::wire_subject::WireRecord::SentPack(sent.clone()),
            )
            .map(|record| gents_pack::pack::plugin_wire::ClientPlan {
                record,
                approvals: None,
            })
            .unwrap()
        };
        let report = crate::http::pack_wire_client::wire_as_client(
            endpoint.clone(),
            owner.clone(),
            client_home.path().to_owned(),
            vec![gents_pack::pack::plugin_wire::ClientWire {
                request: request.clone(),
                plan: Some(plan),
            }],
        )
        .await
        .unwrap();
        let [report] = report.as_slice() else {
            panic!("{document_acp:?}: one wire reports once: {report:?}");
        };
        assert_eq!(report["preview"], false, "{document_acp:?}: {report}");
        let rows = home
            .access
            .execute("{ Tools { tools_id integrations } }")
            .await
            .unwrap();
        assert!(
            rows["data"]["Tools"].as_array().unwrap().iter().any(|row| {
                row["tools_id"] == "client-wire-tools"
                    && row["integrations"]["plugins"]
                        .as_array()
                        .is_some_and(|plugins| {
                            plugins.iter().any(|entry| {
                                entry["plugin"] == "acme/tool"
                                    && entry["digest"] == installed.digest
                            })
                        })
            }),
            "{document_acp:?}: {rows}"
        );
        let outside = crate::http::pack_wire_client::wire_as_client(
            endpoint.clone(),
            owner.clone(),
            client_home.path().to_owned(),
            vec![gents_pack::pack::plugin_wire::ClientWire {
                request: request.clone(),
                plan: Some(gents_pack::pack::plugin_wire::ClientPlan {
                    record: gents_pack::pack::wire_subject::WireSubject {
                        digest: format!("sha256:{}", "d".repeat(64)),
                        ..sent.clone()
                    }
                    .installed(),
                    approvals: None,
                }),
            }],
        )
        .await;
        assert!(
            outside.is_err(),
            "{document_acp:?}: a write the runtime proposes outside the client's plan is not signed"
        );
        let after = home
            .access
            .execute("{ Tools { tools_id integrations } }")
            .await
            .unwrap();
        assert_eq!(
            after, rows,
            "{document_acp:?}: the refused wire wrote nothing"
        );
    }
}

#[nuclei::test]
async fn operator_inventory_authenticates_and_reads_native_metadata() {
    use gents_protocol::file_inventory::{
        DirectFileInventoryRequest, FileInventoryObservation, FileInventoryReadAction,
        FILE_INVENTORY_OPERATOR_PATH,
    };
    use gents_store::client_journal::paths::DesktopPaths;
    use gents_store::client_journal::principal_identity::PrincipalIdentity;

    let temp = tempfile::tempdir().unwrap();
    // The enrolled User holds the operator grants and configures the Node
    // through its own client-signed endpoint.
    let home = crate::test_support::ClientHome::new().await;
    let identity = home.home.node_identity.clone();
    let user = &home.user;
    let foreign_paths = DesktopPaths::from_root(temp.path().join("foreign"));
    foreign_paths.ensure_root_dirs().await.unwrap();
    let foreign = PrincipalIdentity::load_or_create(&foreign_paths)
        .await
        .unwrap();
    let node = home.node().clone();
    let owner = identity.did();
    // The foreign client may read documents on this Node, but no session of
    // the User's is visible to it.
    let admin = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(owner).unwrap(),
    );
    for permission in [
        gents_store::config_client::NodePermission::CollectionGet,
        gents_store::config_client::NodePermission::DocumentRead,
        gents_store::config_client::NodePermission::DocumentUpdate,
    ] {
        admin
            .grant_node_permission(&identity::Did::new(foreign.did()).unwrap(), permission)
            .await
            .unwrap();
    }
    let client = gents_protocol::graphql::http_client_builder()
        .unwrap()
        .no_redirect()
        .build()
        .unwrap();
    let access = home.access.clone();
    let session_id = "operator-http-session";
    let binding = home.agent("fixture").await;
    home.mark_backend_healthy(&binding).await;
    home.agent_session(&binding, session_id).await;
    let runtime = gents::Gents::builder()
        .node(node.clone())
        .backend_admission(home.home.backend_admission())
        .identity(identity.clone())
        .tool_ceiling(gents_tools::surface::ToolCeiling::meta_only())
        .agent("fixture")
        .identity_binding(binding.clone())
        .backend_id(format!("{}:backend", binding.agent_did))
        .model_name("test-model")
        .done()
        .build()
        .await
        .unwrap();
    let mut state = state();
    state.inner_mut().node_did = owner.into();
    assert!(state.activation_runtime.set(runtime).is_ok());
    let app = Router::new()
        .route(
            FILE_INVENTORY_OPERATOR_PATH,
            post(crate::http::file_inventory::operator_inventory_handler),
        )
        .with_state(state);
    let (listener, addr) = gents_store::http_server::bind_loopback().await.unwrap();
    let server = nuclei::spawn(async move {
        gents_store::http_server::serve_router(listener, app)
            .await
            .unwrap();
    });
    let graphql = format!("http://{addr}/api/v0/graphql");
    let endpoint = crate::test_support::user_endpoint(&graphql, user);
    let foreign_endpoint = desktop_endpoint(&graphql, &foreign);
    let url = format!("http://{addr}{FILE_INVENTORY_OPERATOR_PATH}");
    let demand = DirectFileInventoryRequest {
        node_did: owner.into(),
        session_id: session_id.into(),
        action: FileInventoryReadAction::default(),
    };
    let response = client.post(&url).json(&demand).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let response = client
        .post(&url)
        .bearer_auth("invalid-token")
        .json(&demand)
        .send()
        .await
        .unwrap();
    assert!(response.status().is_client_error());
    let wrong_audience =
        crate::test_support::user_endpoint("http://other.invalid/api/v0/graphql", user)
            .runtime_authorization()
            .await
            .unwrap()
            .unwrap();
    let response = client
        .post(&url)
        .header(header::AUTHORIZATION, wrong_audience)
        .json(&demand)
        .send()
        .await
        .unwrap();
    assert!(response.status().is_client_error());
    let response = foreign_endpoint
        .authorize_runtime(client.post(&url))
        .await
        .unwrap()
        .json(&demand)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response
        .json::<Option<FileInventoryObservation>>()
        .await
        .unwrap()
        .is_none());
    let mut retained = None;
    for _ in 0..2 {
        let response = endpoint
            .authorize_runtime(client.post(&url))
            .await
            .unwrap()
            .json(&demand)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let reply = response
            .json::<Option<FileInventoryObservation>>()
            .await
            .unwrap()
            .unwrap();
        let page = reply.current.as_ref().unwrap();
        assert_eq!(page.binding.coverage.entries, 0);
        assert_eq!(page.binding.coverage.pending, 0);
        assert_eq!(page.binding.coverage.unknown, 0);
        if let Some(prior) = &retained {
            assert_eq!(&reply, prior);
        }
        retained = Some(reply);
    }
    let mut wrong_runtime = demand.clone();
    wrong_runtime.node_did = foreign.did().into();
    let response = endpoint
        .authorize_runtime(client.post(&url))
        .await
        .unwrap()
        .json(&wrong_runtime)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let mut missing = demand.clone();
    missing.session_id.push_str("-missing");
    let response = endpoint
        .authorize_runtime(client.post(&url))
        .await
        .unwrap()
        .json(&missing)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response
        .json::<Option<FileInventoryObservation>>()
        .await
        .unwrap()
        .is_none());
    drop(server);
    drop(access);
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn inference_settings_authenticates_the_client_before_reading_configuration() {
    use gents_observe::client_inference::INFERENCE_SETTINGS_PATH;
    use gents_store::client_journal::paths::DesktopPaths;
    use gents_store::client_journal::principal_identity::PrincipalIdentity;
    let temp = tempfile::tempdir().unwrap();
    let paths = DesktopPaths::from_root(temp.path());
    paths.ensure_root_dirs().await.unwrap();
    let identity = PrincipalIdentity::load_or_create(&paths).await.unwrap();
    let app = Router::new()
        .route(
            INFERENCE_SETTINGS_PATH,
            get(crate::http::inference::inference_settings_handler),
        )
        .with_state(state());
    let (listener, addr) = gents_store::http_server::bind_loopback().await.unwrap();
    let server = nuclei::spawn(async move {
        gents_store::http_server::serve_router(listener, app)
            .await
            .unwrap();
    });
    let url = format!("http://{addr}{INFERENCE_SETTINGS_PATH}");
    let client = net::http::Client::new(gents_store::test_support::test_edge());
    let response = client.get(&url).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let response = client
        .get(&url)
        .bearer_auth("invalid-token")
        .send()
        .await
        .unwrap();
    assert!(response.status().is_client_error());
    let foreign_audience = desktop_endpoint("http://other.invalid/api/v0/graphql", &identity)
        .runtime_authorization()
        .await
        .unwrap()
        .unwrap();
    let response = client
        .get(&url)
        .header(header::AUTHORIZATION, foreign_audience)
        .send()
        .await
        .unwrap();
    assert!(response.status().is_client_error());
    let endpoint = desktop_endpoint(format!("http://{addr}/api/v0/graphql"), &identity);
    let response = endpoint
        .authorize_runtime(client.get(&url))
        .await
        .unwrap()
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        response.json::<Value>().await.unwrap()["error"],
        "The runtime is still starting. Try again shortly."
    );
    server.abort();
}

#[test]
fn activation_observation_requires_one_successful_exact_tuple() {
    let observed = RuntimeActivationObservation {
        event: Some((4, "desired".into(), Ok(()))),
        router: Some((4, "desired".into())),
    };
    assert!(observed.successful_for(4, "desired"));
    assert!(!observed.successful_for(5, "desired"));
    assert!(!observed.successful_for(4, "other"));

    let failed = RuntimeActivationObservation {
        event: Some((4, "desired".into(), Err("seed failed".into()))),
        router: Some((4, "desired".into())),
    };
    assert!(!failed.successful_for(4, "desired"));

    let torn = RuntimeActivationObservation {
        event: Some((4, "desired".into(), Ok(()))),
        router: Some((5, "desired".into())),
    };
    assert!(!torn.successful_for(4, "desired"));
}

fn runtime() -> MetricsRuntimeRow {
    MetricsRuntimeRow {
        node_did: "did:key:zAgent".to_string(),
        reconcile_phase: "idle".to_string(),
        last_reconcile_result: "applied".to_string(),
        last_reconcile_completed_at: "2026-06-04T00:00:00Z".to_string(),
    }
}

fn readiness(default_agent_did: &str) -> NodeReadinessRow {
    NodeReadinessRow {
        node_did: "did:key:zAgent".to_string(),
        snapshot_json: serde_json::to_string(&NodeReadinessSnapshot {
            format_version: NODE_READINESS_FORMAT_VERSION,
            process_state: NodeReadinessProcessState::Ready,
            active_generation: 1,
            router_generation: 1,
            default_agent_did: default_agent_did.to_string(),
            agents: vec![AgentReadinessEntry {
                agent_did: default_agent_did.to_string(),
                state: AgentReadinessState::Ready,
                reason: None,
                effective_inference: None,
            }],
            router_failed: false,
        })
        .unwrap(),
        updated_at: "2026-06-04T00:00:00Z".to_string(),
    }
}

#[test]
fn p2p_metrics_snapshot_decodes_pinned_live_sync_status() {
    let mut sync_status = gents_p2p::p2p::observability::P2pSyncStatusSnapshot::default();
    sync_status.push_backlog.queued_items = 7;
    sync_status.push_backlog.stale_head_retirements_total = 17;
    sync_status.push_backlog.peer_capacity_parks_total = 13;
    sync_status.push_backlog.per_peer =
        vec![gents_p2p::p2p::observability::P2pPeerBacklogSnapshot {
            peer_id: "peer-a".to_string(),
            consecutive_failures: 3,
            ..Default::default()
        }];
    sync_status.push_updates_coalesced_total = 43;
    sync_status.persisted_pending_dags = 17;
    sync_status.missing_link_retries = 23;
    sync_status.gossip_direction_filtered_total = 47;
    sync_status.pending_dag_capacity_shed = 59;
    sync_status.next_pending_retry_in_ms = Some(71);
    sync_status.pending_dag_terminal_quarantined = 73;
    sync_status.quarantined_pending_dags = 79;
    let snapshot = p2p_metrics_from_status(
        &json!({
            "enabled": true,
            "p2p_connected_peers": ["peer-a", "peer-b"],
            "p2p_replicator_count": 2,
            "p2p_sync_status": serde_json::to_value(sync_status)
                .expect("serialize pinned sync status")
        }),
        None,
    );

    assert_eq!(snapshot.connected_peers, 2);
    assert_eq!(snapshot.replicators, 2);
    let sync = snapshot.sync_status.expect("valid pinned sync status");
    assert_eq!(sync.push_backlog.queued_items, 7);
    assert_eq!(sync.push_backlog.stale_head_retirements_total, 17);
    assert_eq!(sync.push_backlog.peer_capacity_parks_total, 13);
    assert_eq!(sync.push_backlog.per_peer[0].consecutive_failures, 3);
    assert_eq!(sync.push_updates_coalesced_total, 43);
    assert_eq!(sync.persisted_pending_dags, 17);
    assert_eq!(sync.missing_link_retries, 23);
    assert_eq!(sync.gossip_direction_filtered_total, 47);
    assert_eq!(sync.pending_dag_capacity_shed, 59);
    assert_eq!(sync.next_pending_retry_in_ms, Some(71));
    assert_eq!(sync.pending_dag_terminal_quarantined, 73);
    assert_eq!(sync.quarantined_pending_dags, 79);
}

#[nuclei::test]
async fn status_lifecycle_is_starting_until_serve_marks_it_ready() {
    async fn lifecycle(state: &RuntimeHttpState) -> Value {
        let response = status_handler(State(state.clone()), &state.p2p_graphql, None).await;
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("status body");
        let body = serde_json::from_slice::<Value>(&body).expect("status json");
        assert_eq!(
            body[gents_session::plugin_approval::workspace::STATUS_SUPPORT_FIELD],
            json!(gents_session::plugin_approval::workspace::support()),
        );
        body[gents_protocol::serve_lifecycle::STATUS_LIFECYCLE_FIELD].clone()
    }
    let mut state = state();
    state.inner_mut().graphql = GraphqlEndpoint::anonymous("http://127.0.0.1:9/api/v0/graphql");
    state.inner_mut().p2p_graphql = state.graphql.clone();

    assert_eq!(lifecycle(&state).await, json!("starting"));
    state.serve_lifecycle.mark_ready();
    assert_eq!(lifecycle(&state).await, json!("ready"));
}

#[nuclei::test]
async fn status_advertises_the_question_contract() {
    let mut state = state();
    state.inner_mut().graphql = GraphqlEndpoint::anonymous("http://127.0.0.1:9/api/v0/graphql");
    state.inner_mut().p2p_graphql = state.graphql.clone();
    let response = status_handler(State(state.clone()), &state.p2p_graphql, None).await;
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("status body");
    let body = serde_json::from_slice::<Value>(&body).expect("status json");
    assert_eq!(
        body[gents_protocol::question::STATUS_QUESTION_CONTRACT_FIELD],
        json!(gents_protocol::question::QUESTION_CONTRACT_VERSION),
    );
}

async fn stalled_activity_state(
    core_gate: Option<(
        std::sync::Arc<nuclei::sync::Notify>,
        std::sync::Arc<nuclei::sync::Notify>,
    )>,
) -> (
    RuntimeHttpState,
    gents_store::test_support::wire_database::WireDatabase,
) {
    let claimed_at = chrono::Utc::now() - chrono::Duration::seconds(120);
    let database = gents_store::test_support::wire_database::WireDatabase::spawn(
        json!({
            "NodeRuntime": [serde_json::to_value(runtime()).unwrap()],
            "NodeReadiness": [serde_json::to_value(readiness("default")).unwrap()],
            "AgentRequest": [{
                "_docID": "doc-req-1",
                "request_id": "req-1",
                "node_did": "did:key:zAgent",
                "session_id": "session",
                "filed_under": {"node_did": "did:key:zAgent", "session_id": "session"},
                "lifecycle_state": "processing",
                "claimed_at": claimed_at.to_rfc3339(),
                "deadline": (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
            }],
        }),
        std::sync::Arc::new(move |collection| {
            let core_gate = core_gate.clone();
            Box::pin(async move {
                match collection.as_str() {
                    "NodeRuntime" => {
                        if let Some((entered, release)) = core_gate {
                            entered.notify_one();
                            release.notified().await;
                        }
                    }
                    "InferenceCall" => std::future::pending::<()>().await,
                    _ => {}
                }
                Ok(())
            })
        }),
    )
    .await;
    let mut state = state();
    state.inner_mut().graphql = database.reader();
    state.inner_mut().p2p_graphql = state.graphql.clone();
    (state, database)
}

async fn health_body(response: Response) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("health body");
    (status, serde_json::from_slice(&bytes).expect("health json"))
}

fn assert_unavailable_progress(body: &Value) {
    let request = body
        .pointer("/liveness/requests/0")
        .expect("liveness request row");
    assert_eq!(
        request.get("progress_observation"),
        Some(&json!("unavailable"))
    );
    assert_eq!(
        request.get("last_progress_at"),
        Some(&Value::Null),
        "{request}"
    );
    assert_eq!(
        request.get("last_progress_age_ms"),
        Some(&Value::Null),
        "{request}"
    );
    assert!(
        request.get("claimed_at").and_then(Value::as_str).is_some(),
        "{request}"
    );
}

#[nuclei::test]
async fn stalled_liveness_activity_read_does_not_hold_health() {
    let (state, _database) = stalled_activity_state(None).await;

    let started = std::time::Instant::now();
    let (status, healthz) = health_body(healthz_handler(State(state.clone())).await).await;
    assert!(
        started.elapsed() < Duration::from_millis(1_500),
        "/healthz waited {:?} on a stalled activity read",
        started.elapsed()
    );
    assert_eq!(status, StatusCode::OK, "{healthz}");
    assert_eq!(healthz["ok"], json!(true), "{healthz}");
    assert_unavailable_progress(&healthz);

    let started = std::time::Instant::now();
    let (_, status_body) =
        health_body(status_handler(State(state.clone()), &state.p2p_graphql, None).await).await;
    assert!(
        started.elapsed() < STATUS_PROBE_BUDGET + P2P_METRICS_FETCH_BUDGET,
        "/status waited {:?}",
        started.elapsed()
    );
    assert_eq!(status_body["ok"], json!(true), "{status_body}");
    assert_unavailable_progress(&status_body);
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn late_core_read_leaves_status_ok_when_activity_stalls() {
    let entered = std::sync::Arc::new(nuclei::sync::Notify::new());
    let release = std::sync::Arc::new(nuclei::sync::Notify::new());
    let (state, _database) = stalled_activity_state(Some((entered.clone(), release.clone()))).await;

    let started = std::time::Instant::now();
    let status_fut = async {
        health_body(status_handler(State(state.clone()), &state.p2p_graphql, None).await).await
    };
    let mut status_fut = std::pin::pin!(status_fut);
    let (_, status_body) = nuclei::select! {
        biased;
        result = &mut status_fut => result,
        () = entered.notified() => {
            nuclei::time::pause();
            nuclei::time::advance(Duration::from_millis(1_700)).await;
            release.notify_one();
            nuclei::time::resume();
            status_fut.await
        }
    };
    assert!(
        started.elapsed() < STATUS_PROBE_BUDGET + P2P_METRICS_FETCH_BUDGET,
        "/status waited {:?}",
        started.elapsed()
    );
    assert_eq!(status_body["ok"], json!(true), "{status_body}");
    assert_unavailable_progress(&status_body);
}

#[nuclei::test]
async fn disabled_p2p_metrics_skip_live_status_fetch() {
    let mut state = state();
    state.inner_mut().graphql = GraphqlEndpoint::anonymous("http://127.0.0.1:9/api/v0/graphql");
    state.inner_mut().p2p_graphql = state.graphql.clone();

    let snapshot = load_p2p_metrics_for_scrape(&state).await;

    assert!(!snapshot.enabled);
    assert!(!snapshot.stale);
    assert_eq!(snapshot.connected_peers, 0);
    assert_eq!(snapshot.replicators, 0);
    assert!(snapshot.admission.is_none());
    assert!(snapshot.sync_status.is_none());
}

struct UsageServer {
    address: std::net::SocketAddr,
    client: net::http::Client,
    _server: nuclei::Task<()>,
}

impl UsageServer {
    async fn start(state: &RuntimeHttpState) -> Self {
        let app = Router::new()
            .route("/accounts/usage/read", post(account_usage_read_handler))
            .with_state(state.clone());
        let (listener, address) = gents_store::http_server::bind_loopback().await.unwrap();
        let server = nuclei::spawn(async move {
            gents_store::http_server::serve_router(listener, app)
                .await
                .unwrap();
        });
        Self {
            address,
            client: net::http::Client::new(gents_store::test_support::test_edge()),
            _server: server,
        }
    }

    async fn post(
        &self,
        command: gents_inference::usage_read::UsageReadCommand,
        bearer: Option<&dyn gents_store::identity::NodeIdentity>,
    ) -> (StatusCode, Value) {
        let request = self
            .client
            .post(format!("http://{}/accounts/usage/read", self.address))
            .json(&command);
        let request = if let Some(identity) = bearer {
            GraphqlEndpoint::as_principal(
                format!("http://{}/api/v0/graphql", self.address),
                identity.did(),
            )
            .with_client_signing_capability(identity.client_signing_capability().unwrap())
            .unwrap()
            .authorize_runtime(request)
            .await
            .unwrap()
        } else {
            request
        };
        let response = request.send().await.unwrap();
        let status = response.status();
        (status, response.json().await.expect("usage json"))
    }
}

fn usage_command(signer_did: &str) -> gents_inference::usage_read::UsageReadCommand {
    gents_inference::usage_read::UsageReadCommand {
        trigger: gents_inference::usage_observation::UsageTrigger::Open,
        provider: None,
        signer_did: signer_did.to_string(),
        issued_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        nonce: "nonce-usage-1".to_string(),
        sig: vec![0; 64],
    }
}

#[nuclei::test]
async fn account_usage_route_is_unavailable_before_activation() {
    let server = UsageServer::start(&state()).await;
    let (status, body) = server.post(usage_command("did:key:zAgent"), None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body["error"].is_string(), "{body}");
}

#[nuclei::test]
async fn account_usage_route_refuses_unsigned_and_foreign_signers() {
    let temp = tempfile::tempdir().unwrap();
    let key = |name: &str| -> Arc<dyn gents_store::identity::NodeIdentity> {
        Arc::new(
            gents_store::identity::KeyIdentity::load_or_create(temp.path().join(name), None)
                .unwrap(),
        )
    };
    // The owner is the enrolled User that published the Node; the runtime
    // authenticates its signed reads against the Node it can see.
    let home = crate::test_support::ClientHome::new().await;
    let identity = home.home.node_identity.clone();
    let owner = home.user_signer();
    let other = key("other.key");
    let node = home.node().clone();
    let mut state = state();
    state.inner_mut().node_did = identity.did().into();
    *state.enrollment_decisions.write().await = Some(
        crate::http::enrollment::EnrollmentDecisionService::new(identity.clone(), node),
    );
    let server = UsageServer::start(&state).await;
    let signed = |identity: &Arc<dyn gents_store::identity::NodeIdentity>| {
        let identity = identity.clone();
        async move {
            gents_inference::usage_read::UsageReadCommand::signed(
                identity.as_ref(),
                gents_inference::usage_observation::UsageTrigger::Open,
                None,
            )
            .await
            .unwrap()
        }
    };

    let (status, body) = server
        .post(usage_command(owner.did()), Some(owner.as_ref()))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "unsigned: {body}");
    let (status, body) = server
        .post(signed(&other).await, Some(other.as_ref()))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "foreign: {body}");

    let command = signed(&owner).await;
    let (status, body) = server.post(command.clone(), Some(other.as_ref())).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "bearer mismatch: {body}");
    let (status, body) = server.post(command.clone(), Some(owner.as_ref())).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "signed: {body}");
    let (status, body) = server.post(command, Some(owner.as_ref())).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "replay: {body}");
}

#[nuclei::test]
async fn a_status_read_with_a_nonce_says_whether_the_node_key_signed_it() {
    let mut state = state();
    state.inner_mut().graphql = GraphqlEndpoint::anonymous("http://127.0.0.1:9/api/v0/graphql");
    state.inner_mut().p2p_graphql = state.graphql.clone();
    let app = Router::new()
        .route("/status", get(super::status::status_route))
        .with_state(state);
    let (listener, address) = gents_store::http_server::bind_loopback().await.unwrap();
    let _server = nuclei::spawn(async move {
        gents_store::http_server::serve_router(listener, app)
            .await
            .unwrap();
    });
    let read = |query: Option<&str>| {
        let mut request = net::http::Client::new(gents_store::test_support::test_edge())
            .get(format!("http://{address}/status"));
        if let Some(nonce) = query {
            request = request.query(&[(gents_protocol::home_attestation::HOME_NONCE_QUERY, nonce)]);
        }
        request.send()
    };
    let field = gents_protocol::home_attestation::STATUS_HOME_ATTESTATION_FIELD;

    let displayed: Value = read(None).await.unwrap().json().await.unwrap();
    assert!(displayed.get(field).is_none(), "{displayed}");

    let nonce = gents_protocol::home_attestation::HomeNonce::from_bytes([3; 32]);
    let answered = read(Some(nonce.as_str())).await.unwrap();
    assert_eq!(
        answered.headers().get(header::CACHE_CONTROL).unwrap(),
        "no-store"
    );
    let answered: Value = answered.json().await.unwrap();
    assert_eq!(
        serde_json::from_value::<gents_protocol::home_attestation::HomeAttestation>(
            answered[field].clone()
        )
        .unwrap(),
        gents_protocol::home_attestation::HomeAttestation::Unsigned {
            reason: gents_protocol::home_attestation::UnsignedHomeStatus::RuntimeNotReady,
        },
        "a runtime that has not started holds no node key to sign with"
    );

    assert_eq!(
        read(Some("not-a-nonce")).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
}

#[nuclei::test]
async fn public_status_names_the_address_other_devices_reach_the_node_at() {
    let mut state = state();
    state.inner_mut().advertised_graphql =
        Some("http://192.168.99.26:9191/api/v0/graphql".to_owned());
    let app = Router::new()
        .route("/status", get(super::status::status_route))
        .with_state(state);
    let (listener, address) = gents_store::http_server::bind_loopback().await.unwrap();
    let _server = nuclei::spawn(async move {
        gents_store::http_server::serve_router(listener, app)
            .await
            .unwrap();
    });

    let status: Value = net::http::Client::new(gents_store::test_support::test_edge())
        .get(format!("http://{address}/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(
        status["advertised_graphql"], "http://192.168.99.26:9191/api/v0/graphql",
        "{status}"
    );
}

#[nuclei::test]
async fn hosted_documents_release_conforms_to_lean() {
    use gents_store::identity::KeyIdentity;
    use gents_store::local::document_acp::DocumentAcp;

    let cases = nuclei::task::spawn_blocking(|| {
        gents_lean_vocab::families::contracts_pack_installation_hosted_documents_release::cases()
    })
    .await;
    let stranger_dir = tempfile::tempdir().unwrap();
    let stranger = KeyIdentity::load_or_create(stranger_dir.path().join("stranger"), None).unwrap();

    for case in cases {
        let home = crate::test_support::ClientHome::owned_by_user().await;
        let identity = home.home.node_identity.clone();
        let owner = identity.did().to_owned();
        let binding = home.agent("fixture").await;
        home.mark_backend_healthy(&binding).await;
        let plugins_selection = if case.input.plugins_unselected {
            Value::Null
        } else {
            json!({"plugins": [{"plugin": "acme/hosted_tool"}]})
        };
        let configuration: gents_documents::NodeExportConfig = serde_json::from_value(json!({
            "node": {"node_did": owner},
            "tools": [{"node_did": owner, "tools_id": "hosted-release-tools", "integrations": plugins_selection}],
            "contexts": [{"node_did": owner, "context_id": "hosted-release-ctx", "tools_id": "hosted-release-tools"}],
            "agents": [{"node_did": owner, "agent_did": binding.agent_did,
                "creation_nonce": binding.creation_nonce, "context_id": "hosted-release-ctx",
                "inference_profile_id": format!("{}:inference", binding.agent_did), "enabled": true}]
        }))
        .unwrap();
        let plan = gents_documents::DesiredStateApplyPlan::from_node_export_config(&configuration)
            .unwrap();
        home.access
            .transact_write("test.hosted_release.seed", |txn| {
                let plan = &plan;
                Box::pin(async move {
                    gents_documents::apply_desired_state_plan(
                        txn,
                        plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                })
            })
            .await
            .unwrap();

        let plugin_home = tempfile::tempdir().unwrap();
        let (mut plugin, artifact) = gents_pack::plugin::test_fixtures::build_plugin_pack(
            "hosted_tool",
            &gents_pack::plugin::test_fixtures::constant_output_wat(br#"{"hosted":true}"#),
            None,
        );
        plugin.name = "hosted_tool".into();
        let installed = gents_pack::plugin::install::install_from_pack(
            plugin_home.path(),
            &gents_pack::plugin::install::OwningPack {
                namespace: "acme",
                coordinate: "acme/hosted_doc",
                version: "1.0.0",
                digest: &format!("sha256:{}", "d".repeat(64)),
                gents_version: None,
            },
            gents_pack::plugin::install::ShippedPlugin {
                declaration: &plugin,
                artifact: &artifact,
                instructions: None,
                data_unique_keys: Default::default(),
                data_collection_fields: Default::default(),
                data_collection_schemas: Default::default(),
            },
            false,
        )
        .unwrap();
        if !case.input.pack_removed {
            let doc_pack = gents_pack::pack::PackIdentity {
                installation_doc_id: None,
                agent_bindings: Default::default(),
                coordinate: "acme/hosted_doc".into(),
                version: "1.0.0".into(),
                digest: format!("sha256:{}", "d".repeat(64)),
                collections: Vec::new(),
                plugins: vec![gents_pack::pack::InstalledPackPlugin {
                    name: "hosted_tool".into(),
                    digest: installed.digest.clone(),
                }],
                dependencies: Vec::new(),
                explicit: true,
            };
            home.access
                .transact_write("test.hosted_release.pack", |txn| {
                    let owner = &owner;
                    let doc_pack = &doc_pack;
                    let installed_digest = &installed.digest;
                    Box::pin(async move {
                        let res = txn
                            .execute_client_signed_create(
                                "mutation($input: PackInstallationMutationInputArg!) { create_PackInstallation(input: $input) { _docID } }",
                                &json!({"input": {
                                    "node_did": owner,
                                    "coordinate": doc_pack.coordinate,
                                    "version": doc_pack.version,
                                    "digest": doc_pack.digest,
                                    "plugins": [{"name": "hosted_tool", "digest": installed_digest}],
                                    "explicit": true,
                                    "plugin_store": false,
                                }}),
                                gents_protocol::schemas::PACK_INSTALLATION,
                            )
                            .await?;
                        let doc = gents_store::graphql::created_doc_id(&res, "PackInstallation")?;
                        let node_doc = txn
                            .execute(&format!(
                                "{{ Node(filter: {{node_did: {{_eq: \"{}\"}}}}) {{ _docID }} }}",
                                gents_store::graphql::escape_graphql_string(owner)
                            ))
                            .await?["data"]["Node"][0]["_docID"]
                            .as_str()
                            .unwrap()
                            .to_owned();
                        txn.add_resource_relationship(
                            "PackInstallation",
                            &doc,
                            "parent",
                            "nodes",
                            &node_doc,
                        )
                        .await?;
                        Ok::<_, anyhow::Error>(())
                    })
                })
                .await
                .unwrap();
        }

        let (activation_runtime, activation_observation) = empty_activation_state();
        if case.input.store_available {
            let runtime = gents::Gents::builder()
                .node(home.node().clone())
                .backend_admission(home.home.backend_admission())
                .identity(identity.clone())
                .tool_ceiling(gents_tools::surface::ToolCeiling::meta_only())
                .agent("fixture")
                .identity_binding(binding.clone())
                .backend_id(format!("{}:backend", binding.agent_did))
                .model_name("test-model")
                .done()
                .plugin_home(plugin_home.path())
                .build()
                .await
                .unwrap();
            assert!(activation_runtime.set(runtime).is_ok());
        }

        let (listener, addr) = gents_store::http_server::bind_loopback().await.unwrap();
        let graphql = format!("http://{addr}/api/v0/graphql");
        let app = runtime_contract_router(
            RouterIdentity {
                advertised_graphql: None,
                graphql: graphql.clone(),
                p2p_graphql: GraphqlEndpoint::anonymous(graphql.clone()),
                node_name: "hosted-release".into(),
                node_did: owner.clone(),
                node_identity: None,
                document_acp: DocumentAcp::Local,
            },
            ToolSurface {
                tool_ceiling: "readwrite".into(),
                tool_root: Ok(None),
                cli_tools: Vec::new(),
                home: case
                    .input
                    .store_available
                    .then(|| plugin_home.path().display().to_string()),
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
        )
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
        let _server = nuclei::spawn(async move {
            gents_store::http_server::serve_router(listener, app)
                .await
                .unwrap();
        });

        let caller = if case.input.authorized {
            &home.user
        } else {
            &stranger
        };
        let endpoint = crate::test_support::user_endpoint(&graphql, caller);
        let report = gents_pack::pack::RemoveReport {
            pack: "acme/hosted_doc".into(),
            documents: gents_pack::pack::InstallReport {
                plugins: vec![gents_pack::pack::InstalledPackPlugin {
                    name: "hosted_tool".into(),
                    digest: installed.digest.clone(),
                }],
                ..Default::default()
            },
            retained: Vec::new(),
            dependencies: Vec::new(),
            digests: vec![format!("sha256:{}", "d".repeat(64))],
        };
        let outcome = crate::http::pack_release::release_remote(&endpoint, &report).await;
        case.check(outcome.is_ok());
        if outcome.is_ok() {
            assert!(
                gents_pack::plugin::store::read_record(plugin_home.path(), "acme", "hosted_tool")
                    .is_err(),
                "successful hosted release must remove the plugin record"
            );
        } else {
            assert!(
                gents_pack::plugin::store::read_record(plugin_home.path(), "acme", "hosted_tool")
                    .is_ok(),
                "refused hosted release must keep the plugin record"
            );
        }
    }
}

#[nuclei::test]
async fn hosted_documents_pack_removal_over_graphql_enforces_guard_and_releases_host_home() {
    use gents_store::config_client::ConfigAccess;
    use gents_store::local::document_acp::DocumentAcp;

    let home = crate::test_support::ClientHome::owned_by_user().await;
    let identity = home.home.node_identity.clone();
    let owner = identity.did().to_owned();
    let binding = home.agent("fixture").await;
    home.mark_backend_healthy(&binding).await;

    // Create an external agent selecting acme/hosted_plug so removal is initially refused.
    let configuration: gents_documents::NodeExportConfig = serde_json::from_value(json!({
        "node": {"node_did": owner},
        "tools": [{"node_did": owner, "tools_id": "external-tools", "integrations": {"plugins": [{"plugin": "acme/hosted_plug"}]}}],
        "contexts": [{"node_did": owner, "context_id": "external-ctx", "tools_id": "external-tools"}],
        "agents": [{"node_did": owner, "agent_did": binding.agent_did,
            "creation_nonce": binding.creation_nonce, "context_id": "external-ctx",
            "inference_profile_id": format!("{}:inference", binding.agent_did), "enabled": true}]
    }))
    .unwrap();
    let plan =
        gents_documents::DesiredStateApplyPlan::from_node_export_config(&configuration).unwrap();
    home.access
        .transact_write("test.hosted_remove.seed", |txn| {
            let plan = &plan;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .unwrap();

    // Build a documents pack shipping a plugin and a materialized asset class.
    let pack_dir = tempfile::tempdir().unwrap();
    let root = pack_dir.path().join("pack");
    std::fs::create_dir_all(root.join("plugins")).unwrap();
    std::fs::create_dir_all(root.join("templates")).unwrap();
    let wat = gents_pack::plugin::test_fixtures::constant_output_wat(br#"{"remote":true}"#);
    let afb = gents_pack::plugin::test_fixtures::build_plugin_afb(&wat);
    let plugin_hex = gents_pack::plugin::store::content_digest_hex(&afb);
    std::fs::write(root.join("plugins/hosted_plug.afb"), &afb).unwrap();
    std::fs::write(root.join("templates/note.txt"), "hosted asset\n").unwrap();
    std::fs::write(root.join("README.md"), "# hosted_doc\n").unwrap();
    std::fs::write(
        root.join("pack_config.json"),
        serde_json::to_vec(&json!({
            "tools": [{"tools_id": "pack-owned-tools", "display_name": "Pack owned"}],
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        root.join("manifest.json"),
        serde_json::to_vec(&json!({
            "manifest_version": 1,
            "name": "hosted_doc",
            "namespace": "acme",
            "version": "1.0.0",
            "description": "Hosted documents pack with plugin and assets",
            "authors": ["acme"],
            "tags": [],
            "assets": ["README.md", "pack_config.json", "plugins/hosted_plug.afb", "templates/note.txt"],
            "config": "pack_config.json",
            "plugins": [{
                "name": "hosted_plug",
                "description": "Hosted plugin",
                "artifact": "plugins/hosted_plug.afb",
                "language": "rust",
                "input_schema": {"type": "object", "properties": {}, "additionalProperties": false},
            }],
        }))
        .unwrap(),
    )
    .unwrap();
    let plugin_home = tempfile::tempdir().unwrap();
    let archive = gents_pack::pack::local::open(
        &gents_pack::pack::local::LocalName::Path(&root),
        plugin_home.path(),
    )
    .unwrap();
    let pack_digest = archive.digest().to_owned();
    let writer = gents_pack::plugin::store::StoreWriter::Offline(plugin_home.path().to_owned());
    let prepared = gents_pack::pack::prepare_document_pack_archive(
        &gents_pack::pack::InstallTarget {
            access: &home.access,
            owner: &owner,
            plugin_home: Some(&writer),
        },
        &archive,
        &gents_pack::pack::PackGraphInputs {
            dependencies: &[],
            requested: &Default::default(),
            environment: &|_| None,
            overrides: &Default::default(),
        },
        gents_pack::pack::InstalledVia::Operator,
    )
    .await
    .unwrap();
    gents_pack::pack::install_prepared_document_pack_with_options(
        &gents_pack::pack::InstallTarget {
            access: &home.access,
            owner: &owner,
            plugin_home: Some(&writer),
        },
        &archive,
        &[],
        &prepared,
        gents_pack::pack::DocumentPackInstallOptions {
            grant_authority: false,
            installed_via: gents_pack::pack::InstalledVia::Operator,
            policy: gents_pack::pack::DocumentGraphPolicy {
                drift: gents_pack::pack::DriftPolicy::Refuse,
                profiles: &gents_inference::resolved::ProviderProfilePolicy,
            },
            guard: None,
            held: Some(identity.as_ref()),
        },
    )
    .await
    .unwrap();
    let home_record = gents_pack::pack::read_home_install(plugin_home.path(), "acme/hosted_doc")
        .unwrap()
        .expect("home install record");
    let asset_cache_dir = plugin_home.path().join(&home_record.assets);
    assert!(asset_cache_dir.is_dir());
    assert!(gents_pack::pack::store::PackStore::new(plugin_home.path())
        .contains(&pack_digest)
        .unwrap());

    // Boot runtime and HTTP router serving GraphQL + /packs/release.
    let runtime = gents::Gents::builder()
        .node(home.node().clone())
        .backend_admission(home.home.backend_admission())
        .identity(identity.clone())
        .tool_ceiling(gents_tools::surface::ToolCeiling::meta_only())
        .agent("fixture")
        .identity_binding(binding.clone())
        .backend_id(format!("{}:backend", binding.agent_did))
        .model_name("test-model")
        .done()
        .plugin_home(plugin_home.path())
        .build()
        .await
        .unwrap();
    let (activation_runtime, activation_observation) = empty_activation_state();
    assert!(activation_runtime.set(runtime).is_ok());
    let (listener, addr) = gents_store::http_server::bind_loopback().await.unwrap();
    let graphql = format!("http://{addr}/api/v0/graphql");
    let app = runtime_contract_router(
        RouterIdentity {
            advertised_graphql: None,
            graphql: graphql.clone(),
            p2p_graphql: GraphqlEndpoint::anonymous(graphql.clone()),
            node_name: "hosted-remove".into(),
            node_did: owner.clone(),
            node_identity: None,
            document_acp: DocumentAcp::Local,
        },
        ToolSurface {
            tool_ceiling: "readwrite".into(),
            tool_root: Ok(None),
            cli_tools: Vec::new(),
            home: Some(plugin_home.path().display().to_string()),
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
    )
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
    let _server = nuclei::spawn(async move {
        gents_store::http_server::serve_router(listener, app)
            .await
            .unwrap();
    });

    let graphql_endpoint =
        crate::test_support::user_endpoint(home.home.graphql_endpoint(), &home.user);
    let release_endpoint = crate::test_support::user_endpoint(&graphql, &home.user);
    let remote_access = ConfigAccess::Graphql(graphql_endpoint);

    // 1. Over ConfigAccess::Graphql, remove_pack refuses while external-tools selects acme/hosted_plug.
    let refused = gents_pack::pack::remove_pack(
        &remote_access,
        &owner,
        "acme/hosted_doc",
        gents_pack::pack::DriftPolicy::Refuse,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap_err();
    assert!(
        format!("{refused:#}").contains("acme/hosted_plug")
            && format!("{refused:#}").contains("external-tools"),
        "{refused:#}"
    );
    assert!(
        gents_pack::plugin::store::read_record(plugin_home.path(), "acme", "hosted_plug").is_ok()
    );

    // 2. Unwire acme/hosted_plug, then remove over ConfigAccess::Graphql + release_remote.
    let ext_doc = home
        .access
        .execute(r#"{ Tools(filter: {tools_id: {_eq: "external-tools"}}) { _docID } }"#)
        .await
        .unwrap()["data"]["Tools"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    home.access
        .transact_write("test.hosted_remove.unwire", |txn| {
            let ext_doc = &ext_doc;
            Box::pin(async move {
                let mutation = format!(
                    "mutation($input: ToolsMutationInputArg!) {{ update_Tools(docID: \"{}\", input: $input) {{ _docID }} }}",
                    gents_store::graphql::escape_graphql_string(ext_doc)
                );
                txn.execute_client_signed_update(
                    &mutation,
                    &json!({"input": {"integrations": null}}),
                    gents_protocol::schemas::TOOLS,
                )
                .await
                .map(|_| ())
            })
        })
        .await
        .unwrap();

    let report = gents_pack::pack::remove_pack(
        &remote_access,
        &owner,
        "acme/hosted_doc",
        gents_pack::pack::DriftPolicy::Refuse,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap();
    let released = crate::http::pack_release::release_remote(&release_endpoint, &report)
        .await
        .unwrap();
    assert_eq!(released.plugins.len(), 1);
    assert_eq!(released.plugin_bytes, vec![format!("sha256:{plugin_hex}")]);
    assert_eq!(released.archives, vec![pack_digest.clone()]);
    assert_eq!(released.assets, vec![home_record.assets]);
    assert!(
        gents_pack::pack::read_home_install(plugin_home.path(), "acme/hosted_doc")
            .unwrap()
            .is_none()
    );
    assert!(
        gents_pack::plugin::store::read_record(plugin_home.path(), "acme", "hosted_plug").is_err()
    );
    assert!(gents_pack::plugin::store::read_bytes(plugin_home.path(), &plugin_hex).is_err());
    assert!(!asset_cache_dir.exists());
    assert!(!gents_pack::pack::store::PackStore::new(plugin_home.path())
        .contains(&pack_digest)
        .unwrap());
}

#[nuclei::test]
async fn hosted_documents_release_guards_assets_mismatched_digests_invalid_coords_and_disk_plugins()
{
    use gents_store::local::document_acp::DocumentAcp;

    let home = crate::test_support::ClientHome::owned_by_user().await;
    let identity = home.home.node_identity.clone();
    let owner = identity.did().to_owned();
    let binding = home.agent("fixture").await;
    home.mark_backend_healthy(&binding).await;

    let plugin_home = tempfile::tempdir().unwrap();
    gents_pack::plugin::store::bootstrap_store(plugin_home.path()).unwrap();

    // Seed a live PackKind::Assets install on disk.
    let assets_digest = format!("sha256:{}", "1".repeat(64));
    let assets_rel = format!("packs/acme/live_assets/{}", "1".repeat(64));
    std::fs::create_dir_all(plugin_home.path().join(&assets_rel)).unwrap();
    std::fs::write(
        plugin_home.path().join(&assets_rel).join("README.md"),
        b"hi",
    )
    .unwrap();
    gents_pack::pack::write_home_install(
        plugin_home.path(),
        &gents_pack::pack::HomePackInstall {
            coordinate: "acme/live_assets".into(),
            version: "1.0.0".into(),
            digest: assets_digest.clone(),
            has_documents: false,
            assets: assets_rel.clone(),
            dependency_assets: Default::default(),
            plugins: Vec::new(),
            installed_at: "2026-01-01T00:00:00Z".into(),
            installed_via: Some(gents_pack::pack::InstalledVia::Operator),
            source: None,
            source_history: Vec::new(),
            created_collections: Vec::new(),
            pack_identity: Default::default(),
        },
    )
    .unwrap();

    // Seed a concurrent v2 Documents install + v2 plugin record on disk.
    let v1_digest = format!("sha256:{}", "a".repeat(64));
    let v2_digest = format!("sha256:{}", "b".repeat(64));
    let v2_wat = gents_pack::plugin::test_fixtures::constant_output_wat(br#"{"v":2}"#);
    let v2_afb = gents_pack::plugin::test_fixtures::build_plugin_afb(&v2_wat);
    let v2_plugin_hex = gents_pack::plugin::store::content_digest_hex(&v2_afb);
    let v2_plugin_decl = gents_pack::pack::PackPlugin {
        name: "reinstalled_tool".into(),
        description: "v2 tool".into(),
        artifact: "plugins/reinstalled_tool.afb".into(),
        language: "rust".into(),
        input_schema: json!({"type": "object", "properties": {}, "additionalProperties": false}),
        ..Default::default()
    };
    let v2_installed = gents_pack::plugin::install::install_from_pack(
        plugin_home.path(),
        &gents_pack::plugin::install::OwningPack {
            namespace: "acme",
            coordinate: "acme/reinstalled_doc",
            version: "2.0.0",
            digest: &v2_digest,
            gents_version: None,
        },
        gents_pack::plugin::install::ShippedPlugin {
            declaration: &v2_plugin_decl,
            artifact: &v2_afb,
            instructions: None,
            data_unique_keys: Default::default(),
            data_collection_fields: Default::default(),
            data_collection_schemas: Default::default(),
        },
        false,
    )
    .unwrap();
    let v2_assets_rel = format!("packs/acme/reinstalled_doc/{}", "b".repeat(64));
    std::fs::create_dir_all(plugin_home.path().join(&v2_assets_rel)).unwrap();
    std::fs::write(
        plugin_home.path().join(&v2_assets_rel).join("README.md"),
        b"v2",
    )
    .unwrap();
    gents_pack::pack::write_home_install(
        plugin_home.path(),
        &gents_pack::pack::HomePackInstall {
            coordinate: "acme/reinstalled_doc".into(),
            version: "2.0.0".into(),
            digest: v2_digest.clone(),
            has_documents: true,
            assets: v2_assets_rel.clone(),
            dependency_assets: Default::default(),
            plugins: vec![gents_pack::pack::InstalledPackPlugin {
                name: "reinstalled_tool".into(),
                digest: v2_installed.digest.clone(),
            }],
            installed_at: "2026-01-01T00:00:00Z".into(),
            installed_via: Some(gents_pack::pack::InstalledVia::Operator),
            source: None,
            source_history: Vec::new(),
            created_collections: Vec::new(),
            pack_identity: Default::default(),
        },
    )
    .unwrap();

    // Seed a third Documents pack whose plugin is selected on the node, so we
    // can test that omitting `spec.plugins` still inspects disk plugins.
    let selected_digest = format!("sha256:{}", "c".repeat(64));
    let configuration: gents_documents::NodeExportConfig = serde_json::from_value(json!({
        "node": {"node_did": owner},
        "tools": [{"node_did": owner, "tools_id": "disk-guard-tools", "integrations": {"plugins": [{"plugin": "acme/disk_only_plug"}]}}],
        "contexts": [{"node_did": owner, "context_id": "disk-guard-ctx", "tools_id": "disk-guard-tools"}],
        "agents": [{"node_did": owner, "agent_did": binding.agent_did,
            "creation_nonce": binding.creation_nonce, "context_id": "disk-guard-ctx",
            "inference_profile_id": format!("{}:inference", binding.agent_did), "enabled": true}]
    }))
    .unwrap();
    let plan =
        gents_documents::DesiredStateApplyPlan::from_node_export_config(&configuration).unwrap();
    home.access
        .transact_write("test.hosted_release_guards.seed", |txn| {
            let plan = &plan;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .unwrap();
    gents_pack::pack::write_home_install(
        plugin_home.path(),
        &gents_pack::pack::HomePackInstall {
            coordinate: "acme/disk_guard_doc".into(),
            version: "1.0.0".into(),
            digest: selected_digest.clone(),
            has_documents: true,
            assets: String::new(),
            dependency_assets: Default::default(),
            plugins: vec![gents_pack::pack::InstalledPackPlugin {
                name: "disk_only_plug".into(),
                digest: format!("sha256:{}", "e".repeat(64)),
            }],
            installed_at: "2026-01-01T00:00:00Z".into(),
            installed_via: Some(gents_pack::pack::InstalledVia::Operator),
            source: None,
            source_history: Vec::new(),
            created_collections: Vec::new(),
            pack_identity: Default::default(),
        },
    )
    .unwrap();

    let runtime = gents::Gents::builder()
        .node(home.node().clone())
        .backend_admission(home.home.backend_admission())
        .identity(identity.clone())
        .tool_ceiling(gents_tools::surface::ToolCeiling::meta_only())
        .agent("fixture")
        .identity_binding(binding.clone())
        .backend_id(format!("{}:backend", binding.agent_did))
        .model_name("test-model")
        .done()
        .plugin_home(plugin_home.path())
        .build()
        .await
        .unwrap();
    let (activation_runtime, activation_observation) = empty_activation_state();
    assert!(activation_runtime.set(runtime).is_ok());
    let (listener, addr) = gents_store::http_server::bind_loopback().await.unwrap();
    let graphql = format!("http://{addr}/api/v0/graphql");
    let app = runtime_contract_router(
        RouterIdentity {
            advertised_graphql: None,
            graphql: graphql.clone(),
            p2p_graphql: GraphqlEndpoint::anonymous(graphql.clone()),
            node_name: "hosted-release-guards".into(),
            node_did: owner.clone(),
            node_identity: None,
            document_acp: DocumentAcp::Local,
        },
        ToolSurface {
            tool_ceiling: "readwrite".into(),
            tool_root: Ok(None),
            cli_tools: Vec::new(),
            home: Some(plugin_home.path().display().to_string()),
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
    )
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
    let _server = nuclei::spawn(async move {
        gents_store::http_server::serve_router(listener, app)
            .await
            .unwrap();
    });

    let endpoint = crate::test_support::user_endpoint(&graphql, &home.user);
    let release_url = format!("http://{addr}{}", crate::http::pack_release::PATH);
    let client = net::http::Client::new(gents_store::test_support::test_edge());

    // (c) Invalid coordinate returns 400 Bad Request, not 500.
    let invalid_resp = endpoint
        .authorize(client.post(&release_url).json(&json!({
            "pack": "../escape",
            "plugins": [],
            "digests": [],
            "dependencies": []
        })))
        .unwrap()
        .send()
        .await
        .unwrap();
    assert_eq!(invalid_resp.status(), net::http::StatusCode::BAD_REQUEST);

    // (a) Live PackKind::Assets pack is refused (409) and preserved intact.
    let assets_resp = endpoint
        .authorize(client.post(&release_url).json(&json!({
            "pack": "acme/live_assets",
            "plugins": [],
            "digests": [assets_digest],
            "dependencies": []
        })))
        .unwrap()
        .send()
        .await
        .unwrap();
    assert_eq!(assets_resp.status(), net::http::StatusCode::CONFLICT);
    assert!(
        gents_pack::pack::read_home_install(plugin_home.path(), "acme/live_assets")
            .unwrap()
            .is_some(),
        "live Assets home install must not be wiped"
    );
    assert!(plugin_home.path().join(&assets_rel).is_dir());

    // (b) Mismatched digest (v1 release racing concurrent v2 reinstall) leaves
    // v2's HomePackInstall, plugin record, bytes, and asset cache intact.
    let mismatch_resp = endpoint
        .authorize(client.post(&release_url).json(&json!({
            "pack": "acme/reinstalled_doc",
            "plugins": [{
                "name": "reinstalled_tool",
                "digest": format!("sha256:{}", "9".repeat(64))
            }],
            "digests": [v1_digest],
            "dependencies": []
        })))
        .unwrap()
        .send()
        .await
        .unwrap();
    assert_eq!(mismatch_resp.status(), net::http::StatusCode::OK);
    let surviving_v2 =
        gents_pack::pack::read_home_install(plugin_home.path(), "acme/reinstalled_doc")
            .unwrap()
            .expect("v2 HomePackInstall must remain intact");
    assert_eq!(surviving_v2.digest, v2_digest);
    assert_eq!(
        gents_pack::plugin::store::read_record(plugin_home.path(), "acme", "reinstalled_tool")
            .unwrap()
            .digest,
        v2_installed.digest
    );
    assert!(gents_pack::plugin::store::read_bytes(plugin_home.path(), &v2_plugin_hex).is_ok());
    assert!(plugin_home.path().join(&v2_assets_rel).is_dir());

    // (d) Client omitting `spec.plugins` cannot bypass selection check for
    // plugins recorded in `HomePackInstall` on disk.
    let omitted_plugins_resp = endpoint
        .authorize(client.post(&release_url).json(&json!({
            "pack": "acme/disk_guard_doc",
            "plugins": [],
            "digests": [selected_digest],
            "dependencies": []
        })))
        .unwrap()
        .send()
        .await
        .unwrap();
    assert_eq!(
        omitted_plugins_resp.status(),
        net::http::StatusCode::CONFLICT
    );
    assert!(
        gents_pack::pack::read_home_install(plugin_home.path(), "acme/disk_guard_doc")
            .unwrap()
            .is_some(),
        "home install with selected disk plugin must not be released"
    );
}

/// The `readiness` fixture row (Ready, aligned, its agent ready) with the
/// router failed: only `router_failed` keeps it from admitting work.
fn router_failed_readiness(default_agent_did: &str) -> NodeReadinessRow {
    let mut row = readiness(default_agent_did);
    let mut snapshot: NodeReadinessSnapshot = serde_json::from_str(&row.snapshot_json).unwrap();
    snapshot.router_failed = true;
    row.snapshot_json = serde_json::to_string(&snapshot).unwrap();
    row
}

/// D2 = A through the handlers: /healthz answers 503 with the runtime
/// check's reason `router_failed`. /status is private status and answers 200
/// by design; its body reports the node unhealthy (`ok: false`).
#[nuclei::test]
async fn healthz_and_status_report_a_failed_router() {
    let database = gents_store::test_support::wire_database::WireDatabase::spawn(
        json!({
            "NodeRuntime": [serde_json::to_value(runtime()).unwrap()],
            "NodeReadiness": [serde_json::to_value(router_failed_readiness("default")).unwrap()],
        }),
        std::sync::Arc::new(|_collection| Box::pin(async move { Ok(()) })),
    )
    .await;
    let mut state = state();
    state.inner_mut().graphql = database.reader();
    state.inner_mut().p2p_graphql = state.graphql.clone();

    let (status, healthz) = health_body(healthz_handler(State(state.clone())).await).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{healthz}");
    assert_eq!(healthz["ok"], json!(false), "{healthz}");
    assert_eq!(healthz["status"], json!("unhealthy"), "{healthz}");
    assert_eq!(
        healthz.pointer("/checks/runtime/reason"),
        Some(&json!("router_failed")),
        "{healthz}"
    );

    let (status, body) =
        health_body(status_handler(State(state.clone()), &state.p2p_graphql, None).await).await;
    assert_eq!(status, StatusCode::OK, "/status always answers 200: {body}");
    assert_eq!(body["ok"], json!(false), "{body}");
    assert_eq!(body["status"], json!("unhealthy"), "{body}");
}

/// The activation acknowledgement through its handler, not only its helper:
/// the runtime's configuration is acknowledged at generation 1, so only the
/// readiness row decides. A Ready, aligned row whose router failed gets 503
/// and no fence; the same row without the flag gets the fence (200).
#[nuclei::test]
async fn activation_handler_refuses_a_failed_router_and_fences_a_ready_one() {
    let home = crate::test_support::ClientHome::new().await;
    let identity = home.home.node_identity.clone();
    let node = home.node().clone();
    let binding = home.agent("fixture").await;
    home.mark_backend_healthy(&binding).await;
    // Built from the home's documents, as `gents serve` builds it: only such a
    // runtime has the configuration fingerprint the handler fences on.
    let runtime = gents::Gents::from_default_agent_documents(
        node.clone(),
        identity.clone(),
        gents::DocumentRuntimeOptions {
            backend_admission: Some(home.home.backend_admission()),
            tool_ceiling: gents_tools::surface::ToolCeiling::meta_only(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let fingerprint = runtime
        .document_runtime_configuration_fingerprint()
        .await
        .unwrap();
    let acknowledged = RuntimeActivationObservation {
        event: Some((1, fingerprint.clone(), Ok(()))),
        router: Some((1, fingerprint.clone())),
    };
    assert!(acknowledged.successful_for(1, &fingerprint));

    for (row, expected) in [
        (
            router_failed_readiness("default"),
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (readiness("default"), StatusCode::OK),
    ] {
        let database = gents_store::test_support::wire_database::WireDatabase::spawn(
            json!({ "NodeReadiness": [serde_json::to_value(row).unwrap()] }),
            std::sync::Arc::new(|_collection| Box::pin(async move { Ok(()) })),
        )
        .await;
        let mut state = state();
        state.inner_mut().p2p_graphql = database.reader();
        assert!(state.activation_runtime.set(runtime.clone()).is_ok());
        let (_observation, observed) = watch::channel(acknowledged.clone());
        state.inner_mut().activation_observation = observed;

        let (status, body) = health_body(activation_handler(State(state)).await).await;
        assert_eq!(status, expected, "{body}");
        if expected == StatusCode::OK {
            assert_eq!(body["generation"], json!(1), "{body}");
            assert_eq!(body["fingerprint"], json!(fingerprint), "{body}");
        } else {
            assert_eq!(
                body["error"],
                json!("runtime readiness is not current for activated generation"),
                "{body}"
            );
            assert!(body.get("fingerprint").is_none(), "no fence: {body}");
        }
    }
}

/// The activation acknowledgement hands out a configuration fence only for
/// a generation the runtime admits work on; a failed router admits none.
#[test]
fn activation_acknowledgement_refuses_a_failed_router() {
    let ready: NodeReadinessSnapshot =
        serde_json::from_str(&readiness("default").snapshot_json).unwrap();
    let failed: NodeReadinessSnapshot =
        serde_json::from_str(&router_failed_readiness("default").snapshot_json).unwrap();
    assert_eq!((ready.active_generation, ready.router_generation), (1, 1));

    assert!(super::activated_generation_is_ready(Some(&ready), 1));
    assert!(
        !super::activated_generation_is_ready(Some(&failed), 1),
        "a Ready, aligned row whose router failed must not acknowledge activation"
    );
    assert!(!super::activated_generation_is_ready(Some(&ready), 2));
    assert!(!super::activated_generation_is_ready(None, 1));
}

#[nuclei::test]
async fn status_reports_recovery_posture_and_latest_bundle_metadata() {
    use gents_service::boot_sentinel::{BootPosture, RecoveryBundleMetadata, RecoveryCause};

    let mut state = state();
    state.inner_mut().graphql = GraphqlEndpoint::anonymous("http://127.0.0.1:9/api/v0/graphql");
    state.inner_mut().p2p_graphql = state.graphql.clone();

    // When no recovery status is set, `/status` omits the `recovery` field.
    let (initial_status, initial_body) =
        health_body(status_handler(State(state.clone()), &state.p2p_graphql, None).await).await;
    assert_eq!(initial_status, StatusCode::OK);
    assert!(
        initial_body.get(RECOVERY_STATUS_FIELD).is_none(),
        "recovery field must be omitted before recovery status is populated: {initial_body}"
    );

    let posture = BootPosture::Recovery {
        cause: RecoveryCause::Manual,
    };
    state.set_recovery_status(RecoveryRuntimeStatus {
        posture,
        in_recovery_mode: true,
        fenced_subsystems: vec![
            "request_claiming".to_string(),
            "automation".to_string(),
            "packs_plugins_mcp".to_string(),
            "p2p_sync".to_string(),
            "search_indexer_and_embed".to_string(),
            "voice_and_media".to_string(),
        ],
        allow_p2p_in_recovery: false,
        unclean_streak: 2,
        latest_bundle: None,
    });

    let (status_code, body) =
        health_body(status_handler(State(state.clone()), &state.p2p_graphql, None).await).await;
    assert_eq!(status_code, StatusCode::OK);
    let recovery = body
        .get(RECOVERY_STATUS_FIELD)
        .expect("recovery status field must be present");
    assert_eq!(
        recovery["posture"],
        json!({ "mode": "recovery", "cause": "manual" })
    );
    assert_eq!(recovery["in_recovery_mode"], json!(true));
    assert_eq!(recovery["allow_p2p_in_recovery"], json!(false));
    assert_eq!(recovery["unclean_streak"], json!(2));
    assert_eq!(
        recovery["fenced_subsystems"],
        json!([
            "request_claiming",
            "automation",
            "packs_plugins_mcp",
            "p2p_sync",
            "search_indexer_and_embed",
            "voice_and_media",
        ])
    );
    assert!(
        recovery.get("latest_bundle").is_none(),
        "latest_bundle must be omitted when None: {recovery}"
    );

    state.update_recovery_latest_bundle(Some(RecoveryBundleMetadata {
        bundle_id: "bundle-20261229T160000.000Z-abcd1234".to_string(),
        file_name: "bundle-20261229T160000.000Z-abcd1234.json".to_string(),
        created_at: "2026-12-29T16:00:00Z".to_string(),
        posture,
        unclean_streak: 2,
        has_startup_recovery: true,
        startup_recovery_errors: 0,
        startup_recovery_recovered_total: 3,
    }));

    let (updated_status, updated_body) =
        health_body(status_handler(State(state.clone()), &state.p2p_graphql, None).await).await;
    assert_eq!(updated_status, StatusCode::OK);
    let updated_recovery = updated_body
        .get(RECOVERY_STATUS_FIELD)
        .expect("updated recovery status field must be present");
    assert_eq!(
        updated_recovery["latest_bundle"]["bundle_id"],
        json!("bundle-20261229T160000.000Z-abcd1234")
    );
    assert_eq!(
        updated_recovery["latest_bundle"]["startup_recovery_recovered_total"],
        json!(3)
    );
}
