use super::*;
use rapidhash::{HashMapExt, RapidHashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use nuclei::io::{AsyncReadExt, AsyncWriteExt};
use nuclei::net::{TcpListener, TcpStream};

#[nuclei::test]
async fn list_tools_transport_failure_retries_generated_safe_read_case() {
    for case in
        gents_lean_vocab::families::contracts_tool_retry_list_tools::cases::<String, String>()
    {
        list_tools_after_transport_failure(case).await;
    }
}

async fn list_tools_after_transport_failure(
    case: gents_lean_vocab::family::Case<
        gents_lean_vocab::families::contracts_tool_retry_list_tools::ToolRetryInput<String>,
        String,
    >,
) {
    let connect_attempts = Arc::new(AtomicUsize::new(0));
    let list_calls = Arc::new(AtomicUsize::new(0));
    let connect_attempts_for_fn = Arc::clone(&connect_attempts);
    let list_calls_for_fn = Arc::clone(&list_calls);

    let pool = McpPool::new_with_connector(
        move |_service_id, endpoint, node_did_header, trace_headers| {
            let connect_attempts = Arc::clone(&connect_attempts_for_fn);
            let list_calls = Arc::clone(&list_calls_for_fn);
            async move {
                let attempt = connect_attempts.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(McpConnection {
                    catalog: Default::default(),
                    is_modern: false,
                    endpoint,
                    node_did_header,
                    trace_context_headers: trace_headers,
                    last_used: super::fresh_last_used(),
                    resume_policy: SessionResumePolicy::detached("read-service"),
                    list_tools_fn: Box::new(move || {
                        let list_calls = Arc::clone(&list_calls);
                        Box::pin(async move {
                            list_calls.fetch_add(1, Ordering::SeqCst);
                            if attempt == 1 {
                                anyhow::bail!("transport dropped while listing tools")
                            }
                            Ok(ListToolsResult::default())
                        })
                    }),
                    call_tool_fn: Box::new(|_params, _param_headers, _headers| {
                        Box::pin(async {
                            Err(McpCallFailure::new(
                                McpCallFailureClass::ProtocolOrToolError,
                                "call_tool was not expected",
                            ))
                        })
                    }),
                    get_task_fn: super::unexpected_get_task_fn(),
                    cancel_task_fn: super::unexpected_cancel_task_fn(),
                })
            }
        },
    );

    let listed = pool.list_tools("read-service", "http://mcp.test/mcp").await;
    let connects = connect_attempts.load(Ordering::SeqCst);
    let lists = list_calls.load(Ordering::SeqCst);
    assert_eq!(connects, lists, "{:?}", case.input);
    case.check(
        if listed.is_ok() && lists == 2 {
            "retry_safe_read"
        } else {
            "do_not_retry"
        }
        .to_string(),
    );
}

#[nuclei::test]
async fn call_tool_transport_failure_obeys_generated_no_retry_cases_without_idempotency_metadata() {
    for case in gents_lean_vocab::families::contracts_tool_retry_call::cases::<String, String>() {
        call_tool_after_transport_failure(case).await;
    }
}

async fn call_tool_after_transport_failure(
    case: gents_lean_vocab::family::Case<
        gents_lean_vocab::families::contracts_tool_retry_call::ToolRetryInput<String>,
        String,
    >,
) {
    let pool = McpPool::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_for_fn = Arc::clone(&calls);
    let endpoint = "http://mcp.test/mcp";
    let service_id = format!("mutating-service-{}", case.input.name);

    {
        let mut guard = pool.inner.write().await;
        guard.insert(
            super::ParkKey::new(&service_id, endpoint, None),
            Arc::new(McpConnection {
                catalog: Default::default(),
                is_modern: false,
                endpoint: endpoint.to_string(),
                node_did_header: None,
                trace_context_headers: RapidHashMap::new(),
                last_used: super::fresh_last_used(),
                resume_policy: SessionResumePolicy::detached(&service_id),
                list_tools_fn: Box::new(|| Box::pin(async { Ok(ListToolsResult::default()) })),
                call_tool_fn: Box::new(move |_params, _param_headers, _headers| {
                    let calls = Arc::clone(&calls_for_fn);
                    Box::pin(async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        Err(McpCallFailure::new(
                            McpCallFailureClass::TransportDropped,
                            "transport dropped after dispatch",
                        ))
                    })
                }),
                get_task_fn: super::unexpected_get_task_fn(),
                cancel_task_fn: super::unexpected_cancel_task_fn(),
            }),
        );
    }

    let error = pool
        .call_tool(
            &service_id,
            endpoint,
            "write_record",
            serde_json::json!({ "id": 1 }),
        )
        .await
        .expect_err("dispatch failure should propagate");

    assert!(error.to_string().contains("transport dropped"));
    let calls = calls.load(Ordering::SeqCst);
    let parked =
        pool.inner
            .read()
            .await
            .contains_key(&super::ParkKey::new(&service_id, endpoint, None));
    assert!(
        parked,
        "{}: a failed call_tool must not evict and reconnect",
        case.input.name
    );
    case.check(if calls > 1 { "retried" } else { "do_not_retry" }.to_string());
}

#[nuclei::test]
async fn streamable_http_default_does_not_send_node_did_header() {
    let (endpoint, requests) = spawn_header_capture_mcp_server().await;
    let pool = McpPool::new();

    pool.list_tools("default-service", &endpoint)
        .await
        .expect("mock MCP server should list tools");

    let requests = requests.lock().expect("captures lock");
    assert!(
        requests
            .iter()
            .any(|request| request.method == "tools/list"),
        "expected a tools/list request, got {requests:?}"
    );
    assert!(
        requests
            .iter()
            .all(|request| request.node_did_header.is_none()),
        "default MCP calls must not send {NODE_DID_HEADER}: {requests:?}"
    );
}

#[nuclei::test]
async fn streamable_http_opt_in_sends_node_did_header() {
    let (endpoint, requests) = spawn_header_capture_mcp_server().await;
    let pool = McpPool::new();
    let node_did = "did:key:zIdentityAwareAgent";

    pool.list_tools_with_node_did("identity-service", &endpoint, Some(node_did))
        .await
        .expect("mock MCP server should list tools");

    let requests = requests.lock().expect("captures lock");
    assert!(
        requests
            .iter()
            .any(|request| request.method == "tools/list"),
        "expected a tools/list request, got {requests:?}"
    );
    assert!(
        requests
            .iter()
            .all(|request| request.node_did_header.as_deref() == Some(node_did)),
        "opt-in MCP calls must send {NODE_DID_HEADER}: {requests:?}"
    );
}

#[nuclei::test]
async fn streamable_http_signed_call_identity_headers_verify_with_the_node_key() {
    use crate::mcp::identity_headers::{
        call_signing_payload, McpCallIdentity, MCP_AGENT_DID_HEADER, MCP_IDENTITY_SIGNATURE_HEADER,
        MCP_IDENTITY_SIGNATURE_VERSION, MCP_IDENTITY_SIGNATURE_VERSION_HEADER, MCP_NODE_DID_HEADER,
        MCP_REQUEST_ID_HEADER,
    };

    let (endpoint, requests) = spawn_header_capture_mcp_server().await;
    let node: Arc<dyn gents_store::identity::NodeIdentity> =
        Arc::new(gents_store::identity::KeyIdentity::generate().unwrap());
    let pool = McpPool::new().with_node_identity(Arc::clone(&node));
    let identity = McpCallIdentity {
        request_id: "request-42".to_string(),
        agent_did: "did:key:z6MkSignedAgent".to_string(),
    };

    pool.call_tool_with_options(
        "identity-service",
        &endpoint,
        "echo",
        serde_json::json!({}),
        McpCallOptions {
            node_did: None,
            connect_timeout: MCP_CONNECT_TIMEOUT,
            retry_policy: McpCallRetryPolicy::default(),
            identity: Some(identity.clone()),
        },
    )
    .await
    .expect("mock MCP call should succeed");

    let signature = {
        let requests = requests.lock().expect("captures lock");
        let call = requests
            .iter()
            .find(|request| request.method == "tools/call")
            .unwrap_or_else(|| panic!("expected a tools/call request, got {requests:?}"));
        assert_eq!(
            call.headers.get(MCP_REQUEST_ID_HEADER).map(String::as_str),
            Some(identity.request_id.as_str())
        );
        assert_eq!(
            call.headers.get(MCP_AGENT_DID_HEADER).map(String::as_str),
            Some(identity.agent_did.as_str())
        );
        assert_eq!(
            call.headers.get(MCP_NODE_DID_HEADER).map(String::as_str),
            Some(node.did())
        );
        assert_eq!(
            call.headers
                .get(MCP_IDENTITY_SIGNATURE_VERSION_HEADER)
                .map(String::as_str),
            Some(MCP_IDENTITY_SIGNATURE_VERSION)
        );
        decode_hex(
            call.headers
                .get(MCP_IDENTITY_SIGNATURE_HEADER)
                .expect("signed call identity header"),
        )
    };
    let payload = call_signing_payload(node.did(), &identity.request_id, &identity.agent_did)
        .expect("signing payload");
    assert!(
        node.verify(node.did(), &payload, &signature)
            .await
            .expect("verify signature"),
        "the node key must verify the call identity the proxy receives"
    );
}

