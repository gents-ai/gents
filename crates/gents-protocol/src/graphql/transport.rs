use std::time::Duration;

#[cfg(feature = "native")]
use super::{GraphqlError, Result};

/// `timeout` bounds each attempt by the clock; `None` waits for the answer or
/// a connection failure. A store read takes `None`: a total timeout fails a
/// live server that is only slow on a loaded host
/// (`tla/CommitResponseWait.tla`, `ClientWindow`).
#[derive(Debug, Clone, Copy)]
pub struct GraphqlRequestOptions {
    pub timeout: Option<Duration>,
    pub max_attempts: usize,
    pub retry_backoff: Duration,
}

impl Default for GraphqlRequestOptions {
    fn default() -> Self {
        Self {
            timeout: None,
            max_attempts: 5,
            retry_backoff: Duration::from_millis(100),
        }
    }
}

/// How long a store client waits to establish a connection. A request that
/// never connected was never sent, so giving up decides nothing about its
/// outcome.
#[cfg(feature = "native")]
const STORE_CONNECT_LIMIT: Duration = Duration::from_secs(30);

/// TCP keepalive on store connections: idle time before the first probe, the
/// probe interval and the unanswered probes that end the connection. A live
/// host's kernel answers probes whatever its load, so they end only a
/// connection whose host is gone, which no reset reports
/// (`tla/CommitResponseWait.tla`, `NoKeepalive`).
#[cfg(feature = "native")]
const STORE_KEEPALIVE_IDLE: Duration = Duration::from_secs(15);
#[cfg(feature = "native")]
const STORE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(5);
#[cfg(feature = "native")]
const STORE_KEEPALIVE_RETRIES: u32 = 3;

#[cfg(feature = "native")]
static PROCESS_EDGE: std::sync::OnceLock<edge::Edge> = std::sync::OnceLock::new();

/// Registers the process's single [`edge::Edge`] at its entry point so shared
/// HTTP client builders never start a second on-demand runtime.
#[cfg(feature = "native")]
pub fn install_process_edge(edge: edge::Edge) {
    let _ = PROCESS_EDGE.set(edge);
}

#[cfg(all(feature = "native", any(test, feature = "test-fixtures")))]
fn test_process_edge() -> edge::Edge {
    static TEST_PROCESS_EDGE: std::sync::LazyLock<edge::EdgeRuntime> =
        std::sync::LazyLock::new(|| {
            let config = edge::EdgeConfig {
                thread_name: "gents-test-edge".to_owned(),
                thread_stack_size: Some(16 * 1024 * 1024),
                threads: std::num::NonZeroUsize::new(4),
                ..edge::EdgeConfig::default()
            };
            let runtime = edge::EdgeRuntime::start(config).expect("start shared test edge runtime");
            let _ = PROCESS_EDGE.set(runtime.edge().clone());
            runtime
        });
    TEST_PROCESS_EDGE.edge().clone()
}

/// Returns the process [`edge::Edge`] registered at its entry point via
/// [`install_process_edge`].
#[cfg(feature = "native")]
pub fn process_edge() -> net::Result<edge::Edge> {
    if let Some(edge) = PROCESS_EDGE.get() {
        return Ok(edge.clone());
    }
    #[cfg(any(test, feature = "test-fixtures"))]
    {
        Ok(test_process_edge())
    }
    #[cfg(not(any(test, feature = "test-fixtures")))]
    Err(net::Error::from(net::http::Error::Builder(
        "process network edge is not installed".to_owned(),
    )))
}

/// A [`net::http::ClientBuilder`] on the process's network edge.
#[cfg(feature = "native")]
pub fn http_client_builder() -> net::Result<net::http::ClientBuilder> {
    Ok(net::http::Client::builder(process_edge()?))
}

