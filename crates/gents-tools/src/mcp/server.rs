//! Minimal stateless Streamable HTTP MCP server router over `axum`.

use std::sync::Arc;

use async_trait::async_trait;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use gents_protocol::mcp::{
    CallToolRequestParams, CallToolResult, JsonRpcError, JsonRpcIncoming, JsonRpcResponse,
    ListToolsResult, ServerInfo,
};
use serde_json::json;

/// Application handler for a Streamable HTTP MCP server.
#[async_trait]
pub trait McpServerHandler: Send + Sync + 'static {
    fn server_info(&self) -> ServerInfo;

    async fn list_tools(&self, headers: &HeaderMap) -> Result<ListToolsResult, JsonRpcError>;

    async fn call_tool(
        &self,
        params: CallToolRequestParams,
        headers: &HeaderMap,
    ) -> Result<CallToolResult, JsonRpcError>;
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

    let payload = match request.method.as_str() {
        "initialize" => match serde_json::to_value(state.handler.server_info()) {
            Ok(value) => JsonRpcResponse::ok(request.id, value),
            Err(error) => JsonRpcResponse::err(
                Some(request.id),
                JsonRpcError::internal_error(error.to_string(), None),
            ),
        },
        "ping" => JsonRpcResponse::ok(request.id, json!({})),
        "tools/list" => match state.handler.list_tools(&headers).await {
            Ok(result) => match serde_json::to_value(result) {
                Ok(value) => JsonRpcResponse::ok(request.id, value),
                Err(error) => JsonRpcResponse::err(
                    Some(request.id),
                    JsonRpcError::internal_error(error.to_string(), None),
                ),
            },
            Err(error) => JsonRpcResponse::err(Some(request.id), error),
        },
        "tools/call" => {
            let params: CallToolRequestParams =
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
            match state.handler.call_tool(params, &headers).await {
                Ok(result) => match serde_json::to_value(result) {
                    Ok(value) => JsonRpcResponse::ok(request.id, value),
                    Err(error) => JsonRpcResponse::err(
                        Some(request.id),
                        JsonRpcError::internal_error(error.to_string(), None),
                    ),
                },
                Err(error) => JsonRpcResponse::err(Some(request.id), error),
            }
        }
        other => JsonRpcResponse::err(
            Some(request.id),
            JsonRpcError::method_not_found(format!("method not found: {other}")),
        ),
    };

    Json(payload).into_response()
}
