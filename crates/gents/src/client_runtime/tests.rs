use super::*;
use gents_protocol::runtime_connection::RuntimeConnection;
use gents_protocol::serve_lifecycle::ObservedServeLifecycle;
use gents_store::client_journal::paths::DesktopPaths;
use gents_store::client_journal::runtime_directory::RuntimeDirectory;
use gents_store::runtime_status::{
    graphql_endpoint_for_desktop_access, normalize_runtime_connection_payload, runtime_graphql_url,
    runtime_status_url,
};
use serde_json::json;

fn sample_summary() -> DesktopInitSummary {
    DesktopInitSummary {
        status: "initialized",
        node_home: "/tmp/node".to_string(),
        desktop_home: "/tmp/desktop".to_string(),
        runtime_directory: "/tmp/desktop/connections.json".to_string(),
        label: "Local Node".to_string(),
        node_name: "default".to_string(),
        node_did: "did:test:default".to_string(),
        graphql: "http://127.0.0.1:9191/graphql".to_string(),

        next_steps: vec![
            "Run `gents-desktop` and leave the desktop app open.".to_string(),
            "Wait for the app to show `Connected`.".to_string(),
            "Then submit prompts from Chat, or run `gents` in another terminal.".to_string(),
        ],
    }
}

#[test]
fn init_summary_tells_demo_to_wait_for_the_desktop_connection() {
    let summary = sample_summary();
    assert!(summary
        .next_steps
        .iter()
        .any(|step| step.contains("show `Connected`")));

    let rendered = render_human_summary(&summary);
    assert!(rendered.contains("Runtime connection saved"));
    assert!(rendered.contains("Open the application to request access."));
    assert!(rendered.contains(&summary.graphql));
}

#[test]
fn runtime_status_url_accepts_case_insensitive_http_schemes() {
    for (input, expected) in [
        ("HTTP://Example.COM:9191", "http://example.com:9191/status"),
        (
            "https://example.com/proxy/api/v0/graphql",
            "https://example.com/proxy/status",
        ),
        (
            "hTtPs://Example.COM:9191/api/v0/graphql?query=1#fragment",
            "https://example.com:9191/status",
        ),
        (
            "example.com:9191/prefix?query=1#fragment",
            "http://example.com:9191/prefix/status",
        ),
    ] {
        assert_eq!(runtime_status_url(input).unwrap(), expected, "{input}");
    }
}

#[test]
fn runtime_graphql_url_accepts_case_insensitive_http_schemes() {
    for (input, expected) in [
        (
            "hTtP://Example.COM:9191/api/v0/graphql?query=1#fragment",
            "http://example.com:9191/api/v0/graphql",
        ),
        (
            "HTTPS://Example.COM:9191/api/v0/graphql/",
            "https://example.com:9191/api/v0/graphql",
        ),
        (
            "example.com:9191/prefix/graphql?query=1#fragment",
            "http://example.com:9191/prefix/graphql",
        ),
    ] {
        assert_eq!(runtime_graphql_url(input).unwrap(), expected, "{input}");
    }
    assert!(runtime_graphql_url("HTTPS://example.com:9191/status").is_err());
}

struct TestHttpServer {
    uri: String,
    _task: nuclei::Task<()>,
}

impl TestHttpServer {
    fn uri(&self) -> &str {
        &self.uri
    }
}

#[nuclei::test]
async fn peer_status_fetches_a_mixed_case_http_endpoint() {
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hits_handler = hits.clone();
    let (addr, _task) = gents_store::test_support::spawn_test_router(axum::Router::new().route(
        "/status",
        axum::routing::get(move || {
            hits_handler.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { axum::Json(json!({"node_did": "did:key:node"})) }
        }),
    ))
    .await;
    let endpoint = format!("hTtP://{addr}");
    let record = gents_protocol::runtime_connection::RuntimeConnection {
        label: ("Node").to_string(),
        node_did: ("did:key:node").to_string(),
        graphql: format!("{endpoint}/api/v0/graphql"),
        local_node_home: None,
        access_request: None,
        access_state: None,
    };
    let status = super::http::peer_status(&record).await.unwrap().unwrap();
    assert_eq!(status["node_did"], "did:key:node");
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
}

