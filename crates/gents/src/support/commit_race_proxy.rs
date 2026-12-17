//! An HTTP proxy in front of the test home's DefraDB endpoint that runs a
//! hook before a write transaction begins or commits. A test uses it to land a concurrent
//! write between a client transaction's reads and its commit, so DefraDB
//! itself aborts that commit with a genuine transaction conflict. A
//! client-signed creation conversation (a WebSocket) passes through
//! unobserved; its transaction still commits over HTTP.

use std::sync::{Arc, Mutex};

use rapidhash::RapidHashSet;

use futures::future::BoxFuture;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WriteCheckpoint {
    Begin,
    Commit,
}

pub type ProxyHook = Arc<dyn Fn(WriteCheckpoint) -> BoxFuture<'static, ()> + Send + Sync>;

pub struct CommitRaceProxy {
    /// The proxy's GraphQL URL, in the upstream's `/api/v0/graphql` form.
    pub graphql: String,
    _server: nuclei::Task<()>,
}

struct ProxyState {
    upstream: String,
    hook: ProxyHook,
    client: net::http::Client,
    writes: Mutex<RapidHashSet<u64>>,
}

impl CommitRaceProxy {
    pub async fn spawn(upstream_graphql: &str, hook: ProxyHook) -> Self {
        let upstream = upstream_graphql
            .strip_suffix("/api/v0/graphql")
            .expect("upstream GraphQL endpoint")
            .to_owned();
        let state = Arc::new(ProxyState {
            upstream,
            hook,
            client: net::http::Client::new(gents_store::test_support::test_edge()),
            writes: Mutex::default(),
        });
        let router = axum::Router::new().fallback(forward).with_state(state);
        let (address, server) = gents_store::test_support::spawn_test_router(router).await;
        let graphql = format!("http://{address}/api/v0/graphql");
        Self {
            graphql,
            _server: server,
        }
    }

    /// The User's client-signed access through this proxy.
    pub fn client_access(
        &self,
        identity: &dyn gents_store::identity::NodeIdentity,
    ) -> gents_store::config_client::ConfigAccess {
        gents_store::config_client::ConfigAccess::Graphql(
            gents_store::config_client::GraphqlEndpoint::as_principal(
                &self.graphql,
                identity.did(),
            )
            .with_client_signing_capability(identity.client_signing_capability().unwrap())
            .unwrap()
            .with_client_signed_agent_creates(),
        )
    }
}

impl ProxyState {
    fn checkpoint(&self, method: &str, path: &str) -> Option<WriteCheckpoint> {
        if method == "POST" && path == "/api/v0/tx" {
            return Some(WriteCheckpoint::Begin);
        }
        let id = path.strip_prefix("/api/v0/tx/")?.parse::<u64>().ok()?;
        match method {
            "DELETE" => {
                self.writes.lock().unwrap().remove(&id);
                None
            }
            "POST" if self.writes.lock().unwrap().remove(&id) => Some(WriteCheckpoint::Commit),
            _ => None,
        }
    }
}

async fn forward(
    axum::extract::State(state): axum::extract::State<Arc<ProxyState>>,
    request: axum::extract::Request,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;

    let (mut parts, body) = request.into_parts();
    if parts
        .headers
        .get(axum::http::header::UPGRADE)
        .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"websocket"))
    {
        use axum::extract::FromRequestParts as _;
        let upgrade = gents_store::ws::WsUpgrade::from_request_parts(&mut parts, &())
            .await
            .expect("websocket upgrade");
        let upstream = state.upstream.replacen("http://", "ws://", 1);
        return upgrade.on_upgrade(move |socket| pipe_websocket(socket, upstream, parts));
    }
    let body = axum::body::to_bytes(body, usize::MAX)
        .await
        .expect("proxied request body");
    let path = parts
        .uri
        .path_and_query()
        .map(|path| path.as_str().to_owned())
        .unwrap_or_default();
    let checkpoint = state.checkpoint(parts.method.as_str(), &path);
    if let Some(step) = checkpoint {
        (state.hook)(step).await;
    }
    let method = net::http::Method::from_bytes(parts.method.as_str().as_bytes())
        .expect("proxied request method");
    let mut outbound = state
        .client
        .request(method, format!("{}{path}", state.upstream));
    for (name, value) in &parts.headers {
        // The signed authorization binds the request's authority, so the
        // client's Host travels with it.
        if name != axum::http::header::CONTENT_LENGTH {
            outbound = outbound.header(name.as_str(), value.as_bytes());
        }
    }
    let response = match outbound.body(body).send().await {
        Ok(response) => response,
        Err(error) => {
            return (axum::http::StatusCode::BAD_GATEWAY, error.to_string()).into_response();
        }
    };
    let status =
        axum::http::StatusCode::from_u16(response.status().as_u16()).expect("upstream status");
    let mut headers = axum::http::HeaderMap::new();
    for (name, value) in response.headers() {
        if name != net::http::header::CONTENT_LENGTH && name != net::http::header::TRANSFER_ENCODING
        {
            if let (Ok(name), Ok(value)) = (
                axum::http::HeaderName::from_bytes(name.as_str().as_bytes()),
                axum::http::HeaderValue::from_bytes(value.as_bytes()),
            ) {
                headers.insert(name, value);
            }
        }
    }
    let bytes = response.bytes().await.unwrap_or_default();
    if checkpoint == Some(WriteCheckpoint::Begin) && status.is_success() {
        let receipt: serde_json::Value =
            serde_json::from_slice(&bytes).expect("DefraDB transaction receipt");
        state
            .writes
            .lock()
            .unwrap()
            .insert(receipt["id"].as_u64().expect("DefraDB transaction id"));
    }
    (status, headers, bytes).into_response()
}

async fn pipe_websocket(
    client: gents_store::ws::ServerWebSocket,
    upstream: String,
    parts: axum::http::request::Parts,
) {
    use async_tungstenite::tungstenite::client::IntoClientRequest as _;
    use futures::StreamExt as _;
    use gents_store::ws::Message;

    let path = parts
        .uri
        .path_and_query()
        .map(|path| path.as_str().to_owned())
        .unwrap_or_default();
    let mut request = format!("{upstream}{path}")
        .into_client_request()
        .expect("upstream websocket request");
    for (name, value) in &parts.headers {
        let name = name.as_str();
        if !name.starts_with("sec-websocket")
            && !matches!(name, "connection" | "upgrade" | "content-length")
        {
            request.headers_mut().insert(
                axum::http::HeaderName::from_bytes(name.as_bytes()).expect("header name"),
                axum::http::HeaderValue::from_bytes(value.as_bytes()).expect("header value"),
            );
        }
    }
    let config = gents_store::config_client::client_signed_socket::websocket_config();
    let Ok((node, _)) = gents_store::ws::connect_with_config(request, Some(config)).await else {
        return;
    };
    let (mut node_tx, mut node_rx) = node.split();
    let (mut client_tx, mut client_rx) = client.split();
    // The client ends the conversation once it holds the response; the node
    // drops its side, so only the client's own close ends the pipe.
    let to_node = async {
        while let Some(Ok(message)) = client_rx.next().await {
            if matches!(message, Message::Close(_) | Message::Frame(_)) {
                break;
            }
            if node_tx.send(message).await.is_err() {
                break;
            }
        }
        let _ = node_tx.close(None).await;
    };
    let to_client = async {
        while let Some(Ok(message)) = node_rx.next().await {
            if matches!(message, Message::Close(_) | Message::Frame(_)) {
                break;
            }
            if client_tx.send(message).await.is_err() {
                break;
            }
        }
    };
    nuclei::join!(to_node, to_client);
}
