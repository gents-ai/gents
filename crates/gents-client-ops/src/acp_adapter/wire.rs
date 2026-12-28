//! Official Agent Client Protocol (ACP) v1 JSON-RPC 2.0 wire types.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::decision::ToolStatus;

pub(super) const PROTOCOL_VERSION: u64 = 1;
pub(super) const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

pub(super) const PARSE_ERROR: i64 = -32700;
pub(super) const INVALID_REQUEST: i64 = -32600;
pub(super) const METHOD_NOT_FOUND: i64 = -32601;
pub(super) const INVALID_PARAMS: i64 = -32602;
pub(super) const INTERNAL_ERROR: i64 = -32603;
pub(super) const RESOURCE_NOT_FOUND: i64 = -32002;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum RequestId {
    Null,
    Int(i64),
    String(String),
}

impl RequestId {
    pub(super) fn key(&self) -> String {
        match self {
            Self::Null => "null".to_owned(),
            Self::Int(n) => format!("i:{n}"),
            Self::String(s) => format!("s:{s}"),
        }
    }

    fn from_value(value: &Value) -> Result<Self, ()> {
        match value {
            Value::Null => Ok(Self::Null),
            Value::Number(n) => n.as_i64().map(Self::Int).ok_or(()),
            Value::String(s) => Ok(Self::String(s.clone())),
            _ => Err(()),
        }
    }
}

impl Serialize for RequestId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::Null => serializer.serialize_none(),
            Self::Int(n) => serializer.serialize_i64(*n),
            Self::String(s) => serializer.serialize_str(s),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct JsonRpcErrorObject {
    pub(super) code: i64,
    pub(super) message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) data: Option<Value>,
}

#[derive(Debug)]
pub(super) enum IncomingFrame {
    Request {
        id: RequestId,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    Response {
        id: RequestId,
        result: Option<Value>,
        error: Option<JsonRpcErrorObject>,
    },
    MalformedResponse {
        id: Option<RequestId>,
        reason: String,
    },
}

pub(super) fn parse_frame(
    line: &str,
) -> Result<IncomingFrame, (Option<RequestId>, JsonRpcErrorObject)> {
    let raw: Value = serde_json::from_str(line).map_err(|error| {
        (
            None,
            JsonRpcErrorObject {
                code: PARSE_ERROR,
                message: format!("invalid JSON: {error}"),
                data: None,
            },
        )
    })?;
    let Some(object) = raw.as_object() else {
        return Err((
            None,
            JsonRpcErrorObject {
                code: INVALID_REQUEST,
                message: "JSON-RPC message must be an object; batching is not supported".to_owned(),
                data: None,
            },
        ));
    };

    let has_method = object.contains_key("method");
    let has_result = object.contains_key("result");
    let has_error = object.contains_key("error");
    let is_response_shape = !has_method && (has_result || has_error);

    let parsed_id = match object.get("id") {
        None => None,
        Some(value) => match RequestId::from_value(value) {
            Ok(id) => Some(id),
            Err(()) => {
                if is_response_shape {
                    return Ok(IncomingFrame::MalformedResponse {
                        id: None,
                        reason: "response id must be a string, integer, or null".to_owned(),
                    });
                }
                return Err((
                    None,
                    JsonRpcErrorObject {
                        code: INVALID_REQUEST,
                        message: "request id must be a string or integer".to_owned(),
                        data: None,
                    },
                ));
            }
        },
    };

    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        if is_response_shape {
            return Ok(IncomingFrame::MalformedResponse {
                id: parsed_id,
                reason: "response jsonrpc must be \"2.0\"".to_owned(),
            });
        }
        return Err((
            parsed_id.filter(|id| !matches!(id, RequestId::Null)),
            JsonRpcErrorObject {
                code: INVALID_REQUEST,
                message: "jsonrpc must be \"2.0\"".to_owned(),
                data: None,
            },
        ));
    }

