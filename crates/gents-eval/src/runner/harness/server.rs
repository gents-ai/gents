use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{header, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use rmcp::model::{
    CallToolRequestParams, CallToolResult, Content, ListToolsResult, PaginatedRequestParams,
    ServerCapabilities, ServerInfo, Tool,
};
use rmcp::service::RequestContext;
use rmcp::transport::streamable_http_server::{
    session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
};
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::{json, Map, Value};
use tokio_util::sync::CancellationToken;

use super::{HarnessError, McpTool, Route, ServerFixture};

const BODY_KEPT_BYTES: usize = 16 * 1024;

struct Shared {
    fixture: ServerFixture,
    stages: Vec<String>,
    stage: AtomicUsize,
    requests: Mutex<Vec<Value>>,
}

impl Shared {
    /// How recently `from_stage` began, or none while it has not begun.
    fn began(&self, from_stage: Option<&str>) -> Option<usize> {
        let Some(from_stage) = from_stage else {
            return Some(0);
        };
        let position = self.stages.iter().position(|stage| stage == from_stage)?;
        (position <= self.stage.load(Ordering::SeqCst)).then_some(position + 1)
    }

    fn route(&self, method: &str, path: &str) -> Option<&Route> {
        self.fixture
            .routes
            .iter()
            .enumerate()
            .filter(|(_, route)| {
                route.path == path
                    && route
                        .method
                        .as_deref()
                        .is_none_or(|allowed| allowed.eq_ignore_ascii_case(method))
            })
            .filter_map(|(index, route)| {
                Some(((self.began(route.from_stage.as_deref())?, index), route))
            })
            .max_by_key(|(order, _)| *order)
            .map(|(_, route)| route)
    }

    fn tools(&self) -> Vec<McpTool> {
        let declared = self.fixture.mcp.iter().flat_map(|mcp| &mcp.tools);
        let mut current: Vec<(usize, McpTool)> = Vec::new();
        for tool in declared {
            let Some(began) = self.began(tool.from_stage.as_deref()) else {
                continue;
            };
            match current.iter_mut().find(|(_, held)| held.name == tool.name) {
                Some((held_began, held)) if *held_began <= began => {
                    let mut merged = tool.clone();
                    if merged.description.is_empty() && !held.description.is_empty() {
                        merged.description = held.description.clone();
                    }
                    let is_default_schema = merged.input_schema.len() == 1
                        && merged.input_schema.get("type").and_then(Value::as_str)
                            == Some("object");
                    if is_default_schema {
                        merged.input_schema = held.input_schema.clone();
                    }
                    *held_began = began;
                    *held = merged;
                }
                Some(_) => {}
                None => current.push((began, tool.clone())),
            }
        }
        current.into_iter().map(|(_, tool)| tool).collect()
    }

    fn record(&self, kind: &str, mut row: Map<String, Value>) {
        let stage = self.stage.load(Ordering::SeqCst);
        let mut requests = self.requests.lock().unwrap_or_else(PoisonError::into_inner);
        row.insert("kind".into(), json!(kind));
        row.insert("seq".into(), json!(requests.len()));
        row.insert("stage_id".into(), json!(self.stages.get(stage)));
        for absent in [
            "method",
            "path",
            "query",
            "status",
            "body",
            "tool",
            "arguments",
        ] {
            row.entry(absent).or_insert(Value::Null);
        }
        requests.push(Value::Object(row));
    }
}

fn payload(route: &Route) -> (String, String) {
    let (default_type, body) = match &route.json {
        Some(json) => ("application/json", json.to_string()),
        None => (
            "text/plain; charset=utf-8",
            route.body.clone().unwrap_or_default(),
        ),
    };
    (
        route
            .content_type
            .clone()
            .unwrap_or_else(|| default_type.to_owned()),
        body,
    )
}

async fn answer(
    State(shared): State<Arc<Shared>>,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> Response {
    let route = shared.route(method.as_str(), uri.path());
    let status = route
        .and_then(|route| StatusCode::from_u16(route.status).ok())
        .unwrap_or(StatusCode::NOT_FOUND);
    let kept = &body[..body.len().min(BODY_KEPT_BYTES)];
    let mut row = Map::new();
    row.insert("method".into(), json!(method.as_str()));
    row.insert("path".into(), json!(uri.path()));
    row.insert("query".into(), json!(uri.query()));
    row.insert("status".into(), json!(status.as_u16()));
    row.insert("body".into(), json!(String::from_utf8_lossy(kept)));
    row.insert("matched".into(), json!(route.is_some()));
    shared.record("http", row);
    match route {
        Some(route) => {
            let (content_type, body) = payload(route);
            (status, [(header::CONTENT_TYPE, content_type)], body).into_response()
        }
        None => (status, "not found").into_response(),
    }
}

#[derive(Clone)]
struct Mcp(Arc<Shared>);

impl Mcp {
    fn record(&self, method: &str, tool: Option<&str>, arguments: Option<Value>, matched: bool) {
        let mut row = Map::new();
        row.insert("method".into(), json!(method));
        row.insert(
            "path".into(),
            json!(self.0.fixture.mcp.as_ref().map(|mcp| &mcp.path)),
        );
        row.insert("tool".into(), json!(tool));
        row.insert("arguments".into(), arguments.unwrap_or(Value::Null));
        row.insert("matched".into(), json!(matched));
        self.0.record("mcp", row);
    }
}

impl ServerHandler for Mcp {
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::builder().enable_tools().build())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        self.record("tools/list", None, None, true);
        Ok(ListToolsResult::with_all_items(
            self.0
                .tools()
                .into_iter()
                .map(|tool| {
                    Tool::new(
                        tool.name.clone(),
                        tool.description.clone(),
                        Arc::new(tool.input_schema.clone()),
                    )
                })
                .collect(),
        ))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let tools = self.0.tools();
        let tool = tools.into_iter().find(|tool| tool.name == request.name);
        self.record(
            "tools/call",
            Some(&request.name),
            Some(Value::Object(request.arguments.unwrap_or_default())),
            tool.is_some(),
        );
        let Some(tool) = tool else {
            return Err(ErrorData::invalid_params(
                format!("no tool is named {}", request.name),
                None,
            ));
        };
        Ok(match (&tool.result, tool.is_error) {
            (Value::String(text), false) => CallToolResult::success(vec![Content::text(text)]),
            (Value::String(text), true) => CallToolResult::error(vec![Content::text(text)]),
            (value, false) => CallToolResult::structured(value.clone()),
            (value, true) => CallToolResult::structured_error(value.clone()),
        })
    }
}

