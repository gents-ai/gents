use super::*;

fn bind_addr(bind: &str) -> SocketAddr {
    match bind {
        "loopback" => "127.0.0.1:9197",
        "interface" => "100.64.0.7:9197",
        "unspecified" => "0.0.0.0:9197",
        other => panic!("unknown bind {other}"),
    }
    .parse()
    .unwrap()
}

fn stub_router(addr: SocketAddr, token: Option<&str>) -> Router {
    protect(
        Router::new().route("/metrics", axum::routing::get(|| async { "gents_up 1\n" })),
        addr,
        token.map(ToOwned::to_owned),
    )
}

struct Served {
    endpoint: String,
    _server: nuclei::Task<()>,
}

async fn serve(router: impl FnOnce(SocketAddr) -> Router) -> Served {
    let (listener, addr) = gents_store::http_server::bind_loopback().await.unwrap();
    let router = router(addr);
    let server = gents_store::test_support::spawn_test_router_on(listener, router);
    Served {
        endpoint: format!("http://{addr}"),
        _server: server,
    }
}

fn client() -> net::http::Client {
    gents_protocol::graphql::http_client_builder()
        .unwrap()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .unwrap()
}

#[test]
fn generated_bind_cases_match_listener_validation() {
    for case in gents_lean_vocab::families::metrics_scrape_access_binds::cases() {
        let addr = bind_addr(&case.input.bind);
        let allowed = ScrapeBind::classify(addr.ip()).allowed(case.input.token_configured);
        let token = case.input.token_configured.then_some("secret");
        assert_eq!(
            validate_listen_addr(addr, token).is_ok(),
            allowed,
            "{} token={}",
            case.input.bind,
            case.input.token_configured
        );
        case.check(allowed);
    }
    for ip in ["::1", "127.0.0.2"] {
        assert_eq!(
            ScrapeBind::classify(ip.parse().unwrap()),
            ScrapeBind::Loopback
        );
    }
    assert_eq!(
        ScrapeBind::classify("::".parse().unwrap()),
        ScrapeBind::Unspecified
    );
}

#[nuclei::test]
async fn generated_request_cases_bind_real_requests() {
    gents_lean_vocab::snapshot().await;
    let cases = gents_lean_vocab::families::metrics_scrape_access_requests::cases();
    let http = client();
    let open = serve(|addr| stub_router(addr, None)).await;
    let protected = serve(|addr| stub_router(addr, Some("scrape-secret"))).await;
    for case in cases {
        let served = if case.input.token_configured {
            &protected
        } else {
            &open
        };
        let mut request = http.get(format!("{}/metrics", served.endpoint));
        if case.input.token_presented {
            request = request.bearer_auth("scrape-secret");
        }
        if !case.input.authority_matches {
            request = request.header(header::HOST, "attacker.example:9197");
        }
        let response = request.send().await.unwrap();
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let status = response.status();
        let body = response.text().await.unwrap();
        let decision = match status {
            StatusCode::MISDIRECTED_REQUEST => {
                assert_ne!(
                    body, "gents_up 1\n",
                    "refused requests must not reach exposition"
                );
                "misdirected"
            }
            StatusCode::UNAUTHORIZED => {
                assert_ne!(
                    body, "gents_up 1\n",
                    "refused requests must not reach exposition"
                );
                "unauthorized"
            }
            StatusCode::OK => {
                assert_eq!(
                    body, "gents_up 1\n",
                    "accepted request must reach exposition"
                );
                "metrics"
            }
            other => panic!("unexpected scrape status {other}"),
        };
        case.check(decision.to_owned());
    }
}

#[nuclei::test]
async fn wrong_or_duplicated_bearer_is_refused() {
    let served = serve(|addr| stub_router(addr, Some("scrape-secret"))).await;
    let url = format!("{}/metrics", served.endpoint);
    for authorization in [
        "Bearer wrong",
        "Bearer scrape-secre",
        "scrape-secret",
        "Basic x",
    ] {
        let response = client()
            .get(&url)
            .header(header::AUTHORIZATION, authorization)
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "{authorization}"
        );
    }
    let mut headers = HeaderMap::new();
    headers.append(
        header::AUTHORIZATION,
        "Bearer scrape-secret".parse().unwrap(),
    );
    headers.append(header::AUTHORIZATION, "Bearer wrong".parse().unwrap());
    assert!(!token_presented(&headers, "scrape-secret"));
}

fn runtime_state(graphql: &str, node_did: &str) -> crate::http::router::RuntimeHttpState {
    let (runtime, observation) = crate::http::router::empty_activation_state();
    crate::http::runtime_contract_router(
        crate::http::router::RouterIdentity {
            advertised_graphql: None,
            graphql: format!("{graphql}/api/v0/graphql"),
            p2p_graphql: gents_store::config_client::GraphqlEndpoint::anonymous(format!(
                "{graphql}/api/v0/graphql"
            )),
            node_name: "scrape-test".into(),
            node_did: node_did.into(),
            node_identity: None,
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
    )
    .scrape_state
}

#[nuclei::test]
async fn bound_listener_serves_only_the_exposition_without_operator_identity() {
    let home = tempfile::tempdir().unwrap();
    let paths =
        gents_store::client_journal::paths::DesktopPaths::from_root(home.path().join("node"));
    paths.ensure_root_dirs().await.unwrap();
    let node =
        gents_store::client_journal::principal_identity::PrincipalIdentity::load_or_create(&paths)
            .await
            .unwrap();
    let graphql = serve(|_| {
        Router::new().route(
            "/api/v0/graphql",
            axum::routing::post(|| async { axum::Json(serde_json::json!({ "data": {} })) }),
        )
    })
    .await;
    let listener = MetricsScrapeListener::bind("127.0.0.1:0".parse().unwrap(), None)
        .await
        .unwrap();
    assert!(!listener.auth_required());
    let endpoint = format!("http://{}", listener.addr());
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let handle = listener.spawn(runtime_state(&graphql.endpoint, node.did()), shutdown_rx);

    let response = client()
        .get(format!("{endpoint}/metrics"))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let body = response.text().await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    for family in [
        "gents_up 1",
        "# TYPE gents_p2p_request_dispatch_saturated_total counter",
        "# TYPE process_resident_memory_bytes gauge",
        "# TYPE gents_store_size_bytes gauge",
    ] {
        assert!(body.lines().any(|line| line == family), "{family}");
    }
    for path in [
        "/self",
        "/sessions",
        "/healthz",
        "/status",
        "/api/v0/graphql",
    ] {
        let response = client()
            .get(format!("{endpoint}{path}"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }

    shutdown_tx.send_replace(true);
    nuclei::time::timeout(std::time::Duration::from_secs(5), handle)
        .await
        .expect("metrics listener stops on shutdown")
        .unwrap();
}

#[nuclei::test]
async fn bind_refuses_unsafe_addresses_before_listening() {
    for (addr, token) in [
        ("0.0.0.0:0", Some("t")),
        ("[::]:0", None),
        ("100.64.0.7:0", None),
    ] {
        let error = MetricsScrapeListener::bind(addr.parse().unwrap(), token.map(Into::into))
            .await
            .err()
            .unwrap_or_else(|| panic!("{addr} must be refused"));
        assert!(error.to_string().starts_with("refusing"), "{addr}: {error}");
    }
}