    if has_method {
        let Some(method) = object.get("method").and_then(Value::as_str) else {
            return Err((
                parsed_id.filter(|id| !matches!(id, RequestId::Null)),
                JsonRpcErrorObject {
                    code: INVALID_REQUEST,
                    message: "method must be a string".to_owned(),
                    data: None,
                },
            ));
        };
        let params = object.get("params").cloned().unwrap_or(Value::Null);
        return match parsed_id {
            None => Ok(IncomingFrame::Notification {
                method: method.to_owned(),
                params,
            }),
            Some(RequestId::Null) => Err((
                None,
                JsonRpcErrorObject {
                    code: INVALID_REQUEST,
                    message: "request id must not be null".to_owned(),
                    data: None,
                },
            )),
            Some(id) => Ok(IncomingFrame::Request {
                id,
                method: method.to_owned(),
                params,
            }),
        };
    }

    if is_response_shape {
        let Some(id) = parsed_id.filter(|id| !matches!(id, RequestId::Null)) else {
            return Ok(IncomingFrame::MalformedResponse {
                id: None,
                reason: "response id must be a non-null string or integer".to_owned(),
            });
        };
        if has_result && has_error {
            return Ok(IncomingFrame::MalformedResponse {
                id: Some(id),
                reason: "response must not contain both result and error".to_owned(),
            });
        }
        let error = match object.get("error").cloned() {
            None => None,
            Some(val) => match serde_json::from_value::<JsonRpcErrorObject>(val) {
                Ok(err) => Some(err),
                Err(err) => {
                    return Ok(IncomingFrame::MalformedResponse {
                        id: Some(id),
                        reason: format!("invalid response error object: {err}"),
                    });
                }
            },
        };
        return Ok(IncomingFrame::Response {
            id,
            result: object.get("result").cloned(),
            error,
        });
    }

    Err((
        parsed_id.filter(|id| !matches!(id, RequestId::Null)),
        JsonRpcErrorObject {
            code: INVALID_REQUEST,
            message: "JSON-RPC message must contain method, result, or error".to_owned(),
            data: None,
        },
    ))
}

pub(super) fn encode_result<T>(id: &RequestId, result: &T) -> String
where
    T: Serialize,
{
    serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    }))
    .expect("ACP result serializes")
}

pub(super) fn encode_error(id: Option<&RequestId>, error: &JsonRpcErrorObject) -> String {
    serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": error,
    }))
    .expect("ACP error serializes")
}

pub(super) fn encode_notification<T>(method: &str, params: &T) -> String
where
    T: Serialize,
{
    serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "method": method,
        "params": params,
    }))
    .expect("ACP notification serializes")
}

