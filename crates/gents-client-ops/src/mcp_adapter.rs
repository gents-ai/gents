//! Serves a runtime's sessions to a remote assistant over MCP. The bearer
//! token opens only this adapter, which signs to the runtime with the key of
//! its own enrolled client: revoking that client stops it.
//!
//! Lean owner: `Proofs/Clients/McpAdapter.lean`.

pub mod client;
mod decision;
mod events;
#[cfg(test)]
mod tests;
mod tools;

use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use async_trait::async_trait;
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Router;
use gents_protocol::digest::sha256_digest;
use gents_protocol::error_chain::ErrorChain;
use gents_protocol::mcp::{
    CallToolRequestParams, CallToolResult, Content, JsonRpcError, ListToolsResult,
    ServerCapabilities, ServerInfo,
};
use gents_store::client_journal::paths::DesktopPaths;
use gents_tools::mcp::server::{mcp_router, McpServerHandler};
use subtle::ConstantTimeEq as _;

use decision::{admit, Admission, Token};
pub use tools::Adapter;

struct Handler(Arc<Adapter>);

#[async_trait]
impl McpServerHandler for Handler {
    fn server_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::with_tools()).with_instructions(tools::INSTRUCTIONS)
    }

    async fn list_tools(&self, _: &HeaderMap) -> Result<ListToolsResult, JsonRpcError> {
        Ok(ListToolsResult {
            tools: tools::tools(),
            ..ListToolsResult::default()
        })
    }

    async fn call_tool(
        &self,
        params: CallToolRequestParams,
        _: &HeaderMap,
    ) -> Result<CallToolResult, JsonRpcError> {
        let called = self
            .0
            .call(&params.name, params.arguments.unwrap_or_default())
            .await;
        Ok(match called {
            Ok(value) => CallToolResult::structured(value),
            Err(error) => CallToolResult::error(vec![Content::text(format!(
                "{}\nNext: call `status` to see the sessions and questions as they are now.",
                ErrorChain(error.as_ref())
            ))]),
        })
    }

    fn streams(&self, tool: &str) -> bool {
        tools::is_wait(tool)
    }
}

/// The digest is read for each call, so a replaced or removed token is refused
/// at once.
async fn presented(headers: &HeaderMap, digest_path: &PathBuf) -> Token {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return Token::Absent;
    };
    let Some(token) = value
        .to_str()
        .ok()
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, token)| token.trim())
    else {
        return Token::Absent;
    };
    let Ok(held) = nuclei::fs::read(digest_path).await else {
        return Token::Wrong;
    };
    if bool::from(sha256_digest(token).as_bytes().ct_eq(held.trim_ascii())) {
        Token::Held
    } else {
        Token::Wrong
    }
}

async fn require_token(
    State(digest_path): State<Arc<PathBuf>>,
    request: Request,
    next: Next,
) -> Response {
    match admit(presented(request.headers(), &digest_path).await) {
        Admission::Dispatch => next.run(request).await,
        Admission::Refuse => (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            "a bearer token from `gents runtime mcp connect` is required",
        )
            .into_response(),
    }
}

/// MCP at `/mcp`, for callers holding the token of `paths`.
pub fn router(adapter: Arc<Adapter>, paths: &DesktopPaths) -> Router {
    Router::new()
        .nest_service("/mcp", mcp_router(Handler(adapter)))
        .layer(axum::middleware::from_fn_with_state(
            Arc::new(client::token_path(paths)),
            require_token,
        ))
}

/// Serves until `shutdown`. The token travels in each request, so the adapter
/// listens on loopback only and a remote caller comes through a TLS proxy.
pub async fn serve<F>(
    adapter: Arc<Adapter>,
    paths: &DesktopPaths,
    listen: SocketAddr,
    shutdown: F,
) -> Result<()>
where
    F: Future<Output = ()> + Send,
{
    anyhow::ensure!(
        listen.ip().is_loopback(),
        "refusing to serve MCP on {listen}: listen on loopback and put a TLS proxy or tunnel in front"
    );
    let listener = gents_store::http_server::bind(listen)
        .await
        .with_context(|| format!("binding the MCP listener on {listen}"))?;
    tracing::info!("serving MCP on http://{}/mcp", listener.local_addr()?);
    let router = router(adapter.clone(), paths);
    nuclei::select! {
        served = gents_store::http_server::serve_router_with_shutdown(listener, router, shutdown) => {
            served.context("serving MCP")
        }
        () = adapter.follow() => Ok(()),
    }
}