/// The builder of every HTTP client that talks to a DefraDB endpoint on `edge`:
/// no total request timeout, a connect limit, keepalive probes and the pooled
/// connection idle limit.
#[cfg(feature = "native")]
pub fn store_http_client_builder_on(edge: edge::Edge) -> net::http::ClientBuilder {
    net::http::Client::builder(edge)
        .connect_timeout(STORE_CONNECT_LIMIT)
        .tcp_keepalive(Some(STORE_KEEPALIVE_IDLE))
        .tcp_keepalive_interval(Some(STORE_KEEPALIVE_INTERVAL))
        .tcp_keepalive_retries(Some(STORE_KEEPALIVE_RETRIES))
        .pool_idle_timeout(Some(POOLED_CONNECTION_IDLE_LIMIT))
}

/// The builder of every HTTP client that talks to a DefraDB endpoint: no
/// total request timeout, a connect limit, keepalive probes and the pooled
/// connection idle limit.
#[cfg(feature = "native")]
pub fn store_http_client_builder() -> net::Result<net::http::ClientBuilder> {
    Ok(store_http_client_builder_on(process_edge()?))
}

/// How long a pooled connection to a DefraDB HTTP server may sit idle before
/// a client stops reusing it. The server closes a keep-alive connection that
/// has sent no request for 30 seconds (hyper's HTTP/1 header read timeout,
/// armed by the timer DefraDB's `net::server` sets). A client whose connection
/// task has not yet observed that close would send its next request, a
/// transaction begin or another non-idempotent POST included, into the closed
/// connection and fail with an incomplete message. The pool compares this age
/// when it hands a connection out, so a shorter limit holds whether or not
/// that task has run since the server closed.
pub const POOLED_CONNECTION_IDLE_LIMIT: Duration = Duration::from_secs(20);

#[cfg(feature = "native")]
pub(super) async fn graphql_http_client() -> Result<&'static net::http::Client> {
    static CLIENT: nuclei::sync::OnceCell<net::http::Client> = nuclei::sync::OnceCell::const_new();
    CLIENT
        .get_or_try_init(|| async {
            // Native certificate loading can block; initialize once off the executor.
            nuclei::task::spawn_blocking(|| store_http_client_builder()?.build())
                .join()
                .await
                .map_err(|error| GraphqlError::ClientTask(error.to_string()))?
                .map_err(|error| GraphqlError::ClientBuild(Box::new(error)))
        })
        .await
}

#[cfg(feature = "native")]
pub async fn graphql_endpoint_available(graphql: &str, options: GraphqlRequestOptions) -> bool {
    let client = match graphql_http_client().await {
        Ok(client) => client,
        Err(_) => return false,
    };
    let mut request = client.post(graphql);
    if let Some(timeout) = options.timeout {
        request = request.timeout(timeout);
    }
    match request
        .json(&serde_json::json!({ "query": "{ __typename }" }))
        .send()
        .await
    {
        Ok(response) => {
            response.status().is_success()
                || matches!(
                    response.status(),
                    net::http::StatusCode::UNAUTHORIZED | net::http::StatusCode::FORBIDDEN
                )
        }
        Err(_) => false,
    }
}

/// Execute a GraphQL read. Mutation documents are rejected before network I/O.
/// `authorization` is sent verbatim as the `Authorization` header.
#[cfg(feature = "native")]
pub async fn execute_graphql_async(
    graphql: &str,
    authorization: Option<&str>,
    query: &str,
    options: GraphqlRequestOptions,
) -> Result<serde_json::Value> {
    ensure_query_document(query)?;
    execute_graphql_async_with_tx(graphql, authorization, query, None, options, None, None).await
}

/// [`execute_graphql_async`], with or without variables, by a client whose
/// handle for this endpoint holds `encoding`: what the endpoint's answers said
/// of gzip request bodies. A large body then goes gzipped once the endpoint
/// has said it accepts that (Lean `RequestEncoding`); the functions without
/// an `encoding` always send plain bodies.
#[cfg(feature = "native")]
pub async fn execute_graphql_encoded(
    encoding: &RequestEncoding,
    graphql: &str,
    authorization: Option<&str>,
    query: &str,
    variables: Option<&serde_json::Value>,
    options: GraphqlRequestOptions,
) -> Result<serde_json::Value> {
    ensure_query_document(query)?;
    execute_graphql_async_with_tx(
        graphql,
        authorization,
        query,
        variables,
        options,
        None,
        Some(encoding),
    )
    .await
}