pub(super) fn encode_request<T>(id: &RequestId, method: &str, params: &T) -> String
where
    T: Serialize,
{
    serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    }))
    .expect("ACP request serializes")
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct InitializeParams {
    #[allow(dead_code)]
    pub(super) protocol_version: u64,
    #[serde(default)]
    #[allow(dead_code)]
    pub(super) client_capabilities: Value,
    #[serde(default)]
    #[allow(dead_code)]
    pub(super) client_info: Option<ImplementationInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ImplementationInfo {
    pub(super) name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) title: Option<String>,
    pub(super) version: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct InitializeResult {
    pub(super) protocol_version: u64,
    pub(super) agent_capabilities: AgentCapabilities,
    pub(super) agent_info: ImplementationInfo,
    pub(super) auth_methods: Vec<Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AgentCapabilities {
    pub(super) load_session: bool,
    pub(super) prompt_capabilities: PromptCapabilities,
    pub(super) mcp_capabilities: McpCapabilities,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PromptCapabilities {
    pub(super) image: bool,
    pub(super) audio: bool,
    pub(super) embedded_context: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct McpCapabilities {
    pub(super) http: bool,
    pub(super) sse: bool,
}

pub(super) fn initialize_result() -> InitializeResult {
    InitializeResult {
        protocol_version: PROTOCOL_VERSION,
        agent_capabilities: AgentCapabilities {
            load_session: true,
            prompt_capabilities: PromptCapabilities {
                image: true,
                audio: false,
                embedded_context: true,
            },
            mcp_capabilities: McpCapabilities {
                http: false,
                sse: false,
            },
        },
        agent_info: ImplementationInfo {
            name: "gents".to_owned(),
            title: Some("Gents".to_owned()),
            version: env!("CARGO_PKG_VERSION").to_owned(),
        },
        auth_methods: Vec::new(),
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct NewSessionParams {
    pub(super) cwd: String,
    #[serde(default)]
    pub(super) mcp_servers: Vec<Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct NewSessionResult {
    pub(super) session_id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct LoadSessionParams {
    pub(super) session_id: String,
    pub(super) cwd: String,
    #[serde(default)]
    pub(super) mcp_servers: Vec<Value>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct LoadSessionResult {}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PromptParams {
    pub(super) session_id: String,
    pub(super) prompt: Vec<ContentBlock>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum ContentBlock {
    Text {
        text: String,
    },
    Image {
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        uri: Option<String>,
    },
    Audio {
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
    },
    Resource {
        resource: EmbeddedResource,
    },
    ResourceLink {
        uri: String,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, rename = "mimeType", skip_serializing_if = "Option::is_none")]
        mime_type: Option<String>,
    },
}

impl ContentBlock {
    pub(super) fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum EmbeddedResource {
    Text {
        uri: String,
        #[serde(default, rename = "mimeType", skip_serializing_if = "Option::is_none")]
        mime_type: Option<String>,
        text: String,
    },
    Blob {
        uri: String,
        #[serde(default, rename = "mimeType", skip_serializing_if = "Option::is_none")]
        mime_type: Option<String>,
        blob: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum StopReason {
    EndTurn,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Cancelled,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PromptResult {
    pub(super) stop_reason: StopReason,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CancelParams {
    pub(super) session_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SessionUpdateNotification {
    pub(super) session_id: String,
    pub(super) update: SessionUpdate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ToolKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    Other,
}

pub(super) fn tool_kind_for(tool_name: &str) -> ToolKind {
    match tool_name.trim().to_ascii_lowercase().as_str() {
        "read" | "read_file" | "view_file" | "open_file" | "lsp_hover" | "lsp_definition"
        | "lsp_references" | "lsp_symbols" | "lsp_diagnostics" => ToolKind::Read,
        "edit" | "edit_file" | "write" | "write_file" | "apply_patch" | "patch" | "lsp_edit"
        | "create_file" => ToolKind::Edit,
        "delete" | "delete_file" | "remove_file" => ToolKind::Delete,
        "move" | "move_file" | "rename" | "rename_file" => ToolKind::Move,
        "search" | "grep" | "glob" | "find" | "find_files" | "list_files" | "list_dir"
        | "ripgrep" => ToolKind::Search,
        "bash" | "shell" | "exec" | "execute" | "run_command" | "command" | "terminal" => {
            ToolKind::Execute
        }
        "fetch" | "web_fetch" | "http_fetch" | "web_search" => ToolKind::Fetch,
        _ => ToolKind::Other,
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum ToolCallContent {
    Content { content: ContentBlock },
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "sessionUpdate", rename_all = "snake_case")]
pub(super) enum SessionUpdate {
    UserMessageChunk {
        content: ContentBlock,
    },
    AgentMessageChunk {
        content: ContentBlock,
    },
    AgentThoughtChunk {
        content: ContentBlock,
    },
    #[serde(rename_all = "camelCase")]
    ToolCall {
        tool_call_id: String,
        title: String,
        kind: ToolKind,
        status: ToolStatus,
        #[serde(skip_serializing_if = "Option::is_none")]
        raw_input: Option<Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        raw_output: Option<Value>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        content: Vec<ToolCallContent>,
    },
    #[serde(rename_all = "camelCase")]
    ToolCallUpdate {
        tool_call_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        status: Option<ToolStatus>,
        #[serde(skip_serializing_if = "Option::is_none")]
        content: Option<Vec<ToolCallContent>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        raw_output: Option<Value>,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RequestPermissionParams {
    pub(super) session_id: String,
    pub(super) tool_call: PermissionToolCall,
    pub(super) options: Vec<PermissionOption>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PermissionToolCall {
    pub(super) tool_call_id: String,
    pub(super) title: String,
    pub(super) kind: ToolKind,
    pub(super) status: ToolStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum PermissionOptionKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PermissionOption {
    pub(super) option_id: String,
    pub(super) name: String,
    pub(super) kind: PermissionOptionKind,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RequestPermissionResult {
    pub(super) outcome: PermissionResponseOutcome,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(super) enum PermissionResponseOutcome {
    #[serde(rename_all = "camelCase")]
    Selected {
        option_id: String,
    },
    Cancelled,
}