/// A trial's loopback server of fixed responses, and the record of what it
/// was asked.
pub struct FixtureServer {
    shared: Arc<Shared>,
    address: SocketAddr,
    stop: CancellationToken,
}

impl FixtureServer {
    pub async fn start(fixture: ServerFixture, stages: Vec<String>) -> Result<Self, HarnessError> {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(HarnessError::Listen)?;
        let address = listener.local_addr().map_err(HarnessError::Listen)?;
        let shared = Arc::new(Shared {
            fixture,
            stages,
            stage: AtomicUsize::new(0),
            requests: Mutex::default(),
        });
        let stop = CancellationToken::new();
        let mut app = axum::Router::<Arc<Shared>>::new();
        if let Some(mcp) = &shared.fixture.mcp {
            let mut config = StreamableHttpServerConfig::default();
            config.cancellation_token = stop.child_token();
            let handler = Mcp(shared.clone());
            app = app.nest_service(
                &mcp.path,
                StreamableHttpService::new(
                    move || Ok(handler.clone()),
                    Arc::new(LocalSessionManager::default()),
                    config,
                ),
            );
        }
        let app = app.fallback(answer).with_state(shared.clone());
        let stopped = stop.clone();
        tokio::spawn(async move {
            let served = axum::serve(listener, app)
                .with_graceful_shutdown(async move { stopped.cancelled().await })
                .await;
            if let Err(error) = served {
                tracing::warn!(%error, "eval fixture server stopped serving");
            }
        });
        Ok(Self {
            shared,
            address,
            stop,
        })
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.address)
    }

    /// Routes and tools declared `from_stage` this stage or an earlier one
    /// answer from now on; a stage the case does not name changes nothing.
    pub fn enter_stage(&self, stage_id: &str) {
        if let Some(position) = self
            .shared
            .stages
            .iter()
            .position(|stage| stage == stage_id)
        {
            self.shared.stage.store(position, Ordering::SeqCst);
        }
    }

    /// Every request received so far, in the order received.
    pub fn requests(&self) -> Vec<Value> {
        self.shared
            .requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}