/// [`execute_graphql_async`] with GraphQL variables for the document.
#[cfg(feature = "native")]
pub async fn execute_graphql_with_variables_async(
    graphql: &str,
    authorization: Option<&str>,
    query: &str,
    variables: &serde_json::Value,
    options: GraphqlRequestOptions,
) -> Result<serde_json::Value> {
    ensure_query_document(query)?;
    execute_graphql_async_with_tx(
        graphql,
        authorization,
        query,
        Some(variables),
        options,
        None,
        None,
    )
    .await
}

#[cfg(feature = "native")]
pub(super) async fn execute_graphql_async_with_tx(
    graphql: &str,
    authorization: Option<&str>,
    query: &str,
    variables: Option<&serde_json::Value>,
    options: GraphqlRequestOptions,
    txn_id: Option<&str>,
    encoding: Option<&RequestEncoding>,
) -> Result<serde_json::Value> {
    let client = graphql_http_client().await?;
    let mut last_error: Option<GraphqlError> = None;

    for attempt in 0..options.max_attempts.max(1) {
        let body = match variables {
            Some(variables) => serde_json::json!({ "query": query, "variables": variables }),
            None => serde_json::json!({ "query": query }),
        };
        let encoded = bytes::Bytes::from(serde_json::to_vec(&body).unwrap_or_default());
        let compressed = match encoding.filter(|encoding| encoding.gzip_body(encoded.len())) {
            Some(_) => gzip(encoded.clone()).await,
            None => None,
        };
        let mut request = client
            .post(graphql)
            .header(net::http::header::CONTENT_TYPE, "application/json")
            .header(net::http::header::ACCEPT_ENCODING, "gzip");
        request = match compressed {
            Some(compressed) => request
                .header(net::http::header::CONTENT_ENCODING, "gzip")
                .body(compressed),
            None => request.body(encoded),
        };
        if let Some(timeout) = options.timeout {
            request = request.timeout(timeout);
        }
        if let Some(id) = txn_id {
            request = request.header("x-defradb-tx", id);
        }
        if let Some(authorization) = authorization {
            let mut value = net::http::header::HeaderValue::from_str(authorization)
                .map_err(GraphqlError::AuthorizationHeader)?;
            value.set_sensitive(true);
            request = request.header(net::http::header::AUTHORIZATION, value);
        }
        let response = request.send().await;
        let response = match response {
            Ok(response) => {
                if let Some(encoding) = encoding {
                    encoding.observe(names_gzip(
                        response.headers().get(net::http::header::ACCEPT_ENCODING),
                    ));
                }
                response
            }
            Err(error)
                if graphql_transport_error_is_retryable(&error)
                    && attempt + 1 < options.max_attempts =>
            {
                tracing::warn!(
                    attempt,
                    graphql,
                    error = %error,
                    cause = ?error,
                    is_timeout = error.is_timeout(),
                    is_connect = error.is_connect(),
                    timeout_ms = options.timeout.map(|timeout| timeout.as_millis() as u64),
                    "retrying async GraphQL request after transport error"
                );
                last_error = Some(GraphqlError::Post {
                    graphql: graphql.to_owned(),
                    source: Box::new(error),
                });
                nuclei::time::sleep(scale_backoff(options.retry_backoff, attempt)).await;
                continue;
            }
            Err(error) => {
                return Err(GraphqlError::Post {
                    graphql: graphql.to_owned(),
                    source: Box::new(error),
                });
            }
        };

        if matches!(
            response.status(),
            net::http::StatusCode::UNAUTHORIZED | net::http::StatusCode::FORBIDDEN
        ) {
            let status = response.status();
            let url = response.url().to_string();
            return Err(GraphqlError::Refused {
                graphql: graphql.to_owned(),
                source: Box::new(net::Error::from(net::http::Error::Status { url, status })),
                code: refusal_code(response).await,
            });
        }
        let response = response
            .error_for_status()
            .map_err(|error| GraphqlError::ReadResponse {
                graphql: graphql.to_owned(),
                source: Box::new(error),
            })?;

        let read = if names_gzip(response.headers().get(net::http::header::CONTENT_ENCODING)) {
            match response.bytes().await {
                Ok(bytes) => Ok(inflate_json(graphql, bytes).await?),
                Err(error) => Err(error),
            }
        } else {
            response.json().await
        };
        let value = match read {
            Ok(value) => value,
            Err(error)
                if graphql_transport_error_is_retryable(&error)
                    && attempt + 1 < options.max_attempts =>
            {
                tracing::warn!(
                    attempt,
                    graphql,
                    error = %error,
                    "retrying async GraphQL request after decode error"
                );
                last_error = Some(GraphqlError::DecodeBody {
                    graphql: graphql.to_owned(),
                    source: Box::new(error),
                });
                nuclei::time::sleep(scale_backoff(options.retry_backoff, attempt)).await;
                continue;
            }
            Err(error) => {
                return Err(GraphqlError::DecodeBody {
                    graphql: graphql.to_owned(),
                    source: Box::new(error),
                });
            }
        };

        // DefraDB's HTTP handler already retries auto-commit conflicts up to
        // its `max_txn_retries`; a conflict reaching here exhausted that loop.
        return finish_graphql_response(graphql, value);
    }

    Err(
        last_error.unwrap_or_else(|| GraphqlError::RetriesExhausted {
            graphql: graphql.to_owned(),
        }),
    )
}

