//! Shared WebSocket server upgrade and client connect helpers over `net` and
//! `async-tungstenite`.

#[cfg(feature = "http-server")]
use std::future::Future;

use async_tungstenite::tungstenite::client::IntoClientRequest;
#[cfg(feature = "http-server")]
use async_tungstenite::tungstenite::handshake::derive_accept_key;
#[cfg(feature = "http-server")]
use async_tungstenite::tungstenite::protocol::Role;
use async_tungstenite::WebSocketStream;
#[cfg(feature = "http-server")]
use axum::extract::FromRequestParts;
#[cfg(feature = "http-server")]
use axum::response::{IntoResponse, Response};
#[cfg(feature = "http-server")]
use base64::Engine as _;
#[cfg(feature = "http-server")]
use http::{header, HeaderValue, StatusCode};

pub use async_tungstenite::tungstenite::protocol::WebSocketConfig;
pub use async_tungstenite::tungstenite::{Error as WsError, Message};

#[cfg(feature = "http-server")]
pub type ServerWebSocket = WebSocketStream<net::rt::FromHyper<hyper::upgrade::Upgraded>>;
pub type ClientWebSocket = WebSocketStream<net::ClientStream>;

#[derive(Debug, thiserror::Error)]
pub enum WsConnectError {
    #[error("connecting WebSocket transport: {0}")]
    Connect(#[from] net::Error),
    #[error("WebSocket handshake failed: {0}")]
    Handshake(#[from] WsError),
}

/// Connects a client WebSocket over `net::connect` and `async-tungstenite`.
pub async fn connect<R>(
    request: R,
) -> Result<(ClientWebSocket, http::Response<Option<Vec<u8>>>), WsConnectError>
where
    R: IntoClientRequest + Unpin,
{
    connect_with_config(request, None).await
}

/// Connects a client WebSocket over `net::connect` with explicit protocol limits.
pub async fn connect_with_config<R>(
    request: R,
    config: Option<WebSocketConfig>,
) -> Result<(ClientWebSocket, http::Response<Option<Vec<u8>>>), WsConnectError>
where
    R: IntoClientRequest + Unpin,
{
    let request = request.into_client_request()?;
    let stream = net::connect(request.uri()).await?;
    let (socket, response) =
        async_tungstenite::client_async_with_config(request, stream, config).await?;
    Ok((socket, response))
}

#[cfg(feature = "http-server")]
fn has_token(values: header::GetAll<'_, HeaderValue>, token: &str) -> bool {
    values.iter().any(|value| {
        value.to_str().ok().is_some_and(|v| {
            v.split(',')
                .any(|part| part.trim().eq_ignore_ascii_case(token))
        })
    })
}

/// Axum extractor for upgrading an HTTP/1.1 request to a [`ServerWebSocket`].
#[cfg(feature = "http-server")]
pub struct WsUpgrade {
    accept: String,
    on_upgrade: hyper::upgrade::OnUpgrade,
    config: WebSocketConfig,
    edge: Option<edge::Edge>,
}

#[cfg(feature = "http-server")]
impl WsUpgrade {
    pub fn max_message_size(mut self, max: usize) -> Self {
        self.config.max_message_size = Some(max);
        self
    }

    pub fn max_frame_size(mut self, max: usize) -> Self {
        self.config.max_frame_size = Some(max);
        self
    }

    pub fn on_upgrade<C, Fut>(self, callback: C) -> Response
    where
        C: FnOnce(ServerWebSocket) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let on_upgrade = self.on_upgrade;
        let config = self.config;
        let task = async move {
            match on_upgrade.await {
                Ok(upgraded) => {
                    let socket = WebSocketStream::from_raw_socket(
                        net::rt::FromHyper::new(upgraded),
                        Role::Server,
                        Some(config),
                    )
                    .await;
                    callback(socket).await;
                }
                Err(error) => {
                    tracing::debug!(%error, "WebSocket HTTP upgrade failed");
                }
            }
        };
        if let Some(edge) = self
            .edge
            .or_else(|| gents_protocol::graphql::process_edge().ok())
        {
            drop(edge.spawn(task));
        } else {
            nuclei::spawn(task).detach();
        }
        (
            StatusCode::SWITCHING_PROTOCOLS,
            [
                (header::CONNECTION, "upgrade"),
                (header::UPGRADE, "websocket"),
                (header::SEC_WEBSOCKET_ACCEPT, self.accept.as_str()),
            ],
        )
            .into_response()
    }
}

#[cfg(feature = "http-server")]
impl<S> FromRequestParts<S> for WsUpgrade
where
    S: Send + Sync,
{
    type Rejection = (StatusCode, &'static str);

    async fn from_request_parts(
        parts: &mut http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        if parts.method != http::Method::GET {
            return Err((
                StatusCode::METHOD_NOT_ALLOWED,
                "WebSocket upgrade requires GET",
            ));
        }
        let headers = &parts.headers;
        if !has_token(headers.get_all(header::CONNECTION), "upgrade")
            || !has_token(headers.get_all(header::UPGRADE), "websocket")
            || headers
                .get(header::SEC_WEBSOCKET_VERSION)
                .and_then(|v| v.to_str().ok())
                != Some("13")
        {
            return Err((StatusCode::BAD_REQUEST, "a WebSocket upgrade is required"));
        }
        let key = headers
            .get(header::SEC_WEBSOCKET_KEY)
            .and_then(|v| v.to_str().ok())
            .ok_or((StatusCode::BAD_REQUEST, "missing WebSocket key"))?;
        if base64::engine::general_purpose::STANDARD
            .decode(key)
            .map_or(true, |decoded| decoded.len() != 16)
        {
            return Err((StatusCode::BAD_REQUEST, "invalid WebSocket key"));
        }
        let accept = derive_accept_key(key.as_bytes());
        let edge = parts.extensions.get::<edge::Edge>().cloned();
        let on_upgrade = parts
            .extensions
            .remove::<hyper::upgrade::OnUpgrade>()
            .ok_or((
                StatusCode::UPGRADE_REQUIRED,
                "connection cannot be upgraded",
            ))?;
        Ok(Self {
            accept,
            on_upgrade,
            config: WebSocketConfig::default(),
            edge,
        })
    }
}