async fn status_server(body: serde_json::Value) -> TestHttpServer {
    let (addr, _task) = gents_store::test_support::spawn_test_router(axum::Router::new().route(
        "/status",
        axum::routing::get(move || {
            let body = body.clone();
            async move { axum::Json(body) }
        }),
    ))
    .await;
    TestHttpServer {
        uri: format!("http://{addr}"),
        _task,
    }
}

#[nuclei::test]
async fn an_address_names_the_runtime_it_serves() {
    let server = status_server(json!({"node_did": "did:key:rack", "node_name": "rack-7"})).await;
    assert_eq!(
        runtime_connection_at(server.uri()).await.unwrap(),
        RuntimeConnection {
            node_did: "did:key:rack".to_owned(),
            label: "rack-7".to_owned(),
            graphql: format!("{}/api/v0/graphql", server.uri()),
            local_node_home: None,
            access_request: None,
            access_state: None,
        }
    );

    let unnamed = status_server(json!({"node_did": "did:key:rack"})).await;
    let connection = runtime_connection_at(unnamed.uri()).await.unwrap();
    assert_eq!(connection.label, connection.node_did);
}

#[nuclei::test]
async fn an_address_nothing_answers_is_unreachable_at_its_origin() {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let error = runtime_connection_at(&format!("127.0.0.1:{port}"))
        .await
        .unwrap_err();
    assert_eq!(
        error.code,
        gents_store::client_error::BridgeErrorCode::EndpointUnreachable
    );
    assert_eq!(
        error.endpoint.as_deref(),
        Some(format!("http://127.0.0.1:{port}").as_str())
    );
}