/// The bound on the body of a refusal read for its `code`; a longer body is
/// no edge's answer.
#[cfg(feature = "native")]
const REFUSAL_BODY_LIMIT: usize = 4096;

#[cfg(feature = "native")]
async fn refusal_code(mut response: net::http::Response) -> Option<String> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        body.extend_from_slice(&chunk);
        if body.len() > REFUSAL_BODY_LIMIT {
            return None;
        }
    }
    serde_json::from_slice::<serde_json::Value>(&body)
        .ok()?
        .get("code")?
        .as_str()
        .map(str::to_owned)
}

#[cfg(feature = "native")]
fn ensure_query_document(document: &str) -> Result<()> {
    let document = document.trim_start();
    if document.starts_with('{') || document.starts_with("query") {
        Ok(())
    } else {
        Err(GraphqlError::QueryDocumentRequired)
    }
}

#[cfg(feature = "native")]
fn finish_graphql_response(graphql: &str, value: serde_json::Value) -> Result<serde_json::Value> {
    let errors = value
        .get("errors")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    if !errors.is_empty() {
        return Err(crate::database_error::GraphqlFailure::new(
            format!("from {graphql}"),
            serde_json::Value::Array(errors),
        )
        .into());
    }
    Ok(value)
}

/// Whether `error` is an HTTP request failure after connection establishment.
#[cfg(feature = "native")]
pub fn http_error_is_request(error: &net::Error) -> bool {
    matches!(error.http(), Some(net::http::Error::Request { .. }))
}

/// Whether `error` is an HTTP response-body read failure.
#[cfg(feature = "native")]
pub fn http_error_is_body(error: &net::Error) -> bool {
    matches!(error.http(), Some(net::http::Error::Body { .. }))
}

/// Whether `error` is an HTTP response-body decode failure.
#[cfg(feature = "native")]
pub fn http_error_is_decode(error: &net::Error) -> bool {
    matches!(error.http(), Some(net::http::Error::Decode { .. }))
}

/// The URL carried by an HTTP client failure, if any.
#[cfg(feature = "native")]
pub fn http_error_url(error: &net::Error) -> Option<url::Url> {
    let raw = match error.http()? {
        net::http::Error::Connect { url, .. }
        | net::http::Error::Timeout { url, .. }
        | net::http::Error::Request { url, .. }
        | net::http::Error::Status { url, .. }
        | net::http::Error::Body { url, .. }
        | net::http::Error::Decode { url, .. }
        | net::http::Error::TooManyRedirects { url, .. } => url,
        _ => return None,
    };
    url::Url::parse(raw).ok()
}

