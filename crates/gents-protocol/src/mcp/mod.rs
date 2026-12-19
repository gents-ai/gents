//! Wire types and authorization-challenge parsing for Streamable HTTP MCP.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

mod headers;
pub use headers::{
    decode_mcp_header_value, encode_mcp_header_value, extract_mcp_param_headers,
    validate_tool_mcp_headers, McpHeaderError,
};

pub const PROTOCOL_VERSION: &str = "2026-07-28";
pub const LEGACY_PROTOCOL_VERSION_2025_11_25: &str = "2025-11-25";
pub const LEGACY_PROTOCOL_VERSION_2025_06_18: &str = "2025-06-18";
pub const LEGACY_PROTOCOL_VERSION_2025_03_26: &str = "2025-03-26";
pub const LEGACY_PROTOCOL_VERSIONS: &[&str] = &[
    LEGACY_PROTOCOL_VERSION_2025_11_25,
    LEGACY_PROTOCOL_VERSION_2025_06_18,
    LEGACY_PROTOCOL_VERSION_2025_03_26,
];
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &[
    PROTOCOL_VERSION,
    LEGACY_PROTOCOL_VERSION_2025_11_25,
    LEGACY_PROTOCOL_VERSION_2025_06_18,
    LEGACY_PROTOCOL_VERSION_2025_03_26,
];
pub const TASKS_EXTENSION_ID: &str = "io.modelcontextprotocol/tasks";
pub const MCP_SESSION_ID_HEADER: &str = "mcp-session-id";
pub const MCP_PROTOCOL_VERSION_HEADER: &str = "mcp-protocol-version";
pub const MCP_METHOD_HEADER: &str = "mcp-method";
pub const MCP_NAME_HEADER: &str = "mcp-name";
pub const MCP_PARAM_HEADER_PREFIX: &str = "mcp-param-";
pub const MCP_ACCEPT_HEADER: &str = "application/json, text/event-stream";
pub const META_PROTOCOL_VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
pub const META_CLIENT_CAPABILITIES_KEY: &str = "io.modelcontextprotocol/clientCapabilities";
pub const META_CLIENT_INFO_KEY: &str = "io.modelcontextprotocol/clientInfo";
pub const META_SERVER_INFO_KEY: &str = "io.modelcontextprotocol/serverInfo";
pub const RESULT_TYPE_COMPLETE: &str = "complete";
pub const RESULT_TYPE_INPUT_REQUIRED: &str = "input_required";
pub const RESULT_TYPE_TASK: &str = "task";
pub const JSONRPC_METHOD_NOT_FOUND_CODE: i32 = -32601;
pub const JSONRPC_HEADER_MISMATCH_CODE: i32 = -32020;
pub const JSONRPC_MISSING_CLIENT_CAPABILITY_CODE: i32 = -32021;
pub const JSONRPC_UNSUPPORTED_PROTOCOL_VERSION_CODE: i32 = -32022;

const JSONRPC_VERSION: &str = "2.0";

pub const fn is_recognized_modern_error_code(code: i32) -> bool {
    matches!(
        code,
        JSONRPC_HEADER_MISMATCH_CODE
            | JSONRPC_MISSING_CLIENT_CAPABILITY_CODE
            | JSONRPC_UNSUPPORTED_PROTOCOL_VERSION_CODE
    )
}

/// Lean `ToolExecution.McpProtocol.negotiateLegacyInitializeVersion`: `initialize`
/// selects legacy session semantics and never negotiates `2026-07-28`.
pub fn negotiate_legacy_protocol_version(requested: Option<&str>) -> &'static str {
    match requested.map(str::trim) {
        Some(LEGACY_PROTOCOL_VERSION_2025_11_25) => LEGACY_PROTOCOL_VERSION_2025_11_25,
        Some(LEGACY_PROTOCOL_VERSION_2025_06_18) => LEGACY_PROTOCOL_VERSION_2025_06_18,
        Some(LEGACY_PROTOCOL_VERSION_2025_03_26) => LEGACY_PROTOCOL_VERSION_2025_03_26,
        _ => LEGACY_PROTOCOL_VERSION_2025_11_25,
    }
}

pub fn supports_modern_protocol_version(server_versions: &[String]) -> bool {
    server_versions
        .iter()
        .any(|offered| offered.trim() == PROTOCOL_VERSION)
}

pub fn supports_any_legacy_protocol_version(server_versions: &[String]) -> bool {
    LEGACY_PROTOCOL_VERSIONS.iter().any(|supported| {
        server_versions
            .iter()
            .any(|offered| offered.trim() == *supported)
    })
}

fn default_complete_result_type() -> String {
    RESULT_TYPE_COMPLETE.to_owned()
}

fn default_input_required_result_type() -> String {
    RESULT_TYPE_INPUT_REQUIRED.to_owned()
}

