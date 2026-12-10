//! Minimal HTTP mock server built on `axum` and
//! `gents_store::test_support::spawn_test_router` so headless tests run
//! natively on `nuclei` without `wiremock` or Tokio.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use serde::de::DeserializeOwned;
use serde::Serialize;

pub mod http {
    pub use axum::http::Method;
}

#[derive(Debug, Clone)]
pub struct Request {
    pub url: url::Url,
    pub method: axum::http::Method,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Request {
    pub fn body_json<T>(&self) -> serde_json::Result<T>
    where
        T: DeserializeOwned,
    {
        serde_json::from_slice(&self.body)
    }
}

#[derive(Debug, Clone)]
pub struct ResponseTemplate {
    status: StatusCode,
    headers: Vec<(HeaderName, HeaderValue)>,
    body: Vec<u8>,
    hang: bool,
}

impl ResponseTemplate {
    pub fn new(status: u16) -> Self {
        Self {
            status: StatusCode::from_u16(status).expect("valid HTTP status"),
            headers: Vec::new(),
            body: Vec::new(),
            hang: false,
        }
    }

    pub fn set_body_json<T>(mut self, body: T) -> Self
    where
        T: Serialize,
    {
        self.body = serde_json::to_vec(&body).expect("serialize JSON mock response");
        self.headers.push((
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        ));
        self
    }

    pub fn set_body_string(mut self, body: impl Into<String>) -> Self {
        self.body = body.into().into_bytes();
        self.headers.push((
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        ));
        self
    }

    pub fn insert_header(mut self, name: &str, value: impl AsRef<str>) -> Self {
        self.headers.push((
            HeaderName::from_bytes(name.as_bytes()).expect("valid header name"),
            HeaderValue::from_str(value.as_ref()).expect("valid header value"),
        ));
        self
    }

    pub fn hang(mut self) -> Self {
        self.hang = true;
        self
    }
}

pub trait Match: Send + Sync + 'static {
    fn matches(&self, request: &Request) -> bool;
}

impl<F> Match for F
where
    F: Fn(&Request) -> bool + Send + Sync + 'static,
{
    fn matches(&self, request: &Request) -> bool {
        self(request)
    }
}

pub trait Respond: Send + Sync + 'static {
    fn respond(&self, request: &Request) -> ResponseTemplate;
}

impl Respond for ResponseTemplate {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        self.clone()
    }
}

impl<F> Respond for F
where
    F: Fn(&Request) -> ResponseTemplate + Send + Sync + 'static,
{
    fn respond(&self, request: &Request) -> ResponseTemplate {
        self(request)
    }
}

pub mod matchers {
    use serde::Serialize;

    use super::{Match, Request};

    pub fn any() -> impl Match {
        |_: &Request| true
    }

    pub fn method(expected: &str) -> impl Match {
        let expected = expected.to_ascii_uppercase();
        move |request: &Request| request.method.as_str().eq_ignore_ascii_case(&expected)
    }

    pub fn path(expected: &str) -> impl Match {
        let expected = expected.to_owned();
        move |request: &Request| request.url.path() == expected
    }

    pub fn header_exists(name: &str) -> impl Match {
        let name = name.to_ascii_lowercase();
        move |request: &Request| request.headers.contains_key(name.as_str())
    }

    pub fn query_param(key: &str, value: &str) -> impl Match {
        let key = key.to_owned();
        let value = value.to_owned();
        move |request: &Request| {
            request
                .url
                .query_pairs()
                .any(|(k, v)| k == key && v == value)
        }
    }

    pub fn body_json<T>(expected: T) -> impl Match
    where
        T: Serialize,
    {
        let expected = serde_json::to_value(expected).expect("serialize expected JSON");
        move |request: &Request| {
            serde_json::from_slice::<serde_json::Value>(&request.body)
                .ok()
                .is_some_and(|actual| actual == expected)
        }
    }

    pub fn body_string_contains(needle: &str) -> impl Match {
        let needle = needle.to_owned();
        move |request: &Request| {
            std::str::from_utf8(&request.body)
                .ok()
                .is_some_and(|text| text.contains(&needle))
        }
    }
}

struct MountedMock {
    matchers: Vec<Box<dyn Match>>,
    responder: Box<dyn Respond>,
    priority: u8,
    expected_calls: Option<u64>,
    hits: u64,
}

pub struct MockBuilder {
    matchers: Vec<Box<dyn Match>>,
}

pub struct Mock {
    matchers: Vec<Box<dyn Match>>,
    responder: Box<dyn Respond>,
    priority: u8,
    expected_calls: Option<u64>,
}