#[nuclei::test]
async fn streamable_http_signed_call_identity_reuses_connection_across_list_and_calls() {
    use crate::mcp::identity_headers::{
        call_signing_payload, McpCallIdentity, MCP_AGENT_DID_HEADER, MCP_IDENTITY_SIGNATURE_HEADER,
        MCP_NODE_DID_HEADER, MCP_REQUEST_ID_HEADER,
    };

    let (endpoint, requests) = spawn_header_capture_mcp_server().await;
    let node: Arc<dyn gents_store::identity::NodeIdentity> =
        Arc::new(gents_store::identity::KeyIdentity::generate().unwrap());
    let pool = McpPool::new().with_node_identity(Arc::clone(&node));

    pool.list_tools("reuse-service", &endpoint)
        .await
        .expect("list_tools should succeed");

    let first_identity = McpCallIdentity {
        request_id: "request-1".to_string(),
        agent_did: "did:key:z6MkAgentOne".to_string(),
    };
    let second_identity = McpCallIdentity {
        request_id: "request-2".to_string(),
        agent_did: "did:key:z6MkAgentTwo".to_string(),
    };
    for identity in [&first_identity, &second_identity] {
        pool.call_tool_with_options(
            "reuse-service",
            &endpoint,
            "echo",
            serde_json::json!({}),
            McpCallOptions {
                node_did: None,
                connect_timeout: MCP_CONNECT_TIMEOUT,
                retry_policy: McpCallRetryPolicy::default(),
                identity: Some(identity.clone()),
            },
        )
        .await
        .expect("signed call should succeed");
    }

    let (initialize_count, list_has_identity, captured_calls) = {
        let requests = requests.lock().expect("captures lock");
        let initialize_count = requests
            .iter()
            .filter(|request| request.method == "initialize")
            .count();
        let list_has_identity = requests
            .iter()
            .filter(|request| request.method == "tools/list")
            .any(|request| request.headers.contains_key(MCP_IDENTITY_SIGNATURE_HEADER));
        let captured_calls: Vec<_> = requests
            .iter()
            .filter(|request| request.method == "tools/call")
            .map(|request| request.headers.clone())
            .collect();
        (initialize_count, list_has_identity, captured_calls)
    };

    assert_eq!(
        initialize_count, 1,
        "list_tools and signed calls with different identities must reuse one MCP connection"
    );
    assert!(
        !list_has_identity,
        "tools/list must not carry per-call identity headers"
    );
    assert_eq!(captured_calls.len(), 2);

    for (headers, identity) in captured_calls
        .iter()
        .zip([&first_identity, &second_identity])
    {
        assert_eq!(
            headers.get(MCP_REQUEST_ID_HEADER).map(String::as_str),
            Some(identity.request_id.as_str())
        );
        assert_eq!(
            headers.get(MCP_AGENT_DID_HEADER).map(String::as_str),
            Some(identity.agent_did.as_str())
        );
        assert_eq!(
            headers.get(MCP_NODE_DID_HEADER).map(String::as_str),
            Some(node.did())
        );
        let signature = decode_hex(
            headers
                .get(MCP_IDENTITY_SIGNATURE_HEADER)
                .expect("signed call identity header"),
        );
        let payload = call_signing_payload(node.did(), &identity.request_id, &identity.agent_did)
            .expect("signing payload");
        assert!(
            node.verify(node.did(), &payload, &signature)
                .await
                .expect("verify signature"),
            "each reused-connection call must carry its own valid signature"
        );
    }
}

#[nuclei::test]
async fn mcp_pool_reconnects_when_trace_context_changes() {
    let sequence = Arc::new(AtomicUsize::new(0));
    let sequence_for_headers = Arc::clone(&sequence);
    let (endpoint, requests) = spawn_header_capture_mcp_server().await;
    let pool = McpPool::new().with_trace_context_headers(move || {
        let sequence = sequence_for_headers.fetch_add(1, Ordering::SeqCst) + 1;
        RapidHashMap::from_iter([(
            "traceparent".to_string(),
            format!("00-{sequence:032x}-00f067aa0ba902b7-01"),
        )])
    });

    pool.list_tools("trace-refresh-service", &endpoint)
        .await
        .expect("first mock MCP list_tools should succeed");
    pool.list_tools("trace-refresh-service", &endpoint)
        .await
        .expect("second mock MCP list_tools should succeed");

    let requests = requests.lock().expect("captures lock");
    let traceparents = requests
        .iter()
        .filter(|request| request.method == "tools/list")
        .filter_map(|request| request.traceparent_header.as_deref())
        .collect::<Vec<_>>();

    assert!(
        traceparents.len() >= 2,
        "expected two tools/list requests with trace context, got {requests:?}"
    );
    assert_ne!(
        traceparents[0], traceparents[1],
        "cached MCP connections must refresh when the propagated trace context changes"
    );
}

#[nuclei::test]
async fn replacing_connection_terminates_old_streamable_http_session() {
    let sequence = Arc::new(AtomicUsize::new(0));
    let sequence_for_headers = Arc::clone(&sequence);
    let server = spawn_session_tracking_mcp_server().await;
    let pool = McpPool::new().with_trace_context_headers(move || {
        let sequence = sequence_for_headers.fetch_add(1, Ordering::SeqCst) + 1;
        RapidHashMap::from_iter([(
            "traceparent".to_string(),
            format!("00-{sequence:032x}-00f067aa0ba902b7-01"),
        )])
    });

    pool.list_tools("session-service", &server.endpoint)
        .await
        .expect("first mock MCP list_tools should succeed");
    pool.list_tools("session-service", &server.endpoint)
        .await
        .expect("second mock MCP list_tools should succeed");

    server
        .wait_log(
            std::time::Duration::from_secs(5),
            "expected a DELETE for the replaced connection's session-1; \
             without it every reconnect leaks a server-side session",
            |log| {
                log.iter().any(|entry| {
                    entry.http_method == "DELETE"
                        && entry.session_id.as_deref() == Some("session-1")
                })
            },
        )
        .await;
}

#[nuclei::test]
async fn evicting_connection_terminates_streamable_http_session() {
    let server = spawn_session_tracking_mcp_server().await;
    let pool = McpPool::new();

    pool.list_tools("evict-service", &server.endpoint)
        .await
        .expect("mock MCP list_tools should succeed");
    pool.remove("evict-service").await;

    server
        .wait_log(
            std::time::Duration::from_secs(5),
            "expected a session DELETE after McpPool::remove; \
             evicted connections must not orphan server-side sessions",
            |log| log.iter().any(|entry| entry.http_method == "DELETE"),
        )
        .await;
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn idle_connection_past_ttl_is_replaced_on_next_use() {
    let server = spawn_session_tracking_mcp_server().await;
    let pool = McpPool::new().with_idle_ttl(std::time::Duration::from_millis(50));

    pool.list_tools("ttl-service", &server.endpoint)
        .await
        .expect("first mock MCP list_tools should succeed");
    nuclei::time::pause();
    nuclei::time::advance(std::time::Duration::from_millis(120)).await;
    nuclei::time::resume();
    pool.list_tools("ttl-service", &server.endpoint)
        .await
        .expect("second mock MCP list_tools should succeed");

    server
        .wait_log(
            std::time::Duration::from_secs(5),
            "expected the idle connection to be replaced (2 initializes) and its \
             session-1 deleted after the idle TTL elapsed",
            |log| {
                let sessions_created = log
                    .iter()
                    .filter(|entry| entry.rpc_method.as_deref() == Some("initialize"))
                    .count();
                let deleted = log.iter().any(|entry| {
                    entry.http_method == "DELETE"
                        && entry.session_id.as_deref() == Some("session-1")
                });
                sessions_created >= 2 && deleted
            },
        )
        .await;
}

#[nuclei::test]
async fn connection_within_idle_ttl_is_reused() {
    let server = spawn_session_tracking_mcp_server().await;
    let pool = McpPool::new().with_idle_ttl(std::time::Duration::from_secs(600));

    pool.list_tools("fresh-service", &server.endpoint)
        .await
        .expect("first mock MCP list_tools should succeed");
    pool.list_tools("fresh-service", &server.endpoint)
        .await
        .expect("second mock MCP list_tools should succeed");

    let log = server.log.lock().expect("http log lock");
    let sessions_created = log
        .iter()
        .filter(|entry| entry.rpc_method.as_deref() == Some("initialize"))
        .count();
    assert_eq!(
        sessions_created, 1,
        "a connection inside its idle TTL must be reused, got {log:?}"
    );
}

#[derive(Debug)]
pub(crate) struct CapturedMcpHttpRequest {
    pub(crate) method: String,
    pub(crate) node_did_header: Option<String>,
    traceparent_header: Option<String>,
    headers: RapidHashMap<String, String>,
}

pub(crate) async fn spawn_header_capture_mcp_server(
) -> (String, Arc<Mutex<Vec<CapturedMcpHttpRequest>>>) {
    spawn_http_server(mcp_http_response).await
}

async fn spawn_http_server(
    reply: fn(&str, Option<serde_json::Value>) -> String,
) -> (String, Arc<Mutex<Vec<CapturedMcpHttpRequest>>>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock MCP server");
    let addr = listener.local_addr().expect("mock MCP server address");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let captures = Arc::clone(&requests);

    nuclei::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let captures = Arc::clone(&captures);
            nuclei::spawn(async move {
                let Ok(request) = read_mcp_http_request(&mut stream).await else {
                    return;
                };
                let response = reply(&request.method, request.id);
                captures
                    .lock()
                    .expect("captures lock")
                    .push(CapturedMcpHttpRequest {
                        method: request.method,
                        node_did_header: request.node_did_header,
                        traceparent_header: request.traceparent_header,
                        headers: request.headers,
                    });
                let _ = stream.write_all(response.as_bytes()).await;
            })
            .detach();
        }
    })
    .detach();

    (format!("http://{addr}/mcp"), requests)
}

#[derive(Debug)]
struct SessionHttpLogEntry {
    http_method: String,
    session_id: Option<String>,
    rpc_method: Option<String>,
}

struct SessionHttpServer {
    endpoint: String,
    log: Arc<Mutex<Vec<SessionHttpLogEntry>>>,
    changes: nuclei::sync::watch::Receiver<usize>,
}

impl SessionHttpServer {
    async fn wait_log(
        &self,
        timeout: std::time::Duration,
        message: &str,
        mut predicate: impl FnMut(&[SessionHttpLogEntry]) -> bool,
    ) {
        let mut changes = self.changes.clone();
        nuclei::time::timeout(timeout, async {
            loop {
                let _ = *changes.borrow_and_update();
                {
                    let log = self.log.lock().expect("http log lock");
                    if predicate(&log) {
                        return;
                    }
                }
                if changes.changed().await.is_err() {
                    panic!(
                        "{message}: mock server stopped; log: {:?}",
                        self.log.lock().expect("http log lock")
                    );
                }
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "{message}. log: {:?}",
                self.log.lock().expect("http log lock")
            )
        });
    }
}

async fn spawn_session_tracking_mcp_server() -> SessionHttpServer {
    spawn_session_http_server(
        "HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    )
    .await
}

async fn spawn_session_http_server(get_response: &'static str) -> SessionHttpServer {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock MCP server");
    let addr = listener.local_addr().expect("mock MCP server address");
    let log = Arc::new(Mutex::new(Vec::new()));
    let log_for_server = Arc::clone(&log);
    let session_counter = Arc::new(AtomicUsize::new(0));
    let (changed_tx, changes) = nuclei::sync::watch::channel(0usize);

    nuclei::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let log = Arc::clone(&log_for_server);
            let session_counter = Arc::clone(&session_counter);
            let changed_tx = changed_tx.clone();
            nuclei::spawn(async move {
                let Ok(request) = read_mcp_http_request(&mut stream).await else {
                    return;
                };
                log.lock()
                    .expect("http log lock")
                    .push(SessionHttpLogEntry {
                        http_method: request.http_method.clone(),
                        session_id: request.session_id_header.clone(),
                        rpc_method: (!request.method.is_empty()).then(|| request.method.clone()),
                    });
                changed_tx.send_modify(|n| *n += 1);
                let response = match request.http_method.as_str() {
                    "DELETE" => "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string(),
                    "GET" => get_response.to_string(),
                    _ => {
                        let session_header = if request.method == "initialize" {
                            let n = session_counter.fetch_add(1, Ordering::SeqCst) + 1;
                            Some(format!("session-{n}"))
                        } else {
                            None
                        };
                        mcp_http_response_with_session(
                            &request.method,
                            request.id,
                            session_header.as_deref(),
                        )
                    }
                };
                let _ = stream.write_all(response.as_bytes()).await;
            })
            .detach();
        }
    })
    .detach();

    SessionHttpServer {
        endpoint: format!("http://{addr}/mcp"),
        log,
        changes,
    }
}