#[nuclei::test(threads = 4)]
async fn saved_access_requests_record_each_answer() {
    use gents_protocol::client_access::{
        ClientAccessDecision, ClientAccessState, DecideClientAccess,
    };
    use gents_store::client_journal::principal_identity::PrincipalIdentity;
    use gents_store::client_journal::runtime_access::{self, AccessStatus};
    use gents_store::config_client::runtime_endpoints::RuntimeEndpoints;
    use gents_store::identity::NodeIdentity;

    let runtime = crate::client_test_support::ServedRuntimeHome::start().await;
    let root = tempfile::tempdir().unwrap();
    let paths = DesktopPaths::from_root(root.path());
    paths.ensure_root_dirs().await.unwrap();
    let identity = PrincipalIdentity::load_or_create(&paths).await.unwrap();
    let endpoint = RuntimeEndpoints::new(identity.client_signing_capability().unwrap())
        .endpoint(runtime.node_did(), runtime.graphql())
        .unwrap();
    let directory = RuntimeDirectory::open(paths.runtime_directory_path())
        .await
        .unwrap();
    let node = runtime.node_did();

    let pending = runtime_access::request_access(
        &directory,
        &endpoint,
        RuntimeConnection {
            node_did: node.to_owned(),
            label: "rack-7".to_owned(),
            graphql: runtime.graphql().to_owned(),
            local_node_home: None,
            access_request: None,
            access_state: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(pending.state, ClientAccessState::Pending);
    let saved = runtime_access::saved(&directory, node).unwrap();
    assert_eq!(
        saved
            .access_request
            .as_ref()
            .map(|request| request.request_id.as_str()),
        Some(pending.request_id.as_str())
    );
    assert_eq!(saved.access_state, Some(ClientAccessState::Pending));

    assert!(matches!(
        runtime_access::access_status(&directory, &endpoint, saved)
            .await
            .unwrap(),
        AccessStatus::Answered { changed: false, .. }
    ));

    runtime
        .user_endpoint()
        .decide_runtime_access(&DecideClientAccess {
            node_did: node.to_owned(),
            request_id: pending.request_id.clone(),
            decision: ClientAccessDecision::Reject,
        })
        .await
        .unwrap();
    let saved = runtime_access::saved(&directory, node).unwrap();
    let AccessStatus::Answered {
        receipt,
        changed: true,
    } = runtime_access::access_status(&directory, &endpoint, saved)
        .await
        .unwrap()
    else {
        panic!("a decided request is an answered change");
    };
    assert_eq!(receipt.state, ClientAccessState::Rejected);
    assert_eq!(
        runtime_access::saved(&directory, node)
            .unwrap()
            .access_state,
        Some(ClientAccessState::Rejected)
    );

    runtime_access::rename(&directory, node, "  lab  ")
        .await
        .unwrap();
    assert_eq!(
        runtime_access::saved(&directory, node).unwrap().label,
        "lab"
    );
    assert_eq!(
        runtime_access::rename(&directory, node, "   ")
            .await
            .unwrap_err()
            .to_string(),
        "runtime label is required"
    );
    assert_eq!(
        runtime_access::saved(&directory, "did:key:none")
            .unwrap_err()
            .to_string(),
        "runtime connection is not configured"
    );
    runtime.shutdown().await;
}

#[nuclei::test]
async fn a_runtime_that_names_no_node_is_refused() {
    let server = status_server(json!({})).await;
    let error = runtime_connection_at(server.uri()).await.unwrap_err();
    assert_eq!(error.message, "the runtime did not identify its Node");
}

#[test]
fn desktop_graphql_rewrites_loopback_endpoint_for_remote_status_host() {
    assert_eq!(
        graphql_endpoint_for_desktop_access("http://100.73.235.38:9181/status").as_deref(),
        Some("http://100.73.235.38:9181/api/v0/graphql")
    );
}

#[test]
fn canonical_graphql_is_rewritten_in_status_payload() {
    let payload = normalize_runtime_connection_payload(
        serde_json::json!({
            "node_did": "did:key:z6MkNode",
            "graphql": "http://127.0.0.1:9181/api/v0/graphql"
        }),
        "http://100.73.235.38:9181/status",
    );

    assert_eq!(
        payload.get("graphql").and_then(serde_json::Value::as_str),
        Some("http://100.73.235.38:9181/api/v0/graphql")
    );
}

#[test]
fn reset_desktop_runtime_state_removes_node_dir_only() {
    let tempdir = tempfile::tempdir().expect("tempdir");
    let paths = DesktopPaths::from_root(tempdir.path());
    std::fs::create_dir_all(paths.node_data_dir()).expect("node dir");
    std::fs::write(paths.node_data_dir().join("store.bin"), "x").expect("node data");
    std::fs::write(paths.runtime_directory_path(), "{}").expect("peer directory");

    let cleared = reset_desktop_runtime_state(&paths).expect("reset desktop runtime state");

    assert!(cleared);
    assert!(!paths.node_data_dir().exists());
    assert!(paths.runtime_directory_path().exists());
}

#[test]
fn dangerously_overwrite_desktop_home_removes_root_dir() {
    let tempdir = tempfile::tempdir().expect("tempdir");
    let desktop_root = tempdir.path().join("desktop");
    std::fs::create_dir_all(&desktop_root).expect("desktop root");
    std::fs::write(desktop_root.join("peers.json"), "{}").expect("desktop file");

    dangerously_overwrite_desktop_home(&desktop_root).expect("overwrite desktop home");

    assert!(!desktop_root.exists());
}

#[test]
fn discovery_binds_to_the_live_ready_did() {
    let did = "did:key:z6MkLocal";
    let observe = |status: serde_json::Value| serving_runtime(&status, did);
    assert_eq!(
        observe(json!({ "node_did": did, "lifecycle": "starting" })).unwrap(),
        ObservedServeLifecycle::Starting
    );
    assert_eq!(
        observe(json!({ "node_did": did, "lifecycle": "ready" })).unwrap(),
        ObservedServeLifecycle::Ready
    );
    assert_eq!(
        observe(json!({ "node_did": did, "version": "0.18.2" })).unwrap(),
        ObservedServeLifecycle::Outdated {
            version: Some("0.18.2".to_string())
        }
    );
    for live in [
        json!({ "lifecycle": "ready" }),
        json!({ "node_did": "", "lifecycle": "ready" }),
        json!({ "node_did": "   ", "lifecycle": "ready" }),
        json!({ "node_did": 7, "lifecycle": "ready" }),
        json!({ "node_did": "z6MkLocal", "lifecycle": "ready" }),
        json!({ "node_did": "did:", "lifecycle": "ready" }),
        json!({ "node_did": "did:key:z6MkOther", "lifecycle": "ready" }),
    ] {
        assert!(observe(live.clone()).is_err(), "accepted {live}");
    }
    for blank in ["", "  "] {
        assert!(
            serving_runtime(&json!({ "node_did": blank, "lifecycle": "ready" }), blank).is_err()
        );
    }
}

async fn serve_status_after(
    listener: std::net::TcpListener,
    drop_initial_connections: usize,
    body: serde_json::Value,
) -> nuclei::Task<()> {
    use nuclei::io::{AsyncReadExt, AsyncWriteExt};
    let body = body.to_string();
    nuclei::spawn(async move {
        listener.set_nonblocking(true).unwrap();
        let listener = nuclei::net::TcpListener::new(listener).unwrap();
        let mut remaining_drops = drop_initial_connections;
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            if remaining_drops > 0 {
                remaining_drops -= 1;
                drop(stream);
                continue;
            }
            let mut buffer = [0_u8; 4096];
            let _ = stream.read(&mut buffer).await;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }
    })
}

fn seed_home(home: &std::path::Path, did: &str, graphql: &str) {
    std::fs::create_dir_all(home).unwrap();
    std::fs::write(
        home.join("init.json"),
        json!({ "node_name": "Local", "node_did": did }).to_string(),
    )
    .unwrap();
    std::fs::write(
        home.join("runtime.json"),
        json!({
            "graphql": graphql,
            "node_name": "Local",
            "node_did": did,
            "p2p_transport": "pinc",
        })
        .to_string(),
    )
    .unwrap();
}

#[nuclei::test]
async fn discovery_rejects_a_bad_live_did_without_touching_the_peer_store() {
    let did = "did:key:z6MkLocal";
    for live in [
        json!(null),
        json!(""),
        json!("not-a-did"),
        json!("did:key:z6MkOther"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = serve_status_after(
            listener,
            0,
            json!({ "node_did": live, "lifecycle": "ready" }),
        )
        .await;
        let home = temp.path().join("node");
        seed_home(
            &home,
            did,
            &format!("http://127.0.0.1:{port}/api/v0/graphql"),
        );
        let paths = DesktopPaths::from_root(temp.path().join("desktop"));

        let error = init_standard_local_runtime(DesktopInitOptions {
            node_home: home,
            desktop_paths: paths.clone(),
            label: "Local".to_string(),
        })
        .await
        .expect_err("a live identity other than the initialized one is rejected");
        assert!(error.to_string().contains("serves"), "{error:#}");
        assert!(
            !paths.runtime_directory_path().exists(),
            "no route is saved for {live}"
        );
        server.abort();
    }
}

#[nuclei::test]
async fn discovery_waits_for_a_runtime_that_is_not_listening_yet() {
    let did = "did:key:z6MkLocal";
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let runtime = StoredRuntimeState {
        graphql: format!("http://127.0.0.1:{port}/api/v0/graphql"),
        node_name: "Local".to_string(),
        node_did: did.to_string(),
    };
    let server = serve_status_after(
        listener,
        1,
        json!({ "node_did": did, "lifecycle": "ready" }),
    )
    .await;
    let client = gents_protocol::graphql::http_client_builder()
        .unwrap()
        .timeout(std::time::Duration::from_millis(300))
        .build()
        .unwrap();
    await_serving_runtime_within(&client, &runtime, std::time::Duration::from_secs(10))
        .await
        .expect("discovery waits for the runtime to answer");
    server.abort();
}

#[nuclei::test]
async fn discovery_fails_at_once_for_a_runtime_that_predates_readiness() {
    let did = "did:key:z6MkLocal";
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server =
        serve_status_after(listener, 0, json!({ "node_did": did, "version": "0.18.2" })).await;
    let runtime = StoredRuntimeState {
        graphql: format!("http://127.0.0.1:{port}/api/v0/graphql"),
        node_name: "Local".to_string(),
        node_did: did.to_string(),
    };
    let error = nuclei::time::timeout(
        std::time::Duration::from_secs(5),
        await_serving_runtime_within(
            &net::http::Client::new(gents_store::test_support::test_edge()),
            &runtime,
            std::time::Duration::from_secs(60),
        ),
    )
    .await
    .expect("an outdated runtime is not waited on")
    .unwrap_err();
    assert!(
        error.to_string().contains("v0.18.2) predates this app"),
        "{error:#}"
    );
    server.abort();
}

const HOSTED_GRAPHQL: &str = "http://127.0.0.1:9191/api/v0/graphql";

fn hosted_home(dir: &std::path::Path) -> (std::path::PathBuf, String) {
    use gents_store::identity::NodeIdentity as _;

    let home = dir.join("node");
    std::fs::create_dir_all(&home).unwrap();
    let key_path = home.join("node.key");
    let identity = gents_store::identity::KeyIdentity::load_or_create(&key_path, None).unwrap();
    let did = identity.did().to_string();
    seed_home(&home, &did, HOSTED_GRAPHQL);
    std::fs::write(
        home.join("init.json"),
        json!({ "node_name": "Local", "node_did": did, "key_path": key_path }).to_string(),
    )
    .unwrap();
    (home, did)
}

fn hosted_record(
    home: &std::path::Path,
    did: &str,
    graphql: &str,
) -> gents_protocol::runtime_connection::RuntimeConnection {
    let mut record = gents_protocol::runtime_connection::RuntimeConnection {
        label: ("Local").to_string(),
        node_did: (did).to_string(),
        graphql: (graphql).to_string(),
        local_node_home: None,
        access_request: None,
        access_state: None,
    };
    record.local_node_home = Some(home.to_string_lossy().into_owned());
    record
}

#[nuclei::test]
async fn runtime_status_without_a_user_signer_is_explicitly_unavailable() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().to_owned();
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hits_handler = hits.clone();
    let (addr, _server) =
        gents_store::test_support::spawn_test_router(axum::Router::new().fallback(move || {
            hits_handler.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { axum::http::StatusCode::OK }
        }))
        .await;
    let graphql = format!("http://{addr}/api/v0/graphql");
    let endpoint = graphql.clone();
    let (home, did) = nuclei::task::spawn_blocking(move || {
        let (home, did) = hosted_home(&root);
        seed_home(&home, &did, &endpoint);
        (home, did)
    })
    .await;
    let record = hosted_record(&home, &did, &graphql);
    let error = super::fetch_hosted_runtime_status(&record, None)
        .await
        .unwrap_err();
    assert!(
        matches!(error, super::HostedRuntimeStatusError::NoUserSigner),
        "{error:#}"
    );
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);
}

