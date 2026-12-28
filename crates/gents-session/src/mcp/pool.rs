use rapidhash::{HashMapExt, RapidHashMap};
use std::future::Future;
use std::net::Ipv4Addr;
use std::pin::Pin;
use std::sync::Arc;

use anyhow::{Context, Result};
use gents_protocol::mcp::{
    CallToolRequestParams, CallToolResponse, CancelTaskParams, CancelTaskResult, GetTaskParams,
    GetTaskResult, ListToolsResult,
};
use gents_store::identity::NodeIdentity;
use net::http::{HeaderName, HeaderValue};
use nuclei::sync::RwLock;
use tracing::Instrument;

use crate::mcp::client::{
    McpClientError, SseRetryPolicy, StreamableHttpClient, StreamableHttpClientConfig,
};
use crate::mcp::identity_headers::{McpCallIdentity, McpIdentityHeaders, SignedMcpIdentityHeaders};

mod auth_refusal;
use gents_inference::trace_context::current_trace_context_headers;

mod resume;
mod retry;

pub use auth_refusal::{auth_refusal_of, McpAuthRefusal, McpHandshakeRefused};

pub use crate::mcp::protocol::{
    clamp_poll_interval_ms, classify_poll_failure, decide_mcp_call_response,
    decide_mcp_task_creation, decide_mcp_task_poll_step, effective_task_lifetime_ms,
    mcp_task_status_to_tool_call_state, poll_failure_to_failure_class, McpCallResponseAction,
    McpCallResponseKind, McpTaskCreationAction, McpTaskPollAction, McpTaskPollObservation,
    DEFAULT_POLL_INTERVAL_MS, MAX_CONSECUTIVE_POLL_FAILURES, MAX_POLL_INTERVAL_MS,
    MIN_POLL_INTERVAL_MS,
};
pub use resume::McpResumeStats;
use resume::SessionResumePolicy;
pub use retry::{
    decide_mcp_call_retry_in_phase, decide_mcp_call_retry_step, decide_mcp_task_operation_retry,
    McpCallFailure, McpCallFailureClass, McpCallPhase, McpCallRetryDecision, McpCallRetryPolicy,
    McpTaskOperation, McpToolRetryMetadata, DEFAULT_MCP_CALL_MAX_RETRIES,
    MAX_ALLOWED_MCP_CALL_RETRIES,
};

#[derive(Debug, Clone, PartialEq)]
pub struct McpCallOutcome {
    pub response: CallToolResponse,
    pub tasks_advertised: bool,
}

struct TaskOperationTarget<'a> {
    service_id: &'a str,
    endpoint: &'a str,
    task_id: &'a str,
    node_did: Option<&'a str>,
    connect_timeout: std::time::Duration,
}

pub struct McpCallOptions<'a> {
    pub node_did: Option<&'a str>,
    pub connect_timeout: std::time::Duration,
    pub retry_policy: McpCallRetryPolicy,
    pub identity: Option<McpCallIdentity>,
}

pub const NODE_DID_HEADER: &str = "x-node-did";

/// Unset default of `RemoteServiceTools.connect_timeout_secs`.
pub const MCP_CONNECT_TIMEOUT_SECS: u64 = 15;

/// Unset default of `RemoteServiceTools.discovery_timeout_secs`.
pub const MCP_LIST_TOOLS_TIMEOUT_SECS: u64 = 30;

const MCP_CONNECT_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(MCP_CONNECT_TIMEOUT_SECS);

const MCP_LIST_TOOLS_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(MCP_LIST_TOOLS_TIMEOUT_SECS);

type ListToolsFuture = Pin<Box<dyn Future<Output = Result<ListToolsResult>> + Send + 'static>>;
type CallToolFuture = Pin<
    Box<
        dyn Future<Output = std::result::Result<CallToolResponse, McpCallFailure>> + Send + 'static,
    >,
>;
type GetTaskFuture = Pin<
    Box<dyn Future<Output = std::result::Result<GetTaskResult, McpCallFailure>> + Send + 'static>,
>;
type CancelTaskFuture = Pin<
    Box<
        dyn Future<Output = std::result::Result<CancelTaskResult, McpCallFailure>> + Send + 'static,
    >,
>;
type ConnectFuture = Pin<Box<dyn Future<Output = Result<McpConnection>> + Send + 'static>>;
type ListToolsFn = dyn Fn() -> ListToolsFuture + Send + Sync;
type CallToolFn = dyn Fn(
        CallToolRequestParams,
        Option<Arc<[(String, String)]>>,
        RapidHashMap<HeaderName, HeaderValue>,
    ) -> CallToolFuture
    + Send
    + Sync;
type GetTaskFn = dyn Fn(GetTaskParams) -> GetTaskFuture + Send + Sync;
type CancelTaskFn = dyn Fn(CancelTaskParams) -> CancelTaskFuture + Send + Sync;
type ConnectFn = dyn Fn(String, String, Option<String>, RapidHashMap<String, String>) -> ConnectFuture
    + Send
    + Sync;
type TraceContextHeadersFn = dyn Fn() -> RapidHashMap<String, String> + Send + Sync;

struct McpConnection {
    catalog: Arc<super::catalog::Catalog>,
    is_modern: bool,
    endpoint: String,
    node_did_header: Option<String>,
    trace_context_headers: RapidHashMap<String, String>,
    list_tools_fn: Box<ListToolsFn>,
    call_tool_fn: Box<CallToolFn>,
    get_task_fn: Box<GetTaskFn>,
    cancel_task_fn: Box<CancelTaskFn>,
    last_used: std::sync::Mutex<nuclei::time::Instant>,
    resume_policy: Arc<SessionResumePolicy>,
}