fn mcp_http_response_with_session(
    method: &str,
    id: Option<serde_json::Value>,
    session_id: Option<&str>,
) -> String {
    let base = mcp_http_response(method, id);
    match session_id {
        Some(session_id) => base.replacen(
            "\r\nContent-Type:",
            &format!("\r\nMcp-Session-Id: {session_id}\r\nContent-Type:"),
            1,
        ),
        None => base,
    }
}

struct ParsedMcpHttpRequest {
    method: String,
    id: Option<serde_json::Value>,
    node_did_header: Option<String>,
    traceparent_header: Option<String>,
    http_method: String,
    session_id_header: Option<String>,
    headers: RapidHashMap<String, String>,
    body: serde_json::Value,
}

impl ParsedMcpHttpRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }
}

async fn read_mcp_http_request(stream: &mut TcpStream) -> std::io::Result<ParsedMcpHttpRequest> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = find_bytes(&buf, b"\r\n\r\n") {
            break pos;
        }
    };

    let header_block = String::from_utf8_lossy(&buf[..header_end]);
    let http_method = header_block
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().next())
        .unwrap_or_default()
        .to_string();
    let mut headers = RapidHashMap::new();
    for line in header_block.lines().skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let session_id_header = headers.get("mcp-session-id").cloned();
    let content_length = headers
        .get("content-length")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    let node_did_header = headers.get(NODE_DID_HEADER).cloned();
    let traceparent_header = headers.get("traceparent").cloned();

    let body_start = header_end + b"\r\n\r\n".len();
    while buf.len() < body_start + content_length {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let body = &buf[body_start..body_start + content_length];
    let body: serde_json::Value =
        serde_json::from_slice(body).unwrap_or_else(|_| serde_json::json!({}));
    let method = body
        .get("method")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string();
    let id = body.get("id").cloned();

    Ok(ParsedMcpHttpRequest {
        method,
        id,
        node_did_header,
        traceparent_header,
        http_method,
        session_id_header,
        headers,
        body,
    })
}

fn decode_hex(value: &str) -> Vec<u8> {
    fn digit(byte: u8) -> u8 {
        match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            _ => panic!("not a lowercase hex digit: {byte}"),
        }
    }
    let (chunks, remainder) = value.as_bytes().as_chunks::<2>();
    assert!(
        remainder.is_empty(),
        "hex string must have even length: {value}"
    );
    chunks
        .iter()
        .map(|[high, low]| digit(*high) * 16 + digit(*low))
        .collect()
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn mcp_http_response(method: &str, id: Option<serde_json::Value>) -> String {
    if method == "notifications/initialized" {
        return "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            .to_string();
    }

    let id = id.unwrap_or_else(|| serde_json::json!(0));
    let result = match method {
        "initialize" => serde_json::json!({
            "protocolVersion": "2025-06-18",
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "header-capture-mcp", "version": "0.1.0" }
        }),
        "tools/list" => serde_json::json!({ "tools": [] }),
        _ => serde_json::json!({}),
    };
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
    .to_string();
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
}

#[nuclei::test]
async fn list_changed_in_a_call_response_invalidates_the_flat_catalog() {
    let (endpoint, _) = spawn_http_server(|method, id| {
        if method != "tools/call" {
            return mcp_http_response(method, id);
        }
        let change = serde_json::json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed"});
        let result = serde_json::json!({"jsonrpc":"2.0","id":id,"result":{"content":[]}});
        let body = format!("data: {change}\n\ndata: {result}\n\n");
        format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len())
    }).await;
    let pool = McpPool::new();
    pool.list_tools("shared", &endpoint).await.unwrap();
    assert!(pool.flat_catalog("shared", &endpoint, None).await.is_some());
    pool.call_tool("shared", &endpoint, "reply", serde_json::json!({}))
        .await
        .unwrap();
    assert!(pool.flat_catalog("shared", &endpoint, None).await.is_none());
}

fn pending_connect_pool() -> McpPool {
    McpPool::new_with_connector(|_service_id, _endpoint, _node_did, _trace_headers| async {
        std::future::pending::<anyhow::Result<McpConnection>>().await
    })
}

#[nuclei::test(start_paused = true)]
async fn hung_connect_is_internally_bounded() {
    let pool = pending_connect_pool();
    let result = nuclei::time::timeout(
        std::time::Duration::from_secs(3600),
        pool.list_tools("hf-data", "http://strangenas:9200/mcp"),
    )
    .await
    .expect("list_tools must internally bound a hung MCP connect");
    let error = result.expect_err("hung connect must surface an error");
    let message = format!("{error:#}");
    assert!(
        message.contains("timed out"),
        "expected a timeout error, got: {message}"
    );
}

#[nuclei::test(start_paused = true)]
async fn hung_list_call_is_internally_bounded() {
    let pool = McpPool::new_with_list_tools_handler(|_service_id, _endpoint| async {
        std::future::pending::<anyhow::Result<ListToolsResult>>().await
    });
    let result = nuclei::time::timeout(
        std::time::Duration::from_secs(3600),
        pool.list_tools("hf-data", "http://strangenas:9200/mcp"),
    )
    .await
    .expect("list_tools must internally bound a hung tools/list call");
    let error = result.expect_err("hung list call must surface an error");
    let message = format!("{error:#}");
    assert!(
        message.contains("timed out"),
        "expected a timeout error, got: {message}"
    );
}

#[nuclei::test(start_paused = true)]
async fn hung_connect_does_not_wedge_other_services() {
    let hung_entered = Arc::new(nuclei::sync::Notify::new());
    let hung_entered_for_fn = Arc::clone(&hung_entered);
    let pool = McpPool::new_with_connector(move |service_id, endpoint, node_did, trace_headers| {
        let hung_entered = Arc::clone(&hung_entered_for_fn);
        async move {
            if service_id == "hf-data" {
                hung_entered.notify_one();
                std::future::pending::<()>().await;
            }
            Ok(McpConnection {
                catalog: Default::default(),
                is_modern: false,
                endpoint,
                node_did_header: node_did,
                trace_context_headers: trace_headers,
                list_tools_fn: Box::new(|| Box::pin(async { Ok(ListToolsResult::default()) })),
                call_tool_fn: Box::new(|_params, _param_headers, _headers| {
                    Box::pin(async {
                        Err(McpCallFailure::new(
                            McpCallFailureClass::ProtocolOrToolError,
                            "call_tool was not expected",
                        ))
                    })
                }),
                get_task_fn: super::unexpected_get_task_fn(),
                cancel_task_fn: super::unexpected_cancel_task_fn(),
                last_used: super::fresh_last_used(),
                resume_policy: SessionResumePolicy::detached(&service_id),
            })
        }
    });

    let hung_pool = pool.clone();
    let hung = nuclei::spawn(async move {
        let _ = hung_pool
            .list_tools("hf-data", "http://strangenas:9200/mcp")
            .await;
    });
    hung_entered.notified().await;

    let started = nuclei::time::Instant::now();
    let healthy = nuclei::time::timeout(
        std::time::Duration::from_secs(3600),
        pool.list_tools("x-data", "http://studio-1:9198/mcp"),
    )
    .await
    .expect("a hung connect for one service must not block other services");
    assert!(healthy.is_ok(), "healthy service must list tools");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "healthy service waited {:?} behind the hung connect — connect must \
         not hold the pool lock",
        started.elapsed()
    );

    hung.abort();
}

fn counting_pool(
    connect_attempts: Arc<AtomicUsize>,
    policies: Arc<Mutex<Vec<Arc<SessionResumePolicy>>>>,
    poison_at_creation: bool,
) -> McpPool {
    McpPool::new_with_connector(move |service_id, endpoint, node_did, trace_headers| {
        let connect_attempts = Arc::clone(&connect_attempts);
        let policies = Arc::clone(&policies);
        async move {
            connect_attempts.fetch_add(1, Ordering::SeqCst);
            let resume_policy = SessionResumePolicy::detached(&service_id);
            if poison_at_creation {
                resume_policy.poison_for_test();
            }
            policies
                .lock()
                .expect("policies lock")
                .push(Arc::clone(&resume_policy));
            Ok(McpConnection {
                catalog: Default::default(),
                is_modern: false,
                endpoint,
                node_did_header: node_did,
                trace_context_headers: trace_headers,
                last_used: super::fresh_last_used(),
                resume_policy,
                list_tools_fn: Box::new(|| Box::pin(async { Ok(ListToolsResult::default()) })),
                call_tool_fn: Box::new(|_params, _param_headers, _headers| {
                    Box::pin(async {
                        Err(McpCallFailure::new(
                            McpCallFailureClass::ProtocolOrToolError,
                            "call_tool was not expected",
                        ))
                    })
                }),
                get_task_fn: super::unexpected_get_task_fn(),
                cancel_task_fn: super::unexpected_cancel_task_fn(),
            })
        }
    })
}

#[nuclei::test]
async fn poisoned_session_is_replaced_on_next_use() {
    let connect_attempts = Arc::new(AtomicUsize::new(0));
    let policies = Arc::new(Mutex::new(Vec::new()));
    let pool = counting_pool(Arc::clone(&connect_attempts), Arc::clone(&policies), false);

    pool.list_tools("resume-service", "http://mcp.test/mcp")
        .await
        .expect("first list_tools should succeed");
    assert_eq!(connect_attempts.load(Ordering::SeqCst), 1);

    policies.lock().expect("policies lock")[0].poison_for_test();

    pool.list_tools("resume-service", "http://mcp.test/mcp")
        .await
        .expect("list_tools after poisoning should succeed on a fresh session");
    assert_eq!(
        connect_attempts.load(Ordering::SeqCst),
        2,
        "a poisoned session must be replaced, not reused"
    );

    pool.list_tools("resume-service", "http://mcp.test/mcp")
        .await
        .expect("healthy fresh session should be reused");
    assert_eq!(
        connect_attempts.load(Ordering::SeqCst),
        2,
        "the healthy replacement must be reused, not churned"
    );

    assert_eq!(
        pool.resume_stats("resume-service")
            .session_reinits
            .load(Ordering::SeqCst),
        1,
        "the poison-triggered replacement must be counted"
    );
}

