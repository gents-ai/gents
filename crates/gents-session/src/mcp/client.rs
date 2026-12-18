//! Streamable HTTP MCP client on `net::http::Client` and `edge::Edge`.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eventsource_stream::Eventsource;
use futures::StreamExt;
use gents_protocol::mcp::{
    parse_www_authenticate_all, CallToolRequestParams, CallToolResult, Implementation,
    InitializeParams, JsonRpcError, JsonRpcNotification, JsonRpcRequest, JsonRpcResponse,
    ListToolsResult, McpAuthRefusal, RequestId, ServerInfo, MCP_ACCEPT_HEADER,
    MCP_PROTOCOL_VERSION_HEADER, MCP_SESSION_ID_HEADER, PROTOCOL_VERSION,
};
use net::http::{header, HeaderName, HeaderValue};
use nuclei::sync::Notify;
use rapidhash::RapidHashMap;
use serde::de::DeserializeOwned;

/// Retry policy for reconnecting a server-initiated Streamable HTTP SSE stream.
pub trait SseRetryPolicy: Send + Sync + std::fmt::Debug {
    /// Returns the delay before the next reconnect attempt, or `None` to stop.
    /// `current_times == 0` indicates a graceful stream close (EOF); `>= 1`
    /// counts consecutive connection or stream errors.
    fn retry(&self, current_times: usize) -> Option<Duration>;
}

/// Configuration for [`StreamableHttpClient`].
#[derive(Debug, Clone)]
pub struct StreamableHttpClientConfig {
    pub uri: String,
    pub auth_bearer: Option<String>,
    pub custom_headers: RapidHashMap<HeaderName, HeaderValue>,
    pub retry_policy: Option<Arc<dyn SseRetryPolicy>>,
}

impl StreamableHttpClientConfig {
    pub fn with_uri(uri: impl Into<String>) -> Self {
        Self {
            uri: uri.into(),
            auth_bearer: None,
            custom_headers: RapidHashMap::default(),
            retry_policy: None,
        }
    }

    pub fn auth_header(mut self, bearer_token: impl Into<String>) -> Self {
        self.auth_bearer = Some(bearer_token.into());
        self
    }

    pub fn custom_headers(mut self, headers: RapidHashMap<HeaderName, HeaderValue>) -> Self {
        self.custom_headers = headers;
        self
    }

    pub fn retry_policy(mut self, policy: Arc<dyn SseRetryPolicy>) -> Self {
        self.retry_policy = Some(policy);
        self
    }
}

const DELETE_SESSION_TIMEOUT: Duration = Duration::from_secs(5);

