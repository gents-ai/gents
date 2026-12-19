//! Streamable HTTP MCP client on `net::http::Client` and `edge::Edge`.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eventsource_stream::Eventsource;
use futures::StreamExt;
use gents_protocol::mcp::{
    encode_mcp_header_value, extract_mcp_param_headers, is_recognized_modern_error_code,
    parse_www_authenticate_all, supports_any_legacy_protocol_version,
    supports_modern_protocol_version, validate_tool_mcp_headers, CallToolRequestParams,
    CallToolResponse, CancelTaskParams, CancelTaskResult, ClientCapabilities, DiscoverResult,
    GetTaskParams, GetTaskResult, Implementation, InitializeParams, JsonRpcError,
    JsonRpcNotification, JsonRpcRequest, JsonRpcResponse, ListToolsResult, McpAuthRefusal,
    RequestId, ServerInfo, LEGACY_PROTOCOL_VERSION_2025_11_25, MCP_ACCEPT_HEADER,
    MCP_METHOD_HEADER, MCP_NAME_HEADER, MCP_PROTOCOL_VERSION_HEADER, MCP_SESSION_ID_HEADER,
    META_CLIENT_CAPABILITIES_KEY, META_CLIENT_INFO_KEY, META_PROTOCOL_VERSION_KEY,
    PROTOCOL_VERSION,
};
use net::http::{header, HeaderName, HeaderValue};
use nuclei::sync::Notify;
use rapidhash::RapidHashMap;
use serde::de::DeserializeOwned;

use super::protocol::{decide_client_era, ClientEraDecision, ModernProbeOutcome};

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
        if matches!(
            error.http(),
            Some(net::http::Error::Builder(_) | net::http::Error::Form(_))
        ) {
            Self::Protocol(message)
        } else if error.is_timeout() {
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
    is_modern: bool,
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
        if !self.is_modern {
            if let Some(session_id) = &self.session_id {
                request = request.header(MCP_SESSION_ID_HEADER, session_id.as_str());
            }
        }
        for (name, value) in &self.custom_headers {
            request = request.header(name.clone(), value.clone());
        }
        request
    }

    fn apply_request_headers(
        &self,
        mut request: net::http::RequestBuilder,
        method: &str,
        target_name: Option<&str>,
        param_headers: &[(String, String)],
    ) -> net::http::RequestBuilder {
        request = self.apply_common_headers(request);
        if self.is_modern {
            request = request.header(MCP_METHOD_HEADER, method);
            if let Some(name) = target_name {
                request = request.header(MCP_NAME_HEADER, encode_mcp_header_value(name));
            }
            for (name, value) in param_headers {
                request = request.header(name.as_str(), value.as_str());
            }
        }
        request
    }

    async fn send_delete(&self) {
        if self.is_modern || self.session_id.is_none() {
            return;
        }
        let request = self
            .apply_common_headers(self.http.delete(&self.uri))
            .timeout(DELETE_SESSION_TIMEOUT);
        let _ = request.send().await;
    }
}

pub struct StreamableHttpClient {
    shared: Arc<SharedState>,
    server_info: ServerInfo,
    sse_task: Mutex<Option<edge::Task<()>>>,
}

enum ProbeEvaluation {
    Modern(DiscoverResult),
    Outcome {
        outcome: ModernProbeOutcome,
        error: McpClientError,
    },
}

