//! Minimal stateless dual-era Streamable HTTP MCP server router over `axum`.

use std::sync::Arc;

use async_trait::async_trait;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use gents_protocol::mcp::{
    decode_mcp_header_value, negotiate_legacy_protocol_version, CallToolRequestParams,
    CallToolResult, DiscoverResult, InitializeParams, JsonRpcError, JsonRpcIncoming,
    JsonRpcRequest, JsonRpcResponse, ListToolsResult, RequestId, ServerInfo,
    LEGACY_PROTOCOL_VERSIONS, MCP_METHOD_HEADER, MCP_NAME_HEADER, MCP_PROTOCOL_VERSION_HEADER,
    META_CLIENT_CAPABILITIES_KEY, META_PROTOCOL_VERSION_KEY, PROTOCOL_VERSION,
    SUPPORTED_PROTOCOL_VERSIONS,
};
use serde_json::{json, Value};

#[async_trait]
pub trait McpServerHandler: Send + Sync + 'static {
    fn server_info(&self) -> ServerInfo;

    async fn list_tools(&self, headers: &HeaderMap) -> Result<ListToolsResult, JsonRpcError>;

    async fn call_tool(
        &self,
        params: CallToolRequestParams,
        headers: &HeaderMap,
    ) -> Result<CallToolResult, JsonRpcError>;

    /// Whether a call of `tool` can outlast a proxy's idle limit, so a caller
    /// that accepts an event stream gets its result on one kept alive.
    fn streams(&self, _tool: &str) -> bool {
        false
    }
}

struct ServerState<H> {
    handler: H,
}

/// Builds a stateless `axum::Router` serving Streamable HTTP MCP at `/`
/// (suitable for mounting via `Router::nest_service("/mcp", mcp_router(handler))`).
pub fn mcp_router<H>(handler: H) -> Router
where
    H: McpServerHandler,
{
    let state = Arc::new(ServerState { handler });
    Router::new()
        .route("/", post(handle_post::<H>).get(handle_get))
        .with_state(state)
}

async fn handle_get() -> StatusCode {
    StatusCode::METHOD_NOT_ALLOWED
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, &'static str> {
    match headers.get(name) {
        Some(value) => value
            .to_str()
            .map(Some)
            .map_err(|_| "header value contains invalid ASCII"),
        None => Ok(None),
    }
}

fn is_modern_request(request: &JsonRpcRequest, headers: &HeaderMap) -> bool {
    if request.method == "server/discover" {
        return true;
    }
    if request.method == "initialize" {
        return false;
    }
    let has_modern_meta = request
        .params
        .as_ref()
        .and_then(|params| params.get("_meta"))
        .and_then(Value::as_object)
        .is_some_and(|meta| {
            meta.contains_key(META_PROTOCOL_VERSION_KEY)
                || meta.contains_key(META_CLIENT_CAPABILITIES_KEY)
        });
    if has_modern_meta {
        return true;
    }
    headers
        .get(MCP_PROTOCOL_VERSION_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .is_some_and(|version| !version.is_empty() && !LEGACY_PROTOCOL_VERSIONS.contains(&version))
}

fn validate_modern_request(
    request: &JsonRpcRequest,
    headers: &HeaderMap,
) -> Result<(), (StatusCode, JsonRpcError)> {
    let version_header = header_str(headers, MCP_PROTOCOL_VERSION_HEADER)
        .map_err(|reason| {
            (
                StatusCode::BAD_REQUEST,
                JsonRpcError::header_mismatch(reason),
            )
        })?
        .map(str::trim)
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                JsonRpcError::header_mismatch("missing required MCP-Protocol-Version header"),
            )
        })?;
    if version_header != PROTOCOL_VERSION {
        return Err((
            StatusCode::BAD_REQUEST,
            JsonRpcError::unsupported_protocol_version(version_header, SUPPORTED_PROTOCOL_VERSIONS),
        ));
    }

    let meta = request
        .params
        .as_ref()
        .and_then(|params| params.get("_meta"))
        .and_then(Value::as_object)
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                JsonRpcError::invalid_params("missing required _meta object", None),
            )
        })?;
    let meta_version = meta
        .get(META_PROTOCOL_VERSION_KEY)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                JsonRpcError::invalid_params(
                    format!("missing required _meta.{META_PROTOCOL_VERSION_KEY}"),
                    None,
                ),
            )
        })?;
    if !meta
        .get(META_CLIENT_CAPABILITIES_KEY)
        .is_some_and(Value::is_object)
    {
        return Err((
            StatusCode::BAD_REQUEST,
            JsonRpcError::invalid_params(
                format!("missing required _meta.{META_CLIENT_CAPABILITIES_KEY}"),
                None,
            ),
        ));
    }

    if version_header != meta_version {
        return Err((
            StatusCode::BAD_REQUEST,
            JsonRpcError::header_mismatch(format!(
                "MCP-Protocol-Version header '{version_header}' does not match _meta '{meta_version}'"
            )),
        ));
    }

    let method_header = header_str(headers, MCP_METHOD_HEADER)
        .map_err(|reason| {
            (
                StatusCode::BAD_REQUEST,
                JsonRpcError::header_mismatch(reason),
            )
        })?
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                JsonRpcError::header_mismatch("missing required Mcp-Method header"),
            )
        })?;
    if method_header != request.method {
        return Err((
            StatusCode::BAD_REQUEST,
            JsonRpcError::header_mismatch(format!(
                "Mcp-Method header '{method_header}' does not match body method '{}'",
                request.method
            )),
        ));
    }

    Ok(())
}