/// W7 regression: the managed-runtime status check signs as the User and never
/// opens the co-hosted runtime's node key, even when that key is on disk; a
/// refusal is a typed denial rather than an anonymous retry.
#[nuclei::test]
async fn hosted_runtime_status_reads_as_the_user_and_never_loads_the_node_key() {
    use identity::Identity as _;
    let directory = tempfile::tempdir().unwrap();
    let home = directory.path().join("node");
    std::fs::create_dir_all(&home).unwrap();
    let key_path = home.join("node.key");
    let node = std::sync::Arc::new(
        gents_store::identity::load_or_create_file_identity(&key_path).unwrap(),
    );
    let did = node.did().unwrap().to_string();
    let deny = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let headers_seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let signed_did = did.clone();
    let deny_handler = deny.clone();
    let headers_handler = headers_seen.clone();
    let node_handler = node.clone();
    let (addr, _server) = gents_store::test_support::spawn_test_router(axum::Router::new().route(
        "/status",
        axum::routing::get(
            move |headers: axum::http::HeaderMap, uri: axum::http::Uri| {
                use axum::response::IntoResponse as _;
                use identity::FullIdentity as _;
                headers_handler.lock().unwrap().push(headers);
                let denied = deny_handler.load(std::sync::atomic::Ordering::SeqCst);
                let signed_did = signed_did.clone();
                let node_handler = node_handler.clone();
                async move {
                    if denied {
                        return axum::http::StatusCode::FORBIDDEN.into_response();
                    }
                    let mut status = gents_store::test_support::local_home_status_now(
                        &signed_did,
                        &|payload| node_handler.sign(payload).unwrap(),
                        uri.query(),
                    );
                    status["tool_root"] = "/w".into();
                    axum::Json(status).into_response()
                }
            },
        ),
    ))
    .await;
    let graphql = format!("http://{addr}/api/v0/graphql");
    seed_home(&home, &did, &graphql);
    std::fs::write(
        home.join("init.json"),
        json!({ "node_name": "Local", "node_did": did, "key_path": key_path }).to_string(),
    )
    .unwrap();
    let user =
        gents_store::identity::KeyIdentity::load_or_create(directory.path().join("user.key"), None)
            .unwrap();
    let capability = user.client_signing_capability().unwrap();
    let record = hosted_record(&home, &did, &graphql);
    let payload = super::fetch_hosted_runtime_status(&record, Some(&capability))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(payload["tool_root"], "/w");
    assert!(!gents_store::identity::can_mint_defradb_bearer(&did));
    {
        let requests = headers_seen.lock().unwrap();
        let bearer = requests
            .iter()
            .find_map(|headers| headers.get("authorization"))
            .unwrap()
            .to_str()
            .unwrap()
            .strip_prefix("Bearer ")
            .unwrap();
        assert_eq!(
            identity::from_token(bearer.as_bytes())
                .unwrap()
                .did()
                .unwrap()
                .to_string(),
            gents_store::identity::NodeIdentity::did(&user)
        );
    }

    deny.store(true, std::sync::atomic::Ordering::SeqCst);
    let error = super::fetch_hosted_runtime_status(&record, Some(&capability))
        .await
        .unwrap_err();
    assert!(
        matches!(
            &error,
            super::HostedRuntimeStatusError::Denied { node_did, status: 403 } if node_did == &did
        ),
        "{error:#}"
    );
    assert!(!gents_store::identity::can_mint_defradb_bearer(&did));
}

