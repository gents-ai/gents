use super::*;
use axum::{body::Body, http::Uri};
use gents_store::client_journal::paths::DesktopPaths;
use gents_store::client_journal::principal_identity::PrincipalIdentity;
use serde_json::Value;

fn request(host: &str) -> Request {
    Request::builder()
        .uri("/status")
        .header(header::HOST, host)
        .body(Body::empty())
        .unwrap()
}

#[test]
fn authority_matching_rejects_rebinding_ambiguous_hosts_and_wrong_ports() {
    let policy = HttpAuthority::for_endpoint("http://100.64.0.7:9191/api/v0/graphql");
    for host in [
        "localhost:9191",
        "LOCALHOST:9191",
        "127.0.0.1:9191",
        "[::1]:9191",
        "100.64.0.7:9191",
    ] {
        assert!(policy.accepts(&request(host)), "{host}");
    }
    for host in [
        "attacker.example:9191",
        "localhost",
        "localhost:80",
        "localhost:9192",
        "localhost.attacker.example:9191",
        "localhost.:9191",
        "user@localhost:9191",
        "0.0.0.0:9191",
        "[::]:9191",
        "localhost:invalid",
        "localhost:65536",
        "localhost:",
    ] {
        assert!(!policy.accepts(&request(host)), "{host}");
    }
    let mut ambiguous = request("localhost:9191");
    ambiguous.headers_mut().append(
        header::HOST,
        header::HeaderValue::from_static("127.0.0.1:9191"),
    );
    assert!(!policy.accepts(&ambiguous));
    let mut absolute = request("localhost:9191");
    *absolute.uri_mut() = Uri::from_static("http://attacker.example:9191/status");
    assert!(!policy.accepts(&absolute));
    *absolute.uri_mut() = Uri::from_static("http://localhost:9191/status");
    assert!(policy.accepts(&absolute));
    let mut missing = request("localhost:9191");
    missing.headers_mut().remove(header::HOST);
    assert!(!policy.accepts(&missing));
    assert!(!HttpAuthority::for_endpoint("invalid").accepts(&request("localhost:9191")));
    for invalid in ["localhost:invalid", "localhost:+80", "localhost:"] {
        assert!(!HttpAuthority::for_endpoint("http://localhost").accepts(&request(invalid)));
    }
}

fn principal_endpoint(
    url: impl Into<String>,
    identity: &PrincipalIdentity,
) -> gents_store::config_client::GraphqlEndpoint {
    gents_store::config_client::GraphqlEndpoint::as_principal(url, identity.did())
        .with_client_signing_capability(
            gents_store::config_client::ClientSigningCapability::from_ed25519_key(
                identity.private_key_bytes(),
            )
            .unwrap(),
        )
        .unwrap()
}