/// External premise: `net::http` classifies a connection the peer drops before
/// the response head as a request failure and one dropped mid-body as a body
/// or decode failure; its message carries only that kind and the URL.
#[cfg(feature = "native")]
fn graphql_transport_error_is_retryable(error: &net::Error) -> bool {
    error.is_timeout()
        || error.is_connect()
        || http_error_is_request(error)
        || http_error_is_body(error)
        || http_error_is_decode(error)
}

/// Whether an error in its `source()` chain is retryable under the GraphQL transport policy.
#[cfg(feature = "native")]
pub fn graphql_error_is_retryable(error: &(dyn std::error::Error + 'static)) -> bool {
    if crate::database_error::is_storage_full(error) {
        return false;
    }
    graphql_transport_error_in_chain(error)
        || crate::error_chain::find_source::<GraphqlError>(error)
            .and_then(GraphqlError::database_failure)
            .or_else(|| {
                crate::error_chain::find_source::<crate::database_error::GraphqlFailure>(error)
            })
            .is_some_and(crate::database_error::GraphqlFailure::is_retryable_conflict)
}

/// Whether an error's `source()` chain wraps a retryable GraphQL transport failure.
///
/// Auto-commit reads must use this rather than [`graphql_error_is_retryable`]:
/// DefraDB's HTTP handler already retried their store conflicts.
///
#[cfg(feature = "native")]
pub fn graphql_transport_error_in_chain(error: &(dyn std::error::Error + 'static)) -> bool {
    graphql_transport_source(error).is_some_and(graphql_transport_error_is_retryable)
}

/// External premise: an HTTP transport failure is a `net::Error`, which
/// callers carry erased in the chain.
#[cfg(feature = "native")]
pub fn graphql_transport_source<'a>(
    error: &'a (dyn std::error::Error + 'static),
) -> Option<&'a net::Error> {
    crate::error_chain::find_source::<net::Error>(error)
}

#[cfg(feature = "native")]
fn scale_backoff(base: Duration, attempt: usize) -> Duration {
    let multiplier = attempt.saturating_add(1) as u32;
    base.saturating_mul(multiplier)
}

/// Request bodies larger than this many bytes travel gzipped to an endpoint
/// that accepts them (Lean `RequestEncoding.threshold`).
#[cfg(feature = "native")]
const GZIP_REQUEST_BODIES_OVER: usize = 8 * 1024;

/// What a client knows of one GraphQL endpoint: whether its latest answer
/// said it accepts gzip request bodies (`Accept-Encoding: gzip` on a response,
/// RFC 7694). The client's handle for the endpoint holds it, shared by the
/// handle's clones. An endpoint not yet heard from accepts nothing, so a host
/// that never says so, an older Gents host or a plain DefraDB endpoint, never
/// receives a gzipped body (Lean `RequestEncoding`).
#[cfg(feature = "native")]
#[derive(Debug, Default)]
pub struct RequestEncoding {
    accepts_gzip: std::sync::atomic::AtomicBool,
}