impl McpConnection {
    fn touch(&self) {
        *self.last_used.lock().expect("last_used lock") = nuclei::time::Instant::now();
    }

    fn idle_longer_than(&self, ttl: std::time::Duration) -> bool {
        self.last_used.lock().expect("last_used lock").elapsed() > ttl
    }

    fn resume_poisoned(&self) -> bool {
        self.resume_policy.is_poisoned()
    }
}

fn fresh_last_used() -> std::sync::Mutex<nuclei::time::Instant> {
    std::sync::Mutex::new(nuclei::time::Instant::now())
}

#[cfg(any(test, feature = "test-fixtures"))]
fn unexpected_get_task_fn() -> Box<GetTaskFn> {
    Box::new(|_| {
        Box::pin(async {
            Err(McpCallFailure::new(
                McpCallFailureClass::ProtocolOrToolError,
                "tasks/get was not expected",
            ))
        })
    })
}

#[cfg(any(test, feature = "test-fixtures"))]
fn unexpected_cancel_task_fn() -> Box<CancelTaskFn> {
    Box::new(|_| {
        Box::pin(async {
            Err(McpCallFailure::new(
                McpCallFailureClass::ProtocolOrToolError,
                "tasks/cancel was not expected",
            ))
        })
    })
}

fn wrap_connection(
    endpoint: String,
    client: StreamableHttpClient,
    resume_policy: Arc<SessionResumePolicy>,
) -> McpConnection {
    let client = Arc::new(client);
    let c1 = Arc::clone(&client);
    let c2 = Arc::clone(&client);
    let c3 = Arc::clone(&client);
    let c4 = Arc::clone(&client);

    McpConnection {
        catalog: client.catalog(),
        is_modern: client.is_modern(),
        endpoint,
        node_did_header: None,
        trace_context_headers: RapidHashMap::new(),
        last_used: fresh_last_used(),
        resume_policy,
        list_tools_fn: Box::new(move || {
            let c = Arc::clone(&c1);
            Box::pin(async move { c.list_tools().await.context("list_tools") })
        }),
        call_tool_fn: Box::new(move |params, param_headers, extra_headers| {
            let c = Arc::clone(&c2);
            Box::pin(async move {
                c.call_tool_with_headers(params, param_headers.as_deref(), &extra_headers)
                    .await
                    .map_err(McpCallFailure::from_client_error)
            })
        }),
        get_task_fn: Box::new(move |params| {
            let c = Arc::clone(&c3);
            Box::pin(async move {
                c.get_task(params)
                    .await
                    .map_err(|error| McpCallFailure::from_client_error_for("tasks/get", error))
            })
        }),
        cancel_task_fn: Box::new(move |params| {
            let c = Arc::clone(&c4);
            Box::pin(async move {
                c.cancel_task(params)
                    .await
                    .map_err(|error| McpCallFailure::from_client_error_for("tasks/cancel", error))
            })
        }),
    }
}

fn streamable_http_transport_config(
    endpoint: &str,
    node_did_header: Option<&str>,
    trace_context_headers: &RapidHashMap<String, String>,
) -> Result<StreamableHttpClientConfig> {
    let mut config = StreamableHttpClientConfig::with_uri(endpoint.to_string());
    let mut headers = RapidHashMap::new();
    if let Some(node_did) = node_did_header {
        headers.insert(
            HeaderName::from_static(NODE_DID_HEADER),
            HeaderValue::from_str(node_did).context("invalid node DID header value")?,
        );
    }
    insert_trace_context_headers(&mut headers, trace_context_headers);
    if !headers.is_empty() {
        config = config.custom_headers(headers);
    }
    Ok(config)
}

fn insert_trace_context_headers(
    headers: &mut RapidHashMap<HeaderName, HeaderValue>,
    trace_context_headers: &RapidHashMap<String, String>,
) {
    for (name, value) in trace_context_headers {
        let Ok(name) = HeaderName::from_bytes(name.as_bytes()) else {
            continue;
        };
        let Ok(value) = HeaderValue::from_str(value.as_str()) else {
            continue;
        };
        headers.entry(name).or_insert(value);
    }
}

fn parse_call_headers(
    raw_headers: RapidHashMap<String, String>,
) -> Result<RapidHashMap<HeaderName, HeaderValue>> {
    let mut headers = RapidHashMap::with_capacity_and_hasher(raw_headers.len(), Default::default());
    for (name, value) in raw_headers {
        let header_name = HeaderName::from_bytes(name.as_bytes())
            .with_context(|| format!("invalid MCP call header name '{name}'"))?;
        let header_value = HeaderValue::from_str(value.as_str())
            .with_context(|| format!("invalid MCP call header value for '{name}'"))?;
        headers.insert(header_name, header_value);
    }
    Ok(headers)
}

async fn connect_mcp_service(
    edge: edge::Edge,
    service_id: &str,
    endpoint: &str,
    node_did_header: Option<&str>,
    trace_context_headers: RapidHashMap<String, String>,
    resume_stats: Arc<McpResumeStats>,
) -> Result<McpConnection> {
    let resume_policy = Arc::new(SessionResumePolicy::new(service_id, resume_stats));
    let config =
        streamable_http_transport_config(endpoint, node_did_header, &trace_context_headers)?
            .retry_policy(Arc::clone(&resume_policy) as Arc<dyn SseRetryPolicy>);
    let client = StreamableHttpClient::connect_on(edge, config)
        .await
        .map_err(|error| match error {
            McpClientError::AuthRefused(refusal) => anyhow::Error::new(McpHandshakeRefused {
                service_id: service_id.to_owned(),
                endpoint: endpoint.to_owned(),
                refusal,
            }),
            other => anyhow::anyhow!("MCP handshake failed for '{service_id}': {other}"),
        })?;
    let mut connection = wrap_connection(endpoint.to_string(), client, resume_policy);
    connection.node_did_header = node_did_header.map(ToOwned::to_owned);
    connection.trace_context_headers = trace_context_headers;
    Ok(connection)
}