struct Fixture {
    _temp: tempfile::TempDir,
    _server: nuclei::Task<()>,
    owner: PrincipalIdentity,
    other: PrincipalIdentity,
    admin: PrincipalIdentity,
    endpoint: String,
    client: net::http::Client,
    queries: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    query_bearers: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    status_requests: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

fn runtime_routes(endpoint: &str, owner: &PrincipalIdentity) -> axum::Router {
    let (runtime, observation) = crate::http::router::empty_activation_state();
    crate::http::runtime_contract_router(
        crate::http::router::RouterIdentity {
            advertised_graphql: None,
            graphql: format!("{endpoint}/api/v0/graphql"),
            p2p_graphql: gents_store::config_client::GraphqlEndpoint::as_principal(
                format!("{endpoint}/api/v0/graphql"),
                owner.did(),
            )
            .with_client_signing_capability(
                gents_store::config_client::ClientSigningCapability::from_ed25519_key(
                    owner.private_key_bytes(),
                )
                .unwrap(),
            )
            .unwrap(),
            node_name: "test-runtime".into(),
            node_did: owner.did().into(),
            node_identity: Some(std::sync::Arc::new(owner.clone())),
            document_acp: Default::default(),
        },
        crate::http::router::ToolSurface {
            tool_ceiling: "readwrite".into(),
            tool_root: Ok(Some("/private/operator/workspace".into())),
            cli_tools: Vec::new(),
            home: Some("/private/operator/home".into()),
            store_dir: None,
            mcp: None,
        },
        crate::http::router::EnrollmentHandles {
            offer_issuer: crate::http::enrollment::empty_issuer_handle(),
            decisions: crate::http::enrollment::empty_decision_service_handle(),
            p2p_admission: None,
        },
        crate::http::router::RuntimeActivation {
            runtime,
            observation,
            replicated_schema: Default::default(),
            serve_lifecycle: Default::default(),
        },
        None,
        16,
    )
    .contract
    .merge(gents_store::config_client::OwnerStagedRoute::new().router())
}

impl Fixture {
    async fn start() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let owner_paths = DesktopPaths::from_root(temp.path().join("owner"));
        let other_paths = DesktopPaths::from_root(temp.path().join("other"));
        // The admin is the CLI client key under `Fixture::desktop`, as
        // provisioning makes it for a desktop-created home.
        let admin_paths = DesktopPaths::from_root(temp.path().join("desktop")).cli_client();
        owner_paths.ensure_root_dirs().await.unwrap();
        other_paths.ensure_root_dirs().await.unwrap();
        admin_paths.ensure_root_dirs().await.unwrap();
        let owner = PrincipalIdentity::load_or_create(&owner_paths)
            .await
            .unwrap();
        let other = PrincipalIdentity::load_or_create(&other_paths)
            .await
            .unwrap();
        let admin = PrincipalIdentity::load_or_create(&admin_paths)
            .await
            .unwrap();
        let (listener, addr) = gents_store::http_server::bind_loopback().await.unwrap();
        let endpoint = format!("http://{addr}");
        let router = runtime_routes(&endpoint, &owner);
        let queries = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed_queries = queries.clone();
        let query_bearers = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let observed_bearers = query_bearers.clone();
        let admin_did = admin.did().to_owned();
        // Every database exchange is observed with its bearer: a read-only
        // transaction's begin, its queries and its end, and a plain query.
        let database = move |body: Value| {
            let queries = observed_queries.clone();
            let bearers = observed_bearers.clone();
            move |headers: axum::http::HeaderMap| {
                let (queries, bearers, body) = (queries.clone(), bearers.clone(), body.clone());
                async move {
                    queries.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if let Some(bearer) = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|value| value.to_str().ok())
                    {
                        bearers.lock().unwrap().push(bearer.to_owned());
                    }
                    axum::Json(body)
                }
            }
        };
        let router = router
            .merge(
                axum::Router::new()
                    .route(
                        "/api/v0/graphql",
                        axum::routing::post(database(serde_json::json!({ "data": {} }))),
                    )
                    .route(
                        "/api/v0/tx",
                        axum::routing::post(database(serde_json::json!({ "id": "status" }))),
                    )
                    .route(
                        "/api/v0/tx/{id}",
                        axum::routing::post(database(serde_json::json!({})))
                            .delete(database(serde_json::json!({}))),
                    ),
            )
            // Native NAC's explanation to the subject itself; only the
            // fixture admin holds the `admin` relation.
            .merge(axum::Router::new().route(
                "/api/v0/acp/node/explain",
                axum::routing::get(
                    move |query: axum::extract::Query<rapidhash::RapidHashMap<String, String>>| {
                        let admin_did = admin_did.clone();
                        async move {
                            let grants = if query.get("subject") == Some(&admin_did) {
                                vec![acp::nac::PermissionProvenance {
                                    permission: acp::nac::NodePermission::NacStatus,
                                    via: acp::nac::PermissionVia::Admin,
                                }]
                            } else {
                                Vec::new()
                            };
                            axum::Json(grants)
                        }
                    },
                ),
            ));
        let status_requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed_status = status_requests.clone();
        let router = router.layer(axum::middleware::from_fn(
            move |request: Request, next: axum::middleware::Next| {
                let observed_status = observed_status.clone();
                async move {
                    let status = request.uri().path() == "/status";
                    if status {
                        observed_status.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    let response = next.run(request).await;
                    if !status {
                        return response;
                    }
                    let (mut parts, body) = response.into_parts();
                    parts.headers.remove(header::CONTENT_LENGTH);
                    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
                    let mut body: Value = serde_json::from_slice(&bytes).unwrap();
                    body[gents_protocol::client_authentication::STATUS_FIELD] =
                        serde_json::to_value(
                            gents_protocol::client_authentication::ClientAuthentication::Local,
                        )
                        .unwrap();
                    axum::response::Response::from_parts(
                        parts,
                        Body::from(serde_json::to_vec(&body).unwrap()),
                    )
                }
            },
        ));
        let router = HttpAuthority::for_endpoint(&endpoint).wrap(router);
        let server = gents_store::test_support::spawn_test_router_on(listener, router);
        Self {
            _temp: temp,
            _server: server,
            owner,
            other,
            admin,
            endpoint,
            client: gents_protocol::graphql::http_client_builder()
                .unwrap()
                .no_proxy()
                .build()
                .unwrap(),
            queries,
            query_bearers,
            status_requests,
        }
    }

    fn get(&self, path: &str) -> net::http::RequestBuilder {
        self.client.get(format!("{}{path}", self.endpoint))
    }

    fn desktop(&self) -> DesktopPaths {
        DesktopPaths::from_root(self._temp.path().join("desktop"))
    }
}