#[cfg(feature = "native")]
impl RequestEncoding {
    /// Records what an answer from the endpoint said (Lean `remember`).
    pub fn observe(&self, accepts_gzip: bool) {
        self.accepts_gzip
            .store(accepts_gzip, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether a body of `length` bytes goes to the endpoint gzipped (Lean
    /// `gzipBody`).
    pub fn gzip_body(&self, length: usize) -> bool {
        length > GZIP_REQUEST_BODIES_OVER
            && self.accepts_gzip.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Whether a `Content-Encoding` or `Accept-Encoding` value names gzip.
#[cfg(feature = "native")]
fn names_gzip(value: Option<&net::http::header::HeaderValue>) -> bool {
    value
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value.split(',').any(|coding| {
                coding
                    .split(';')
                    .next()
                    .is_some_and(|name| name.trim().eq_ignore_ascii_case("gzip"))
            })
        })
}

/// `bytes` gzipped. A body of megabytes is tens of milliseconds of codec
/// work, so it runs on the blocking pool, never on a runtime worker.
#[cfg(feature = "native")]
async fn gzip(bytes: bytes::Bytes) -> Option<Vec<u8>> {
    nuclei::task::spawn_blocking(move || {
        use std::io::Write as _;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&bytes).ok()?;
        encoder.finish().ok()
    })
    .join()
    .await
    .ok()
    .flatten()
}

/// The JSON of a response body the host gzipped, inflated and parsed on the
/// blocking pool like [`gzip`].
#[cfg(feature = "native")]
async fn inflate_json(graphql: &str, bytes: bytes::Bytes) -> Result<serde_json::Value> {
    nuclei::task::spawn_blocking(move || -> std::io::Result<serde_json::Value> {
        let mut inflated = Vec::new();
        std::io::Read::read_to_end(
            &mut flate2::read::GzDecoder::new(bytes.as_ref()),
            &mut inflated,
        )?;
        Ok(serde_json::from_slice(&inflated)?)
    })
    .join()
    .await
    .map_err(|error| std::io::Error::other(error.to_string()))
    .and_then(|inflated| inflated)
    .map_err(|source| GraphqlError::DecodeContent {
        graphql: graphql.to_owned(),
        source,
    })
}

#[cfg(all(test, feature = "native"))]
mod request_encoding_tests {
    use super::*;

    /// The client gzips exactly as the Lean model does
    /// (`RequestEncoding.Contracts.gzip`).
    #[test]
    fn request_encoding_matches_the_lean_model() {
        use gents_lean_vocab::families::request_encoding_contracts_gzip as family;
        family::replay(|input: &family::Input| {
            let encoding = RequestEncoding::default();
            for &accepts in &input.answers {
                encoding.observe(accepts);
            }
            encoding.gzip_body(input.length as usize)
        });
    }

    #[nuclei::test]
    async fn a_gzipped_answer_is_inflated() {
        let body = bytes::Bytes::from_static(br#"{"data":{"Agent":[]}}"#);
        let value = inflate_json("graphql", gzip(body.clone()).await.unwrap().into())
            .await
            .unwrap();
        assert_eq!(value, serde_json::json!({"data": {"Agent": []}}));
        assert!(inflate_json("graphql", body).await.is_err());
    }

    /// The codec owns its input until it finishes. Observe where it releases
    /// that input even if the worker finishes before the runtime polls again.
    fn tracked_input(
        data: Vec<u8>,
    ) -> (
        bytes::Bytes,
        nuclei::sync::oneshot::Receiver<std::thread::ThreadId>,
    ) {
        struct Input {
            data: Vec<u8>,
            released: Option<nuclei::sync::oneshot::Sender<std::thread::ThreadId>>,
        }
        impl AsRef<[u8]> for Input {
            fn as_ref(&self) -> &[u8] {
                &self.data
            }
        }
        impl Drop for Input {
            fn drop(&mut self) {
                if let Some(sender) = self.released.take() {
                    let _ = sender.send(std::thread::current().id());
                }
            }
        }
        let (sender, receiver) = nuclei::sync::oneshot::channel();
        (
            bytes::Bytes::from_owner(Input {
                data,
                released: Some(sender),
            }),
            receiver,
        )
    }

    #[nuclei::test(threads = 0)]
    async fn the_codec_leaves_the_runtime_thread_free() {
        let runtime = std::thread::current().id();
        let answer =
            serde_json::json!({ "data": { "Agent": [{ "_docID": "b".repeat(1 << 20) }] } });
        let (body, compressed_on) = tracked_input(serde_json::to_vec(&answer).unwrap());
        let compressed = gzip(body).await.unwrap();
        assert_ne!(
            compressed_on.await.unwrap(),
            runtime,
            "gzip ran on the runtime"
        );

        let (body, inflated_on) = tracked_input(compressed);
        let inflated = inflate_json("graphql", body).await.unwrap();
        assert_ne!(
            inflated_on.await.unwrap(),
            runtime,
            "inflate ran on the runtime"
        );
        assert_eq!(inflated, answer);
    }
}