fn default_connect_fn(edge: edge::Edge, stats: ResumeStatsRegistry) -> Arc<ConnectFn> {
    Arc::new(
        move |service_id: String,
              endpoint: String,
              node_did_header: Option<String>,
              trace_context_headers: RapidHashMap<String, String>| {
            let resume_stats = stats.stats_for(&service_id);
            let edge = edge.clone();
            Box::pin(async move {
                connect_mcp_service(
                    edge,
                    &service_id,
                    &endpoint,
                    node_did_header.as_deref(),
                    trace_context_headers,
                    resume_stats,
                )
                .await
            })
        },
    )
}

#[derive(Clone, Default)]
struct ResumeStatsRegistry {
    inner: Arc<std::sync::Mutex<RapidHashMap<String, Arc<McpResumeStats>>>>,
}

impl ResumeStatsRegistry {
    fn stats_for(&self, service_id: &str) -> Arc<McpResumeStats> {
        let mut guard = self.inner.lock().expect("resume stats lock");
        Arc::clone(guard.entry(service_id.to_string()).or_default())
    }
}

#[derive(Clone)]
pub struct McpPool {
    owner_node_did: Option<String>,
    inner: Arc<RwLock<RapidHashMap<ParkKey, Arc<McpConnection>>>>,
    connect_fn: Arc<ConnectFn>,
    trace_context_headers_fn: Arc<TraceContextHeadersFn>,
    identity_headers: Option<Arc<dyn McpIdentityHeaders>>,
    idle_ttl: Option<std::time::Duration>,
    resume_stats: ResumeStatsRegistry,
    park: Arc<std::sync::Mutex<RapidHashMap<ParkKey, ParkState>>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ParkKey {
    owner_node_did: Option<String>,
    service_id: String,
    endpoint: String,
    node_did_header: Option<String>,
}

impl ParkKey {
    fn new(service_id: &str, endpoint: &str, node_did_header: Option<&str>) -> Self {
        Self {
            owner_node_did: None,
            service_id: service_id.to_string(),
            endpoint: endpoint.to_string(),
            node_did_header: node_did_header.map(ToOwned::to_owned),
        }
    }
}

/// Lean `MCPHealth.Recovery.StrikeCause`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(serde::Deserialize), serde(rename_all = "snake_case"))]
enum StrikeCause {
    ConnectFailed,
    SessionPoisoned,
}

impl StrikeCause {
    fn describe(self) -> &'static str {
        match self {
            Self::ConnectFailed => "connect failed",
            Self::SessionPoisoned => "session poisoned (resume terminal)",
        }
    }
}

/// Lean `MCPHealth.Recovery.probeReleasesPark`.
fn probe_releases_park(cause: StrikeCause) -> bool {
    match cause {
        StrikeCause::ConnectFailed => true,
        StrikeCause::SessionPoisoned => false,
    }
}

#[derive(Debug, Clone, Copy)]
struct ParkState {
    strikes: u32,
    last_strike: nuclei::time::Instant,
    parked_until: nuclei::time::Instant,
    connect_in_flight: bool,
    safe_read_retry_credit: bool,
    cause: StrikeCause,
}

const MCP_PARK_BASE: std::time::Duration = std::time::Duration::from_secs(1);
const MCP_PARK_MAX: std::time::Duration = std::time::Duration::from_secs(15 * 60);
const MCP_STRIKE_DECAY: std::time::Duration = std::time::Duration::from_secs(30 * 60);

enum DialReservation {
    Unreserved,
    Reserved {
        park: Arc<std::sync::Mutex<RapidHashMap<ParkKey, ParkState>>>,
        key: ParkKey,
    },
}