async fn probe_modern_discover(
    http: &net::http::Client,
    config: &StreamableHttpClientConfig,
    catalog: &super::catalog::Catalog,
) -> ProbeEvaluation {
    let discover_id = RequestId::Number(1);
    let discover_params =
        attach_2026_request_meta(None, PROTOCOL_VERSION, &ClientCapabilities::with_tasks());
    let discover_request = JsonRpcRequest::new(
        discover_id.clone(),
        "server/discover",
        Some(discover_params),
    );
    let response = match apply_bootstrap_headers(
        http.post(&config.uri)
            .header(header::ACCEPT, MCP_ACCEPT_HEADER)
            .header(MCP_PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .header(MCP_METHOD_HEADER, "server/discover")
            .json(&discover_request),
        config.auth_bearer.as_deref(),
        &config.custom_headers,
    )
    .send()
    .await
    {
        Ok(response) => response,
        Err(error) => {
            return ProbeEvaluation::Outcome {
                outcome: ModernProbeOutcome::TransportOrServerFailure,
                error: McpClientError::from_net(error),
            };
        }
    };

    let status = response.status();
    match decode_rpc_response::<DiscoverResult>(response, &discover_id, catalog).await {
        Ok(discover) => {
            if supports_modern_protocol_version(&discover.supported_versions) {
                ProbeEvaluation::Modern(discover)
            } else if supports_any_legacy_protocol_version(&discover.supported_versions) {
                ProbeEvaluation::Outcome {
                    outcome: ModernProbeOutcome::DiscoveredLegacyOnly,
                    error: McpClientError::Protocol(format!(
                        "MCP server advertises only legacy protocol versions: {:?}",
                        discover.supported_versions
                    )),
                }
            } else {
                ProbeEvaluation::Outcome {
                    outcome: ModernProbeOutcome::DiscoveredIncompatible,
                    error: McpClientError::Protocol(format!(
                        "MCP server supports no compatible protocol version: {:?}",
                        discover.supported_versions
                    )),
                }
            }
        }
        Err(error @ McpClientError::AuthRefused(_)) => ProbeEvaluation::Outcome {
            outcome: ModernProbeOutcome::AuthRefused,
            error,
        },
        Err(McpClientError::Rpc(rpc)) => {
            let outcome = if is_recognized_modern_error_code(rpc.code) {
                ModernProbeOutcome::ModernProtocolError
            } else {
                ModernProbeOutcome::NonModernRejection
            };
            ProbeEvaluation::Outcome {
                outcome,
                error: McpClientError::Rpc(rpc),
            }
        }
        Err(
            error @ McpClientError::UnexpectedStatus {
                status: 400 | 404 | 405,
                ..
            },
        ) => ProbeEvaluation::Outcome {
            outcome: ModernProbeOutcome::NonModernRejection,
            error,
        },
        Err(error @ McpClientError::Protocol(_)) if status.is_success() => {
            ProbeEvaluation::Outcome {
                outcome: ModernProbeOutcome::NonModernRejection,
                error,
            }
        }
        Err(error) => ProbeEvaluation::Outcome {
            outcome: ModernProbeOutcome::TransportOrServerFailure,
            error,
        },
    }
}

impl StreamableHttpClient {
    pub async fn connect_on(
        edge: edge::Edge,
        config: StreamableHttpClientConfig,
    ) -> Result<Self, McpClientError> {
        let http = net::http::Client::builder(edge.clone())
            .build()
            .map_err(McpClientError::from_net)?;
        let catalog = Arc::new(super::catalog::Catalog::default());

        let (server_info, session_id, is_modern, next_id) =
            match probe_modern_discover(&http, &config, &catalog).await {
                ProbeEvaluation::Modern(discover) => {
                    debug_assert_eq!(
                        decide_client_era(ModernProbeOutcome::DiscoveredModern),
                        ClientEraDecision::UseModern
                    );
                    (discover.into_server_info(PROTOCOL_VERSION), None, true, 2)
                }
                ProbeEvaluation::Outcome { outcome, error } => match decide_client_era(outcome) {
                    ClientEraDecision::UseModern => {
                        unreachable!("only ProbeEvaluation::Modern produces DiscoveredModern")
                    }
                    ClientEraDecision::FailAuthRefused
                    | ClientEraDecision::FailProtocol
                    | ClientEraDecision::FailTransport => return Err(error),
                    ClientEraDecision::FallbackToLegacyInitialize => {
                        let init_id = RequestId::Number(2);
                        let init_params = InitializeParams {
                            protocol_version: LEGACY_PROTOCOL_VERSION_2025_11_25.to_owned(),
                            capabilities: ClientCapabilities::default(),
                            client_info: client_implementation(),
                        };
                        let init_request = JsonRpcRequest::new(
                            init_id.clone(),
                            "initialize",
                            Some(
                                serde_json::to_value(&init_params)
                                    .map_err(|err| McpClientError::Protocol(err.to_string()))?,
                            ),
                        );
                        let response = apply_bootstrap_headers(
                            http.post(&config.uri)
                                .header(header::ACCEPT, MCP_ACCEPT_HEADER)
                                .json(&init_request),
                            config.auth_bearer.as_deref(),
                            &config.custom_headers,
                        )
                        .send()
                        .await
                        .map_err(McpClientError::from_net)?;
                        let init_session_id = response
                            .headers()
                            .get(MCP_SESSION_ID_HEADER)
                            .and_then(|value| value.to_str().ok())
                            .map(str::trim)
                            .filter(|value| !value.is_empty())
                            .map(ToOwned::to_owned);
                        let server_info: ServerInfo =
                            decode_rpc_response(response, &init_id, &catalog).await?;
                        (server_info, init_session_id, false, 3)
                    }
                },
            };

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
            is_modern,
            next_id: AtomicI64::new(next_id),
            closed: AtomicBool::new(false),
            stop: Notify::new(),
        });

        if !is_modern {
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
        }

        let sse_task = if !is_modern && shared.session_id.is_some() {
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

    pub(super) fn is_modern(&self) -> bool {
        self.shared.is_modern
    }

    pub fn server_info(&self) -> &ServerInfo {
        &self.server_info
    }

    pub fn protocol_version(&self) -> &str {
        self.shared.protocol_version.as_str()
    }

    pub async fn list_tools(&self) -> Result<ListToolsResult, McpClientError> {
        let mut result: ListToolsResult = self.rpc_call("tools/list", None, None, &[]).await?;
        if self.shared.is_modern {
            result
                .tools
                .retain(|tool| match validate_tool_mcp_headers(&tool.input_schema) {
                    Ok(()) => true,
                    Err(reason) => {
                        tracing::warn!(
                            tool_name = %tool.name,
                            reason = %reason,
                            "rejecting MCP tool definition with invalid x-mcp-header annotation"
                        );
                        false
                    }
                });
        }
        self.shared.catalog.record_tools(&result.tools).await;
        Ok(result)
    }

    pub async fn call_tool(
        &self,
        params: CallToolRequestParams,
    ) -> Result<CallToolResponse, McpClientError> {
        self.call_tool_with_headers(params, None, &RapidHashMap::default())
            .await
    }

    pub(super) async fn call_tool_with_headers(
        &self,
        params: CallToolRequestParams,
        precomputed_param_headers: Option<&[(String, String)]>,
        extra_headers: &RapidHashMap<HeaderName, HeaderValue>,
    ) -> Result<CallToolResponse, McpClientError> {
        let tool_name = params.name.clone();
        let extracted_headers;
        let param_headers: &[(String, String)] = if self.shared.is_modern {
            if let Some(headers) = precomputed_param_headers {
                headers
            } else {
                extracted_headers = match self.shared.catalog.latest_tool(&tool_name).await {
                    Some(tool) => {
                        extract_mcp_param_headers(&tool.input_schema, params.arguments.as_ref())
                            .map_err(|err| McpClientError::Protocol(err.to_string()))?
                    }
                    None => Vec::new(),
                };
                &extracted_headers
            }
        } else {
            &[]
        };
        let params = serde_json::to_value(params)
            .map_err(|error| McpClientError::Protocol(error.to_string()))?;
        self.rpc_call_with_headers(
            "tools/call",
            Some(params),
            Some(tool_name.as_str()),
            param_headers,
            extra_headers,
        )
        .await
    }

    pub async fn get_task(&self, params: GetTaskParams) -> Result<GetTaskResult, McpClientError> {
        let task_id = params.task_id.clone();
        let params = serde_json::to_value(params)
            .map_err(|error| McpClientError::Protocol(error.to_string()))?;
        self.rpc_call("tasks/get", Some(params), Some(task_id.as_str()), &[])
            .await
    }

    pub async fn cancel_task(
        &self,
        params: CancelTaskParams,
    ) -> Result<CancelTaskResult, McpClientError> {
        let task_id = params.task_id.clone();
        let params = serde_json::to_value(params)
            .map_err(|error| McpClientError::Protocol(error.to_string()))?;
        self.rpc_call("tasks/cancel", Some(params), Some(task_id.as_str()), &[])
            .await
    }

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
        target_name: Option<&str>,
        param_headers: &[(String, String)],
    ) -> Result<T, McpClientError>
    where
        T: DeserializeOwned,
    {
        self.rpc_call_with_headers(
            method,
            params,
            target_name,
            param_headers,
            &RapidHashMap::default(),
        )
        .await
    }

    async fn rpc_call_with_headers<T>(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
        target_name: Option<&str>,
        param_headers: &[(String, String)],
        extra_headers: &RapidHashMap<HeaderName, HeaderValue>,
    ) -> Result<T, McpClientError>
    where
        T: DeserializeOwned,
    {
        let params = if self.shared.is_modern {
            Some(attach_2026_request_meta(
                params,
                self.shared.protocol_version.as_str(),
                &ClientCapabilities::with_tasks(),
            ))
        } else {
            params
        };
        let id = RequestId::Number(self.shared.next_id.fetch_add(1, Ordering::Relaxed));
        let request = JsonRpcRequest::new(id.clone(), method, params);
        let mut http_request = self.shared.apply_request_headers(
            self.shared
                .http
                .post(&self.shared.uri)
                .header(header::ACCEPT, MCP_ACCEPT_HEADER)
                .json(&request),
            method,
            target_name,
            param_headers,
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

fn client_implementation() -> Implementation {
    Implementation {
        name: "gents".to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
    }
}

fn apply_bootstrap_headers(
    mut request: net::http::RequestBuilder,
    auth_bearer: Option<&str>,
    custom_headers: &RapidHashMap<HeaderName, HeaderValue>,
) -> net::http::RequestBuilder {
    if let Some(token) = auth_bearer {
        request = request.bearer_auth(token);
    }
    for (name, value) in custom_headers {
        request = request.header(name.clone(), value.clone());
    }
    request
}

fn attach_2026_request_meta(
    params: Option<serde_json::Value>,
    protocol_version: &str,
    capabilities: &ClientCapabilities,
) -> serde_json::Value {
    let mut object = match params {
        Some(serde_json::Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    };
    let meta_entry = object
        .entry("_meta".to_owned())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    if !meta_entry.is_object() {
        *meta_entry = serde_json::Value::Object(serde_json::Map::new());
    }
    if let Some(meta) = meta_entry.as_object_mut() {
        meta.insert(
            META_PROTOCOL_VERSION_KEY.to_owned(),
            serde_json::Value::String(protocol_version.to_owned()),
        );
        meta.insert(
            META_CLIENT_CAPABILITIES_KEY.to_owned(),
            serde_json::to_value(capabilities).expect("ClientCapabilities serialization"),
        );
        meta.insert(
            META_CLIENT_INFO_KEY.to_owned(),
            serde_json::to_value(client_implementation()).expect("Implementation serialization"),
        );
    }
    serde_json::Value::Object(object)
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
        if !was_closed && !self.shared.is_modern && self.shared.session_id.is_some() {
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
    if matches!(status.as_u16(), 400 | 404) {
        if let Ok(rpc) = serde_json::from_str::<JsonRpcResponse>(&body) {
            if let Some(error) = rpc.error {
                return Err(McpClientError::Rpc(error));
            }
        }
    }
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