fn validate_modern_tool_name_header(
    headers: &HeaderMap,
    tool_name: &str,
) -> Result<(), (StatusCode, JsonRpcError)> {
    let raw = header_str(headers, MCP_NAME_HEADER)
        .map_err(|reason| {
            (
                StatusCode::BAD_REQUEST,
                JsonRpcError::header_mismatch(reason),
            )
        })?
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                JsonRpcError::header_mismatch("missing required Mcp-Name header"),
            )
        })?;
    let decoded = decode_mcp_header_value(raw).map_err(|err| {
        (
            StatusCode::BAD_REQUEST,
            JsonRpcError::header_mismatch(err.to_string()),
        )
    })?;
    if decoded != tool_name {
        return Err((
            StatusCode::BAD_REQUEST,
            JsonRpcError::header_mismatch(format!(
                "Mcp-Name header '{decoded}' does not match body tool name '{tool_name}'"
            )),
        ));
    }
    Ok(())
}

async fn handle_post<H>(
    State(state): State<Arc<ServerState<H>>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response
where
    H: McpServerHandler,
{
    let incoming: JsonRpcIncoming = match serde_json::from_slice(&body) {
        Ok(incoming) => incoming,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(JsonRpcResponse::err(
                    None,
                    JsonRpcError::parse_error(error.to_string()),
                )),
            )
                .into_response();
        }
    };

    let request = match incoming {
        JsonRpcIncoming::Notification(_) => return StatusCode::ACCEPTED.into_response(),
        JsonRpcIncoming::Request(request) => request,
    };

    let modern = is_modern_request(&request, &headers);
    if modern {
        if let Err((status, error)) = validate_modern_request(&request, &headers) {
            return (status, Json(JsonRpcResponse::err(Some(request.id), error))).into_response();
        }
    }

    let (status, payload) = match request.method.as_str() {
        "initialize" => {
            let params: InitializeParams =
                match serde_json::from_value(request.params.unwrap_or_else(|| json!({}))) {
                    Ok(params) => params,
                    Err(error) => {
                        return Json(JsonRpcResponse::err(
                            Some(request.id),
                            JsonRpcError::invalid_params(error.to_string(), None),
                        ))
                        .into_response();
                    }
                };
            let mut info = state.handler.server_info();
            info.protocol_version =
                negotiate_legacy_protocol_version(Some(&params.protocol_version)).to_owned();
            match serde_json::to_value(info) {
                Ok(value) => (StatusCode::OK, JsonRpcResponse::ok(request.id, value)),
                Err(error) => (
                    StatusCode::OK,
                    JsonRpcResponse::err(
                        Some(request.id),
                        JsonRpcError::internal_error(error.to_string(), None),
                    ),
                ),
            }
        }
        "server/discover" => {
            let discover = DiscoverResult::from_server_info(state.handler.server_info());
            match serde_json::to_value(discover) {
                Ok(value) => (StatusCode::OK, JsonRpcResponse::ok(request.id, value)),
                Err(error) => (
                    StatusCode::OK,
                    JsonRpcResponse::err(
                        Some(request.id),
                        JsonRpcError::internal_error(error.to_string(), None),
                    ),
                ),
            }
        }
        "ping" if !modern => (StatusCode::OK, JsonRpcResponse::ok(request.id, json!({}))),
        "tools/list" => match state.handler.list_tools(&headers).await {
            Ok(mut result) => {
                result.ttl_ms.get_or_insert(0);
                result
                    .cache_scope
                    .get_or_insert_with(|| "private".to_owned());
                match serde_json::to_value(result) {
                    Ok(value) => (StatusCode::OK, JsonRpcResponse::ok(request.id, value)),
                    Err(error) => (
                        StatusCode::OK,
                        JsonRpcResponse::err(
                            Some(request.id),
                            JsonRpcError::internal_error(error.to_string(), None),
                        ),
                    ),
                }
            }
            Err(error) => (
                StatusCode::OK,
                JsonRpcResponse::err(Some(request.id), error),
            ),
        },
        "tools/call" => {
            let params: CallToolRequestParams =
                match serde_json::from_value(request.params.unwrap_or_else(|| json!({}))) {
                    Ok(params) => params,
                    Err(error) => {
                        let status = if modern {
                            StatusCode::BAD_REQUEST
                        } else {
                            StatusCode::OK
                        };
                        return (
                            status,
                            Json(JsonRpcResponse::err(
                                Some(request.id),
                                JsonRpcError::invalid_params(error.to_string(), None),
                            )),
                        )
                            .into_response();
                    }
                };
            if modern {
                if let Err((status, error)) =
                    validate_modern_tool_name_header(&headers, &params.name)
                {
                    return (status, Json(JsonRpcResponse::err(Some(request.id), error)))
                        .into_response();
                }
            }
            if state.handler.streams(&params.name) && accepts_event_stream(&headers) {
                return stream_call(state, params, headers, request.id);
            }
            (
                StatusCode::OK,
                answer_call(&state, params, &headers, request.id).await,
            )
        }
        other => (
            if modern {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::OK
            },
            JsonRpcResponse::err(
                Some(request.id),
                JsonRpcError::method_not_found(format!("method not found: {other}")),
            ),
        ),
    };

    (status, Json(payload)).into_response()
}