impl Drop for DialReservation {
    fn drop(&mut self) {
        let Self::Reserved { park, key } = self else {
            return;
        };
        let Ok(mut park) = park.lock() else {
            return;
        };
        if let Some(state) = park.get_mut(key) {
            state.connect_in_flight = false;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParkAdmission {
    Normal,
    SafeReadRetry,
}

/// Closes pooled MCP connections idle this long. Callers reconnect transparently, so this is host connection hygiene, not agent behaviour; per-service timeouts live on `RemoteServiceTools`.
pub const DEFAULT_MCP_IDLE_TTL: std::time::Duration = std::time::Duration::from_secs(15 * 60);

impl McpPool {
    pub fn with_edge(edge: edge::Edge) -> Self {
        let resume_stats = ResumeStatsRegistry::default();
        Self {
            owner_node_did: None,
            inner: Arc::new(RwLock::new(RapidHashMap::new())),
            connect_fn: default_connect_fn(edge, resume_stats.clone()),
            trace_context_headers_fn: Arc::new(current_trace_context_headers),
            identity_headers: None,
            idle_ttl: Some(DEFAULT_MCP_IDLE_TTL),
            resume_stats,
            park: Arc::new(std::sync::Mutex::new(RapidHashMap::new())),
        }
    }

    #[cfg(feature = "embedded-node")]
    pub fn for_node(node: &defra_node::Node) -> Self {
        let edge = gents_store::edge_runtime::node_edge(node)
            .or_else(|| gents_protocol::graphql::process_edge().ok())
            .expect("McpPool::for_node requires an Edge attached to the node or process");
        Self::with_edge(edge)
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn new() -> Self {
        Self::with_edge(gents_store::test_support::test_edge())
    }

    pub fn for_agent(&self, node_did: &str) -> Self {
        let mut pool = self.clone();
        pool.owner_node_did = Some(node_did.to_string());
        pool
    }

    fn scoped_key(&self, service: &str, endpoint: &str, header: Option<&str>) -> ParkKey {
        let mut key = ParkKey::new(service, endpoint, header);
        key.owner_node_did = self.owner_node_did.clone();
        key
    }

    /// Configure idle connection retirement for this host pool. This does not
    /// set an individual MCP service's connection or call timeout.
    pub fn with_idle_ttl(mut self, ttl: std::time::Duration) -> Self {
        self.idle_ttl = Some(ttl);
        self
    }

    pub fn with_node_identity(mut self, identity: Arc<dyn NodeIdentity>) -> Self {
        self.identity_headers = Some(Arc::new(SignedMcpIdentityHeaders::new(identity)));
        self
    }

    pub fn with_identity_header_provider(mut self, provider: Arc<dyn McpIdentityHeaders>) -> Self {
        self.identity_headers = Some(provider);
        self
    }

    pub fn resume_stats(&self, service_id: &str) -> Arc<McpResumeStats> {
        self.resume_stats.stats_for(service_id)
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    fn new_with_connector<F, Fut>(connector: F) -> Self
    where
        F: Fn(String, String, Option<String>, RapidHashMap<String, String>) -> Fut
            + Send
            + Sync
            + 'static,
        Fut: Future<Output = Result<McpConnection>> + Send + 'static,
    {
        Self {
            owner_node_did: None,
            inner: Arc::new(RwLock::new(RapidHashMap::new())),
            connect_fn: Arc::new(
                move |service_id, endpoint, node_did_header, trace_headers| {
                    Box::pin(connector(
                        service_id,
                        endpoint,
                        node_did_header,
                        trace_headers,
                    ))
                },
            ),
            trace_context_headers_fn: Arc::new(current_trace_context_headers),
            identity_headers: None,
            idle_ttl: None,
            resume_stats: ResumeStatsRegistry::default(),
            park: Arc::new(std::sync::Mutex::new(RapidHashMap::new())),
        }
    }

    #[cfg(test)]
    fn with_trace_context_headers<F>(mut self, headers: F) -> Self
    where
        F: Fn() -> RapidHashMap<String, String> + Send + Sync + 'static,
    {
        self.trace_context_headers_fn = Arc::new(headers);
        self
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn new_with_list_tools_handler<F, Fut>(handler: F) -> Self
    where
        F: Fn(String, String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<ListToolsResult>> + Send + 'static,
    {
        Self::new_with_tool_handlers(handler, |_| async {
            Err::<CallToolResponse, _>(anyhow::anyhow!("call_tool was not expected"))
        })
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn new_with_tool_handlers<F, Fut, C, CFut, R>(handler: F, call: C) -> Self
    where
        F: Fn(String, String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<ListToolsResult>> + Send + 'static,
        C: Fn(CallToolRequestParams) -> CFut + Send + Sync + 'static,
        CFut: Future<Output = Result<R>> + Send + 'static,
        R: Into<CallToolResponse> + 'static,
    {
        let call = Arc::new(call);
        let handler = Arc::new(handler);
        Self::new_with_connector(
            move |service_id, endpoint, node_did_header, trace_headers| {
                let handler = Arc::clone(&handler);
                let call = Arc::clone(&call);
                async move {
                    let service_id_for_list = service_id.clone();
                    let endpoint_for_list = endpoint.clone();
                    Ok(McpConnection {
                        catalog: Default::default(),
                        is_modern: false,
                        endpoint,
                        node_did_header,
                        trace_context_headers: trace_headers,
                        last_used: fresh_last_used(),
                        resume_policy: SessionResumePolicy::detached(&service_id),
                        list_tools_fn: Box::new(move || {
                            let handler = Arc::clone(&handler);
                            let service_id = service_id_for_list.clone();
                            let endpoint = endpoint_for_list.clone();
                            Box::pin(async move { handler(service_id, endpoint).await })
                        }),
                        call_tool_fn: Box::new(move |params, _param_headers, _extra_headers| {
                            let call = Arc::clone(&call);
                            Box::pin(async move {
                                call(params).await.map(Into::into).map_err(|error| {
                                    McpCallFailure::new(
                                        McpCallFailureClass::TransportDropped,
                                        format!("{error:#}"),
                                    )
                                })
                            })
                        }),
                        get_task_fn: unexpected_get_task_fn(),
                        cancel_task_fn: unexpected_cancel_task_fn(),
                    })
                }
            },
        )
    }

    pub async fn list_tools(&self, service_id: &str, endpoint: &str) -> Result<ListToolsResult> {
        self.list_tools_with_node_did(service_id, endpoint, None)
            .await
    }

    pub async fn list_tools_with_node_did(
        &self,
        service_id: &str,
        endpoint: &str,
        node_did: Option<&str>,
    ) -> Result<ListToolsResult> {
        self.list_tools_with_limits(
            service_id,
            endpoint,
            node_did,
            MCP_CONNECT_TIMEOUT,
            MCP_LIST_TOOLS_TIMEOUT,
        )
        .await
    }

    pub async fn list_tools_with_limits(
        &self,
        service_id: &str,
        endpoint: &str,
        node_did: Option<&str>,
        connect_timeout: std::time::Duration,
        discovery_timeout: std::time::Duration,
    ) -> Result<ListToolsResult> {
        async {
            let connection = self
                .get_or_connect(
                    service_id,
                    endpoint,
                    node_did,
                    ParkAdmission::Normal,
                    connect_timeout,
                )
                .await?;
            match self
                .list_tools_once(service_id, &connection, discovery_timeout)
                .await
            {
                Ok(result) => {
                    tracing::Span::current().record("tool_count", result.tools.len() as i64);
                    Ok(result)
                }
                Err(error) => {
                    tracing::Span::current().record("retried", true);
                    tracing::warn!(
                        service_id = %service_id,
                        error = %error,
                        "MCP list_tools failed, evicting connection and retrying"
                    );
                    self.remove(service_id).await;
                    let connection = self
                        .get_or_connect(
                            service_id,
                            endpoint,
                            node_did,
                            ParkAdmission::SafeReadRetry,
                            connect_timeout,
                        )
                        .await?;
                    let result = self
                        .list_tools_once(service_id, &connection, discovery_timeout)
                        .await?;
                    tracing::Span::current().record("tool_count", result.tools.len() as i64);
                    Ok(result)
                }
            }
        }
        .instrument(tracing::info_span!(
            "mcp.list_tools",
            service_id = %service_id,
            endpoint = %endpoint,
            node_did_bound = node_did.is_some(),
            retried = false,
            tool_count = tracing::field::Empty,
        ))
        .await
    }

    /// Dispatch failures are not retried unless the caller supplies retry-safe
    /// tool metadata through `call_tool_with_options`.
    pub async fn call_tool(
        &self,
        service_id: &str,
        endpoint: &str,
        tool_name: &str,
        arguments: serde_json::Value,
    ) -> Result<CallToolResponse> {
        self.call_tool_with_node_did(service_id, endpoint, tool_name, arguments, None)
            .await
    }

    pub async fn call_tool_with_node_did(
        &self,
        service_id: &str,
        endpoint: &str,
        tool_name: &str,
        arguments: serde_json::Value,
        node_did: Option<&str>,
    ) -> Result<CallToolResponse> {
        self.call_tool_with_connect_timeout(
            service_id,
            endpoint,
            tool_name,
            arguments,
            node_did,
            MCP_CONNECT_TIMEOUT,
        )
        .await
    }

    pub async fn call_tool_with_connect_timeout(
        &self,
        service_id: &str,
        endpoint: &str,
        tool_name: &str,
        arguments: serde_json::Value,
        node_did: Option<&str>,
        connect_timeout: std::time::Duration,
    ) -> Result<CallToolResponse> {
        self.call_tool_with_options(
            service_id,
            endpoint,
            tool_name,
            arguments,
            McpCallOptions {
                node_did,
                connect_timeout,
                retry_policy: McpCallRetryPolicy::default(),
                identity: None,
            },
        )
        .await
    }

    pub async fn call_tool_with_options(
        &self,
        service_id: &str,
        endpoint: &str,
        tool_name: &str,
        arguments: serde_json::Value,
        options: McpCallOptions<'_>,
    ) -> Result<CallToolResponse> {
        let params = build_call_tool_params(tool_name, arguments);
        self.call_tool_params_with_options(service_id, endpoint, params, options)
            .await
    }

    pub async fn call_tool_with_protocol_options(
        &self,
        service_id: &str,
        endpoint: &str,
        tool_name: &str,
        arguments: serde_json::Value,
        options: McpCallOptions<'_>,
    ) -> Result<McpCallOutcome> {
        let params = build_call_tool_params(tool_name, arguments);
        self.call_tool_params_with_protocol_options(service_id, endpoint, params, options)
            .await
    }

    pub async fn call_tool_params_with_options(
        &self,
        service_id: &str,
        endpoint: &str,
        params: CallToolRequestParams,
        options: McpCallOptions<'_>,
    ) -> Result<CallToolResponse> {
        self.call_tool_params_with_protocol_options(service_id, endpoint, params, options)
            .await
            .map(|outcome| outcome.response)
    }

    pub async fn call_tool_params_with_protocol_options(
        &self,
        service_id: &str,
        endpoint: &str,
        params: CallToolRequestParams,
        options: McpCallOptions<'_>,
    ) -> Result<McpCallOutcome> {
        let argument_count = params.arguments.as_ref().map_or(0, serde_json::Map::len);
        let tool_name = params.name.clone();
        let phase = if params.is_mrtr_continuation() {
            McpCallPhase::InputRequiredContinuation
        } else {
            McpCallPhase::InitialCall
        };
        async {
            let call_headers = self
                .signed_call_headers(options.identity.as_ref())
                .await?;
            let mut retries_used = 0usize;
            let mut admission = ParkAdmission::Normal;
            let mut cached_param_headers: Option<Arc<[(String, String)]>> = None;
            loop {
                let connection = match self
                    .get_or_connect(
                        service_id,
                        endpoint,
                        options.node_did,
                        admission,
                        options.connect_timeout,
                    )
                    .await
                {
                    Ok(connection) => connection,
                    Err(error) => {
                        let failure_class = if auth_refusal_of(&error).is_some() {
                            McpCallFailureClass::AuthRefused
                        } else {
                            McpCallFailureClass::ConnectFailed
                        };
                        debug_assert_eq!(
                            decide_mcp_call_retry_in_phase(
                                phase,
                                options.retry_policy,
                                failure_class,
                                retries_used,
                            ),
                            McpCallRetryDecision::FailFinal
                        );
                        return Err(error);
                    }
                };
                if cached_param_headers.is_none() && connection.is_modern {
                    if let Some(tool) = connection.catalog.latest_tool(&tool_name).await {
                        let headers = gents_protocol::mcp::extract_mcp_param_headers(
                            &tool.input_schema,
                            params.arguments.as_ref(),
                        )
                        .map_err(|err| {
                            anyhow::Error::new(McpCallFailure::from_client_error(
                                McpClientError::Protocol(err.to_string()),
                            ))
                        })?;
                        cached_param_headers = Some(Arc::from(headers));
                    }
                }
                match self
                    .call_tool_once(
                        &connection,
                        params.clone(),
                        cached_param_headers.clone(),
                        call_headers.clone(),
                    )
                    .await
                {
                    Ok(response) => {
                        tracing::Span::current().record(
                            "mcp_result_is_error",
                            response
                                .as_complete()
                                .and_then(|result| result.is_error)
                                .unwrap_or(false),
                        );
                        return Ok(McpCallOutcome {
                            response,
                            tasks_advertised: connection.is_modern,
                        });
                    }
                    Err(failure) => {
                        match decide_mcp_call_retry_in_phase(
                            phase,
                            options.retry_policy,
                            failure.class,
                            retries_used,
                        ) {
                            McpCallRetryDecision::EvictAndRetry => {
                                retries_used += 1;
                                tracing::Span::current().record("retries", retries_used as i64);
                                tracing::warn!(
                                    service_id = %service_id,
                                    tool_name = %tool_name,
                                    retries_used,
                                    error = %failure,
                                    "MCP call_tool hit a transient transport failure on a retry-safe tool, evicting connection and retrying"
                                );
                                self.remove(service_id).await;
                                admission = ParkAdmission::SafeReadRetry;
                            }
                            McpCallRetryDecision::FailFinal => {
                                return Err(anyhow::Error::new(failure));
                            }
                        }
                    }
                }
            }
        }
        .instrument(tracing::info_span!(
            "mcp.call_tool",
            service_id = %service_id,
            endpoint = %endpoint,
            tool_name = %tool_name,
            node_did_bound = options.node_did.is_some(),
            argument_count = argument_count as i64,
            retries = 0i64,
            mcp_result_is_error = tracing::field::Empty,
        ))
        .await
    }

    pub async fn get_task(
        &self,
        service_id: &str,
        endpoint: &str,
        task_id: &str,
        node_did: Option<&str>,
        connect_timeout: std::time::Duration,
    ) -> std::result::Result<GetTaskResult, McpCallFailure> {
        let params = GetTaskParams::new(task_id);
        let target = TaskOperationTarget {
            service_id,
            endpoint,
            task_id,
            node_did,
            connect_timeout,
        };
        self.run_task_operation(McpTaskOperation::TasksGet, target, move |connection| {
            (connection.get_task_fn)(params.clone())
        })
        .await
    }

    pub async fn cancel_task(
        &self,
        service_id: &str,
        endpoint: &str,
        task_id: &str,
        node_did: Option<&str>,
        connect_timeout: std::time::Duration,
    ) -> std::result::Result<CancelTaskResult, McpCallFailure> {
        let params = CancelTaskParams::new(task_id);
        let target = TaskOperationTarget {
            service_id,
            endpoint,
            task_id,
            node_did,
            connect_timeout,
        };
        self.run_task_operation(McpTaskOperation::TasksCancel, target, move |connection| {
            (connection.cancel_task_fn)(params.clone())
        })
        .await
    }

    async fn run_task_operation<T, F, Fut>(
        &self,
        operation: McpTaskOperation,
        target: TaskOperationTarget<'_>,
        invoke: F,
    ) -> std::result::Result<T, McpCallFailure>
    where
        F: Fn(&McpConnection) -> Fut,
        Fut: Future<Output = std::result::Result<T, McpCallFailure>>,
    {
        let mut retries_used = 0usize;
        let mut admission = ParkAdmission::Normal;
        loop {
            let connection = match self
                .get_or_connect(
                    target.service_id,
                    target.endpoint,
                    target.node_did,
                    admission,
                    target.connect_timeout,
                )
                .await
            {
                Ok(connection) => connection,
                Err(error) => {
                    let class = if auth_refusal_of(&error).is_some() {
                        McpCallFailureClass::AuthRefused
                    } else {
                        McpCallFailureClass::ConnectFailed
                    };
                    return Err(McpCallFailure::new(class, format!("{error:#}")));
                }
            };
            if !connection.is_modern {
                return Err(McpCallFailure::new(
                    McpCallFailureClass::ProtocolOrToolError,
                    format!(
                        "MCP service '{}' did not negotiate protocol 2026-07-28 for task operation",
                        target.service_id
                    ),
                ));
            }
            match invoke(&connection).await {
                Ok(result) => return Ok(result),
                Err(failure) => {
                    let budget_available = retries_used < DEFAULT_MCP_CALL_MAX_RETRIES;
                    match decide_mcp_task_operation_retry(
                        operation,
                        failure.class,
                        budget_available,
                    ) {
                        McpCallRetryDecision::EvictAndRetry => {
                            retries_used += 1;
                            tracing::warn!(
                                service_id = %target.service_id,
                                task_id = %target.task_id,
                                operation = ?operation,
                                retries_used,
                                error = %failure,
                                "MCP task operation hit transient transport failure, evicting connection and retrying"
                            );
                            self.remove(target.service_id).await;
                            admission = ParkAdmission::SafeReadRetry;
                        }
                        McpCallRetryDecision::FailFinal => return Err(failure),
                    }
                }
            }
        }
    }

    pub async fn flat_catalog(
        &self,
        service_id: &str,
        endpoint: &str,
        node_did: Option<&str>,
    ) -> Option<Arc<ListToolsResult>> {
        let key = self.scoped_key(service_id, endpoint, node_did);
        let connection = self.inner.read().await.get(&key).cloned()?;
        if connection.resume_poisoned() {
            return None;
        }
        connection.catalog.current().await
    }

    pub async fn remove(&self, service_id: &str) {
        let mut guard = self.inner.write().await;
        guard.retain(|key, _| {
            key.service_id != service_id || key.owner_node_did != self.owner_node_did
        });
    }

    async fn list_tools_once(
        &self,
        service_id: &str,
        connection: &McpConnection,
        timeout: std::time::Duration,
    ) -> Result<ListToolsResult> {
        nuclei::time::timeout(
            timeout,
            connection.catalog.list(|| (connection.list_tools_fn)()),
        )
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "MCP list_tools on '{service_id}' timed out after {}s",
                timeout.as_secs()
            )
        })?
    }

    async fn signed_call_headers(
        &self,
        identity: Option<&McpCallIdentity>,
    ) -> Result<RapidHashMap<HeaderName, HeaderValue>> {
        match (&self.identity_headers, identity) {
            (Some(provider), Some(identity)) => {
                parse_call_headers(provider.headers(identity).await?)
            }
            _ => Ok(RapidHashMap::new()),
        }
    }

    async fn call_tool_once(
        &self,
        connection: &McpConnection,
        params: CallToolRequestParams,
        param_headers: Option<Arc<[(String, String)]>>,
        extra_headers: RapidHashMap<HeaderName, HeaderValue>,
    ) -> std::result::Result<CallToolResponse, McpCallFailure> {
        (connection.call_tool_fn)(params, param_headers, extra_headers).await
    }

    async fn get_or_connect(
        &self,
        service_id: &str,
        endpoint: &str,
        node_did: Option<&str>,
        park_admission: ParkAdmission,
        connect_timeout: std::time::Duration,
    ) -> Result<Arc<McpConnection>> {
        let key = self.scoped_key(service_id, endpoint, node_did);
        let node_did_header = node_did.map(ToOwned::to_owned);
        let trace_context_headers = (self.trace_context_headers_fn)();
        {
            let guard = self.inner.read().await;
            if let Some(conn) = guard.get(&key) {
                if conn.endpoint == endpoint
                    && conn.node_did_header == node_did_header
                    && conn.trace_context_headers == trace_context_headers
                    && !self.idle_ttl.is_some_and(|ttl| conn.idle_longer_than(ttl))
                    && !conn.resume_poisoned()
                {
                    conn.touch();
                    return Ok(Arc::clone(conn));
                }
            }
        }

        let mut poison_detected_for_key = None;
        {
            let mut guard = self.inner.write().await;
            if let Some(conn) = guard.get(&key) {
                let old_endpoint = conn.endpoint.clone();
                let old_node_did_header = conn.node_did_header.clone();
                let endpoint_changed = conn.endpoint != endpoint;
                let node_did_changed = conn.node_did_header != node_did_header;
                let trace_context_changed = conn.trace_context_headers != trace_context_headers;
                let idle_ttl_expired = self.idle_ttl.is_some_and(|ttl| conn.idle_longer_than(ttl));
                let resume_poisoned = conn.resume_poisoned();
                if !endpoint_changed
                    && !node_did_changed
                    && !trace_context_changed
                    && !idle_ttl_expired
                    && !resume_poisoned
                {
                    conn.touch();
                    return Ok(Arc::clone(conn));
                }
                tracing::info!(
                    service_id,
                    old_endpoint = %conn.endpoint,
                    new_endpoint = %endpoint,
                    endpoint_changed,
                    node_did_changed,
                    trace_context_changed,
                    idle_ttl_expired,
                    resume_poisoned,
                    "MCP connection context changed, reconnecting"
                );
                if resume_poisoned {
                    self.resume_stats
                        .stats_for(service_id)
                        .session_reinits
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    guard.retain(|key, _| {
                        key.service_id != service_id || key.owner_node_did != self.owner_node_did
                    });
                    poison_detected_for_key = Some((old_endpoint, old_node_did_header));
                }
            }
        }

        let park_node_did_header = node_did_header.clone();
        let _dial_reservation = self.reserve_dial_if_struck(
            service_id,
            endpoint,
            park_node_did_header.as_deref(),
            park_admission,
        )?;
        if let Some((poisoned_endpoint, poisoned_node_did_header)) = poison_detected_for_key {
            self.record_strike(
                service_id,
                &poisoned_endpoint,
                poisoned_node_did_header.as_deref(),
                StrikeCause::SessionPoisoned,
            );
        }

        tracing::info!(service_id, endpoint, "connecting MCP client");
        let connection = match nuclei::time::timeout(
            connect_timeout,
            (self.connect_fn)(
                service_id.to_string(),
                endpoint.to_string(),
                node_did_header,
                trace_context_headers,
            ),
        )
        .await
        {
            Err(_elapsed) => {
                self.record_connect_failure(service_id, endpoint, park_node_did_header.as_deref());
                anyhow::bail!(
                    "MCP connect to '{service_id}' timed out after {}s",
                    connect_timeout.as_secs()
                );
            }
            Ok(Err(error)) => {
                self.record_connect_failure(service_id, endpoint, park_node_did_header.as_deref());
                return Err(error);
            }
            Ok(Ok(connection)) => connection,
        };

        let mut guard = self.inner.write().await;
        let connection = Arc::new(connection);
        guard.insert(key, Arc::clone(&connection));
        Ok(connection)
    }

    fn reserve_dial_if_struck(
        &self,
        service_id: &str,
        endpoint: &str,
        node_did_header: Option<&str>,
        admission: ParkAdmission,
    ) -> Result<DialReservation> {
        let mut park = self.park.lock().expect("park lock");
        let key = self.scoped_key(service_id, endpoint, node_did_header);
        if let Some(state) = park.get_mut(&key) {
            let now = nuclei::time::Instant::now();
            if now < state.parked_until {
                if admission == ParkAdmission::SafeReadRetry
                    && state.safe_read_retry_credit
                    && !state.connect_in_flight
                {
                    state.safe_read_retry_credit = false;
                    state.connect_in_flight = true;
                    return Ok(DialReservation::Reserved {
                        park: Arc::clone(&self.park),
                        key,
                    });
                }
                anyhow::bail!(
                    "MCP service '{service_id}' is parked for {}s after \
                     {} consecutive connection/session failures",
                    (state.parked_until - now).as_secs().max(1),
                    state.strikes
                );
            }
            if state.connect_in_flight {
                anyhow::bail!(
                    "MCP service '{service_id}' connect already in flight \
                     after {} consecutive connection/session failures",
                    state.strikes
                );
            }
            state.connect_in_flight = true;
            return Ok(DialReservation::Reserved {
                park: Arc::clone(&self.park),
                key,
            });
        }
        Ok(DialReservation::Unreserved)
    }

    fn record_connect_failure(
        &self,
        service_id: &str,
        endpoint: &str,
        node_did_header: Option<&str>,
    ) {
        self.resume_stats
            .stats_for(service_id)
            .connect_failures
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.record_strike(
            service_id,
            endpoint,
            node_did_header,
            StrikeCause::ConnectFailed,
        );
    }

    /// Ends the parks a successful probe of the endpoint answers, for every
    /// owner that reaches it with the same header.
    pub(crate) fn release_parks_after_probe(
        &self,
        service_id: &str,
        endpoint: &str,
        node_did_header: Option<&str>,
    ) {
        let now = nuclei::time::Instant::now();
        let mut park = self.park.lock().expect("park lock");
        for (key, state) in park.iter_mut() {
            if key.service_id == service_id
                && key.endpoint == endpoint
                && key.node_did_header.as_deref() == node_did_header
                && now < state.parked_until
                && probe_releases_park(state.cause)
            {
                state.parked_until = now;
                tracing::info!(
                    service_id,
                    endpoint,
                    strikes = state.strikes,
                    "MCP service answered a probe; connects released"
                );
            }
        }
    }

    fn record_strike(
        &self,
        service_id: &str,
        endpoint: &str,
        node_did_header: Option<&str>,
        cause: StrikeCause,
    ) {
        let mut park = self.park.lock().expect("park lock");
        let now = nuclei::time::Instant::now();
        let state = park
            .entry(self.scoped_key(service_id, endpoint, node_did_header))
            .or_insert_with(|| ParkState {
                strikes: 0,
                last_strike: now,
                parked_until: now,
                connect_in_flight: false,
                safe_read_retry_credit: false,
                cause,
            });
        if now.saturating_duration_since(state.last_strike) > MCP_STRIKE_DECAY {
            state.strikes = 0;
            state.safe_read_retry_credit = false;
        }
        state.strikes = state.strikes.saturating_add(1);
        state.last_strike = now;
        state.safe_read_retry_credit = cause == StrikeCause::SessionPoisoned;
        state.cause = cause;
        let horizon = MCP_PARK_BASE
            .saturating_mul(2u32.saturating_pow(state.strikes.saturating_sub(1).min(30)))
            .min(MCP_PARK_MAX);
        state.parked_until = now + horizon;
        tracing::warn!(
            service_id,
            endpoint,
            node_did_bound = node_did_header.is_some(),
            reason = cause.describe(),
            strikes = state.strikes,
            park_seconds = horizon.as_secs(),
            "MCP service struck; new connects parked"
        );
    }
}

#[cfg(any(test, feature = "test-fixtures"))]
impl Default for McpPool {
    fn default() -> Self {
        Self::new()
    }
}

fn build_call_tool_params(tool_name: &str, arguments: serde_json::Value) -> CallToolRequestParams {
    let json_args = match arguments {
        serde_json::Value::Object(map) => Some(map),
        serde_json::Value::Null => None,
        other => {
            let mut map = serde_json::Map::new();
            map.insert("input".to_string(), other);
            Some(map)
        }
    };

    let mut params = CallToolRequestParams::new(tool_name.to_string());
    if let Some(args) = json_args {
        params = params.with_arguments(args);
    }
    params
}

pub fn resolve_mcp_url(
    service_hostname: &str,
    service_tailscale_ip: &str,
    service_lan_ip: &str,
    mcp_port: u16,
    mcp_path: &str,
    local_hostname: &str,
    local_subnet_cidr: Option<&str>,
) -> String {
    let path = normalize_mcp_path(mcp_path);

    if !service_hostname.is_empty() && service_hostname == local_hostname {
        return format!("http://127.0.0.1:{mcp_port}{path}");
    }

    if !service_lan_ip.is_empty() {
        if let Some(cidr) = local_subnet_cidr {
            if ip_in_cidr(service_lan_ip, cidr) {
                return format!("http://{service_lan_ip}:{mcp_port}{path}");
            }
        }
    }

    let host = if !service_tailscale_ip.is_empty() {
        service_tailscale_ip
    } else if !service_lan_ip.is_empty() {
        service_lan_ip
    } else {
        service_hostname
    };

    format!("http://{host}:{mcp_port}{path}")
}

fn ip_in_cidr(ip: &str, cidr: &str) -> bool {
    let Some((network, prefix)) = cidr.split_once('/') else {
        return false;
    };
    let Ok(ip_addr) = ip.parse::<Ipv4Addr>() else {
        return false;
    };
    let Ok(net_addr) = network.parse::<Ipv4Addr>() else {
        return false;
    };
    let Ok(prefix_len) = prefix.parse::<u32>() else {
        return false;
    };
    if prefix_len > 32 {
        return false;
    }

    let mask = if prefix_len == 0 {
        0u32
    } else {
        !0u32 << (32 - prefix_len)
    };
    (u32::from(ip_addr) & mask) == (u32::from(net_addr) & mask)
}

fn normalize_mcp_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        String::new()
    } else if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    }
}

#[cfg(test)]
pub(crate) mod tests;