impl Mock {
    pub fn given(matcher: impl Match) -> MockBuilder {
        MockBuilder {
            matchers: vec![Box::new(matcher)],
        }
    }

    pub fn expect(mut self, calls: u64) -> Self {
        self.expected_calls = Some(calls);
        self
    }

    pub fn with_priority(mut self, priority: u8) -> Self {
        self.priority = priority;
        self
    }

    pub async fn mount(self, server: &MockServer) {
        let mut state = server.state.lock().expect("mock server state lock");
        state.mocks.push(MountedMock {
            matchers: self.matchers,
            responder: self.responder,
            priority: self.priority,
            expected_calls: self.expected_calls,
            hits: 0,
        });
        state.mocks.sort_by_key(|mock| mock.priority);
    }
}

impl MockBuilder {
    pub fn and(mut self, matcher: impl Match) -> Self {
        self.matchers.push(Box::new(matcher));
        self
    }

    pub fn respond_with(self, responder: impl Respond) -> Mock {
        Mock {
            matchers: self.matchers,
            responder: Box::new(responder),
            priority: 5,
            expected_calls: None,
        }
    }
}

struct ServerState {
    base_url: String,
    mocks: Vec<MountedMock>,
    received: Vec<Request>,
}

pub struct MockServer {
    addr: SocketAddr,
    state: Arc<Mutex<ServerState>>,
    shutdown: Option<nuclei::sync::oneshot::Sender<()>>,
    _task: edge::Task<()>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if !std::thread::panicking() {
            self.verify_sync();
        }
    }
}

impl MockServer {
    pub async fn start() -> Self {
        let edge = gents_store::test_support::test_edge();
        let state = Arc::new(Mutex::new(ServerState {
            base_url: String::new(),
            mocks: Vec::new(),
            received: Vec::new(),
        }));
        let (addr_tx, addr_rx) = nuclei::sync::oneshot::channel();
        let (shutdown_tx, shutdown_rx) = nuclei::sync::oneshot::channel();
        let task_edge = edge.clone();
        let task_state = Arc::clone(&state);
        let task = edge.spawn(async move {
            let (listener, addr) = gents_store::http_server::bind_loopback()
                .await
                .expect("bind loopback mock server");
            {
                let mut guard = task_state.lock().expect("mock server state lock");
                guard.base_url = format!("http://{addr}");
            }
            let _ = addr_tx.send(addr);
            let router = Router::new()
                .fallback(handle_request)
                .with_state(task_state);
            let _ = gents_store::http_server::serve_router_with_shutdown_on(
                listener,
                router,
                task_edge,
                async move {
                    let _ = shutdown_rx.await;
                },
            )
            .await;
        });
        let addr = addr_rx.await.expect("mock server bound loopback address");
        Self {
            addr,
            state,
            shutdown: Some(shutdown_tx),
            _task: task,
        }
    }

    pub fn uri(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub async fn received_requests(&self) -> Option<Vec<Request>> {
        Some(
            self.state
                .lock()
                .expect("mock server state lock")
                .received
                .clone(),
        )
    }

    pub async fn reset(&self) {
        let mut state = self.state.lock().expect("mock server state lock");
        state.mocks.clear();
        state.received.clear();
    }

    pub async fn verify(&self) {
        self.verify_sync();
    }

    fn verify_sync(&self) {
        let state = self.state.lock().expect("mock server state lock");
        for (index, mock) in state.mocks.iter().enumerate() {
            if let Some(expected) = mock.expected_calls {
                assert_eq!(
                    mock.hits, expected,
                    "mock #{index} expected {expected} call(s) but received {}",
                    mock.hits
                );
            }
        }
    }
}

async fn handle_request(
    State(state): State<Arc<Mutex<ServerState>>>,
    method: axum::http::Method,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let template = {
        let mut guard = state.lock().expect("mock server state lock");
        let path_and_query = uri.path_and_query().map_or("/", |pq| pq.as_str());
        let full_url = url::Url::parse(&format!("{}{}", guard.base_url, path_and_query))
            .expect("valid mock request URL");
        let recorded = Request {
            url: full_url,
            method,
            headers,
            body: body.to_vec(),
        };
        guard.received.push(recorded.clone());
        let mut matched = None;
        for mock in &mut guard.mocks {
            if mock.matchers.iter().all(|m| m.matches(&recorded)) {
                mock.hits += 1;
                matched = Some(mock.responder.respond(&recorded));
                break;
            }
        }
        matched
    };

    let Some(template) = template else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if template.hang {
        std::future::pending::<()>().await;
    }
    let mut response = (template.status, template.body).into_response();
    for (name, value) in template.headers {
        response.headers_mut().append(name, value);
    }
    response
}