#[nuclei::test(start_paused = true)]
async fn repeated_connect_failures_park_the_service() {
    let connect_attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_fn = Arc::clone(&connect_attempts);
    let pool =
        McpPool::new_with_connector(move |_service_id, _endpoint, _node_did, _trace_headers| {
            let attempts = Arc::clone(&attempts_for_fn);
            async move {
                attempts.fetch_add(1, Ordering::SeqCst);
                anyhow::bail!("connection refused")
            }
        });

    let mut parked_failures = 0usize;
    for _ in 0..240 {
        let error = pool
            .list_tools("down-service", "http://mcp.test/mcp")
            .await
            .expect_err("connects to a dead service must fail");
        if format!("{error:#}").contains("parked") {
            parked_failures += 1;
        }
        nuclei::time::advance(std::time::Duration::from_secs(30)).await;
    }

    let attempts = connect_attempts.load(Ordering::SeqCst);
    assert!(
        attempts <= 30,
        "connect attempts must be park-bounded over simulated time, got {attempts} in 240 calls"
    );
    assert!(
        parked_failures >= 200,
        "most calls to a parked service must fail fast without a connect \
         attempt, got {parked_failures} parked failures"
    );
}

#[nuclei::test(start_paused = true)]
async fn server_that_kills_every_fresh_session_gets_parked() {
    let connect_attempts = Arc::new(AtomicUsize::new(0));
    let policies = Arc::new(Mutex::new(Vec::new()));
    let pool = counting_pool(Arc::clone(&connect_attempts), policies, true);

    for _ in 0..600 {
        let _ = pool
            .list_tools("flapping-service", "http://mcp.test/mcp")
            .await;
        nuclei::time::advance(std::time::Duration::from_secs(10)).await;
    }

    let attempts = connect_attempts.load(Ordering::SeqCst);
    assert!(
        attempts <= 35,
        "session re-inits against a flapping server must be park-bounded, \
         got {attempts} connects in 600 calls"
    );
}

#[nuclei::test(start_paused = true)]
async fn concurrent_callers_to_struck_service_share_one_dial() {
    let connect_attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_fn = Arc::clone(&connect_attempts);
    let release_dial = Arc::new(nuclei::sync::Notify::new());
    let release_for_fn = Arc::clone(&release_dial);
    let pool =
        McpPool::new_with_connector(move |_service_id, _endpoint, _node_did, _trace_headers| {
            let attempts = Arc::clone(&attempts_for_fn);
            let release = Arc::clone(&release_for_fn);
            async move {
                let attempt = attempts.fetch_add(1, Ordering::SeqCst) + 1;
                if attempt >= 2 {
                    release.notified().await;
                }
                anyhow::bail!("connection refused")
            }
        });

    let _ = pool
        .list_tools("struck-service", "http://mcp.test/mcp")
        .await;
    assert_eq!(connect_attempts.load(Ordering::SeqCst), 1);
    nuclei::time::advance(std::time::Duration::from_secs(2)).await;

    let mut set = nuclei::task::JoinSet::new();
    for _ in 0..8 {
        let pool = pool.clone();
        set.spawn(async move {
            pool.list_tools("struck-service", "http://mcp.test/mcp")
                .await
        });
    }
    let mut fast_failures = 0usize;
    while set.len() > 1 {
        let error = set
            .join_next()
            .await
            .expect("follower task")
            .expect("task join")
            .expect_err("dials to a dead service must fail");
        let message = format!("{error:#}");
        if message.contains("parked") || message.contains("already in flight") {
            fast_failures += 1;
        }
    }
    release_dial.notify_waiters();
    let leader = set
        .join_next()
        .await
        .expect("leader task")
        .expect("task join")
        .expect_err("dials to a dead service must fail");
    let leader_message = format!("{leader:#}");
    if leader_message.contains("parked") || leader_message.contains("already in flight") {
        fast_failures += 1;
    }

    assert_eq!(
        connect_attempts.load(Ordering::SeqCst),
        2,
        "concurrent callers past an expired horizon must share one dial"
    );
    assert_eq!(
        fast_failures, 7,
        "the seven followers must fail fast without dialing"
    );
}

#[nuclei::test(start_paused = true)]
async fn healthy_service_concurrent_cold_connects_stay_benign() {
    let connect_attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_fn = Arc::clone(&connect_attempts);
    let barrier = Arc::new(nuclei::sync::Barrier::new(4));
    let barrier_for_fn = Arc::clone(&barrier);
    let pool = McpPool::new_with_connector(move |service_id, endpoint, node_did, trace_headers| {
        let attempts = Arc::clone(&attempts_for_fn);
        let barrier = Arc::clone(&barrier_for_fn);
        async move {
            attempts.fetch_add(1, Ordering::SeqCst);
            barrier.wait().await;
            Ok(McpConnection {
                catalog: Default::default(),
                is_modern: false,
                endpoint,
                node_did_header: node_did,
                trace_context_headers: trace_headers,
                last_used: super::fresh_last_used(),
                resume_policy: SessionResumePolicy::detached(&service_id),
                list_tools_fn: Box::new(|| Box::pin(async { Ok(ListToolsResult::default()) })),
                call_tool_fn: Box::new(|_params, _param_headers, _headers| {
                    Box::pin(async {
                        Err(McpCallFailure::new(
                            McpCallFailureClass::ProtocolOrToolError,
                            "call_tool was not expected",
                        ))
                    })
                }),
                get_task_fn: super::unexpected_get_task_fn(),
                cancel_task_fn: super::unexpected_cancel_task_fn(),
            })
        }
    });

    let mut handles = Vec::new();
    for _ in 0..4 {
        let pool = pool.clone();
        handles.push(nuclei::spawn(async move {
            pool.list_tools("cold-service", "http://mcp.test/mcp").await
        }));
    }
    nuclei::time::timeout(std::time::Duration::from_secs(5), async {
        for handle in handles {
            handle
                .await
                .expect("concurrent cold connects to a healthy service must all succeed");
        }
    })
    .await
    .expect("concurrent cold connects must not serialize behind a lock");
    assert_eq!(
        connect_attempts.load(Ordering::SeqCst),
        4,
        "healthy cold starts keep benign duplicate connects (no reservation)"
    );
}

#[nuclei::test(start_paused = true)]
async fn poison_recovery_preserves_list_tools_safe_read_retry() {
    let connect_attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_fn = Arc::clone(&connect_attempts);
    let policies = Arc::new(Mutex::new(Vec::new()));
    let policies_for_fn = Arc::clone(&policies);
    let pool = McpPool::new_with_connector(move |service_id, endpoint, node_did, trace_headers| {
        let attempts = Arc::clone(&attempts_for_fn);
        let policies = Arc::clone(&policies_for_fn);
        async move {
            let attempt = attempts.fetch_add(1, Ordering::SeqCst) + 1;
            let resume_policy = SessionResumePolicy::detached(&service_id);
            policies
                .lock()
                .expect("policies lock")
                .push(Arc::clone(&resume_policy));
            Ok(McpConnection {
                catalog: Default::default(),
                is_modern: false,
                endpoint,
                node_did_header: node_did,
                trace_context_headers: trace_headers,
                last_used: super::fresh_last_used(),
                resume_policy,
                list_tools_fn: Box::new(move || {
                    Box::pin(async move {
                        if attempt == 2 {
                            anyhow::bail!("transport dropped after poison recovery")
                        }
                        Ok(ListToolsResult::default())
                    })
                }),
                call_tool_fn: Box::new(|_params, _param_headers, _headers| {
                    Box::pin(async {
                        Err(McpCallFailure::new(
                            McpCallFailureClass::ProtocolOrToolError,
                            "call_tool was not expected",
                        ))
                    })
                }),
                get_task_fn: super::unexpected_get_task_fn(),
                cancel_task_fn: super::unexpected_cancel_task_fn(),
            })
        }
    });

    pool.list_tools("retry-service", "http://mcp.test/mcp")
        .await
        .expect("first list_tools should succeed");
    policies.lock().expect("policies lock")[0].poison_for_test();

    pool.list_tools("retry-service", "http://mcp.test/mcp")
        .await
        .expect("safe-read retry after poison recovery must not be blocked by parking");

    assert_eq!(
        connect_attempts.load(Ordering::SeqCst),
        3,
        "poison recovery should connect once, then safe-read retry once"
    );
}

#[nuclei::test(start_paused = true)]
async fn parked_endpoint_does_not_block_different_endpoint_for_same_service() {
    let connect_attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_fn = Arc::clone(&connect_attempts);
    let pool =
        McpPool::new_with_connector(move |_service_id, _endpoint, _node_did, _trace_headers| {
            let attempts = Arc::clone(&attempts_for_fn);
            async move {
                attempts.fetch_add(1, Ordering::SeqCst);
                anyhow::bail!("connection refused")
            }
        });

    let _ = pool
        .list_tools("dynamic-service", "http://old-endpoint.test/mcp")
        .await;
    assert_eq!(connect_attempts.load(Ordering::SeqCst), 1);

    let error = pool
        .list_tools("dynamic-service", "http://new-endpoint.test/mcp")
        .await
        .expect_err("new endpoint still fails in this test connector");

    assert!(
        format!("{error:#}").contains("connection refused"),
        "new endpoint should dial and surface connector error, not inherit old endpoint park: {error:#}"
    );
    assert_eq!(
        connect_attempts.load(Ordering::SeqCst),
        2,
        "parking one endpoint must not block a different endpoint"
    );
}

#[nuclei::test(start_paused = true)]
async fn parked_node_did_does_not_block_different_node_did_for_same_service_endpoint() {
    let connect_attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_fn = Arc::clone(&connect_attempts);
    let pool =
        McpPool::new_with_connector(move |_service_id, _endpoint, _node_did, _trace_headers| {
            let attempts = Arc::clone(&attempts_for_fn);
            async move {
                attempts.fetch_add(1, Ordering::SeqCst);
                anyhow::bail!("connection refused")
            }
        });

    let _ = pool
        .list_tools_with_node_did(
            "multi-principal-service",
            "http://mcp.test/mcp",
            Some("did:key:agent-a"),
        )
        .await;
    assert_eq!(connect_attempts.load(Ordering::SeqCst), 1);

    let error = pool
        .list_tools_with_node_did(
            "multi-principal-service",
            "http://mcp.test/mcp",
            Some("did:key:agent-b"),
        )
        .await
        .expect_err("second node still fails in this test connector");

    assert!(
        format!("{error:#}").contains("connection refused"),
        "different node DID should dial and surface connector error, not inherit the first node's park: {error:#}"
    );
    assert_eq!(
        connect_attempts.load(Ordering::SeqCst),
        2,
        "parking one bound node DID must not block a different bound node DID"
    );
}

#[test]
fn probe_releases_park_matches_lean() {
    gents_lean_vocab::families::proofs_mcp_health_recovery_probe_releases_park::replay(
        |input: &gents_lean_vocab::families::proofs_mcp_health_recovery_probe_releases_park::Input<
            StrikeCause,
        >| probe_releases_park(input.strike_cause),
    );
}