#[nuclei::test]
async fn managed_readiness_status_rejects_redirects_without_forwarding_authority() {
    let directory = tempfile::tempdir().unwrap();
    let (home, did) = hosted_home(directory.path());
    let status_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let forwarded_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let status_hits_h = status_hits.clone();
    let forwarded_hits_h = forwarded_hits.clone();
    let redirect_did = did.clone();
    let (listener, addr) = gents_store::http_server::bind_loopback().await.unwrap();
    let forwarded_url = format!("http://{addr}/forwarded");
    let _server = gents_store::test_support::spawn_test_router_on(
        listener,
        axum::Router::new()
            .route(
                "/status",
                axum::routing::get(move || {
                    status_hits_h.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let location = forwarded_url.clone();
                    let redirect_did = redirect_did.clone();
                    async move {
                        (
                            axum::http::StatusCode::FOUND,
                            [(axum::http::header::LOCATION, location)],
                            axum::Json(
                                json!({"node_did": redirect_did, "tool_root": "unreviewed"}),
                            ),
                        )
                    }
                }),
            )
            .route(
                "/forwarded",
                axum::routing::get(move || {
                    forwarded_hits_h.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    async { axum::Json(json!({})) }
                }),
            ),
    );
    let graphql = format!("http://{addr}/api/v0/graphql");
    // Re-point only the live runtime state: `init.json` keeps the runtime
    // key path the hosted record opens.
    std::fs::write(
        home.join("runtime.json"),
        json!({"graphql": graphql, "node_name": "Local", "node_did": did, "p2p_transport": "pinc"})
            .to_string(),
    )
    .unwrap();
    let caller = gents_store::identity::KeyIdentity::load_or_create(
        directory.path().join("caller.key"),
        None,
    )
    .unwrap();
    let error = super::fetch_hosted_runtime_status(
        &hosted_record(&home, &did, &graphql),
        Some(&caller.client_signing_capability().unwrap()),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("302"), "{error:#}");
    assert_eq!(status_hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(forwarded_hits.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[nuclei::test]
async fn document_operator_endpoint_preserves_client_without_loading_runtime_key() {
    let directory = tempfile::tempdir().unwrap();
    let runtime_key = std::sync::Arc::new(
        gents_store::identity::load_or_create_file_identity(&directory.path().join("runtime.key"))
            .unwrap(),
    );
    let runtime_did = {
        use identity::Identity as _;
        runtime_key.did().unwrap().to_string()
    };
    let runtime = runtime_did.as_str();
    let caller = gents_store::identity::KeyIdentity::load_or_create(
        directory.path().join("caller.key"),
        None,
    )
    .unwrap();
    let signed_did = runtime_did.clone();
    let key_handler = runtime_key.clone();
    let (addr, _server) = gents_store::test_support::spawn_test_router(axum::Router::new().route(
        "/status",
        axum::routing::get(move |uri: axum::http::Uri| {
            use identity::FullIdentity as _;
            let signed_did = signed_did.clone();
            let key_handler = key_handler.clone();
            async move {
                axum::Json(gents_store::test_support::local_home_status_now(
                    &signed_did,
                    &|payload| key_handler.sign(payload).unwrap(),
                    uri.query(),
                ))
            }
        }),
    ))
    .await;
    let record = hosted_record(
        directory.path(),
        runtime,
        &format!("http://{addr}/api/v0/graphql"),
    );
    let capability = caller.client_signing_capability().unwrap();
    let endpoint = super::operator_endpoint(&record, &capability).unwrap();
    assert!(endpoint.runtime_authorization().await.unwrap().is_some());
    assert!(!gents_store::identity::can_mint_defradb_bearer(runtime));
}

#[nuclei::test]
async fn runtime_status_uses_the_caller_and_rejects_another_node() {
    use gents_store::identity::NodeIdentity as _;
    use identity::Identity as _;
    let directory = tempfile::tempdir().unwrap();
    let caller = gents_store::identity::KeyIdentity::load_or_create(
        directory.path().join("caller.key"),
        None,
    )
    .unwrap();
    let headers_seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let headers_handler = headers_seen.clone();
    let (addr, _server) = gents_store::test_support::spawn_test_router(axum::Router::new().route(
        "/status",
        axum::routing::get(move |headers: axum::http::HeaderMap| {
            headers_handler.lock().unwrap().push(headers);
            async { axum::Json(json!({"node_did":"did:key:target", "service":"gents"})) }
        }),
    ))
    .await;
    let endpoint = gents_store::config_client::GraphqlEndpoint::as_principal(
        format!("http://{addr}/api/v0/graphql"),
        caller.did(),
    )
    .with_client_signing_capability(caller.client_signing_capability().unwrap())
    .unwrap();
    let value = super::fetch_runtime_status_for_node(&endpoint, "did:key:target")
        .await
        .unwrap();
    assert!(value.get("liveness").is_none());
    assert!(
        super::fetch_runtime_status_for_node(&endpoint, "did:key:other")
            .await
            .is_err()
    );
    let requests = headers_seen.lock().unwrap();
    assert_eq!(requests.len(), 2);
    for headers in requests.iter() {
        let bearer = headers
            .get("authorization")
            .unwrap()
            .to_str()
            .unwrap()
            .strip_prefix("Bearer ")
            .unwrap();
        assert_eq!(
            identity::from_token(bearer.as_bytes())
                .unwrap()
                .did()
                .unwrap()
                .to_string(),
            caller.did()
        );
    }
}

/// A home whose edge requires a delegation this client cannot learn to
/// present is told as an update of Gents, never as a raw refusal.
#[nuclei::test]
async fn a_status_read_refused_at_a_vera_edge_asks_for_an_update() {
    let home = std::sync::Arc::new(gents_store::test_support::test_identity(
        "update-required-home",
    ));
    let home_did = gents_store::identity::NodeIdentity::did(home.as_ref()).to_owned();
    let signer = home.clone();
    let edge = axum::Router::new().route(
        "/status",
        axum::routing::get(
            move |headers: axum::http::HeaderMap,
                  query: axum::extract::Query<rapidhash::RapidHashMap<String, String>>| {
                let signer = signer.clone();
                async move {
                    use axum::response::IntoResponse;
                    if headers.contains_key(axum::http::header::AUTHORIZATION) {
                        return (
                            axum::http::StatusCode::UNAUTHORIZED,
                            axum::Json(json!({
                                "code": gents_protocol::delegation_audience::DELEGATION_REQUIRED_CODE,
                                "error": "refused",
                            })),
                        )
                            .into_response();
                    }
                    let Some(nonce) = query
                        .get(gents_protocol::home_attestation::HOME_NONCE_QUERY)
                        .and_then(|nonce| {
                            gents_protocol::home_attestation::HomeNonce::parse(nonce).ok()
                        })
                    else {
                        return axum::http::StatusCode::BAD_REQUEST.into_response();
                    };
                    axum::Json(
                        gents_store::test_support::signed_home_status(
                            signer.as_ref(),
                            &gents_protocol::delegation_audience::ReportedDelegationAudience::Absent,
                            None,
                            &nonce,
                        )
                        .await,
                    )
                    .into_response()
                }
            },
        ),
    );
    let (address, served) = gents_store::test_support::spawn_test_router(edge).await;
    let user = gents_store::test_support::test_identity("update-required-user");
    let capability = gents_store::identity::NodeIdentity::client_signing_capability(&user).unwrap();
    let record = hosted_record(
        std::path::Path::new("."),
        &home_did,
        &format!("http://{address}/api/v0/graphql"),
    );
    let error = super::fetch_hosted_runtime_status(&record, Some(&capability))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, super::HostedRuntimeStatusError::Failed(failed)
            if failed.downcast_ref::<gents_store::client_error::BridgeError>().map(|bridge| bridge.code)
                == Some(gents_store::client_error::BridgeErrorCode::UpdateRequired)),
        "{error:#}"
    );
    assert!(format!("{error:#}").contains("update Gents"));
    served.abort();
}

/// A GraphQL request whose identity token the edge of a Vera home refuses is
/// told as the same update of Gents, not as a raw HTTP 401; any other 401
/// stays the refusal it was.
#[nuclei::test]
async fn a_graphql_request_refused_at_a_vera_edge_asks_for_an_update() {
    for (body, update) in [
        (
            json!({
                "code": gents_protocol::delegation_audience::DELEGATION_REQUIRED_CODE,
                "error": "refused",
            }),
            true,
        ),
        (json!({ "error": "refused" }), false),
    ] {
        let (addr, _server) =
            gents_store::test_support::spawn_test_router(axum::Router::new().route(
                "/api/v0/graphql",
                axum::routing::post(move || {
                    let body = body.clone();
                    async move { (axum::http::StatusCode::UNAUTHORIZED, axum::Json(body)) }
                }),
            ))
            .await;
        let user = gents_store::test_support::test_identity("graphql-update-user");
        let capability =
            gents_store::identity::NodeIdentity::client_signing_capability(&user).unwrap();
        let endpoint = gents_store::config_client::GraphqlEndpoint::as_principal(
            format!("http://{addr}/api/v0/graphql"),
            capability.did(),
        )
        .with_client_signing_capability(capability)
        .unwrap();
        let error =
            gents_store::config_client::post_graphql(&endpoint, "query { Node { _docID } }")
                .await
                .unwrap_err();
        let bridge = gents_store::client_error::BridgeError::classify_transport_error(error.into());
        assert_eq!(
            bridge.code == gents_store::client_error::BridgeErrorCode::UpdateRequired,
            update,
            "{bridge:?}"
        );
    }
}
