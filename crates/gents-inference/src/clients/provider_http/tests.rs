use std::time::Duration;

use futures::StreamExt;
use gents_loop::provider::ProviderClient;
use gents_loop::provider::ProviderModel;
use nuclei::io::{AsyncReadExt, AsyncWriteExt};

use super::*;
use gents_loop::error::InferenceError;
use gents_loop::provider::error::classify_completion_error;

pub(crate) async fn one_shot_server(
    status: &'static str,
    headers: &'static [(&'static str, &'static str)],
    body: &'static str,
) -> String {
    server_for(1, status, headers, body).await
}

pub(crate) async fn server_for(
    requests: usize,
    status: &'static str,
    headers: &'static [(&'static str, &'static str)],
    body: &'static str,
) -> String {
    let listener = nuclei::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    nuclei::spawn(async move {
        for _ in 0..requests {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = socket.read(&mut chunk).await.expect("read");
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf).to_ascii_lowercase();
                if let Some(end) = text.find("\r\n\r\n") {
                    let length = text[..end]
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:"))
                        .and_then(|value| value.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if buf.len() >= end + 4 + length {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            let extra: String = headers
                .iter()
                .map(|(name, value)| format!("{name}: {value}\r\n"))
                .collect();
            let response = format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\n{extra}content-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
            socket.write_all(response.as_bytes()).await.expect("write");
            socket.shutdown().await.ok();
        }
    })
    .detach();
    url
}

fn classify_http(error: http_client::Error) -> InferenceError {
    classify_completion_error(&gents_loop::provider::error::StreamingError::Completion(
        gents_loop::provider::error::CompletionError::HttpError(error),
    ))
    .error
}

fn post(url: &str) -> Request<Bytes> {
    Request::builder()
        .method("POST")
        .uri(format!("{url}/v1/responses"))
        .body(Bytes::from_static(b"{}"))
        .expect("request")
}

async fn body_of(response: http_client::StreamingResponse) -> Bytes {
    let chunks: Vec<_> = response.into_body().collect().await;
    chunks
        .into_iter()
        .flat_map(|chunk| chunk.expect("body"))
        .collect()
}

#[nuclei::test]
async fn credential_client_does_not_follow_redirects() {
    let url = one_shot_server("302 Found", &[("location", "/other")], "").await;
    let request = Request::builder()
        .method("GET")
        .uri(&url)
        .header("authorization", "Bearer test-credential")
        .body(Bytes::new())
        .unwrap();
    let client = ProviderHttpClient::new(ProviderHttpClient::credential_client().unwrap());
    let error = client
        .send_streaming(&Default::default(), request)
        .await
        .err()
        .expect("redirect rejected");
    assert!(
        matches!(error, http_client::Error::InvalidStatusCodeWithMessage(status, _) if status == StatusCode::FOUND)
    );
}

#[nuclei::test]
async fn streaming_429_keeps_anthropic_unified_reset() {
    let url = one_shot_server(
        "429 Too Many Requests",
        &[
            ("retry-after", "6000"),
            ("anthropic-ratelimit-unified-status", "rejected"),
            ("anthropic-ratelimit-unified-reset", "1790354400"),
        ],
        r#"{"type":"error","error":{"type":"rate_limit_error","message":"This request would exceed your account's rate limit. Please try again later."}}"#,
    )
    .await;
    let error = ProviderHttpClient::default()
        .send_streaming(&Default::default(), post(&url))
        .await
        .err()
        .expect("429");
    let text = error.to_string();
    assert!(text.contains("Invalid status code 429"), "{text}");
    assert!(
        text.ends_with("reset-at=2026-09-25T16:40:00Z usage-exhausted]"),
        "{text}"
    );
    match classify_http(error) {
        InferenceError::UsageLimited(limit) => {
            assert_eq!(
                limit.resets_at.map(|at| at.timestamp()),
                Some(1_790_354_400)
            );
        }
        other => panic!("expected usage limit, got {other:?}"),
    }
}

#[nuclei::test]
async fn a_429_honors_short_retry_after() {
    let url = one_shot_server(
        "429 Too Many Requests",
        &[("retry-after", "3")],
        r#"{"code":"Too many requests","error":"slow down"}"#,
    )
    .await;
    let error = ProviderHttpClient::default()
        .send_streaming(&Default::default(), post(&url))
        .await
        .err()
        .expect("429");
    match classify_http(error) {
        InferenceError::RateLimited {
            retry_after: Some(wait),
        } => assert!(
            wait <= Duration::from_secs(3) && wait >= Duration::from_secs(2),
            "{wait:?}"
        ),
        other => panic!("expected throttle, got {other:?}"),
    }
}

#[nuclei::test]
async fn success_passes_the_body_through() {
    let url = one_shot_server("200 OK", &[], r#"{"ok":true}"#).await;
    let response = ProviderHttpClient::default()
        .send_streaming(&Default::default(), post(&url))
        .await
        .expect("200");
    assert_eq!(
        body_of(response).await,
        Bytes::from_static(br#"{"ok":true}"#)
    );
}

#[nuclei::test]
async fn codex_usage_limit_survives_the_responses_stream() {
    let url = one_shot_server(
        "429 Too Many Requests",
        &[
            ("x-codex-primary-used-percent", "100"),
            ("x-codex-primary-reset-at", "1790350000"),
        ],
        r#"{"error":{"type":"usage_limit_reached","message":"The usage limit has been reached","plan_type":"plus","resets_at":1790354400}}"#,
    )
    .await;
    let client = crate::clients::openai_responses::OpenAiResponsesClient::new(
        "test-key",
        &format!("{url}/v1"),
        ProviderHttpClient::default(),
        Default::default(),
        gents_loop::openai_responses_wire::ResponsesDialect::OpenAi,
    )
    .expect("client");
    let model = client.completion_model("gpt-5");
    let request = gents_loop::provider::completion::CompletionRequest::prompt("hi");
    let error = match model.stream(&request, &Default::default()).await {
        Err(error) => error,
        Ok(mut stream) => stream
            .next()
            .await
            .expect("stream item")
            .expect_err("usage-limit error"),
    };
    match classify_completion_error(&gents_loop::provider::error::StreamingError::Completion(
        error,
    ))
    .error
    {
        InferenceError::UsageLimited(limit) => {
            assert_eq!(
                limit.resets_at.map(|at| at.timestamp()),
                Some(1_790_354_400)
            );
            assert_eq!(limit.detail, "The usage limit has been reached");
        }
        other => panic!("expected usage limit, got {other:?}"),
    }
}

#[nuclei::test]
async fn overloaded_529_with_overage_rejected_stays_transient() {
    let url = one_shot_server(
        "529 Overloaded",
        &[
            ("anthropic-ratelimit-unified-status", "allowed"),
            ("anthropic-ratelimit-unified-overage-status", "rejected"),
            ("anthropic-ratelimit-unified-overage-reset", "1790354400"),
        ],
        r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
    )
    .await;
    let error = ProviderHttpClient::default()
        .send_streaming(&Default::default(), post(&url))
        .await
        .err()
        .expect("529");
    match classify_http(error) {
        InferenceError::TransientFailure { reason } => {
            assert!(!reason.contains("provider-limit"), "{reason}");
        }
        other => panic!("expected transient failure, got {other:?}"),
    }
}

async fn openrouter_stream_error(url: &str) -> gents_loop::provider::error::CompletionError {
    let client = crate::clients::openai_chat::OpenAiChatClient::openrouter(
        "test-key",
        url,
        crate::rendered_request::RenderedRequestCapturingHttpClient::<ProviderHttpClient>::default(
        ),
    )
    .expect("client");
    let model = client.completion_model("test/model");
    let request = gents_loop::provider::completion::CompletionRequest::prompt("hi");
    match model.stream(&request, &Default::default()).await {
        Err(error) => error,
        Ok(mut stream) => stream
            .next()
            .await
            .expect("stream item")
            .expect_err("402 error"),
    }
}

#[nuclei::test]
async fn openrouter_credits_402_is_a_usage_limit() {
    let url = one_shot_server(
        "402 Payment Required",
        &[],
        r#"{"error":{"code":402,"message":"Insufficient credits. Add more using https://openrouter.ai/credits"}}"#,
    )
    .await;
    let error = openrouter_stream_error(&url).await;
    match classify_completion_error(&gents_loop::provider::error::StreamingError::Completion(
        error,
    ))
    .error
    {
        InferenceError::UsageLimited(limit) => assert!(
            limit.to_string().starts_with(
                "provider usage limit reached (reset time not reported): Insufficient credits"
            ),
            "{limit}"
        ),
        other => panic!("expected usage limit, got {other:?}"),
    }
}

#[nuclei::test]
async fn openrouter_in_flight_402_waits_for_retry_after() {
    let url = one_shot_server(
        "402 Payment Required",
        &[("retry-after", "30")],
        r#"{"error":{"code":402,"message":"This request would exceed your available credits given your current in-flight requests. Retry after in-flight requests settle, or add credits.","metadata":{"reason":"in_flight_budget_exhausted","limit_source":"openrouter_in_flight_budget","remedy_hint":"Retry after your in-flight requests settle (see the Retry-After header). Adding credits at https://openrouter.ai/settings/credits raises your in-flight budget, up to a capped ceiling."}}}"#,
    )
    .await;
    let error = openrouter_stream_error(&url).await;
    match classify_completion_error(&gents_loop::provider::error::StreamingError::Completion(
        error,
    ))
    .error
    {
        InferenceError::RateLimited {
            retry_after: Some(wait),
        } => assert!(
            wait <= Duration::from_secs(30) && wait >= Duration::from_secs(28),
            "{wait:?}"
        ),
        other => panic!("expected throttle, got {other:?}"),
    }
}

fn usage_account(node_did: &str, backend_id: &str) -> crate::usage_observation::UsageAccount {
    crate::usage_observation::UsageAccount::Backend {
        node_did: node_did.to_string(),
        provider: "ChatGptCodex".to_string(),
        backend_id: backend_id.to_string(),
        connection: backend_id.to_string(),
    }
}

async fn usage_client(
    cache: &std::sync::Arc<crate::usage_observation::UsageCache>,
    backend_id: &str,
) -> (
    gents_store::test_support::TestStore,
    crate::usage_observation::UsageAccount,
    ProviderHttpClient,
) {
    let db = gents_store::test_support::TestStore::start(
        "provider-http-usage",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let account = usage_account(db.node_identity.did(), backend_id);
    let reporter = crate::usage_observation::UsageReporter::new(
        cache.clone(),
        db.node.clone(),
        account.clone(),
    );
    (
        db,
        account,
        ProviderHttpClient::with_usage(
            HttpClient::new(gents_store::test_support::test_edge()),
            reporter,
        ),
    )
}

/// Resolves with the first `Some` that `read` returns, re-running it after
/// each observation `cache` records and failing with `what` once none has been
/// recorded for the suite's `STALL_CEILING`. The subscription opens before the
/// first read, so a record landing between two reads is never missed
/// (TLA+ `UsageRecordObservation`).
pub(crate) async fn when_usage_recorded<T, F>(
    cache: &crate::usage_observation::UsageCache,
    what: &str,
    mut read: F,
) -> T
where
    F: AsyncFnMut() -> Option<T>,
{
    use gents_store::test_support::STALL_CEILING;
    let mut records = cache.subscribe_records();
    loop {
        let seen = *records.borrow_and_update();
        if let Some(value) = read().await {
            return value;
        }
        match nuclei::time::timeout(STALL_CEILING, records.changed()).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => panic!("{what}: the usage cache closed after {seen} records"),
            Err(_) => {
                panic!("{what}: no usage recorded for {STALL_CEILING:?} after {seen} records")
            }
        }
    }
}

pub(crate) async fn stored_usage_when_recorded(
    cache: &crate::usage_observation::UsageCache,
    node: &std::sync::Arc<defra_node::Node>,
    account: &crate::usage_observation::UsageAccount,
) -> crate::usage_observation::UsageObservation {
    let access =
        gents_store::config_client::ConfigAccess::local_as_served_node(node).expect("served node");
    when_usage_recorded(cache, &format!("usage for {account:?}"), async || {
        crate::usage_observation::load_usage(cache, &access, account)
            .await
            .expect("load usage")
    })
    .await
}

const CODEX_USAGE_HEADERS: &[(&str, &str)] = &[
    ("x-codex-primary-used-percent", "12"),
    ("x-codex-primary-window-minutes", "300"),
];

#[nuclei::test]
async fn usage_capture_success_send_records_header_windows() {
    let cache: std::sync::Arc<crate::usage_observation::UsageCache> = std::sync::Arc::default();
    let (db, account, client) = usage_client(&cache, "backend-usage-send").await;
    let url = one_shot_server("200 OK", CODEX_USAGE_HEADERS, r#"{"ok":true}"#).await;
    client
        .send_streaming(&Default::default(), post(&url))
        .await
        .expect("200");

    let stored = stored_usage_when_recorded(&cache, &db.node, &account).await;
    let window = &stored.report.windows[0];
    assert_eq!((window.label.as_str(), window.used_pct), ("primary", 12.0));
    assert_eq!(
        window.source,
        gents_loop::account_usage::UsageSource::Header
    );
}

#[nuclei::test]
async fn usage_capture_streaming_success_records_header_windows() {
    let cache: std::sync::Arc<crate::usage_observation::UsageCache> = std::sync::Arc::default();
    let (db, account, client) = usage_client(&cache, "backend-usage-stream").await;
    let url = one_shot_server("200 OK", CODEX_USAGE_HEADERS, "data: {}\n\n").await;
    let response = client
        .send_streaming(&Default::default(), post(&url))
        .await
        .expect("200");
    let mut body = response.into_body();
    while body.next().await.is_some() {}

    let stored = stored_usage_when_recorded(&cache, &db.node, &account).await;
    assert_eq!(stored.report.windows[0].used_pct, 12.0);
}

#[nuclei::test]
async fn usage_capture_rejected_records_error_source_and_keeps_the_marker() {
    let cache: std::sync::Arc<crate::usage_observation::UsageCache> = std::sync::Arc::default();
    let (db, account, client) = usage_client(&cache, "backend-usage-rejected").await;
    let url = one_shot_server(
        "429 Too Many Requests",
        &[
            ("x-codex-primary-used-percent", "100"),
            ("x-codex-primary-reset-at", "1790354400"),
        ],
        r#"{"error":{"type":"usage_limit_reached"}}"#,
    )
    .await;
    let error = client
        .send_streaming(&Default::default(), post(&url))
        .await
        .err()
        .expect("429");
    assert!(
        error
            .to_string()
            .ends_with("reset-at=2026-09-25T16:40:00Z usage-exhausted]"),
        "{error}"
    );

    let stored = stored_usage_when_recorded(&cache, &db.node, &account).await;
    let window = &stored.report.windows[0];
    assert_eq!(window.used_pct, 100.0);
    assert_eq!(window.source, gents_loop::account_usage::UsageSource::Error);
}

#[nuclei::test]
async fn usage_capture_requires_no_persistent_schema() {
    use gents_store::identity::NodeIdentity;
    let identity = nuclei::task::spawn_blocking(|| {
        gents_store::test_support::test_identity("provider-no-schema")
    })
    .join()
    .await
    .unwrap();
    let node = std::sync::Arc::new(
        defra_node::Node::builder()
            .with_node_identity_did(identity.did())
            .build()
            .await
            .expect("node without schemas"),
    );
    let cache: std::sync::Arc<crate::usage_observation::UsageCache> = std::sync::Arc::default();
    let account = usage_account(identity.did(), "backend-usage-failure");
    let reporter =
        crate::usage_observation::UsageReporter::new(cache.clone(), node.clone(), account.clone());
    let client = ProviderHttpClient::with_usage(
        HttpClient::new(gents_store::test_support::test_edge()),
        reporter,
    );
    let url = one_shot_server("200 OK", CODEX_USAGE_HEADERS, r#"{"ok":true}"#).await;
    let response = client
        .send_streaming(&Default::default(), post(&url))
        .await
        .expect("the call succeeds");
    assert_eq!(
        body_of(response).await,
        Bytes::from_static(br#"{"ok":true}"#)
    );
    let stored = stored_usage_when_recorded(&cache, &node, &account).await;
    assert_eq!(stored.report.windows[0].used_pct, 12.0);
}

#[test]
fn provider_rejection_errors_carry_no_request_headers() {
    let mut headers = net::http::header::HeaderMap::new();
    headers.insert(
        net::http::header::AUTHORIZATION,
        "Bearer sk-ant-api03-HEADERSECRET".parse().unwrap(),
    );
    headers.insert("x-api-key", "sk-proj-HEADERSECRET".parse().unwrap());
    headers.insert("retry-after", "30".parse().unwrap());
    let error = rejected_response_error(
        net::http::StatusCode::TOO_MANY_REQUESTS,
        &headers,
        r#"{"error":{"type":"rate_limit_error"}}"#,
    );
    let rendered = error.to_string();
    assert!(!rendered.contains("HEADERSECRET"), "{rendered}");
    assert!(rendered.contains("rate_limit_error"));
}

fn scripted_model(
    backend: &crate::test_support::scripted_backend::ScriptedBackend,
) -> impl ProviderModel {
    crate::clients::openai_chat::OpenAiChatClient::new(
        "key",
        backend.endpoint(),
        ProviderHttpClient::new(ProviderHttpClient::credential_client().unwrap()),
    )
    .unwrap()
    .completion_model("model")
}

async fn stream_to_end<M>(model: &M) -> Result<(), gents_loop::provider::error::CompletionError>
where
    M: ProviderModel,
{
    let mut request = gents_loop::provider::completion::CompletionRequest::prompt("hello");
    request.max_tokens = Some(16);
    let mut stream = model.stream(&request, &Default::default()).await?;
    while let Some(item) = stream.next().await {
        item?;
    }
    Ok(())
}

async fn answered_without_a_body(client: &ProviderHttpClient, endpoint: &str) {
    let request = Request::builder()
        .method("POST")
        .uri(format!("{endpoint}/chat/completions"))
        .body(Bytes::from_static(b"{}"))
        .expect("request");
    let response = client
        .send_streaming(&Default::default(), request)
        .await
        .unwrap_or_else(|error| panic!("the call failed: {error:?}"));
    assert_eq!(response.status(), StatusCode::OK);
}

/// External premise: hyper-util 0.1.20 can return the sender to the pool
/// on a separate task after delivering even an empty response. Hold the
/// second lookup so checkout can wait for that sender without a competing
/// connection reaching the server.
#[nuclei::test]
async fn a_second_call_reuses_the_connection_while_a_fresh_lookup_is_pending() {
    use crate::test_support::doubles::SingleAddressResolver;
    use crate::test_support::scripted_backend::{ScriptedBackend, StreamResponse};

    let backend = ScriptedBackend::builder("model")
        .respond(|_| Some(StreamResponse::Events(String::new())))
        .start()
        .unwrap();
    let uri: http::Uri = backend.endpoint().parse().unwrap();
    let address = uri.authority().unwrap().as_str().parse().unwrap();
    let endpoint = backend
        .endpoint()
        .replace(uri.host().unwrap(), "backend.invalid");
    let (resolver, hold) = SingleAddressResolver::new(address);
    let client = ProviderHttpClient::new(
        ProviderHttpClient::credential_client_builder()
            .unwrap()
            .no_proxy()
            .dns_resolver(resolver)
            .build()
            .unwrap(),
    );
    let calls = async {
        answered_without_a_body(&client, &endpoint).await;
        answered_without_a_body(&client, &endpoint).await;
    };
    nuclei::time::timeout(gents_store::test_support::STALL_CEILING, calls)
        .await
        .unwrap_or_else(|_| {
            panic!(
                "pool stalled after {} accepts and {} requests",
                backend.accepted_connections(),
                backend.observed_completion_requests()
            )
        });
    drop(hold);
    assert_eq!(backend.accepted_connections(), 1);
    assert_eq!(backend.observed_completion_requests(), 2);
}

/// A local server closes a connection kept alive for 5 s as the next request
/// arrives on it; `POOL_IDLE_TIMEOUT` is shorter than 5 s and evicting an idle
/// connection forces the next call onto a fresh connection.
#[nuclei::test]
async fn a_call_after_a_local_servers_keep_alive_timeout_opens_a_fresh_connection() {
    use nuclei::io::{AsyncReadExt, AsyncWriteExt};
    use std::sync::atomic::{AtomicUsize, Ordering};

    assert!(
        POOL_IDLE_TIMEOUT < Duration::from_secs(5),
        "provider pool idle timeout must stay below local servers' 5 s keep-alive timeout"
    );

    let listener = nuclei::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    let first_closed = Arc::new(nuclei::sync::Notify::new());

    let server_accepted = Arc::clone(&accepted);
    let server_closed = Arc::clone(&first_closed);
    let server = nuclei::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let conn_id = server_accepted.fetch_add(1, Ordering::SeqCst);
            let closed = Arc::clone(&server_closed);
            nuclei::spawn(async move {
                let mut buf = [0u8; 4096];
                let mut pending = Vec::new();
                loop {
                    let read = match stream.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    pending.extend_from_slice(&buf[..read]);
                    if pending.windows(4).any(|w| w == b"\r\n\r\n") {
                        pending.clear();
                        let reply = b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: keep-alive\r\n\r\n";
                        if stream.write_all(reply).await.is_err() {
                            break;
                        }
                    }
                }
                if conn_id == 0 {
                    closed.notify_waiters();
                }
            })
            .detach();
        }
    });

    let client = ProviderHttpClient::new(
        ProviderHttpClient::credential_client_with_idle_timeout(Duration::from_millis(25)).unwrap(),
    );
    let url = format!("http://{addr}/chat/completions");
    let call = gents_loop::provider_call::ProviderCall::default();
    let send = || {
        let request = Request::builder()
            .method("POST")
            .uri(&url)
            .body(Bytes::from_static(b"{}"))
            .expect("request");
        client.send_streaming(&call, request)
    };

    let first_closed_wait = first_closed.notified();
    futures::pin_mut!(first_closed_wait);
    first_closed_wait.as_mut().enable();

    let first = send().await.expect("first call succeeds");
    assert_eq!(first.status(), StatusCode::OK);
    drop(first);
    assert_eq!(accepted.load(Ordering::SeqCst), 1);

    nuclei::time::timeout(gents_store::test_support::STALL_CEILING, first_closed_wait)
        .await
        .expect("idle pool timeout should close the first connection");

    let second = send()
        .await
        .expect("second call succeeds on a fresh connection");
    assert_eq!(second.status(), StatusCode::OK);
    drop(second);
    assert_eq!(accepted.load(Ordering::SeqCst), 2);

    server.abort();
    let _ = server.join().await;
}

/// A server that reads a request and drops its connection without a response
/// byte may have begun the completion, so the transport does not send it
/// again: the call fails with the transport error, which the owned loop reads
/// as transient and retries under its transport budget.
#[nuclei::test]
async fn a_request_the_server_read_and_dropped_unanswered_is_not_sent_again() {
    use crate::test_support::scripted_backend::{ScriptedBackend, StreamResponse};
    let replies = std::sync::atomic::AtomicUsize::new(0);
    let backend = ScriptedBackend::builder("model")
        .respond(move |_| {
            Some(
                match replies.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                    1 => StreamResponse::Disconnect,
                    _ => StreamResponse::text("ok"),
                },
            )
        })
        .start()
        .unwrap();
    let model = scripted_model(&backend);
    stream_to_end(&model).await.unwrap();

    let error = stream_to_end(&model)
        .await
        .expect_err("a dropped request fails its call");
    assert_eq!(backend.observed_completion_requests(), 2);
    let classified = classify_completion_error(
        &gents_loop::provider::error::StreamingError::Completion(error),
    )
    .error;
    assert!(
        matches!(classified, InferenceError::TransientFailure { .. }),
        "the loop retries a transport failure under its own budget: {classified:?}"
    );
}

#[nuclei::test]
async fn scripted_backend_400_refusing_reasoning_effort_produces_actionable_message() {
    use crate::test_support::scripted_backend::{ScriptedBackend, StreamResponse};
    use gents_documents::inference_defaults::ReasoningEffort;

    let body = serde_json::json!({
        "error": {
            "type": "invalid_request_error",
            "message": "Model does not support disabling thinking. Please use low, high, or max."
        }
    })
    .to_string();
    let backend = ScriptedBackend::builder("glm-5.4")
        .respond(move |_| Some(StreamResponse::status(400, body.clone())))
        .start()
        .unwrap();
    let model = scripted_model(&backend);
    let error = stream_to_end(&model)
        .await
        .expect_err("HTTP 400 must fail the completion");
    let classified = classify_completion_error(
        &gents_loop::provider::error::StreamingError::Completion(error),
    );
    let rejected = classified
        .report
        .reasoning_effort_rejected
        .expect("adapter classifier must recognize reasoning_effort 400 refusal");
    let accepted = rejected.accepted();
    assert_eq!(
        crate::resolved::format_reasoning_effort_rejection(
            Some("opencode-coder"),
            Some(ReasoningEffort::Medium),
            "glm-5.4",
            &accepted,
        ),
        "profile opencode-coder: reasoning_effort 'medium' isn't accepted by glm-5.4; it accepts low, high or max"
    );
}

#[nuclei::test]
async fn redacted_net_error_never_leaks_query_secrets_across_formats_or_sources() {
    use std::error::Error as _;

    const SECRET: &str = "TOPSECRET";
    let secret_url = format!("https://generativelanguage.googleapis.com/v1/models?key={SECRET}");
    // Produce a real `net::http::Error::Connect` against an unbound loopback port.
    let closed_port = {
        let listener = nuclei::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("ephemeral port");
        listener.local_addr().expect("addr").port()
    };
    let connect_url = format!("http://127.0.0.1:{closed_port}/v1/models?key={SECRET}");
    let edge = gents_store::test_support::test_edge();
    let connect_err = net::http::Client::builder(edge)
        .timeout(Duration::from_secs(2))
        .build()
        .expect("build client")
        .get(&connect_url)
        .send()
        .await
        .expect_err("closed port must fail with connect error");

    let cases: Vec<(&str, net::Error)> = vec![
        (
            "Builder",
            net::Error::from(net::http::Error::Builder(format!(
                "invalid url {secret_url}"
            ))),
        ),
        (
            "Timeout",
            net::Error::from(net::http::Error::Timeout {
                url: secret_url.clone(),
                connecting: false,
            }),
        ),
        (
            "Status",
            net::Error::from(net::http::Error::Status {
                url: secret_url,
                status: StatusCode::UNAUTHORIZED,
            }),
        ),
        ("Connect", connect_err),
    ];

    for (label, raw) in cases {
        let redacted = RedactedNetError(raw);
        for (fmt_kind, rendered) in [
            ("Display", format!("{redacted}")),
            ("AltDisplay", format!("{redacted:#}")),
            ("Debug", format!("{redacted:?}")),
            ("AltDebug", format!("{redacted:#?}")),
        ] {
            assert!(
                !rendered.contains(SECRET),
                "{label} leaked secret in {fmt_kind}: {rendered}"
            );
        }
        let mut cursor = redacted.source();
        while let Some(cause) = cursor {
            let rendered = format!("{cause} | {cause:?}");
            assert!(
                !rendered.contains(SECRET),
                "{label} leaked secret in source chain: {rendered}"
            );
            cursor = cause.source();
        }
    }
}