/// Time is paused, so only the health checker's probe can end the park.
#[nuclei::test(start_paused = true)]
async fn a_healthy_probe_ends_a_connect_park_for_its_own_header_only() {
    use crate::mcp::health::{
        run_health_check_cycle_for_actor, HealthCheckerOptions, HealthCycleScope, LocalNetwork,
        McpHealthCheckService, ServiceHealthMap,
    };
    let up = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let serving = Arc::clone(&up);
    let service = McpPool::new_with_list_tools_handler(|_, _| async {
        Ok(gents_protocol::mcp::ListToolsResult::default())
    });
    let pool = McpPool::new_with_connector(move |service_id, endpoint, node_did, trace| {
        let connect = serving
            .load(Ordering::SeqCst)
            .then(|| (service.connect_fn)(service_id, endpoint, node_did, trace));
        async move {
            match connect {
                Some(connect) => connect.await,
                None => anyhow::bail!("connection refused"),
            }
        }
    });
    let agent = pool.for_agent("agent");
    let endpoint = "http://mcp.test/mcp";
    let dial = |header| agent.list_tools_with_node_did("returning", endpoint, header);
    for header in [None, Some("node")] {
        let refused = dial(header).await.unwrap_err();
        assert!(format!("{refused:#}").contains("refused"), "{refused:#}");
    }
    up.store(true, Ordering::SeqCst);
    for header in [None, Some("node")] {
        let parked = dial(header).await.unwrap_err();
        assert!(format!("{parked:#}").contains("parked"), "{parked:#}");
    }

    run_health_check_cycle_for_actor(
        vec![McpHealthCheckService {
            service_id: "returning".into(),
            hostname: String::new(),
            tailscale_ip: String::new(),
            lan_ip: String::new(),
            mcp_port: None,
            mcp_path: String::new(),
            endpoint_url: endpoint.into(),
            send_node_did: false,
        }],
        chrono::Utc::now(),
        HealthCycleScope {
            mcp_pool: &pool,
            health_map: &ServiceHealthMap::new(),
            local: LocalNetwork {
                hostname: "local",
                subnet: None,
            },
            options: &HealthCheckerOptions::default(),
        },
        gents_store::test_support::PIN_FIXED_DID,
    )
    .await
    .unwrap();

    dial(None).await.unwrap();
    let parked = dial(Some("node")).await.unwrap_err();
    assert!(format!("{parked:#}").contains("parked"), "{parked:#}");
}

#[nuclei::test(start_paused = true)]
async fn park_strikes_decay_after_quiet_period() {
    let connect_attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_fn = Arc::clone(&connect_attempts);
    let pool =
        McpPool::new_with_connector(move |_service_id, _endpoint, _node_did, _trace_headers| {
            let attempts = Arc::clone(&attempts_for_fn);
            async move {
                attempts.fetch_add(1, Ordering::SeqCst);
                anyhow::bail!("connection refused")
            }
        });

    for _ in 0..5 {
        let _ = pool
            .list_tools("blippy-service", "http://mcp.test/mcp")
            .await;
        nuclei::time::advance(std::time::Duration::from_secs(1000)).await;
    }
    assert_eq!(connect_attempts.load(Ordering::SeqCst), 5);

    nuclei::time::advance(std::time::Duration::from_secs(31 * 60)).await;
    let _ = pool
        .list_tools("blippy-service", "http://mcp.test/mcp")
        .await;
    assert_eq!(connect_attempts.load(Ordering::SeqCst), 6);

    nuclei::time::advance(std::time::Duration::from_secs(3)).await;
    let _ = pool
        .list_tools("blippy-service", "http://mcp.test/mcp")
        .await;
    assert_eq!(
        connect_attempts.load(Ordering::SeqCst),
        7,
        "decayed strikes must not inherit the pre-quiet park horizon"
    );
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn empty_stream_resume_is_terminal_and_reinitializes() {
    let server = spawn_empty_sse_stream_mcp_server().await;
    let pool = McpPool::new();

    pool.list_tools("resume-storm-service", &server.endpoint)
        .await
        .expect("first mock MCP list_tools should succeed");

    let stats = pool.resume_stats("resume-storm-service");
    nuclei::time::timeout(std::time::Duration::from_secs(10), stats.wait_poisoned())
        .await
        .unwrap_or_else(|_| {
            panic!(
                "session should have been poisoned after the empty-stream resume; log: {:?}",
                server.log.lock().expect("http log lock")
            )
        });

    nuclei::time::pause();
    for _ in 0..5 {
        nuclei::time::advance(std::time::Duration::from_millis(500)).await;
        nuclei::task::yield_now().await;
    }
    nuclei::time::resume();
    {
        let log = server.log.lock().expect("http log lock");
        let gets = log.iter().filter(|e| e.http_method == "GET").count();
        assert_eq!(
            gets, 2,
            "expected exactly the initial GET plus one resume attempt, got {gets}: {log:?}"
        );
    }

    pool.list_tools("resume-storm-service", &server.endpoint)
        .await
        .expect("list_tools after poisoning should succeed on a fresh session");

    server
        .wait_log(
            std::time::Duration::from_secs(5),
            "expected a second initialize and a DELETE for session-1 after \
             the poisoned session was replaced",
            |log| {
                let initializes = log
                    .iter()
                    .filter(|e| e.rpc_method.as_deref() == Some("initialize"))
                    .count();
                let deleted = log.iter().any(|e| {
                    e.http_method == "DELETE" && e.session_id.as_deref() == Some("session-1")
                });
                initializes >= 2 && deleted
            },
        )
        .await;
    assert_eq!(
        stats.session_reinits.load(Ordering::SeqCst),
        1,
        "the poison-triggered re-initialization must be counted"
    );
}

async fn spawn_empty_sse_stream_mcp_server() -> SessionHttpServer {
    spawn_session_http_server(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
    )
    .await
}

#[nuclei::test]
async fn principal_cache_scope_does_not_depend_on_outbound_header() {
    let pool =
        McpPool::new_with_list_tools_handler(|_, _| async { Ok(ListToolsResult::default()) });
    let first = pool.for_agent("did:test:first");
    let second = pool.for_agent("did:test:second");
    first.list_tools("shared", "http://remote").await.unwrap();
    second.list_tools("shared", "http://remote").await.unwrap();
    let guard = pool.inner.read().await;
    assert_eq!(guard.len(), 2);
    assert!(guard.keys().all(|key| key.node_did_header.is_none()));
    assert!(guard
        .keys()
        .any(|key| key.owner_node_did.as_deref() == Some("did:test:first")));
    assert!(guard
        .keys()
        .any(|key| key.owner_node_did.as_deref() == Some("did:test:second")));
}

#[nuclei::test]
async fn pinned_connection_cannot_be_rebound_between_admission_and_dispatch() {
    let pool = McpPool::new_with_connector(|service, endpoint, header, trace| async move {
        let result = header.clone().unwrap_or_default();
        Ok(McpConnection {
            catalog: Default::default(),
            is_modern: false,
            endpoint,
            node_did_header: header,
            trace_context_headers: trace,
            last_used: fresh_last_used(),
            resume_policy: SessionResumePolicy::detached(&service),
            list_tools_fn: Box::new(|| Box::pin(async { Ok(ListToolsResult::default()) })),
            call_tool_fn: Box::new(move |_, _, _headers| {
                let result = result.clone();
                Box::pin(async move {
                    Ok(CallToolResponse::Complete(
                        gents_protocol::mcp::CallToolResult::success(vec![
                            gents_protocol::mcp::Content::text(result),
                        ]),
                    ))
                })
            }),
            get_task_fn: super::unexpected_get_task_fn(),
            cancel_task_fn: super::unexpected_cancel_task_fn(),
        })
    });
    let first = pool
        .get_or_connect(
            "shared",
            "http://remote",
            Some("did:test:first"),
            ParkAdmission::Normal,
            MCP_CONNECT_TIMEOUT,
        )
        .await
        .unwrap();
    pool.get_or_connect(
        "shared",
        "http://remote",
        Some("did:test:second"),
        ParkAdmission::Normal,
        MCP_CONNECT_TIMEOUT,
    )
    .await
    .unwrap();
    let result = pool
        .call_tool_once(
            &first,
            build_call_tool_params("run", serde_json::json!({})),
            None,
            RapidHashMap::new(),
        )
        .await
        .unwrap()
        .into_complete()
        .unwrap();
    assert_eq!(result.content[0].as_text().unwrap(), "did:test:first");
}

/// Answers every request with one fixed raw HTTP response, like an MCP server
/// that demands authorization before the handshake.
async fn spawn_refusing_mcp_server(response: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind refusing MCP server");
    let addr = listener.local_addr().expect("refusing MCP server address");
    nuclei::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            nuclei::spawn(async move {
                let _ = read_mcp_http_request(&mut stream).await;
                let _ = stream.write_all(response.as_bytes()).await;
            })
            .detach();
        }
    })
    .detach();
    format!("http://{addr}/mcp")
}

const UNAUTHORIZED: &str = "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Bearer resource_metadata=\"https://mcp.example.com/.well-known/oauth-protected-resource\", scope=\"read\", error_description=\"token tok_SECRET expired\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const FORBIDDEN_SCOPE: &str = "HTTP/1.1 403 Forbidden\r\nWWW-Authenticate: Bearer error=\"insufficient_scope\", scope=\"files:write\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

#[nuclei::test]
async fn handshake_401_is_a_typed_auth_refusal_with_its_challenge() {
    let endpoint = spawn_refusing_mcp_server(UNAUTHORIZED).await;
    let error = McpPool::new()
        .list_tools_with_node_did("svc", &endpoint, None)
        .await
        .unwrap_err();
    let refused = error
        .downcast_ref::<McpHandshakeRefused>()
        .unwrap_or_else(|| panic!("expected a typed refusal, got: {error:#}"));
    assert_eq!(
        refused.refusal,
        McpAuthRefusal::Required {
            resource_metadata: Some(
                "https://mcp.example.com/.well-known/oauth-protected-resource".into()
            ),
            scope: Some("read".into()),
        }
    );
    let message = error.to_string();
    assert!(
        message.contains("authorization required (HTTP 401)"),
        "{message}"
    );
    assert!(
        !message.contains("tok_SECRET"),
        "server text must not be echoed: {message}"
    );
}

#[nuclei::test]
async fn handshake_403_scope_challenge_is_a_typed_auth_refusal() {
    let endpoint = spawn_refusing_mcp_server(FORBIDDEN_SCOPE).await;
    let error = McpPool::new()
        .list_tools_with_node_did("svc", &endpoint, None)
        .await
        .unwrap_err();
    let refused = error
        .downcast_ref::<McpHandshakeRefused>()
        .unwrap_or_else(|| panic!("expected a typed refusal, got: {error:#}"));
    assert_eq!(
        refused.refusal,
        McpAuthRefusal::InsufficientScope {
            scope: Some("files:write".into())
        }
    );
}

fn decode_hint_value(value: &str) -> Option<bool> {
    match value {
        "absent" => None,
        "is_false" => Some(false),
        "is_true" => Some(true),
        other => panic!("unexpected Lean HintValue: {other:?}"),
    }
}