fn default_task_result_type() -> String {
    RESULT_TYPE_TASK.to_owned()
}

fn default_private_cache_scope() -> String {
    "private".to_owned()
}

fn deserialize_complete_result_type<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    if value == RESULT_TYPE_COMPLETE {
        Ok(value)
    } else {
        Err(serde::de::Error::custom(format!(
            "expected MCP resultType '{RESULT_TYPE_COMPLETE}', got '{value}'"
        )))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestId {
    Number(i64),
    String(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    pub id: RequestId,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl JsonRpcRequest {
    pub fn new(id: RequestId, method: impl Into<String>, params: Option<Value>) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id,
            method: method.into(),
            params,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcNotification {
    pub jsonrpc: String,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl JsonRpcNotification {
    pub fn new(method: impl Into<String>, params: Option<Value>) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            method: method.into(),
            params,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum JsonRpcIncoming {
    Request(JsonRpcRequest),
    Notification(JsonRpcNotification),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[error("JSON-RPC error {code}: {message}")]
pub struct JsonRpcError {
    pub code: i32,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl JsonRpcError {
    pub fn parse_error(message: impl Into<String>) -> Self {
        Self {
            code: -32700,
            message: message.into(),
            data: None,
        }
    }

    pub fn invalid_request(message: impl Into<String>, data: Option<Value>) -> Self {
        Self {
            code: -32600,
            message: message.into(),
            data,
        }
    }

    pub fn method_not_found(message: impl Into<String>) -> Self {
        Self {
            code: JSONRPC_METHOD_NOT_FOUND_CODE,
            message: message.into(),
            data: None,
        }
    }

    pub fn invalid_params(message: impl Into<String>, data: Option<Value>) -> Self {
        Self {
            code: -32602,
            message: message.into(),
            data,
        }
    }

    pub fn internal_error(message: impl Into<String>, data: Option<Value>) -> Self {
        Self {
            code: -32603,
            message: message.into(),
            data,
        }
    }

    pub fn header_mismatch(message: impl Into<String>) -> Self {
        Self {
            code: JSONRPC_HEADER_MISMATCH_CODE,
            message: message.into(),
            data: None,
        }
    }

    pub fn unsupported_protocol_version(requested: impl Into<String>, supported: &[&str]) -> Self {
        Self {
            code: JSONRPC_UNSUPPORTED_PROTOCOL_VERSION_CODE,
            message: "Unsupported protocol version".to_owned(),
            data: Some(serde_json::json!({
                "supported": supported,
                "requested": requested.into(),
            })),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: String,
    #[serde(default)]
    pub id: Option<RequestId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

impl JsonRpcResponse {
    pub fn ok(id: RequestId, result: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: Some(id),
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: Option<RequestId>, error: JsonRpcError) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id,
            result: None,
            error: Some(error),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Implementation {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolsCapability {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_changed: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extensions: Option<Map<String, Value>>,
}

impl ClientCapabilities {
    pub fn with_tasks() -> Self {
        let mut extensions = Map::new();
        extensions.insert(TASKS_EXTENSION_ID.to_owned(), Value::Object(Map::new()));
        Self {
            extensions: Some(extensions),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<ToolsCapability>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extensions: Option<Map<String, Value>>,
}

impl ServerCapabilities {
    pub fn with_tools() -> Self {
        Self {
            tools: Some(ToolsCapability::default()),
            extensions: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeParams {
    pub protocol_version: String,
    #[serde(default)]
    pub capabilities: ClientCapabilities,
    pub client_info: Implementation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoverResult {
    #[serde(deserialize_with = "deserialize_complete_result_type")]
    pub result_type: String,
    #[serde(rename = "_meta", default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
    pub supported_versions: Vec<String>,
    #[serde(default)]
    pub capabilities: ServerCapabilities,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    #[serde(default)]
    pub ttl_ms: u64,
    #[serde(default = "default_private_cache_scope")]
    pub cache_scope: String,
}

impl DiscoverResult {
    pub fn from_server_info(info: ServerInfo) -> Self {
        let mut meta = Map::new();
        meta.insert(
            META_SERVER_INFO_KEY.to_owned(),
            serde_json::json!({
                "name": info.server_info.name,
                "version": info.server_info.version,
            }),
        );
        Self {
            result_type: default_complete_result_type(),
            meta: Some(meta),
            supported_versions: SUPPORTED_PROTOCOL_VERSIONS
                .iter()
                .map(|version| (*version).to_owned())
                .collect(),
            capabilities: info.capabilities,
            instructions: info.instructions,
            ttl_ms: 0,
            cache_scope: default_private_cache_scope(),
        }
    }

    pub fn into_server_info(self, negotiated_version: &str) -> ServerInfo {
        let server_info = self
            .meta
            .as_ref()
            .and_then(|meta| meta.get(META_SERVER_INFO_KEY))
            .and_then(|value| serde_json::from_value::<Implementation>(value.clone()).ok())
            .unwrap_or_else(|| Implementation {
                name: String::new(),
                version: String::new(),
            });
        ServerInfo {
            protocol_version: negotiated_version.to_owned(),
            capabilities: self.capabilities,
            server_info,
            instructions: self.instructions,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerInfo {
    pub protocol_version: String,
    #[serde(default)]
    pub capabilities: ServerCapabilities,
    pub server_info: Implementation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

impl ServerInfo {
    pub fn new(capabilities: ServerCapabilities) -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION.to_owned(),
            capabilities,
            server_info: Implementation {
                name: "gents".to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
            },
            instructions: None,
        }
    }

    pub fn with_instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolAnnotations {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only_hint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destructive_hint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotent_hint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_world_hint: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tool {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub input_schema: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<ToolAnnotations>,
}

impl Tool {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: Map<String, Value>,
    ) -> Self {
        Self {
            name: name.into(),
            description: Some(description.into()),
            input_schema,
            annotations: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListToolsResult {
    #[serde(
        default = "default_complete_result_type",
        deserialize_with = "deserialize_complete_result_type"
    )]
    pub result_type: String,
    #[serde(default)]
    pub tools: Vec<Tool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_scope: Option<String>,
    #[serde(rename = "_meta", default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
}

impl Default for ListToolsResult {
    fn default() -> Self {
        Self {
            result_type: default_complete_result_type(),
            tools: Vec::new(),
            next_cursor: None,
            ttl_ms: None,
            cache_scope: None,
            meta: None,
        }
    }
}

impl ListToolsResult {
    pub fn with_all_items(tools: Vec<Tool>) -> Self {
        Self {
            result_type: default_complete_result_type(),
            tools,
            next_cursor: None,
            ttl_ms: None,
            cache_scope: None,
            meta: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallToolRequestParams {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_responses: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_state: Option<String>,
    #[serde(rename = "_meta", default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
}

impl CallToolRequestParams {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            arguments: None,
            input_responses: None,
            request_state: None,
            meta: None,
        }
    }

    pub fn with_arguments(mut self, arguments: Map<String, Value>) -> Self {
        self.arguments = Some(arguments);
        self
    }

    pub fn with_request_state(mut self, request_state: impl Into<String>) -> Self {
        self.request_state = Some(request_state.into());
        self
    }

    pub fn is_mrtr_continuation(&self) -> bool {
        self.input_responses.is_some() || self.request_state.is_some()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Content {
    Text { text: String },
    Other(Value),
}

impl Serialize for Content {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::Text { text } => {
                let mut map = Map::with_capacity(2);
                map.insert("type".to_owned(), Value::String("text".to_owned()));
                map.insert("text".to_owned(), Value::String(text.clone()));
                Value::Object(map).serialize(serializer)
            }
            Self::Other(value) => value.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for Content {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        if value.get("type").and_then(Value::as_str) == Some("text") {
            if let Some(text) = value.get("text").and_then(Value::as_str) {
                return Ok(Self::Text {
                    text: text.to_owned(),
                });
            }
        }
        Ok(Self::Other(value))
    }
}

impl Content {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into() }
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text { text } => Some(text.as_str()),
            Self::Other(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallToolResult {
    #[serde(default = "default_complete_result_type")]
    pub result_type: String,
    #[serde(default)]
    pub content: Vec<Content>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    #[serde(rename = "_meta", default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
}

impl Default for CallToolResult {
    fn default() -> Self {
        Self {
            result_type: default_complete_result_type(),
            content: Vec::new(),
            structured_content: None,
            is_error: None,
            meta: None,
        }
    }
}

impl CallToolResult {
    pub fn success(content: Vec<Content>) -> Self {
        Self {
            result_type: default_complete_result_type(),
            content,
            structured_content: None,
            is_error: Some(false),
            meta: None,
        }
    }

    pub fn error(content: Vec<Content>) -> Self {
        Self {
            result_type: default_complete_result_type(),
            content,
            structured_content: None,
            is_error: Some(true),
            meta: None,
        }
    }

    pub fn structured(value: Value) -> Self {
        Self {
            result_type: default_complete_result_type(),
            content: vec![Content::text(value.to_string())],
            structured_content: Some(value),
            is_error: Some(false),
            meta: None,
        }
    }

    pub fn structured_error(value: Value) -> Self {
        Self {
            result_type: default_complete_result_type(),
            content: vec![Content::text(value.to_string())],
            structured_content: Some(value),
            is_error: Some(true),
            meta: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InputRequiredResult {
    #[serde(default = "default_input_required_result_type")]
    pub result_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_requests: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_state: Option<String>,
    #[serde(rename = "_meta", default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Working,
    InputRequired,
    Completed,
    Failed,
    Cancelled,
}

impl TaskStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::InputRequired => "input_required",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum McpTaskResultDecodeError {
    #[error("MCP task '{task_id}' completed without a result payload")]
    MissingResult { task_id: String },
    #[error("MCP task '{task_id}' returned unexpected nested resultType '{result_type}'")]
    UnexpectedResultType {
        task_id: String,
        result_type: String,
    },
    #[error("MCP task '{task_id}' returned an invalid tool result: {source}")]
    InvalidResult {
        task_id: String,
        #[source]
        source: serde_json::Error,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateTaskResult {
    #[serde(default = "default_task_result_type")]
    pub result_type: String,
    pub task_id: String,
    pub status: TaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_message: Option<String>,
    pub created_at: String,
    pub last_updated_at: String,
    #[serde(default)]
    pub ttl_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_interval_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_requests: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
    #[serde(rename = "_meta", default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
}

impl CreateTaskResult {
    pub fn decode_call_tool_result(&self) -> Result<CallToolResult, McpTaskResultDecodeError> {
        decode_task_call_tool_result(&self.task_id, self.result.as_ref())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetTaskParams {
    pub task_id: String,
    #[serde(rename = "_meta", default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
}

impl GetTaskParams {
    pub fn new(task_id: impl Into<String>) -> Self {
        Self {
            task_id: task_id.into(),
            meta: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetTaskResult {
    #[serde(
        default = "default_complete_result_type",
        deserialize_with = "deserialize_complete_result_type"
    )]
    pub result_type: String,
    pub task_id: String,
    pub status: TaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_message: Option<String>,
    pub created_at: String,
    pub last_updated_at: String,
    #[serde(default)]
    pub ttl_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_interval_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_requests: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
    #[serde(rename = "_meta", default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
}

impl GetTaskResult {
    pub fn decode_call_tool_result(&self) -> Result<CallToolResult, McpTaskResultDecodeError> {
        decode_task_call_tool_result(&self.task_id, self.result.as_ref())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelTaskParams {
    pub task_id: String,
    #[serde(rename = "_meta", default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
}

impl CancelTaskParams {
    pub fn new(task_id: impl Into<String>) -> Self {
        Self {
            task_id: task_id.into(),
            meta: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelTaskResult {
    #[serde(
        default = "default_complete_result_type",
        deserialize_with = "deserialize_complete_result_type"
    )]
    pub result_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<TaskStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_updated_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_interval_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_requests: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
    #[serde(rename = "_meta", default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
}

fn decode_task_call_tool_result(
    task_id: &str,
    result: Option<&Map<String, Value>>,
) -> Result<CallToolResult, McpTaskResultDecodeError> {
    let payload = result.ok_or_else(|| McpTaskResultDecodeError::MissingResult {
        task_id: task_id.to_owned(),
    })?;
    match payload.get("resultType") {
        None => {}
        Some(Value::String(kind)) if kind == RESULT_TYPE_COMPLETE => {}
        Some(Value::String(other)) => {
            return Err(McpTaskResultDecodeError::UnexpectedResultType {
                task_id: task_id.to_owned(),
                result_type: other.clone(),
            });
        }
        Some(other) => {
            return Err(McpTaskResultDecodeError::UnexpectedResultType {
                task_id: task_id.to_owned(),
                result_type: other.to_string(),
            });
        }
    }
    serde_json::from_value::<CallToolResult>(Value::Object(payload.clone())).map_err(|source| {
        McpTaskResultDecodeError::InvalidResult {
            task_id: task_id.to_owned(),
            source,
        }
    })
}

#[derive(Debug, Clone, PartialEq)]
pub enum CallToolResponse {
    Complete(CallToolResult),
    InputRequired(InputRequiredResult),
    Task(CreateTaskResult),
}

impl CallToolResponse {
    pub fn into_complete(self) -> Option<CallToolResult> {
        match self {
            Self::Complete(result) => Some(result),
            Self::InputRequired(_) | Self::Task(_) => None,
        }
    }

    pub fn as_complete(&self) -> Option<&CallToolResult> {
        match self {
            Self::Complete(result) => Some(result),
            Self::InputRequired(_) | Self::Task(_) => None,
        }
    }
}

impl From<CallToolResult> for CallToolResponse {
    fn from(result: CallToolResult) -> Self {
        Self::Complete(result)
    }
}

impl Serialize for CallToolResponse {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::Complete(result) => result.serialize(serializer),
            Self::InputRequired(result) => result.serialize(serializer),
            Self::Task(result) => result.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for CallToolResponse {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        let Some(object) = value.as_object() else {
            return Err(serde::de::Error::custom(
                "MCP tools/call result must be a JSON object",
            ));
        };
        let result_type = match object.get("resultType") {
            None => RESULT_TYPE_COMPLETE,
            Some(Value::String(kind)) => kind.as_str(),
            Some(_) => {
                return Err(serde::de::Error::custom(
                    "MCP resultType must be a JSON string",
                ));
            }
        };
        match result_type {
            RESULT_TYPE_COMPLETE => serde_json::from_value::<CallToolResult>(value)
                .map(Self::Complete)
                .map_err(serde::de::Error::custom),
            RESULT_TYPE_INPUT_REQUIRED => {
                let result = serde_json::from_value::<InputRequiredResult>(value)
                    .map_err(serde::de::Error::custom)?;
                if result.input_requests.is_none() && result.request_state.is_none() {
                    return Err(serde::de::Error::custom(
                        "MCP InputRequiredResult must include inputRequests or requestState",
                    ));
                }
                Ok(Self::InputRequired(result))
            }
            RESULT_TYPE_TASK => serde_json::from_value::<CreateTaskResult>(value)
                .map(Self::Task)
                .map_err(serde::de::Error::custom),
            other => Err(serde::de::Error::custom(format!(
                "unsupported MCP resultType: {other}"
            ))),
        }
    }
}

/// Why an MCP server refused the connection. Only the challenge parameters a
/// client acts on are kept; the raw header is server-chosen text and is never
/// stored or echoed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum McpAuthRefusal {
    #[error(
        "authorization required (HTTP 401){}",
        challenge(resource_metadata, scope)
    )]
    Required {
        /// RFC 9728 protected-resource metadata URL, when the server names one.
        resource_metadata: Option<String>,
        scope: Option<String>,
    },
    #[error("insufficient scope (HTTP 403){}", challenge(&None, scope))]
    InsufficientScope { scope: Option<String> },
}

impl McpAuthRefusal {
    /// Health `last_error_class` for this refusal.
    pub fn class(&self) -> &'static str {
        match self {
            Self::Required { .. } => "auth_required",
            Self::InsufficientScope { .. } => "insufficient_scope",
        }
    }

    /// Finds an authorization refusal on an erased error's source chain.
    pub fn in_chain<'a>(error: &'a (dyn std::error::Error + 'static)) -> Option<&'a Self> {
        crate::error_chain::find_map_source(error, |cause| cause.downcast_ref::<Self>())
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ChallengeParams {
    resource_metadata: Option<String>,
    scope: Option<String>,
    error: Option<String>,
}

/// Parses an HTTP 401/403 `WWW-Authenticate` header into a typed MCP auth
/// refusal, keeping only `resource_metadata` (valid http/https URL) and `scope`.
pub fn parse_www_authenticate(status: u16, header: Option<&str>) -> Option<McpAuthRefusal> {
    parse_www_authenticate_all(status, header)
}

/// Parses all HTTP 401/403 `WWW-Authenticate` header values into a typed MCP
/// auth refusal, keeping only `resource_metadata` (valid http/https URL) and
/// `scope`.
pub fn parse_www_authenticate_all<'a>(
    status: u16,
    headers: impl IntoIterator<Item = &'a str>,
) -> Option<McpAuthRefusal> {
    let mut params = ChallengeParams::default();
    for header in headers {
        challenge_params(header, &mut params);
    }
    match status {
        401 => Some(McpAuthRefusal::Required {
            resource_metadata: params.resource_metadata,
            scope: params.scope,
        }),
        403 if params.error.as_deref() == Some("insufficient_scope") => {
            Some(McpAuthRefusal::InsufficientScope {
                scope: params.scope,
            })
        }
        _ => None,
    }
}

fn challenge_params(header: &str, params: &mut ChallengeParams) {
    let mut rest = header.trim();
    while !rest.is_empty() {
        rest = rest.trim_start_matches(|c: char| c == ',' || c.is_whitespace());
        if rest.is_empty() {
            break;
        }
        let token_end = rest
            .find(|c: char| c == '=' || c == ',' || c.is_whitespace())
            .unwrap_or(rest.len());
        let token = &rest[..token_end];
        let after_token = &rest[token_end..];
        let after_ws = after_token.trim_start();
        let Some(after_eq) = after_ws.strip_prefix('=') else {
            rest = after_token.trim_start_matches(|c: char| c == ',' || c.is_whitespace());
            continue;
        };
        let name = token.trim().to_ascii_lowercase();
        let after_eq = after_eq.trim_start();
        let (value, tail) = if let Some(quoted) = after_eq.strip_prefix('"') {
            parse_quoted_string(quoted)
        } else {
            match after_eq.find(',') {
                Some(end) => (after_eq[..end].trim().to_owned(), &after_eq[end..]),
                None => (after_eq.trim().to_owned(), ""),
            }
        };
        match name.as_str() {
            "resource_metadata" if params.resource_metadata.is_none() => {
                params.resource_metadata = url::Url::parse(&value)
                    .ok()
                    .filter(|url| matches!(url.scheme(), "http" | "https"))
                    .map(String::from);
            }
            "scope" if !value.is_empty() && params.scope.is_none() => params.scope = Some(value),
            "error" if !value.is_empty() && params.error.is_none() => {
                params.error = Some(value.to_ascii_lowercase())
            }
            _ => {}
        }
        rest = tail;
    }
}

fn parse_quoted_string(input: &str) -> (String, &str) {
    let mut out = String::new();
    let mut chars = input.char_indices();
    while let Some((idx, ch)) = chars.next() {
        match ch {
            '\\' => {
                if let Some((_, escaped)) = chars.next() {
                    out.push(escaped);
                }
            }
            '"' => return (out, &input[idx + 1..]),
            other => out.push(other),
        }
    }
    (out, "")
}

fn challenge(resource_metadata: &Option<String>, scope: &Option<String>) -> String {
    let mut text = String::new();
    if let Some(url) = resource_metadata {
        text.push_str("; resource_metadata=");
        text.push_str(url);
    }
    if let Some(scope) = scope {
        text.push_str("; scope=");
        text.push_str(scope);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn challenge_keeps_only_resource_metadata_and_scope() {
        let refusal = parse_www_authenticate(
            401,
            Some(
                r#"Bearer realm="x", error="invalid_token", error_description="token abc123 expired", resource_metadata="https://mcp.example.com/.well-known/oauth-protected-resource", scope="read write""#,
            ),
        )
        .expect("401 parses as auth refusal");
        assert_eq!(
            refusal,
            McpAuthRefusal::Required {
                resource_metadata: Some(
                    "https://mcp.example.com/.well-known/oauth-protected-resource".into()
                ),
                scope: Some("read write".into()),
            }
        );
        assert!(!refusal.to_string().contains("abc123"));
    }

    #[test]
    fn challenge_tolerates_bare_tokens_and_rejects_non_http_metadata() {
        let refusal = parse_www_authenticate(
            401,
            Some("Bearer scope=read, resource_metadata=javascript:alert(1)"),
        )
        .expect("401 parses");
        assert_eq!(
            refusal,
            McpAuthRefusal::Required {
                resource_metadata: None,
                scope: Some("read".into()),
            }
        );
        let empty = parse_www_authenticate(401, Some("Bearer")).expect("401 without params");
        assert_eq!(
            empty,
            McpAuthRefusal::Required {
                resource_metadata: None,
                scope: None,
            }
        );
    }

    #[test]
    fn forbidden_requires_insufficient_scope_error() {
        assert_eq!(
            parse_www_authenticate(
                403,
                Some(r#"Bearer error="insufficient_scope", scope="files:write""#)
            ),
            Some(McpAuthRefusal::InsufficientScope {
                scope: Some("files:write".into())
            })
        );
        assert_eq!(
            parse_www_authenticate(403, Some("Bearer realm=\"x\"")),
            None
        );
        assert_eq!(parse_www_authenticate(403, None), None);
    }

    #[test]
    fn structured_results_populate_both_text_and_structured_content() {
        let payload = serde_json::json!({"ok": true});
        let ok = CallToolResult::structured(payload.clone());
        assert_eq!(ok.is_error, Some(false));
        assert_eq!(ok.structured_content.as_ref(), Some(&payload));
        assert_eq!(ok.content[0].as_text(), Some(r#"{"ok":true}"#));

        let err = CallToolResult::structured_error(payload.clone());
        assert_eq!(err.is_error, Some(true));
        assert_eq!(err.structured_content.as_ref(), Some(&payload));
        assert_eq!(err.content[0].as_text(), Some(r#"{"ok":true}"#));
    }

    #[test]
    fn challenge_handles_multiple_schemes_headers_and_escaped_quotes() {
        let multi = parse_www_authenticate(
            401,
            Some(
                r#"Basic realm="legacy", Bearer error_description="bad \"token\" value", resource_metadata="https://mcp.example.com/.well-known/oauth-protected-resource", scope="mcp:read""#,
            ),
        )
        .expect("multi-challenge 401");
        assert_eq!(
            multi,
            McpAuthRefusal::Required {
                resource_metadata: Some(
                    "https://mcp.example.com/.well-known/oauth-protected-resource".into()
                ),
                scope: Some("mcp:read".into()),
            }
        );

        let separate = parse_www_authenticate_all(
            403,
            [
                r#"Basic realm="legacy""#,
                r#"Bearer error="insufficient_scope", scope="files:write""#,
            ],
        );
        assert_eq!(
            separate,
            Some(McpAuthRefusal::InsufficientScope {
                scope: Some("files:write".into())
            })
        );
    }

    #[test]
    fn content_other_preserves_raw_json_fields() {
        let raw = serde_json::json!({
            "type": "image",
            "data": "aGVsbG8=",
            "mimeType": "image/png"
        });
        let decoded: Content = serde_json::from_value(raw.clone()).expect("decode image content");
        assert_eq!(decoded, Content::Other(raw.clone()));
        assert_eq!(serde_json::to_value(&decoded).expect("re-encode"), raw);
    }

    #[test]
    fn legacy_initialize_version_negotiation_matches_lean() {
        gents_lean_vocab::families::tool_execution_mcp_protocol_negotiate_legacy_initialize_version::replay::<
            String,
            String,
        >(|input| {
            let requested = match input.requested.as_str() {
                "v2026_07_28" => Some(PROTOCOL_VERSION),
                "v2025_11_25" => Some(LEGACY_PROTOCOL_VERSION_2025_11_25),
                "v2025_06_18" => Some(LEGACY_PROTOCOL_VERSION_2025_06_18),
                "v2025_03_26" => Some(LEGACY_PROTOCOL_VERSION_2025_03_26),
                "other" => Some("2024-11-05"),
                other => panic!("unexpected Lean RequestedProtocolVersion: {other:?}"),
            };
            match negotiate_legacy_protocol_version(requested) {
                LEGACY_PROTOCOL_VERSION_2025_11_25 => "v2025_11_25".to_owned(),
                LEGACY_PROTOCOL_VERSION_2025_06_18 => "v2025_06_18".to_owned(),
                LEGACY_PROTOCOL_VERSION_2025_03_26 => "v2025_03_26".to_owned(),
                other => panic!("initialize negotiated non-legacy version: {other}"),
            }
        });
    }

    #[test]
    fn list_tools_and_discover_reject_non_complete_result_type() {
        assert!(
            serde_json::from_value::<ListToolsResult>(serde_json::json!({
                "resultType": "input_required",
                "requestState": "tok"
            }))
            .is_err()
        );
        assert!(serde_json::from_value::<DiscoverResult>(serde_json::json!({
            "resultType": "task",
            "supportedVersions": ["2026-07-28"]
        }))
        .is_err());
        assert!(
            serde_json::from_value::<ListToolsResult>(serde_json::json!({
                "tools": []
            }))
            .is_ok()
        );
    }

    #[test]
    fn call_tool_response_decodes_complete_legacy_input_required_and_task_with_meta() {
        let legacy: CallToolResponse = serde_json::from_value(serde_json::json!({
            "content": [{"type": "text", "text": "ok"}],
            "isError": false
        }))
        .expect("legacy complete without resultType");
        match legacy {
            CallToolResponse::Complete(result) => {
                assert_eq!(result.result_type, RESULT_TYPE_COMPLETE);
                assert_eq!(result.content[0].as_text(), Some("ok"));
            }
            other => panic!("expected Complete, got {other:?}"),
        }

        let input_required_json = serde_json::json!({
            "resultType": "input_required",
            "inputRequests": {
                "approval": {
                    "method": "elicitation/create",
                    "params": { "message": "Approve deployment?" }
                }
            },
            "requestState": "opaque-state-token",
            "_meta": {
                "io.modelcontextprotocol/serverInfo": { "name": "wrasse", "version": "1.0.0" },
                "traceparent": "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"
            }
        });
        let decoded_input: CallToolResponse =
            serde_json::from_value(input_required_json.clone()).expect("input_required with _meta");
        match &decoded_input {
            CallToolResponse::InputRequired(result) => {
                assert_eq!(result.request_state.as_deref(), Some("opaque-state-token"));
                assert!(result
                    .input_requests
                    .as_ref()
                    .is_some_and(|map| map.contains_key("approval")));
                assert_eq!(
                    result
                        .meta
                        .as_ref()
                        .and_then(|meta| meta.get("traceparent"))
                        .and_then(Value::as_str),
                    Some("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01")
                );
            }
            other => panic!("expected InputRequired, got {other:?}"),
        }
        assert_eq!(
            serde_json::to_value(&decoded_input).expect("re-encode input_required"),
            input_required_json
        );

        assert!(
            serde_json::from_value::<CallToolResponse>(serde_json::json!({
                "resultType": "input_required"
            }))
            .is_err(),
            "input_required without inputRequests or requestState must fail closed"
        );

        let task_json = serde_json::json!({
            "resultType": "task",
            "taskId": "task-42",
            "status": "completed",
            "statusMessage": "Finished immediately",
            "createdAt": "2026-07-28T10:00:00Z",
            "lastUpdatedAt": "2026-07-28T10:00:01Z",
            "ttlMs": null,
            "pollIntervalMs": 2000,
            "result": { "resultType": "complete", "content": [{ "type": "text", "text": "ok" }] },
            "_meta": {
                "io.modelcontextprotocol/serverInfo": { "name": "wrasse", "version": "1.0.0" }
            }
        });
        let decoded_task: CallToolResponse =
            serde_json::from_value(task_json.clone()).expect("flat CreateTaskResult with _meta");
        match &decoded_task {
            CallToolResponse::Task(task) => {
                assert_eq!(task.task_id, "task-42");
                assert_eq!(task.status, TaskStatus::Completed);
                assert!(task.result.is_some());
                assert_eq!(task.ttl_ms, None);
                assert_eq!(task.poll_interval_ms, Some(2000));
                assert!(task.meta.is_some());
            }
            other => panic!("expected Task, got {other:?}"),
        }
        assert_eq!(
            serde_json::to_value(&decoded_task).expect("re-encode task"),
            task_json
        );

        assert!(
            serde_json::from_value::<CallToolResponse>(serde_json::json!({
                "resultType": "unknown_future_variant"
            }))
            .is_err()
        );
    }

    #[test]
    fn task_get_and_cancel_wire_types_and_capabilities_round_trip() {
        let caps = ClientCapabilities::with_tasks();
        assert_eq!(
            serde_json::to_value(&caps).expect("serialize caps"),
            serde_json::json!({
                "extensions": {
                    TASKS_EXTENSION_ID: {}
                }
            })
        );

        let get_params = GetTaskParams::new("task-99");
        assert_eq!(
            serde_json::to_value(&get_params).expect("serialize get_params"),
            serde_json::json!({ "taskId": "task-99" })
        );
        let cancel_params = CancelTaskParams::new("task-99");
        assert_eq!(
            serde_json::to_value(&cancel_params).expect("serialize cancel_params"),
            serde_json::json!({ "taskId": "task-99" })
        );

        let get_json = serde_json::json!({
            "resultType": "complete",
            "taskId": "task-99",
            "status": "completed",
            "statusMessage": "Approved and deployed",
            "createdAt": "2026-07-28T10:00:00Z",
            "lastUpdatedAt": "2026-07-28T10:00:05Z",
            "ttlMs": 60000,
            "pollIntervalMs": 500,
            "result": {
                "resultType": "complete",
                "content": [{ "type": "text", "text": "deployed" }],
                "isError": false
            }
        });
        let decoded_get: GetTaskResult =
            serde_json::from_value(get_json.clone()).expect("decode GetTaskResult");
        assert_eq!(decoded_get.status, TaskStatus::Completed);
        assert_eq!(decoded_get.ttl_ms, Some(60_000));
        let tool_result = decoded_get
            .decode_call_tool_result()
            .expect("decode CallToolResult from GetTaskResult");
        assert_eq!(tool_result.content[0].as_text(), Some("deployed"));
        assert_eq!(
            serde_json::to_value(&decoded_get).expect("encode"),
            get_json
        );

        let mut bad_nested = decoded_get.clone();
        bad_nested.result = Some(
            serde_json::json!({ "resultType": "input_required", "requestState": "tok" })
                .as_object()
                .unwrap()
                .clone(),
        );
        assert!(matches!(
            bad_nested.decode_call_tool_result(),
            Err(McpTaskResultDecodeError::UnexpectedResultType { ref result_type, .. })
                if result_type == "input_required"
        ));

        let empty_cancel_json = serde_json::json!({
            "resultType": "complete"
        });
        let decoded_empty_cancel: CancelTaskResult =
            serde_json::from_value(empty_cancel_json.clone())
                .expect("decode empty CancelTaskResult");
        assert_eq!(decoded_empty_cancel.result_type, RESULT_TYPE_COMPLETE);
        assert_eq!(decoded_empty_cancel.task_id, None);
        assert_eq!(decoded_empty_cancel.status, None);
        assert_eq!(
            serde_json::to_value(&decoded_empty_cancel).expect("encode empty cancel"),
            empty_cancel_json
        );

        let cancel_json = serde_json::json!({
            "resultType": "complete",
            "taskId": "task-99",
            "status": "cancelled",
            "statusMessage": "Cancelled by client",
            "createdAt": "2026-07-28T10:00:00Z",
            "lastUpdatedAt": "2026-07-28T10:00:02Z"
        });
        let decoded_cancel: CancelTaskResult =
            serde_json::from_value(cancel_json.clone()).expect("decode CancelTaskResult");
        assert_eq!(decoded_cancel.status, Some(TaskStatus::Cancelled));
        assert_eq!(TaskStatus::InputRequired.as_str(), "input_required");
        assert_eq!(
            serde_json::to_value(&decoded_cancel).expect("encode"),
            cancel_json
        );
    }
}