/// Errors produced by [`StreamableHttpClient`].
#[derive(Debug, thiserror::Error)]
pub enum McpClientError {
    #[error("network edge unavailable: {0}")]
    Edge(#[from] edge::EdgeError),
    #[error(fmt = gents_protocol::error_chain::held)]
    AuthRefused(#[from] McpAuthRefusal),
    #[error("MCP request timed out: {0}")]
    Timeout(String),
    #[error("MCP transport error: {0}")]
    Transport(String),
    #[error("MCP stream closed before response arrived")]
    StreamClosed,
    #[error("MCP server returned HTTP {status}: {body}")]
    UnexpectedStatus { status: u16, body: String },
    #[error("MCP JSON-RPC error: {0}")]
    Rpc(#[from] JsonRpcError),
    #[error("MCP protocol error: {0}")]
    Protocol(String),
}

impl McpClientError {
    fn from_net(error: net::Error) -> Self {
        let message = redact_net_error(&error);
        if error.is_timeout() {
            Self::Timeout(message)
        } else {
            Self::Transport(message)
        }
    }
}

fn redact_net_error(error: &net::Error) -> String {
    match error.http() {
        Some(net::http::Error::Builder(_)) => "invalid HTTP request".to_owned(),
        Some(net::http::Error::Form(source)) => format!("invalid HTTP form body: {source}"),
        Some(net::http::Error::Connect { source, .. }) => format!("cannot connect: {source}"),
        Some(net::http::Error::Timeout { .. }) => "the request timed out".to_owned(),
        Some(net::http::Error::Request { source, .. }) => format!("the request failed: {source}"),
        Some(net::http::Error::Status { status, .. }) => format!("HTTP status {status}"),
        Some(net::http::Error::Body { source, .. }) => {
            format!("reading the response failed: {source}")
        }
        Some(net::http::Error::Decode { source, .. }) => {
            format!("decoding the response failed: {source}")
        }
        Some(net::http::Error::TooManyRedirects { limit, .. }) => {
            format!("redirected more than {limit} times")
        }
        _ => "network request failed".to_owned(),
    }
}

struct SharedState {
    catalog: Arc<super::catalog::Catalog>,
    edge: edge::Edge,
    http: net::http::Client,
    uri: String,
    auth_bearer: Option<String>,
    custom_headers: RapidHashMap<HeaderName, HeaderValue>,
    session_id: Option<String>,
    protocol_version: String,
    next_id: AtomicI64,
    closed: AtomicBool,
    stop: Notify,
}

impl SharedState {
    fn apply_common_headers(
        &self,
        mut request: net::http::RequestBuilder,
    ) -> net::http::RequestBuilder {
        request = request.header(MCP_PROTOCOL_VERSION_HEADER, self.protocol_version.as_str());
        if let Some(token) = &self.auth_bearer {
            request = request.bearer_auth(token);
        }
        if let Some(session_id) = &self.session_id {
            request = request.header(MCP_SESSION_ID_HEADER, session_id.as_str());
        }
        for (name, value) in &self.custom_headers {
            request = request.header(name.clone(), value.clone());
        }
        request
    }

    async fn send_delete(&self) {
        if self.session_id.is_none() {
            return;
        }
        let request = self
            .apply_common_headers(self.http.delete(&self.uri))
            .timeout(DELETE_SESSION_TIMEOUT);
        let _ = request.send().await;
    }
}

/// Streamable HTTP MCP client owning one initialized MCP session.
pub struct StreamableHttpClient {
    shared: Arc<SharedState>,
    server_info: ServerInfo,
    sse_task: Mutex<Option<edge::Task<()>>>,
}

impl StreamableHttpClient {
    /// Connects to an MCP Streamable HTTP endpoint on the given network `edge`.
    pub async fn connect_on(
        edge: edge::Edge,
        config: StreamableHttpClientConfig,
    ) -> Result<Self, McpClientError> {
        let http = net::http::Client::builder(edge.clone())
            .build()
            .map_err(McpClientError::from_net)?;

        let init_id = RequestId::Number(1);
        let init_params = InitializeParams {
            protocol_version: PROTOCOL_VERSION.to_owned(),
            capabilities: serde_json::json!({}),
            client_info: Implementation {
                name: "gents".to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
            },
        };
        let init_request = JsonRpcRequest::new(
            init_id.clone(),
            "initialize",
            Some(
                serde_json::to_value(&init_params)
                    .map_err(|error| McpClientError::Protocol(error.to_string()))?,
            ),
        );

        let mut req = http
            .post(&config.uri)
            .header(header::ACCEPT, MCP_ACCEPT_HEADER)
            .json(&init_request);
        if let Some(token) = &config.auth_bearer {
            req = req.bearer_auth(token);
        }
        for (name, value) in &config.custom_headers {
            req = req.header(name.clone(), value.clone());
        }

        let response = req.send().await.map_err(McpClientError::from_net)?;
        let session_id = response
            .headers()
            .get(MCP_SESSION_ID_HEADER)
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned);
        let catalog = Arc::new(super::catalog::Catalog::default());
        let server_info: ServerInfo = decode_rpc_response(response, &init_id, &catalog).await?;
        let protocol_version = server_info.protocol_version.trim();
        if protocol_version.is_empty() {
            return Err(McpClientError::Protocol(
                "MCP initialize response missing protocolVersion".to_owned(),
            ));
        }

        let shared = Arc::new(SharedState {
            catalog,
            edge: edge.clone(),
            http,
            uri: config.uri,
            auth_bearer: config.auth_bearer,
            custom_headers: config.custom_headers,
            session_id,
            protocol_version: protocol_version.to_owned(),
            next_id: AtomicI64::new(2),
            closed: AtomicBool::new(false),
            stop: Notify::new(),
        });

        let initialized = JsonRpcNotification::new("notifications/initialized", None);
        let notify_result = async {
            let notify_response = shared
                .apply_common_headers(
                    shared
                        .http
                        .post(&shared.uri)
                        .header(header::ACCEPT, MCP_ACCEPT_HEADER)
                        .json(&initialized),
                )
                .send()
                .await
                .map_err(McpClientError::from_net)?;
            check_http_status(notify_response).await?;
            Ok::<(), McpClientError>(())
        }
        .await;
        if let Err(error) = notify_result {
            shared.send_delete().await;
            return Err(error);
        }

        let sse_task = if shared.session_id.is_some() {
            let shared_for_sse = Arc::clone(&shared);
            let retry_policy = config.retry_policy;
            Some(edge.spawn(async move {
                run_sse_loop(shared_for_sse, retry_policy).await;
            }))
        } else {
            None
        };

        Ok(Self {
            shared,
            server_info,
            sse_task: Mutex::new(sse_task),
        })
    }

    pub(super) fn catalog(&self) -> Arc<super::catalog::Catalog> {
        Arc::clone(&self.shared.catalog)
    }

    pub fn server_info(&self) -> &ServerInfo {
        &self.server_info
    }

    pub async fn list_tools(&self) -> Result<ListToolsResult, McpClientError> {
        self.rpc_call("tools/list", None).await
    }

    pub async fn call_tool(
        &self,
        params: CallToolRequestParams,
    ) -> Result<CallToolResult, McpClientError> {
        self.call_tool_with_headers(params, &RapidHashMap::default())
            .await
    }

    pub async fn call_tool_with_headers(
        &self,
        params: CallToolRequestParams,
        extra_headers: &RapidHashMap<HeaderName, HeaderValue>,
    ) -> Result<CallToolResult, McpClientError> {
        let params = serde_json::to_value(params)
            .map_err(|error| McpClientError::Protocol(error.to_string()))?;
        self.rpc_call_with_headers("tools/call", Some(params), extra_headers)
            .await
    }

    /// Terminates the MCP session cleanly and stops any background SSE reader.
    pub async fn close(&self) {
        let was_closed = self.shared.closed.swap(true, Ordering::AcqRel);
        self.shared.stop.notify_waiters();
        if let Ok(mut guard) = self.sse_task.lock() {
            if let Some(task) = guard.take() {
                task.abort();
            }
        }
        if !was_closed {
            self.shared.send_delete().await;
        }
    }

    async fn rpc_call<T>(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> Result<T, McpClientError>
    where
        T: DeserializeOwned,
    {
        self.rpc_call_with_headers(method, params, &RapidHashMap::default())
            .await
    }

    async fn rpc_call_with_headers<T>(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
        extra_headers: &RapidHashMap<HeaderName, HeaderValue>,
    ) -> Result<T, McpClientError>
    where
        T: DeserializeOwned,
    {
        let id = RequestId::Number(self.shared.next_id.fetch_add(1, Ordering::Relaxed));
        let request = JsonRpcRequest::new(id.clone(), method, params);
        let mut http_request = self.shared.apply_common_headers(
            self.shared
                .http
                .post(&self.shared.uri)
                .header(header::ACCEPT, MCP_ACCEPT_HEADER)
                .json(&request),
        );
        for (name, value) in extra_headers {
            http_request = http_request.header(name.clone(), value.clone());
        }
        let response = http_request
            .send()
            .await
            .map_err(McpClientError::from_net)?;
        decode_rpc_response(response, &id, &self.shared.catalog).await
    }
}

impl Drop for StreamableHttpClient {
    fn drop(&mut self) {
        let was_closed = self.shared.closed.swap(true, Ordering::AcqRel);
        self.shared.stop.notify_waiters();
        if let Ok(mut guard) = self.sse_task.lock() {
            if let Some(task) = guard.take() {
                task.abort();
            }
        }
        if !was_closed && self.shared.session_id.is_some() {
            let shared = Arc::clone(&self.shared);
            // Dropping an `edge::Task` detaches it to run to completion on the edge executor.
            drop(self.shared.edge.spawn(async move {
                shared.send_delete().await;
            }));
        }
    }
}

async fn check_http_status(
    response: net::http::Response,
) -> Result<net::http::Response, McpClientError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let www_auth: Vec<String> = response
        .headers()
        .get_all(header::WWW_AUTHENTICATE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .map(ToOwned::to_owned)
        .collect();
    if let Some(refusal) =
        parse_www_authenticate_all(status.as_u16(), www_auth.iter().map(String::as_str))
    {
        return Err(McpClientError::AuthRefused(refusal));
    }
    let body = response.text().await.unwrap_or_default();
    Err(McpClientError::UnexpectedStatus {
        status: status.as_u16(),
        body,
    })
}

fn validate_rpc_envelope(
    rpc: &JsonRpcResponse,
    expected_id: &RequestId,
) -> Result<(), McpClientError> {
    if rpc.result.is_none() && rpc.error.is_none() {
        return Err(McpClientError::Protocol(
            "JSON-RPC response must include result or error".to_owned(),
        ));
    }
    let id_matches = match (&rpc.id, &rpc.error) {
        (Some(id), _) => id == expected_id,
        (None, Some(_)) => true,
        (None, None) => false,
    };
    if !id_matches {
        return Err(McpClientError::Protocol(format!(
            "JSON-RPC response id mismatch: expected {expected_id:?}, got {:?}",
            rpc.id
        )));
    }
    Ok(())
}

async fn decode_rpc_response<T>(
    response: net::http::Response,
    expected_id: &RequestId,
    catalog: &super::catalog::Catalog,
) -> Result<T, McpClientError>
where
    T: DeserializeOwned,
{
    let response = check_http_status(response).await?;
    let is_sse = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("text/event-stream"));

    let rpc = if is_sse {
        read_sse_rpc_response(response, expected_id, catalog).await?
    } else {
        let bytes = response.bytes().await.map_err(McpClientError::from_net)?;
        let rpc = serde_json::from_slice::<JsonRpcResponse>(&bytes).map_err(|error| {
            McpClientError::Protocol(format!("invalid JSON-RPC response: {error}"))
        })?;
        validate_rpc_envelope(&rpc, expected_id)?;
        rpc
    };

    if let Some(error) = rpc.error {
        return Err(McpClientError::Rpc(error));
    }
    let result = rpc
        .result
        .ok_or_else(|| McpClientError::Protocol("JSON-RPC response missing result".to_owned()))?;
    serde_json::from_value(result)
        .map_err(|error| McpClientError::Protocol(format!("invalid MCP result payload: {error}")))
}

async fn read_sse_rpc_response(
    response: net::http::Response,
    expected_id: &RequestId,
    catalog: &super::catalog::Catalog,
) -> Result<JsonRpcResponse, McpClientError> {
    let mut stream = response.bytes_stream().eventsource();
    while let Some(item) = stream.next().await {
        let event = match item {
            Ok(event) => event,
            Err(eventsource_stream::EventStreamError::Transport(error)) => {
                return Err(McpClientError::from_net(error));
            }
            Err(error) => {
                return Err(McpClientError::Protocol(format!(
                    "malformed SSE event: {error}"
                )));
            }
        };
        let data = event.data.trim();
        if data.is_empty() {
            continue;
        }
        catalog.observe(data);
        if let Ok(rpc) = serde_json::from_str::<JsonRpcResponse>(data) {
            if validate_rpc_envelope(&rpc, expected_id).is_ok() {
                return Ok(rpc);
            }
        }
    }
    Err(McpClientError::StreamClosed)
}

async fn run_sse_loop(shared: Arc<SharedState>, retry_policy: Option<Arc<dyn SseRetryPolicy>>) {
    let mut last_event_id: Option<String> = None;
    let mut consecutive_errors: usize = 0;

    loop {
        if shared.closed.load(Ordering::Acquire) {
            return;
        }

        let mut req = shared
            .apply_common_headers(shared.http.get(&shared.uri))
            .header(header::ACCEPT, "text/event-stream");
        if let Some(event_id) = &last_event_id {
            req = req.header("last-event-id", event_id.as_str());
        }

        let response = match req.send().await {
            Ok(response) => response,
            Err(_) => {
                consecutive_errors = consecutive_errors.saturating_add(1);
                if !wait_retry(&shared, retry_policy.as_deref(), consecutive_errors, None).await {
                    return;
                }
                continue;
            }
        };

        let status = response.status();
        if matches!(
            status,
            net::http::StatusCode::UNAUTHORIZED
                | net::http::StatusCode::FORBIDDEN
                | net::http::StatusCode::NOT_FOUND
                | net::http::StatusCode::METHOD_NOT_ALLOWED
        ) {
            return;
        }
        if !status.is_success() {
            consecutive_errors = consecutive_errors.saturating_add(1);
            if !wait_retry(&shared, retry_policy.as_deref(), consecutive_errors, None).await {
                return;
            }
            continue;
        }

        let is_sse = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("text/event-stream"));
        if !is_sse {
            return;
        }

        // A listing during the gap may predate a change the server never replayed.
        shared.catalog.invalidate();
        let mut server_retry: Option<Duration> = None;
        let mut stream_failed = false;
        let mut stream = response.bytes_stream().eventsource();
        while let Some(item) = stream.next().await {
            if shared.closed.load(Ordering::Acquire) {
                return;
            }
            match item {
                Ok(event) => {
                    shared.catalog.observe(&event.data);
                    consecutive_errors = 0;
                    if !event.id.is_empty() {
                        last_event_id = Some(event.id);
                    }
                    if let Some(retry) = event.retry {
                        server_retry = Some(retry);
                    }
                }
                Err(_) => {
                    stream_failed = true;
                    break;
                }
            }
        }

        if shared.closed.load(Ordering::Acquire) {
            return;
        }

        shared.catalog.invalidate();
        let attempt = if stream_failed {
            consecutive_errors = consecutive_errors.saturating_add(1);
            consecutive_errors
        } else {
            0
        };
        if !wait_retry(&shared, retry_policy.as_deref(), attempt, server_retry).await {
            return;
        }
    }
}

async fn wait_retry(
    shared: &SharedState,
    retry_policy: Option<&dyn SseRetryPolicy>,
    attempt: usize,
    server_retry: Option<Duration>,
) -> bool {
    let Some(policy_delay) = retry_policy.and_then(|policy| policy.retry(attempt)) else {
        return false;
    };
    let delay = server_retry.unwrap_or(policy_delay);
    let mut notified = std::pin::pin!(shared.stop.notified());
    notified.as_mut().enable();
    if shared.closed.load(Ordering::Acquire) {
        return false;
    }
    let timer = nuclei::time::sleep(delay);
    futures::pin_mut!(timer);
    matches!(
        futures::future::select(notified, timer).await,
        futures::future::Either::Right(_)
    ) && !shared.closed.load(Ordering::Acquire)
}