#[test]
fn mcp_tool_annotation_classification_matches_lean() {
    gents_lean_vocab::families::tool_execution_mcp_retry_classify_annotations::replay::<
        String,
        McpToolRetryMetadata,
    >(|input| {
        let read_only_hint = decode_hint_value(&input.read_only_hint);
        let idempotent_hint = decode_hint_value(&input.idempotent_hint);
        let annotations = match (read_only_hint, idempotent_hint) {
            (None, None) => None,
            _ => Some(gents_protocol::mcp::ToolAnnotations {
                read_only_hint,
                idempotent_hint,
                ..Default::default()
            }),
        };
        McpToolRetryMetadata::from_annotations(annotations.as_ref())
    });
}

#[nuclei::test]
async fn mcp_call_tool_retry_matches_lean_contract() {
    use gents_lean_vocab::families::contracts_mcp_call_retry::{cases, McpCallRetryOutput};

    for case in cases::<McpCallFailureClass, McpCallRetryDecision, McpToolRetryMetadata>() {
        let connect_attempts = Arc::new(AtomicUsize::new(0));
        let call_attempts = Arc::new(AtomicUsize::new(0));
        let seen_params = Arc::new(Mutex::new(Vec::<CallToolRequestParams>::new()));
        let failure_class = case.input.failure;
        let service_id = format!("retry-contract-{}", case.input.name);
        let endpoint = "http://mcp.test/mcp";

        let connect_attempts_for_fn = Arc::clone(&connect_attempts);
        let call_attempts_for_fn = Arc::clone(&call_attempts);
        let seen_params_for_fn = Arc::clone(&seen_params);
        let pool = McpPool::new_with_connector(
            move |service_id, endpoint, node_did_header, trace_headers| {
                let connect_attempts = Arc::clone(&connect_attempts_for_fn);
                let call_attempts = Arc::clone(&call_attempts_for_fn);
                let seen_params = Arc::clone(&seen_params_for_fn);
                async move {
                    connect_attempts.fetch_add(1, Ordering::SeqCst);
                    match failure_class {
                        McpCallFailureClass::AuthRefused => {
                            return Err(anyhow::Error::new(McpHandshakeRefused {
                                service_id,
                                endpoint,
                                refusal: McpAuthRefusal::Required {
                                    resource_metadata: None,
                                    scope: Some("tools:call".into()),
                                },
                            }));
                        }
                        McpCallFailureClass::ConnectFailed => {
                            anyhow::bail!("connection refused");
                        }
                        _ => {}
                    }
                    Ok(McpConnection {
                        catalog: Default::default(),
                        is_modern: false,
                        endpoint,
                        node_did_header,
                        trace_context_headers: trace_headers,
                        last_used: super::fresh_last_used(),
                        resume_policy: SessionResumePolicy::detached(&service_id),
                        list_tools_fn: Box::new(|| {
                            Box::pin(async { Ok(ListToolsResult::default()) })
                        }),
                        call_tool_fn: Box::new(move |params, _param_headers, _headers| {
                            let call_attempts = Arc::clone(&call_attempts);
                            let seen_params = Arc::clone(&seen_params);
                            Box::pin(async move {
                                call_attempts.fetch_add(1, Ordering::SeqCst);
                                seen_params.lock().expect("seen_params lock").push(params);
                                Err(McpCallFailure::new(
                                    failure_class,
                                    format!("simulated {failure_class:?}"),
                                ))
                            })
                        }),
                        get_task_fn: super::unexpected_get_task_fn(),
                        cancel_task_fn: super::unexpected_cancel_task_fn(),
                    })
                }
            },
        );

        let arguments = serde_json::json!({ "key": "alpha", "count": 7 });
        let max_retries = usize::try_from(case.input.max_retries).expect("max_retries fits usize");
        let policy =
            McpCallRetryPolicy::for_metadata(case.input.metadata).with_max_retries(max_retries);

        let error = pool
            .call_tool_with_options(
                &service_id,
                endpoint,
                "target_tool",
                arguments.clone(),
                McpCallOptions {
                    node_did: None,
                    connect_timeout: MCP_CONNECT_TIMEOUT,
                    retry_policy: policy,
                    identity: None,
                },
            )
            .await
            .expect_err("all-failing attempt sequence must return an error");
        let _ = error;

        let connects = connect_attempts.load(Ordering::SeqCst);
        let calls = call_attempts.load(Ordering::SeqCst);
        let retries_performed = calls.saturating_sub(1);
        let evicted_connection = connects > 1;
        let first_decision = if retries_performed > 0 {
            McpCallRetryDecision::EvictAndRetry
        } else {
            McpCallRetryDecision::FailFinal
        };

        if matches!(
            failure_class,
            McpCallFailureClass::AuthRefused | McpCallFailureClass::ConnectFailed
        ) {
            assert_eq!(
                connects, 1,
                "{}: connect/auth failure must not redial",
                case.input.name
            );
            assert_eq!(
                calls, 0,
                "{}: connect/auth failure must not dispatch call_tool",
                case.input.name
            );
        } else {
            assert_eq!(
                connects, calls,
                "{}: each retry must dial one fresh connection",
                case.input.name
            );
            if !evicted_connection {
                assert!(
                    pool.inner.read().await.contains_key(&super::ParkKey::new(
                        &service_id,
                        endpoint,
                        None
                    )),
                    "{}: non-retried failure must keep the pooled connection",
                    case.input.name
                );
            }
        }

        let captured = seen_params.lock().expect("seen_params lock");
        let expected_params = build_call_tool_params("target_tool", arguments);
        for replay_params in captured.iter() {
            assert_eq!(
                replay_params.name, expected_params.name,
                "{}: retried call must keep identical tool name",
                case.input.name
            );
            assert_eq!(
                replay_params.arguments, expected_params.arguments,
                "{}: retried call must keep identical arguments",
                case.input.name
            );
        }

        case.check(McpCallRetryOutput {
            first_decision,
            retries_performed: retries_performed as u64,
            evicted_connection,
        });
    }
}

/// Spawns a streamable HTTP MCP server whose first `tools/call` drops the TCP
/// socket mid-response and whose second `tools/call` succeeds, or returns a
/// JSON-RPC error / `isError: true` payload depending on tool name.
async fn spawn_flaky_call_tool_mcp_server() -> (String, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind flaky MCP server");
    let addr = listener.local_addr().expect("flaky MCP server address");
    let initialize_count = Arc::new(AtomicUsize::new(0));
    let call_count = Arc::new(AtomicUsize::new(0));
    let init_for_server = Arc::clone(&initialize_count);
    let calls_for_server = Arc::clone(&call_count);

    nuclei::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let init_count = Arc::clone(&init_for_server);
            let call_count = Arc::clone(&calls_for_server);
            nuclei::spawn(async move {
                let Ok(request) = read_mcp_http_request(&mut stream).await else {
                    return;
                };
                if request.http_method == "GET" {
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                    return;
                }
                if request.http_method == "DELETE" {
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                    return;
                }
                match request.method.as_str() {
                    "initialize" => {
                        let session_n = init_count.fetch_add(1, Ordering::SeqCst) + 1;
                        let response = mcp_http_response_with_session(
                            "initialize",
                            request.id,
                            Some(&format!("flaky-session-{session_n}")),
                        );
                        let _ = stream.write_all(response.as_bytes()).await;
                    }
                    "notifications/initialized" => {
                        let response = mcp_http_response("notifications/initialized", None);
                        let _ = stream.write_all(response.as_bytes()).await;
                    }
                    "tools/call" => {
                        let attempt = call_count.fetch_add(1, Ordering::SeqCst) + 1;
                        if attempt == 1 {
                            drop(stream);
                            return;
                        }
                        let body = serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": request.id.unwrap_or_else(|| serde_json::json!(1)),
                            "result": {
                                "content": [{ "type": "text", "text": "recovered-ok" }],
                                "isError": false
                            }
                        })
                        .to_string();
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(response.as_bytes()).await;
                    }
                    other => {
                        let response = mcp_http_response(other, request.id);
                        let _ = stream.write_all(response.as_bytes()).await;
                    }
                }
            })
            .detach();
        }
    })
    .detach();

    (format!("http://{addr}/mcp"), initialize_count, call_count)
}

#[nuclei::test]
async fn streamable_http_idempotent_call_recovers_after_dropped_connection_while_default_does_not()
{
    let (idempotent_endpoint, idempotent_inits, idempotent_calls) =
        spawn_flaky_call_tool_mcp_server().await;
    let pool = McpPool::new();

    let result = pool
        .call_tool_with_options(
            "idempotent-http-svc",
            &idempotent_endpoint,
            "fetch_item",
            serde_json::json!({ "id": "42" }),
            McpCallOptions {
                node_did: None,
                connect_timeout: MCP_CONNECT_TIMEOUT,
                retry_policy: McpCallRetryPolicy::for_metadata(McpToolRetryMetadata::Idempotent),
                identity: None,
            },
        )
        .await
        .expect("idempotent tool call must recover on fresh session after TCP drop")
        .into_complete()
        .expect("expected complete tool result");
    assert_eq!(result.content[0].as_text().unwrap(), "recovered-ok");
    assert_eq!(idempotent_calls.load(Ordering::SeqCst), 2);
    assert_eq!(idempotent_inits.load(Ordering::SeqCst), 2);

    let (default_endpoint, default_inits, default_calls) = spawn_flaky_call_tool_mcp_server().await;
    let error = pool
        .call_tool(
            "default-http-svc",
            &default_endpoint,
            "create_item",
            serde_json::json!({ "id": "42" }),
        )
        .await
        .expect_err("tool without retry metadata must not retry after TCP drop");
    let _ = error;
    assert_eq!(default_calls.load(Ordering::SeqCst), 1);
    assert_eq!(default_inits.load(Ordering::SeqCst), 1);
}

#[test]
fn mcp_call_retry_step_matches_lean() {
    gents_lean_vocab::families::tool_execution_mcp_retry_decide_mcp_call_retry_step::replay::<
        McpCallFailureClass,
        McpCallPhase,
        McpCallRetryDecision,
        McpToolRetryMetadata,
    >(|input| {
        decide_mcp_call_retry_step(
            input.phase,
            input.metadata,
            input.failure,
            input.budget_available,
        )
    });
}

async fn spawn_parsed_mcp_http_server<F>(handler: F) -> String
where
    F: Fn(ParsedMcpHttpRequest) -> Option<String> + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind parsed MCP server");
    let addr = listener.local_addr().expect("parsed MCP server address");
    let handler = Arc::new(handler);

    nuclei::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let handler = Arc::clone(&handler);
            nuclei::spawn(async move {
                let Ok(request) = read_mcp_http_request(&mut stream).await else {
                    return;
                };
                if let Some(response) = handler(request) {
                    let _ = stream.write_all(response.as_bytes()).await;
                }
            })
            .detach();
        }
    })
    .detach();

    format!("http://{addr}/mcp")
}