#[nuclei::test]
async fn startup_gate_blocks_concurrent_client_operations_until_owner_bootstrap_finishes() {
    use axum::{
        routing::{get, post},
        Router,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    let ready = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let (listener, addr) = gents_store::http_server::bind_loopback().await.unwrap();
    let endpoint = format!("http://{addr}");
    let router = Router::new()
        .route("/private-bind-probe", get(|| async { "probe" }))
        .route(
            "/api/v0/graphql",
            post(move || {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    "ok"
                }
            }),
        );
    let router = HttpAuthority::for_endpoint(&endpoint)
        .with_startup_gate(ready.clone(), "/private-bind-probe".into())
        .wrap(router);
    let _server = gents_store::test_support::spawn_test_router_on(listener, router);
    let client = net::http::Client::new(gents_store::test_support::test_edge());
    assert_eq!(
        client
            .get(format!("{endpoint}/private-bind-probe"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let mut pending = nuclei::task::JoinSet::new();
    for _ in 0..16 {
        let client = client.clone();
        let url = format!("{endpoint}/api/v0/graphql");
        pending.spawn(async move { client.post(url).send().await.unwrap().status() });
    }
    while let Some(response) = pending.join_next().await {
        assert_eq!(response.unwrap(), StatusCode::SERVICE_UNAVAILABLE);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    ready.store(true, Ordering::Release);
    assert_eq!(
        client
            .post(format!("{endpoint}/api/v0/graphql"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[nuclei::test]
async fn complete_http_router_refuses_foreign_hosts_and_preserves_operator_authorization() {
    let directory = tempfile::tempdir().unwrap();
    let paths = DesktopPaths::from_root(directory.path().join("operator"));
    paths.ensure_root_dirs().await.unwrap();
    let owner = PrincipalIdentity::load_or_create(&paths).await.unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let endpoint = format!("http://{address}");
    let ready = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let config = HttpAuthority::for_endpoint(&endpoint)
        .with_startup_gate(ready.clone(), "/private-bind-probe".into())
        .protect_http(
            gents::defra_node::HttpConfig::with_listener(listener)
                .unwrap()
                .with_authenticated_routes(runtime_routes(&endpoint, &owner)),
        );
    let node = gents::defra_node::Node::builder()
        .with_signing_key(gents::defra_node::SigningKey::Ed25519(
            owner.private_key_bytes().to_vec(),
        ))
        .with_node_acp_enabled()
        .with_http(config)
        .build()
        .await
        .unwrap();
    let client = gents_protocol::graphql::http_client_builder()
        .unwrap()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .unwrap();

    for path in ["/api/v0/graphql", "/api/v0/collections", "/status"] {
        assert_eq!(
            client
                .get(format!("{endpoint}{path}"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
    ready.store(true, std::sync::atomic::Ordering::Release);

    for path in [
        "/health-check",
        "/api/v0/version",
        "/api/v1/version/",
        "/api/v0/graphql",
        "/api/v0/schema",
        "/api/v0/collections",
        "/api/v0/p2p/info",
        "/version",
        "/status",
        "/self",
        "/sessions",
        "/missing/",
    ] {
        for method in [net::http::Method::GET, net::http::Method::POST] {
            let response = client
                .request(method.clone(), format!("{endpoint}{path}"))
                .header(header::HOST, "attacker.example:9191")
                .send()
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::MISDIRECTED_REQUEST,
                "{method} {path}"
            );
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                "no-store",
                "{method} {path}"
            );
        }
    }

    for (path, expected) in [
        ("/health-check", StatusCode::OK),
        ("/api/v0/version", StatusCode::OK),
        ("/api/v1/version/", StatusCode::OK),
        ("/version", StatusCode::OK),
        ("/missing/", StatusCode::NOT_FOUND),
        ("/sessions", StatusCode::UNAUTHORIZED),
    ] {
        let response = client
            .get(format!("{endpoint}{path}"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), expected, "{path}");
    }
    let response = principal_endpoint(format!("{endpoint}/api/v0/graphql"), &owner)
        .authorize_runtime(client.get(format!("{endpoint}/api/v0/collections")))
        .await
        .unwrap()
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    node.shutdown().await.expect("node shutdown");
}

async fn observe_http_access(
    f: &Fixture,
    authority_matches: bool,
    surface: &str,
    identity_name: &str,
) -> (String, Option<String>) {
    let path = match surface {
        "bootstrap" => "/status",
        "operator" => "/activation",
        "snapshot" => "/fleet/slots",
        _ => panic!("unknown surface"),
    };
    let mut request = f.get(path);
    let identity = match identity_name {
        "operator" => Some(&f.owner),
        "other" => Some(&f.other),
        "admin" => Some(&f.admin),
        "anonymous" => None,
        _ => panic!("unknown identity"),
    };
    let mut bearer = None;
    if let Some(identity) = identity {
        let authorization = principal_endpoint(format!("{}/api/v0/graphql", f.endpoint), identity)
            .runtime_authorization()
            .await
            .unwrap()
            .unwrap();
        request = request.header(header::AUTHORIZATION, &authorization);
        bearer = Some(authorization);
    }
    f.query_bearers.lock().unwrap().clear();
    if !authority_matches {
        request = request.header(header::HOST, "attacker.example:9191");
    }
    let queries_before = f.queries.load(std::sync::atomic::Ordering::SeqCst);
    let response = request.send().await.unwrap();
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let status = response.status();
    let www_authenticate = response
        .headers()
        .get(header::WWW_AUTHENTICATE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let bearers = f.query_bearers.lock().unwrap().clone();
    let queries_after = f.queries.load(std::sync::atomic::Ordering::SeqCst);
    if path == "/fleet/slots" {
        let decision = match status {
            StatusCode::MISDIRECTED_REQUEST => "misdirected",
            StatusCode::UNAUTHORIZED => {
                assert_eq!(www_authenticate.as_deref(), Some("Bearer"));
                "unauthorized"
            }
            StatusCode::FORBIDDEN => "forbidden",
            StatusCode::OK => "operator",
            other => panic!("unexpected /fleet/slots status {other}"),
        };
        let reads_as = if decision == "operator" {
            assert!(!bearers.is_empty(), "the slot snapshot is read");
            assert!(
                bearers.iter().all(|seen| Some(seen) == bearer.as_ref()),
                "the slot snapshot reads as its caller {identity_name}: {bearers:?}"
            );
            Some(identity_name.to_owned())
        } else {
            assert!(bearers.is_empty(), "refused snapshots read nothing");
            assert_eq!(
                queries_after, queries_before,
                "refused snapshots must not query as the node"
            );
            None
        };
        (decision.to_owned(), reads_as)
    } else {
        let body: Value = response.json().await.unwrap();
        let decision = match status {
            StatusCode::MISDIRECTED_REQUEST => "misdirected",
            StatusCode::UNAUTHORIZED => {
                assert_eq!(www_authenticate.as_deref(), Some("Bearer"));
                assert_eq!(body["error"], "Runtime operator authorization is required.");
                "unauthorized"
            }
            StatusCode::FORBIDDEN => "forbidden",
            StatusCode::SERVICE_UNAVAILABLE if path == "/activation" => "operator",
            StatusCode::OK if path == "/status" && body.get("home").is_some() => "operator",
            StatusCode::OK if path == "/status" => "bootstrap",
            other => panic!("unexpected {path} status {other}: {body}"),
        };
        let reads_as = if decision == "operator" && path == "/status" {
            assert_eq!(body["home"], "/private/operator/home");
            assert_eq!(body["tool_root"], "/private/operator/workspace");
            assert!(!bearers.is_empty(), "private status reads the node's data");
            assert!(
                bearers.iter().all(|seen| Some(seen) == bearer.as_ref()),
                "private status reads as its caller {identity_name}: {bearers:?}"
            );
            Some(identity_name.to_owned())
        } else {
            if decision != "operator" {
                assert_eq!(
                    queries_after, queries_before,
                    "refused and bootstrap requests must not query as the node"
                );
            }
            if decision == "bootstrap" {
                assert_eq!(body["node_did"], f.owner.did());
                assert!(body.get("enrollment").is_some());
                assert!(body
                    .get(gents_protocol::serve_lifecycle::STATUS_LIFECYCLE_FIELD)
                    .is_some());
                for key in [
                    "ok",
                    "status",
                    "home",
                    "tool_root",
                    "tool_root_error",
                    "cli_tools",
                    "agents",
                    "backends",
                    "runtimes",
                    "context",
                    "context_budget",
                    "p2p",
                    "error",
                ] {
                    assert!(body.get(key).is_none(), "private bootstrap field: {key}");
                }
            }
            None
        };
        (decision.to_owned(), reads_as)
    }
}

#[nuclei::test]
async fn generated_http_access_cases_bind_real_bearers_and_router_dispatch() {
    gents_lean_vocab::snapshot().await;
    let f = Fixture::start().await;
    for case in gents_lean_vocab::families::http_access_decision::cases() {
        let (decision, _) = observe_http_access(
            &f,
            case.input.authority_matches,
            &case.input.surface,
            &case.input.identity,
        )
        .await;
        case.check(decision);
    }
    for case in gents_lean_vocab::families::http_access_read_principal::cases() {
        let (_, reads_as) = observe_http_access(
            &f,
            case.input.authority_matches,
            &case.input.surface,
            &case.input.identity,
        )
        .await;
        case.check(reads_as);
    }
}

#[nuclei::test]
async fn runtime_http_routes_enforce_authentication_and_host_authority() {
    let f = Fixture::start().await;
    let authorization = principal_endpoint(format!("{}/api/v0/graphql", f.endpoint), &f.other)
        .runtime_authorization()
        .await
        .unwrap()
        .unwrap();
    for path in [
        "/self",
        "/sessions",
        "/fleet",
        "/fleet/slots",
        "/mcp/pool",
        "/healthz",
        "/metrics",
        "/activation",
        "/identity/decide",
        "/packs/ux/watch",
    ] {
        for foreign in [false, true] {
            let mut request = if path == "/identity/decide" {
                f.client.post(format!("{}{path}", f.endpoint)).json(&serde_json::json!({ "actor": "untrusted", "permission": "read", "resource": "policy/row/document" }))
            } else if path == "/packs/ux/watch" {
                f.client
                    .post(format!("{}{path}", f.endpoint))
                    .json(&serde_json::json!({"ux":"x", "nodeDid":"x", "surface":"x", "tool":"x"}))
            } else {
                f.get(path)
            };
            if foreign {
                request = request.header(header::AUTHORIZATION, &authorization);
            }
            let response = request.send().await.unwrap();
            assert_eq!(
                response.status(),
                if foreign {
                    StatusCode::FORBIDDEN
                } else {
                    StatusCode::UNAUTHORIZED
                },
                "{path}"
            );
        }
    }
    let invalid = f
        .get("/sessions")
        .bearer_auth("invalid")
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), StatusCode::FORBIDDEN);

    let plugin_path = format!(
        "{}?plugin=acme/tool",
        gents_pack::pack::plugin_wire::PLUGIN_RECORD_PATH
    );
    assert_eq!(
        f.get(&plugin_path).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        f.get(&plugin_path)
            .header(header::AUTHORIZATION, &authorization)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    for path in [
        "/version",
        "/status",
        "/healthz",
        "/metrics",
        "/self",
        "/sessions",
        "/fleet",
        "/fleet/slots",
        "/mcp/pool",
        "/activation",
        "/identity/decide",
        gents_protocol::agent_identity::AGENT_IDENTITY_PATH,
        "/enrollment/decisions",
        "/enrollment/pending",
        "/accounts/usage/read",
        gents_protocol::owner_staged::OWNER_STAGED_PATH,
        gents_protocol::serve_lifecycle::control::RUNTIME_CONTROL_PATH,
        gents_protocol::operations::p2p::PEER_REGISTRY_REGISTER_PATH,
        gents_protocol::operations::p2p::PEER_REGISTRY_DEREGISTER_PATH,
        gents_observe::client_inference::INFERENCE_SETTINGS_PATH,
        gents_protocol::file_inventory::FILE_INVENTORY_OPERATOR_PATH,
        gents_pack::pack::plugin_wire::PLUGIN_RECORD_PATH,
    ] {
        let response = f
            .get(path)
            .header(header::HOST, "attacker.example")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::MISDIRECTED_REQUEST, "{path}");
    }

    let response = f
        .client
        .post(format!("{}/packs/install", f.endpoint))
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let identity_url = format!(
        "{}{}",
        f.endpoint,
        gents_protocol::agent_identity::AGENT_IDENTITY_PATH
    );
    let unsigned = f
        .client
        .post(&identity_url)
        .json(&serde_json::json!({"node_did": f.owner.did()}))
        .send()
        .await
        .unwrap();
    assert_eq!(unsigned.status(), StatusCode::UNAUTHORIZED);
    let endpoint = principal_endpoint(format!("{}/api/v0/graphql", f.endpoint), &f.owner);
    let response = endpoint
        .authorize_runtime(
            f.client
                .post(&identity_url)
                .json(&serde_json::json!({"node_did": "different-node"})),
        )
        .await
        .unwrap()
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(f.queries.load(std::sync::atomic::Ordering::SeqCst), 0);
}

/// The desktop's managed-runtime status check reads as the User through the
/// client-signed endpoint. It never loads the hosted runtime's node key, and
/// without a User signer it sends nothing rather than reading anonymously.
#[nuclei::test]
async fn managed_readiness_status_reads_as_the_user_never_the_node_key() {
    use gents_observe::client_runtime::{fetch_hosted_runtime_status, HostedRuntimeStatusError};
    use identity::Identity as _;
    let f = Fixture::start().await;
    // A home whose init.json names a node key: reading status must not open it.
    let home = f._temp.path().join("runtime-home");
    std::fs::create_dir_all(&home).unwrap();
    let graphql = format!("{}/api/v0/graphql", f.endpoint);
    std::fs::write(
        home.join("runtime.json"),
        serde_json::json!({
            "node_name":"test-runtime", "node_did": f.owner.did(), "graphql":graphql,
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        home.join("init.json"),
        serde_json::json!({
            "node_name":"test-runtime", "node_did": f.owner.did(),
            "key_path": home.join("missing-node.key"),
        })
        .to_string(),
    )
    .unwrap();
    let mut record = gents_protocol::runtime_connection::RuntimeConnection {
        label: ("Local").to_string(),
        node_did: (f.owner.did()).to_string(),
        graphql: graphql.to_string(),
        local_node_home: None,
        access_request: None,
        access_state: None,
    };
    record.local_node_home = Some(home.to_string_lossy().into_owned());
    let public = gents_store::runtime_status::fetch_runtime_connection_payload(&format!(
        "{}/status",
        f.endpoint
    ))
    .await
    .unwrap();
    assert!(public.get("tool_root").is_none());
    let calls = f.status_requests.load(std::sync::atomic::Ordering::SeqCst);

    let error = fetch_hosted_runtime_status(&record, None)
        .await
        .expect_err("no User signer means no status read");
    assert!(
        matches!(error, HostedRuntimeStatusError::NoUserSigner),
        "{error:#}"
    );
    assert_eq!(
        f.status_requests.load(std::sync::atomic::Ordering::SeqCst),
        calls,
        "an unsigned private status read is never sent"
    );

    let user = gents_store::config_client::ClientSigningCapability::from_ed25519_key(
        f.admin.private_key_bytes(),
    )
    .unwrap();
    f.query_bearers.lock().unwrap().clear();
    let private = fetch_hosted_runtime_status(&record, Some(&user))
        .await
        .unwrap()
        .expect("a local runtime record has a status endpoint");
    assert_eq!(private["tool_root"], "/private/operator/workspace");
    let bearers = f.query_bearers.lock().unwrap().clone();
    assert!(!bearers.is_empty(), "private status reads the node's data");
    for bearer in bearers {
        let token = bearer.strip_prefix("Bearer ").unwrap();
        assert_eq!(
            identity::from_token(token.as_bytes())
                .unwrap()
                .did()
                .unwrap()
                .to_string(),
            f.admin.did(),
            "private status reads as the User, not the node"
        );
    }
}

#[nuclei::test]
async fn hosted_status_reader_uses_the_home_admin_independently_of_saved_access_state() {
    use gents_observe::client_runtime::{fetch_hosted_runtime_status, hosted_status_signer};
    use gents_store::identity::NodeIdentity as _;
    let f = Fixture::start().await;
    let desktop = f.desktop();
    let node_did = f.owner.did().to_owned();
    let graphql = format!("{}/api/v0/graphql", f.endpoint);
    let record = gents_protocol::runtime_connection::RuntimeConnection {
        label: ("Local").to_string(),
        node_did: node_did.to_string(),
        graphql: graphql.to_string(),
        local_node_home: None,
        access_request: None,
        access_state: None,
    };

    // Fresh home: no desktop key yet, nothing enrolled.
    assert!(!desktop.identity_key_path().exists());
    let fresh = hosted_status_signer(None, &desktop, None)
        .await
        .expect("the provisioned CLI admin signs the fresh-home read");
    assert_eq!(fresh.did(), f.admin.did());
    let private = fetch_hosted_runtime_status(&record, Some(&fresh))
        .await
        .unwrap()
        .expect("a local runtime record has a status endpoint");
    assert_eq!(private["tool_root"], "/private/operator/workspace");

    // Crash gap: the desktop key exists and the client runs, but pairing
    // never completed, so the desktop key is not this home's admin yet.
    let desktop_user = PrincipalIdentity::load_or_create(&desktop).await.unwrap();
    let running = desktop_user.client_signing_capability().unwrap();
    let unpaired = hosted_status_signer(None, &desktop, Some(running.clone()))
        .await
        .unwrap();
    assert_eq!(unpaired.did(), f.admin.did());
    let private = fetch_hosted_runtime_status(&record, Some(&unpaired))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(private["tool_root"], "/private/operator/workspace");

    let other_node = hosted_status_signer(None, &desktop, Some(running.clone()))
        .await
        .unwrap();
    assert_eq!(other_node.did(), f.admin.did(), "enrollment is per Node");
    let chosen = hosted_status_signer(None, &desktop, Some(running.clone()))
        .await
        .unwrap();
    assert_eq!(chosen.did(), f.admin.did());
    let stored = hosted_status_signer(None, &desktop, None).await.unwrap();
    assert_eq!(stored.did(), f.admin.did());
    let private = fetch_hosted_runtime_status(&record, Some(&chosen))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(private["node_did"], node_did.as_str());
    assert_eq!(private["tool_root"], "/private/operator/workspace");
    assert_eq!(private["home"], "/private/operator/home");

    // Recorded client_identity: a home that records Desktop's root picks Desktop's
    // principal (reusing `running` only when its DID matches on-disk) and never
    // falls back to a stale desktop/cli key when the recorded key is missing.
    let desktop_home = f._temp.path().join("desktop-owned-home");
    std::fs::create_dir_all(&desktop_home).unwrap();
    std::fs::write(
        desktop_home.join("init.json"),
        serde_json::json!({ "client_identity": desktop.root() }).to_string(),
    )
    .unwrap();
    let matched_running =
        hosted_status_signer(Some(&desktop_home), &desktop, Some(running.clone()))
            .await
            .unwrap();
    assert_eq!(matched_running.did(), desktop_user.did());
    let wrong_running = f.other.client_signing_capability().unwrap();
    let replaced = hosted_status_signer(Some(&desktop_home), &desktop, Some(wrong_running))
        .await
        .unwrap();
    assert_eq!(
        replaced.did(),
        desktop_user.did(),
        "running signer is reused only when its DID matches the recorded on-disk principal"
    );
    let missing_home = f._temp.path().join("missing-recorded-home");
    std::fs::create_dir_all(&missing_home).unwrap();
    std::fs::write(
        missing_home.join("init.json"),
        serde_json::json!({ "client_identity": f._temp.path().join("deleted-desktop") })
            .to_string(),
    )
    .unwrap();
    assert!(
        hosted_status_signer(Some(&missing_home), &desktop, Some(running.clone()))
            .await
            .is_none(),
        "missing recorded key must return None rather than falling back to stale desktop/cli"
    );

    let orphan = DesktopPaths::from_root(f._temp.path().join("orphan"));
    orphan.ensure_root_dirs().await.unwrap();
    let orphan_user = PrincipalIdentity::load_or_create(&orphan).await.unwrap();
    assert!(!orphan.cli_client().identity_key_path().exists());
    let orphan_running = hosted_status_signer(None, &orphan, Some(running))
        .await
        .unwrap();
    assert_eq!(orphan_running.did(), desktop_user.did());
    let fallback = hosted_status_signer(None, &orphan, None).await.unwrap();
    assert_eq!(fallback.did(), orphan_user.did());
    let public = fetch_hosted_runtime_status(&record, Some(&fallback))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(public["node_did"], node_did.as_str());
    for key in ["tool_root", "home"] {
        assert!(
            public.get(key).is_none(),
            "a key that is not the home's admin reads only the public body: {key}"
        );
    }
}

#[test]
fn advertised_authority_is_explicit_and_does_not_trust_forwarded_headers() {
    let authority = HttpAuthority::for_endpoint("http://0.0.0.0:9191/api/v0/graphql")
        .with_advertised_endpoint(Some("https://runtime.example:8443/api/v0/graphql"));
    assert!(authority.accepts(&request("runtime.example:8443")));
    assert!(authority.accepts(&request("localhost:9191")));
    assert!(!authority.accepts(&request("runtime.example:9191")));
    let mut foreign = request("attacker.example:8443");
    foreign.headers_mut().insert(
        "x-forwarded-host",
        header::HeaderValue::from_static("runtime.example:8443"),
    );
    assert!(!authority.accepts(&foreign));
}

#[nuclei::test]
async fn p2p_registry_http_endpoints_register_update_and_deregister_for_admin_clients(
) -> anyhow::Result<()> {
    use gents_protocol::operations::p2p::{
        RegistryDeregistration, RegistryRegistration, PEER_REGISTRY_DEREGISTER_PATH,
        PEER_REGISTRY_REGISTER_PATH,
    };
    use gents_store::config_client::ConfigAccess;
    use gents_store::node_scope::ContextCalls as _;

    let directory = tempfile::tempdir()?;
    let owner_paths = DesktopPaths::from_root(directory.path().join("owner"));
    let admin_paths = DesktopPaths::from_root(directory.path().join("admin"));
    let other_paths = DesktopPaths::from_root(directory.path().join("other"));
    owner_paths.ensure_root_dirs().await?;
    admin_paths.ensure_root_dirs().await?;
    other_paths.ensure_root_dirs().await?;
    let owner = PrincipalIdentity::load_or_create(&owner_paths).await?;
    let admin = PrincipalIdentity::load_or_create(&admin_paths).await?;
    let other = PrincipalIdentity::load_or_create(&other_paths).await?;

    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let endpoint = format!("http://{address}");
    let graphql_url = format!("{endpoint}/api/v0/graphql");
    let (runtime, observation) = crate::http::router::empty_activation_state();
    let routers = crate::http::runtime_contract_router(
        crate::http::router::RouterIdentity {
            advertised_graphql: None,
            graphql: graphql_url.clone(),
            p2p_graphql: principal_endpoint(graphql_url.clone(), &owner),
            node_name: "test-runtime".into(),
            node_did: owner.did().into(),
            node_identity: Some(Arc::new(owner.clone())),
            document_acp: Default::default(),
        },
        crate::http::router::ToolSurface {
            tool_ceiling: "readwrite".into(),
            tool_root: Ok(None),
            cli_tools: Vec::new(),
            home: None,
            store_dir: None,
            mcp: None,
        },
        crate::http::router::EnrollmentHandles {
            offer_issuer: crate::http::enrollment::empty_issuer_handle(),
            decisions: crate::http::enrollment::empty_decision_service_handle(),
            p2p_admission: None,
        },
        crate::http::router::RuntimeActivation {
            runtime,
            observation,
            replicated_schema: Default::default(),
            serve_lifecycle: Default::default(),
        },
        None,
        16,
    );
    let observation_node = routers.scrape_state.observation_node.clone();
    let config = HttpAuthority::for_endpoint(&endpoint).protect_http(
        gents::defra_node::HttpConfig::with_listener(listener)?
            .with_authenticated_routes(routers.contract),
    );
    let node = Arc::new(
        gents::defra_node::Node::builder()
            .with_signing_key(gents::defra_node::SigningKey::Ed25519(
                owner.private_key_bytes().to_vec(),
            ))
            .with_node_acp_enabled()
            .with_http(config)
            .build()
            .await?,
    );
    let _ = observation_node.set(Arc::clone(&node));

    let node_context =
        defra_core::RequestContext::default().with_identity(Some(owner.did().to_owned()));
    node.add_dac_policy_with_counter_as(
        &node_context,
        gents_protocol::schemas::AGENT_OWNERSHIP_POLICY,
        0,
    )
    .await?;
    let ids = gents_protocol::schemas::HomePolicyIds::node_store();
    for schema in [
        gents_protocol::schemas::NODE,
        gents_protocol::schemas::PEER_REGISTRY,
    ] {
        node.add_collection(&ids.render(schema)).await?;
    }
    let owner_local = ConfigAccess::local_as(Arc::clone(&node), identity::Did::new(owner.did())?);
    owner_local
        .grant_node_admin(&identity::Did::new(admin.did())?)
        .await?;

    let client_access = ConfigAccess::Graphql(
        principal_endpoint(graphql_url.clone(), &admin).with_client_signed_agent_creates(),
    );
    let owner_access = ConfigAccess::Graphql(
        principal_endpoint(graphql_url.clone(), &owner).with_client_signed_agent_creates(),
    );
    let other_access = ConfigAccess::Graphql(
        principal_endpoint(graphql_url.clone(), &other).with_client_signed_agent_creates(),
    );
    let hybrid_admin_access =
        ConfigAccess::local_as(Arc::clone(&node), identity::Did::new(admin.did())?)
            .with_client_signed_writes_through(
                principal_endpoint(graphql_url.clone(), &admin).with_client_signed_agent_creates(),
            )?;

    let peer_id = "12D3KooWTestRegistryPeerHttp0001".to_owned();
    let listen_address = format!("/ip4/127.0.0.1/tcp/4001/p2p/{peer_id}");
    let now = chrono::Utc::now();
    let registration = RegistryRegistration {
        peer_id: Some(peer_id.clone()),
        node_did: owner.did().to_owned(),
        listen_addresses: vec![listen_address.clone()],
        display_name: Some(" Studio ".to_owned()),
        templates: vec!["machine".to_owned(), "machine".to_owned()],
        network_id: Some("abc-mesh".to_owned()),
    };
    let deregistration = RegistryDeregistration {
        peer_id: peer_id.clone(),
        node_did: Some(owner.did().to_owned()),
    };

    let http = gents_protocol::graphql::http_client_builder()?
        .no_proxy()
        .build()?;
    let admin_ep = principal_endpoint(graphql_url.clone(), &admin);
    let other_ep = principal_endpoint(graphql_url.clone(), &other);

    // Host authority rejects foreign Host headers on POST for both endpoints.
    for path in [PEER_REGISTRY_REGISTER_PATH, PEER_REGISTRY_DEREGISTER_PATH] {
        let misdirected = http
            .post(format!("{endpoint}{path}"))
            .header(header::HOST, "attacker.example:9191")
            .json(&serde_json::json!({}))
            .send()
            .await?;
        assert_eq!(
            misdirected.status(),
            StatusCode::MISDIRECTED_REQUEST,
            "{path}"
        );
        assert_eq!(misdirected.headers()[header::CACHE_CONTROL], "no-store");
    }

    // Unauthenticated callers are refused with 401 and no-store.
    let unauth_register = http
        .post(format!("{endpoint}{PEER_REGISTRY_REGISTER_PATH}"))
        .json(&registration)
        .send()
        .await?;
    assert_eq!(unauth_register.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(unauth_register.headers()[header::CACHE_CONTROL], "no-store");
    let unauth_deregister = http
        .post(format!("{endpoint}{PEER_REGISTRY_DEREGISTER_PATH}"))
        .json(&deregistration)
        .send()
        .await?;
    assert_eq!(unauth_deregister.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        unauth_deregister.headers()[header::CACHE_CONTROL],
        "no-store"
    );

    // Authenticated non-admin callers are refused with 403 on BOTH endpoints.
    let non_admin_register_http = other_ep
        .authorize_runtime(
            http.post(format!("{endpoint}{PEER_REGISTRY_REGISTER_PATH}"))
                .json(&registration),
        )
        .await?
        .send()
        .await?;
    assert_eq!(non_admin_register_http.status(), StatusCode::FORBIDDEN);
    let non_admin_deregister_http = other_ep
        .authorize_runtime(
            http.post(format!("{endpoint}{PEER_REGISTRY_DEREGISTER_PATH}"))
                .json(&deregistration),
        )
        .await?
        .send()
        .await?;
    assert_eq!(non_admin_deregister_http.status(), StatusCode::FORBIDDEN);

    let non_admin_register_err =
        gents_p2p::operations::registry::register_self(&other_access, &registration, now)
            .await
            .expect_err("non-admin register must be refused");
    assert!(
        non_admin_register_err.to_string().contains("403"),
        "expected HTTP 403 detail, got: {non_admin_register_err}"
    );
    let non_admin_deregister_err =
        gents_p2p::operations::registry::deregister_self(&other_access, Some(&peer_id))
            .await
            .expect_err("non-admin deregister must be refused");
    assert!(
        non_admin_deregister_err.to_string().contains("403"),
        "expected HTTP 403 detail, got: {non_admin_deregister_err}"
    );

    // Mismatched node_did is refused with 400 on BOTH endpoints.
    let mismatched_register_err = gents_p2p::operations::registry::register_self(
        &client_access,
        &RegistryRegistration {
            node_did: other.did().to_owned(),
            ..registration.clone()
        },
        now,
    )
    .await
    .expect_err("mismatched node_did register must be refused");
    assert!(
        mismatched_register_err.to_string().contains("400"),
        "expected HTTP 400 detail, got: {mismatched_register_err}"
    );
    let mismatched_deregister_err = gents_p2p::operations::registry::deregister_self_for_node(
        &client_access,
        Some(&peer_id),
        other.did(),
    )
    .await
    .expect_err("mismatched node_did deregister must be refused");
    assert!(
        mismatched_deregister_err.to_string().contains("400"),
        "expected HTTP 400 detail, got: {mismatched_deregister_err}"
    );

    // Wire validation: unknown fields -> 422, missing peer_id / unknown template -> 400.
    let unknown_field = admin_ep
        .authorize_runtime(
            http.post(format!("{endpoint}{PEER_REGISTRY_REGISTER_PATH}"))
                .json(&serde_json::json!({
                    "node_did": owner.did(),
                    "unexpected": true
                })),
        )
        .await?
        .send()
        .await?;
    assert_eq!(unknown_field.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let missing_peer_id = admin_ep
        .authorize_runtime(
            http.post(format!("{endpoint}{PEER_REGISTRY_REGISTER_PATH}"))
                .json(&serde_json::json!({ "node_did": owner.did() })),
        )
        .await?
        .send()
        .await?;
    assert_eq!(missing_peer_id.status(), StatusCode::BAD_REQUEST);
    let unknown_template = admin_ep
        .authorize_runtime(
            http.post(format!("{endpoint}{PEER_REGISTRY_REGISTER_PATH}"))
                .json(&serde_json::json!({
                    "peer_id": peer_id,
                    "node_did": owner.did(),
                    "templates": ["nonexistent-template"]
                })),
        )
        .await?
        .send()
        .await?;
    assert_eq!(unknown_template.status(), StatusCode::BAD_REQUEST);

    // Served-node caller (`owner`) can register over HTTP.
    let owner_registered =
        gents_p2p::operations::registry::register_self(&owner_access, &registration, now).await?;
    assert_eq!(owner_registered.peer_id, peer_id);

    // Admin client registers, lists, updates in place, and hybrid local+HTTP access works too.
    let registered =
        gents_p2p::operations::registry::register_self(&client_access, &registration, now).await?;
    assert_eq!(registered.peer_id, peer_id);
    assert_eq!(registered.node_did, owner.did());
    assert_eq!(registered.display_name.as_deref(), Some("Studio"));
    assert_eq!(registered.templates, ["machine"]);
    assert_eq!(registered.network_id, "abc-mesh");
    assert_eq!(registered.addresses, std::slice::from_ref(&listen_address));

    let peers = gents_p2p::operations::registry::list_registered_peers(&client_access, now).await?;
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0].peer_id, peer_id);
    assert_eq!(peers[0].display_name.as_deref(), Some("Studio"));
    assert_eq!(peers[0].network_id, "abc-mesh");
    assert!(peers[0].online);

    let updated_registration = RegistryRegistration {
        display_name: Some("Lab".to_owned()),
        templates: vec!["client".to_owned()],
        network_id: Some("lab-mesh".to_owned()),
        ..registration.clone()
    };
    let updated = gents_p2p::operations::registry::register_self(
        &hybrid_admin_access,
        &updated_registration,
        now + chrono::Duration::seconds(10),
    )
    .await?;
    assert_eq!(updated.display_name.as_deref(), Some("Lab"));
    assert_eq!(updated.templates, ["client"]);
    assert_eq!(updated.network_id, "lab-mesh");

    // Deregister is strictly scoped to the served node's own node_did: a foreign
    // peer row cannot be removed through this endpoint.
    let foreign_peer_id = "12D3KooWForeignRegistryPeer0002".to_owned();
    gents_p2p::operations::registry::register_self(
        &owner_local,
        &RegistryRegistration {
            peer_id: Some(foreign_peer_id.clone()),
            node_did: other.did().to_owned(),
            listen_addresses: vec![format!("/ip4/127.0.0.1/tcp/4002/p2p/{foreign_peer_id}")],
            display_name: Some("Foreign".to_owned()),
            templates: vec!["machine".to_owned()],
            network_id: Some("abc-mesh".to_owned()),
        },
        now + chrono::Duration::seconds(10),
    )
    .await?;
    let foreign_removed =
        gents_p2p::operations::registry::deregister_self(&client_access, Some(&foreign_peer_id))
            .await?;
    assert_eq!(foreign_removed.removed_count, 0);

    let removed =
        gents_p2p::operations::registry::deregister_self(&hybrid_admin_access, Some(&peer_id))
            .await?;
    assert_eq!(removed.removed_count, 1);

    let remaining = gents_p2p::operations::registry::list_registered_peers(
        &client_access,
        now + chrono::Duration::seconds(10),
    )
    .await?;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].peer_id, foreign_peer_id);

    let already_removed =
        gents_p2p::operations::registry::deregister_self(&client_access, Some(&peer_id)).await?;
    assert_eq!(already_removed.removed_count, 0);

    node.shutdown().await?;
    Ok(())
}