async fn answer_call<H>(
    state: &ServerState<H>,
    params: CallToolRequestParams,
    headers: &HeaderMap,
    id: RequestId,
) -> JsonRpcResponse
where
    H: McpServerHandler,
{
    let result = state.handler.call_tool(params, headers).await;
    match result.map(serde_json::to_value) {
        Ok(Ok(value)) => JsonRpcResponse::ok(id, value),
        Ok(Err(error)) => JsonRpcResponse::err(
            Some(id),
            JsonRpcError::internal_error(error.to_string(), None),
        ),
        Err(error) => JsonRpcResponse::err(Some(id), error),
    }
}

/// How often an unfinished streamed call sends a comment, which keeps idle
/// connections open through proxies.
const KEEP_ALIVE: std::time::Duration = std::time::Duration::from_secs(15);

fn accepts_event_stream(headers: &HeaderMap) -> bool {
    headers
        .get_all(axum::http::header::ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|media| media.split(';').next())
        .any(|media| media.trim().eq_ignore_ascii_case("text/event-stream"))
}

/// The call runs inside the response stream, so a caller that goes away drops
/// it.
fn stream_call<H>(
    state: Arc<ServerState<H>>,
    params: CallToolRequestParams,
    headers: HeaderMap,
    id: RequestId,
) -> Response
where
    H: McpServerHandler,
{
    let call = Box::pin(async move { answer_call(&state, params, &headers, id).await });
    let events = futures::stream::unfold(Some(call), |call| async move {
        let mut call = call?;
        nuclei::select! {
            response = &mut call => Some((Event::default().event("message").json_data(response), None)),
            () = nuclei::time::sleep(KEEP_ALIVE) => {
                Some((Ok(Event::default().comment("keep-alive")), Some(call)))
            }
        }
    });
    Sse::new(events).into_response()
}