fn json_http_response(status_line: &str, body: serde_json::Value) -> String {
    let encoded = body.to_string();
    format!(
        "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        encoded.len(),
        encoded
    )
}

#[nuclei::test]
async fn mrtr_continuation_does_not_retry_even_for_read_only_tools_on_2026_server() {
    use gents_protocol::mcp::PROTOCOL_VERSION;

    let discover_count = Arc::new(AtomicUsize::new(0));
    let call_count = Arc::new(AtomicUsize::new(0));
    let discover_for_srv = Arc::clone(&discover_count);
    let call_for_srv = Arc::clone(&call_count);

    let endpoint = spawn_parsed_mcp_http_server(move |request| match request.method.as_str() {
        "server/discover" => {
            discover_for_srv.fetch_add(1, Ordering::SeqCst);
            Some(json_http_response(
                "200 OK",
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": request.id,
                    "result": {
                        "resultType": "complete",
                        "supportedVersions": [PROTOCOL_VERSION],
                        "capabilities": { "tools": {} },
                        "ttlMs": 0,
                        "cacheScope": "private"
                    }
                }),
            ))
        }
        "tools/call" => {
            call_for_srv.fetch_add(1, Ordering::SeqCst);
            None
        }
        _ => Some(json_http_response(
            "404 Not Found",
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": request.id,
                "error": { "code": -32601, "message": "not found" }
            }),
        )),
    })
    .await;

    let pool = McpPool::new();
    let params =
        CallToolRequestParams::new("fetch_item").with_request_state("opaque-continuation-token");
    let error = pool
        .call_tool_params_with_options(
            "mrtr-http-svc",
            &endpoint,
            params,
            McpCallOptions {
                node_did: None,
                connect_timeout: MCP_CONNECT_TIMEOUT,
                retry_policy: McpCallRetryPolicy::for_metadata(McpToolRetryMetadata::ReadOnly),
                identity: None,
            },
        )
        .await
        .expect_err("MRTR continuation must never replay call_tool on TCP drop");
    assert!(
        error.to_string().contains("call_tool:"),
        "expected transport failure error from call_tool, got: {error}"
    );
    assert_eq!(call_count.load(Ordering::SeqCst), 1);
    assert_eq!(discover_count.load(Ordering::SeqCst), 1);
}

#[nuclei::test]
async fn streamable_http_connects_to_2026_only_server_and_enforces_headers_and_result_decoding() {
    use gents_protocol::mcp::{
        decode_mcp_header_value, encode_mcp_header_value, CallToolResponse, TaskStatus,
        MCP_METHOD_HEADER, MCP_NAME_HEADER, MCP_PROTOCOL_VERSION_HEADER,
        META_CLIENT_CAPABILITIES_KEY, META_PROTOCOL_VERSION_KEY, PROTOCOL_VERSION,
        TASKS_EXTENSION_ID,
    };

    type RecordedRequest = (
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<serde_json::Value>,
    );
    let recorded = Arc::new(Mutex::new(Vec::<RecordedRequest>::new()));
    let recorded_for_srv = Arc::clone(&recorded);

    let endpoint = spawn_parsed_mcp_http_server(move |request| {
        recorded_for_srv.lock().expect("recorded").push((
            request.http_method.clone(),
            request.method.clone(),
            request
                .header(MCP_PROTOCOL_VERSION_HEADER)
                .map(str::to_owned),
            request.header(MCP_METHOD_HEADER).map(str::to_owned),
            request.header(MCP_NAME_HEADER).map(str::to_owned),
            request.header("mcp-param-region").map(str::to_owned),
            request.body.pointer("/params/_meta").cloned(),
        ));
        if request.method == "initialize" || request.http_method == "DELETE" {
            return Some(json_http_response(
                "400 Bad Request",
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": request.id,
                    "error": { "code": -32020, "message": "modern-only 2026 server" }
                }),
            ));
        }
        let result = match request.method.as_str() {
            "server/discover" => serde_json::json!({
                "resultType": "complete",
                "supportedVersions": [PROTOCOL_VERSION],
                "capabilities": { "tools": {} },
                "ttlMs": 0,
                "cacheScope": "private",
                "_meta": {
                    "io.modelcontextprotocol/serverInfo": { "name": "stateless-2026", "version": "1.0" }
                }
            }),
            "tools/list" => serde_json::json!({
                "resultType": "complete",
                "ttlMs": 0,
                "cacheScope": "private",
                "tools": [
                    {
                        "name": "deploy_🚀",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "region": { "type": "string", "x-mcp-header": "Region" }
                            }
                        }
                    },
                    {
                        "name": "invalid_header_tool",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "ratio": { "type": "number", "x-mcp-header": "Ratio" }
                            }
                        }
                    }
                ]
            }),
            "tools/call" => match request
                .body
                .pointer("/params/name")
                .and_then(serde_json::Value::as_str)
            {
                Some("needs_approval") => serde_json::json!({
                    "resultType": "input_required",
                    "inputRequests": {
                        "confirm": { "method": "elicitation/create", "params": { "message": "Proceed?" } }
                    },
                    "requestState": "sealed-state-1",
                    "_meta": { "trace": "mrtr-meta" }
                }),
                Some("starts_task") => serde_json::json!({
                    "resultType": "task",
                    "taskId": "task-99",
                    "status": "working",
                    "createdAt": "2026-07-28T10:00:00Z",
                    "lastUpdatedAt": "2026-07-28T10:00:00Z",
                    "ttlMs": null,
                    "pollIntervalMs": 1500,
                    "_meta": { "trace": "task-meta" }
                }),
                _ => serde_json::json!({
                    "resultType": "complete",
                    "content": [{ "type": "text", "text": "done" }],
                    "isError": false
                }),
            },
            _ => {
                return Some(json_http_response(
                    "404 Not Found",
                    serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": request.id,
                        "error": { "code": -32601, "message": "method not found" }
                    }),
                ));
            }
        };
        Some(json_http_response(
            "200 OK",
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": request.id,
                "result": result
            }),
        ))
    })
    .await;

    let client = StreamableHttpClient::connect_on(
        gents_store::test_support::test_edge(),
        StreamableHttpClientConfig::with_uri(endpoint),
    )
    .await
    .expect("2026-only server must connect via server/discover without initialize");
    assert_eq!(client.protocol_version(), PROTOCOL_VERSION);
    assert_eq!(client.server_info().server_info.name, "stateless-2026");

    let listed = client.list_tools().await.expect("tools/list");
    assert_eq!(
        listed
            .tools
            .iter()
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>(),
        vec!["deploy_🚀"],
        "invalid x-mcp-header tool must be filtered out"
    );

    let mut args = serde_json::Map::new();
    args.insert("region".to_owned(), serde_json::json!("us-west1"));
    let mut caller_meta = serde_json::Map::new();
    caller_meta.insert(
        META_PROTOCOL_VERSION_KEY.to_owned(),
        serde_json::json!("1999-01-01"),
    );
    caller_meta.insert("caller_tag".to_owned(), serde_json::json!("keep"));
    let mut deploy_params = CallToolRequestParams::new("deploy_🚀").with_arguments(args);
    deploy_params.meta = Some(caller_meta);
    let called = client
        .call_tool(deploy_params)
        .await
        .expect("non-ASCII tool call with x-mcp-header must succeed");
    assert_eq!(
        called.into_complete().unwrap().content[0].as_text(),
        Some("done")
    );

    let mrtr = client
        .call_tool(CallToolRequestParams::new("needs_approval"))
        .await
        .expect("input_required call should decode");
    match mrtr {
        CallToolResponse::InputRequired(result) => {
            assert_eq!(result.request_state.as_deref(), Some("sealed-state-1"));
            assert_eq!(
                result
                    .meta
                    .as_ref()
                    .and_then(|meta| meta.get("trace"))
                    .and_then(serde_json::Value::as_str),
                Some("mrtr-meta")
            );
        }
        other => panic!("expected InputRequired, got {other:?}"),
    }

    let task = client
        .call_tool(CallToolRequestParams::new("starts_task"))
        .await
        .expect("task call should decode");
    match task {
        CallToolResponse::Task(result) => {
            assert_eq!(result.task_id, "task-99");
            assert_eq!(result.status, TaskStatus::Working);
            assert_eq!(result.poll_interval_ms, Some(1500));
            assert_eq!(
                result
                    .meta
                    .as_ref()
                    .and_then(|meta| meta.get("trace"))
                    .and_then(serde_json::Value::as_str),
                Some("task-meta")
            );
        }
        other => panic!("expected Task, got {other:?}"),
    }

    client.close().await;

    let recorded = recorded.lock().expect("recorded");
    assert!(
        recorded.iter().all(|(http_method, rpc_method, ..)| {
            http_method == "POST"
                && rpc_method != "initialize"
                && rpc_method != "notifications/initialized"
        }),
        "modern 2026 client must never send initialize, notifications/initialized, or DELETE: {recorded:?}"
    );
    let deploy_call = recorded
        .iter()
        .find(|(_, method, _, _, name, ..)| {
            method == "tools/call"
                && name.as_deref() == Some(encode_mcp_header_value("deploy_🚀").as_str())
        })
        .expect("expected encoded Mcp-Name header for deploy_🚀");
    assert_eq!(
        decode_mcp_header_value(deploy_call.4.as_deref().unwrap()).unwrap(),
        "deploy_🚀"
    );
    assert_eq!(deploy_call.5.as_deref(), Some("us-west1"));
    assert_eq!(
        deploy_call
            .6
            .as_ref()
            .and_then(|meta| meta.get("caller_tag"))
            .and_then(serde_json::Value::as_str),
        Some("keep")
    );

    for (_, method, version, mcp_method, _, _, meta) in recorded.iter() {
        assert_eq!(version.as_deref(), Some(PROTOCOL_VERSION));
        assert_eq!(mcp_method.as_deref(), Some(method.as_str()));
        let meta = meta.as_ref().expect("2026 request must carry _meta");
        assert_eq!(
            meta.get(META_PROTOCOL_VERSION_KEY)
                .and_then(serde_json::Value::as_str),
            Some(PROTOCOL_VERSION)
        );
        let caps = meta
            .get(META_CLIENT_CAPABILITIES_KEY)
            .expect("2026 request must carry clientCapabilities");
        assert!(
            caps.get("extensions")
                .and_then(|ext| ext.get(TASKS_EXTENSION_ID))
                .is_some(),
            "2026-07-28 client must advertise io.modelcontextprotocol/tasks: {caps}"
        );
    }
}

#[nuclei::test]
async fn streamable_http_modern_400_error_does_not_fall_back_while_legacy_400_falls_back() {
    use gents_protocol::mcp::{
        JSONRPC_UNSUPPORTED_PROTOCOL_VERSION_CODE, LEGACY_PROTOCOL_VERSION_2025_06_18,
        LEGACY_PROTOCOL_VERSION_2025_11_25,
    };

    let modern_methods = Arc::new(Mutex::new(Vec::<String>::new()));
    let modern_methods_srv = Arc::clone(&modern_methods);
    let modern_400_endpoint = spawn_parsed_mcp_http_server(move |request| {
        modern_methods_srv
            .lock()
            .expect("modern_methods")
            .push(request.method.clone());
        Some(json_http_response(
            "400 Bad Request",
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": request.id,
                "error": {
                    "code": JSONRPC_UNSUPPORTED_PROTOCOL_VERSION_CODE,
                    "message": "Unsupported protocol version",
                    "data": { "supported": ["2099-01-01"], "requested": "2026-07-28" }
                }
            }),
        ))
    })
    .await;

    let err = match StreamableHttpClient::connect_on(
        gents_store::test_support::test_edge(),
        StreamableHttpClientConfig::with_uri(modern_400_endpoint),
    )
    .await
    {
        Ok(_) => panic!("modern 400 -32022 must fail"),
        Err(err) => err,
    };
    assert!(
        matches!(err, McpClientError::Rpc(ref rpc) if rpc.code == JSONRPC_UNSUPPORTED_PROTOCOL_VERSION_CODE),
        "expected typed -32022 Rpc error, got {err:?}"
    );
    assert_eq!(
        *modern_methods.lock().expect("modern_methods"),
        vec!["server/discover".to_owned()],
        "modern 400 -32022 must NOT fall back to legacy initialize"
    );

    let legacy_init_versions = Arc::new(Mutex::new(Vec::<String>::new()));
    let legacy_init_srv = Arc::clone(&legacy_init_versions);
    let legacy_400_endpoint = spawn_parsed_mcp_http_server(move |request| {
        match request.method.as_str() {
            "server/discover" => Some(
                "HTTP/1.1 400 Bad Request\r\nContent-Length: 11\r\nConnection: close\r\n\r\nbad request"
                    .to_owned(),
            ),
            "initialize" => {
                if let Some(version) = request
                    .body
                    .pointer("/params/protocolVersion")
                    .and_then(serde_json::Value::as_str)
                {
                    legacy_init_srv
                        .lock()
                        .expect("legacy_init")
                        .push(version.to_owned());
                }
                Some(json_http_response(
                    "200 OK",
                    serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": request.id,
                        "result": {
                            "protocolVersion": LEGACY_PROTOCOL_VERSION_2025_06_18,
                            "capabilities": { "tools": {} },
                            "serverInfo": { "name": "legacy-2025", "version": "1.0" }
                        }
                    }),
                ))
            }
            "notifications/initialized" => Some(
                "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_owned(),
            ),
            _ => None,
        }
    })
    .await;

    let legacy_client = StreamableHttpClient::connect_on(
        gents_store::test_support::test_edge(),
        StreamableHttpClientConfig::with_uri(legacy_400_endpoint),
    )
    .await
    .expect("legacy 400 non-modern error must fall back to initialize");
    assert_eq!(
        legacy_client.protocol_version(),
        LEGACY_PROTOCOL_VERSION_2025_06_18
    );
    assert_eq!(
        *legacy_init_versions.lock().expect("legacy_init"),
        vec![LEGACY_PROTOCOL_VERSION_2025_11_25.to_owned()],
        "legacy fallback must request highest legacy version, never 2026-07-28"
    );
}

#[nuclei::test]
async fn streamable_http_2026_retry_preserves_mcp_param_headers_across_reconnect() {
    use gents_protocol::mcp::PROTOCOL_VERSION;

    let discover_count = Arc::new(AtomicUsize::new(0));
    let call_count = Arc::new(AtomicUsize::new(0));
    let seen_region_headers = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let discover_for_srv = Arc::clone(&discover_count);
    let call_for_srv = Arc::clone(&call_count);
    let headers_for_srv = Arc::clone(&seen_region_headers);

    let endpoint = spawn_parsed_mcp_http_server(move |request| match request.method.as_str() {
        "server/discover" => {
            discover_for_srv.fetch_add(1, Ordering::SeqCst);
            Some(json_http_response(
                "200 OK",
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": request.id,
                    "result": {
                        "resultType": "complete",
                        "supportedVersions": [PROTOCOL_VERSION],
                        "capabilities": { "tools": {} },
                        "ttlMs": 0,
                        "cacheScope": "private"
                    }
                }),
            ))
        }
        "tools/list" => Some(json_http_response(
            "200 OK",
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": request.id,
                "result": {
                    "resultType": "complete",
                    "ttlMs": 60_000,
                    "cacheScope": "private",
                    "tools": [{
                        "name": "lookup_region",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "region": { "type": "string", "x-mcp-header": "Region" }
                            }
                        },
                        "annotations": { "readOnlyHint": true }
                    }]
                }
            }),
        )),
        "tools/call" => {
            let attempt = call_for_srv.fetch_add(1, Ordering::SeqCst) + 1;
            headers_for_srv
                .lock()
                .expect("headers lock")
                .push(request.header("mcp-param-region").map(str::to_owned));
            if attempt == 1 {
                return None;
            }
            Some(json_http_response(
                "200 OK",
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": request.id,
                    "result": {
                        "resultType": "complete",
                        "content": [{ "type": "text", "text": "recovered-with-header" }],
                        "isError": false
                    }
                }),
            ))
        }
        _ => None,
    })
    .await;

    let pool = McpPool::new();
    pool.list_tools("retry-headers-svc", &endpoint)
        .await
        .expect("initial tools/list");

    let result = pool
        .call_tool_with_options(
            "retry-headers-svc",
            &endpoint,
            "lookup_region",
            serde_json::json!({ "region": "us-west1" }),
            McpCallOptions {
                node_did: None,
                connect_timeout: MCP_CONNECT_TIMEOUT,
                retry_policy: McpCallRetryPolicy::for_metadata(McpToolRetryMetadata::ReadOnly),
                identity: None,
            },
        )
        .await
        .expect("retry-safe call must recover on fresh 2026 connection")
        .into_complete()
        .expect("complete result");

    assert_eq!(result.content[0].as_text(), Some("recovered-with-header"));
    assert_eq!(discover_count.load(Ordering::SeqCst), 2);
    assert_eq!(call_count.load(Ordering::SeqCst), 2);
    assert_eq!(
        *seen_region_headers.lock().expect("headers lock"),
        vec![Some("us-west1".to_owned()), Some("us-west1".to_owned())],
        "reconnect retry must preserve Mcp-Param-* headers even when the new client catalog is empty"
    );
}

#[nuclei::test]
async fn streamable_http_tasks_get_and_cancel_retry_transient_transport_drop() {
    use gents_protocol::mcp::{
        TaskStatus, MCP_METHOD_HEADER, MCP_NAME_HEADER, META_CLIENT_CAPABILITIES_KEY,
        PROTOCOL_VERSION, RESULT_TYPE_COMPLETE, TASKS_EXTENSION_ID,
    };

    type SeenTaskCall = (String, Option<String>, Option<String>, bool);

    let get_attempts = Arc::new(AtomicUsize::new(0));
    let cancel_attempts = Arc::new(AtomicUsize::new(0));
    let seen_methods = Arc::new(Mutex::new(Vec::<SeenTaskCall>::new()));
    let get_srv = Arc::clone(&get_attempts);
    let cancel_srv = Arc::clone(&cancel_attempts);
    let methods_srv = Arc::clone(&seen_methods);

    let endpoint = spawn_parsed_mcp_http_server(move |request| {
        let advertised_tasks = request
            .body
            .get("params")
            .and_then(|p| p.get("_meta"))
            .and_then(|m| m.get(META_CLIENT_CAPABILITIES_KEY))
            .and_then(|c| c.get("extensions"))
            .and_then(|e| e.get(TASKS_EXTENSION_ID))
            .is_some();
        methods_srv.lock().expect("methods lock").push((
            request.method.clone(),
            request.header(MCP_METHOD_HEADER).map(str::to_owned),
            request.header(MCP_NAME_HEADER).map(str::to_owned),
            advertised_tasks,
        ));
        match request.method.as_str() {
            "server/discover" => Some(json_http_response(
                "200 OK",
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": request.id,
                    "result": {
                        "resultType": "complete",
                        "supportedVersions": [PROTOCOL_VERSION],
                        "capabilities": {
                            "tools": {},
                            "extensions": { TASKS_EXTENSION_ID: {} }
                        },
                        "ttlMs": 0,
                        "cacheScope": "private"
                    }
                }),
            )),
            "tasks/get" => {
                let attempt = get_srv.fetch_add(1, Ordering::SeqCst) + 1;
                if attempt == 1 {
                    return None;
                }
                Some(json_http_response(
                    "200 OK",
                    serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": request.id,
                        "result": {
                            "resultType": "complete",
                            "taskId": "task-123",
                            "status": "input_required",
                            "statusMessage": "Approval pending in wrasse",
                            "createdAt": "2026-07-28T10:00:00Z",
                            "lastUpdatedAt": "2026-07-28T10:00:01Z",
                            "ttlMs": 60000,
                            "pollIntervalMs": 100
                        }
                    }),
                ))
            }
            "tasks/cancel" => {
                let attempt = cancel_srv.fetch_add(1, Ordering::SeqCst) + 1;
                if attempt == 1 {
                    return None;
                }
                Some(json_http_response(
                    "200 OK",
                    serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": request.id,
                        "result": {
                            "resultType": "complete"
                        }
                    }),
                ))
            }
            _ => None,
        }
    })
    .await;

    let pool = McpPool::new();
    let polled = pool
        .get_task("wrasse", &endpoint, "task-123", None, MCP_CONNECT_TIMEOUT)
        .await
        .expect("tasks/get must retry once on transport drop");
    assert_eq!(polled.task_id, "task-123");
    assert_eq!(polled.status, TaskStatus::InputRequired);
    assert_eq!(
        polled.status_message.as_deref(),
        Some("Approval pending in wrasse")
    );
    assert_eq!(get_attempts.load(Ordering::SeqCst), 2);

    let cancelled = pool
        .cancel_task("wrasse", &endpoint, "task-123", None, MCP_CONNECT_TIMEOUT)
        .await
        .expect("tasks/cancel must retry once on transport drop");
    assert_eq!(cancelled.result_type, RESULT_TYPE_COMPLETE);
    assert_eq!(cancel_attempts.load(Ordering::SeqCst), 2);

    let recorded = seen_methods.lock().expect("methods lock");
    assert!(recorded
        .iter()
        .all(|(method, method_header, name_header, advertised)| {
            let expected_name = match method.as_str() {
                "tasks/get" | "tasks/cancel" => Some("task-123"),
                _ => None,
            };
            method_header.as_deref() == Some(method.as_str())
                && name_header.as_deref() == expected_name
                && *advertised
        }));
}
