//! Wire types and authorization-challenge parsing for Streamable HTTP MCP.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const PROTOCOL_VERSION: &str = "2025-06-18";
pub const MCP_SESSION_ID_HEADER: &str = "mcp-session-id";
pub const MCP_PROTOCOL_VERSION_HEADER: &str = "mcp-protocol-version";
pub const MCP_ACCEPT_HEADER: &str = "application/json, text/event-stream";

const JSONRPC_VERSION: &str = "2.0";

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
            code: -32601,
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
pub struct ServerCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<ToolsCapability>,
}

impl ServerCapabilities {
    pub fn with_tools() -> Self {
        Self {
            tools: Some(ToolsCapability::default()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeParams {
    pub protocol_version: String,
    #[serde(default)]
    pub capabilities: Value,
    pub client_info: Implementation,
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

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListToolsResult {
    #[serde(default)]
    pub tools: Vec<Tool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

impl ListToolsResult {
    pub fn with_all_items(tools: Vec<Tool>) -> Self {
        Self {
            tools,
            next_cursor: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallToolRequestParams {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Map<String, Value>>,
}

impl CallToolRequestParams {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            arguments: None,
        }
    }

    pub fn with_arguments(mut self, arguments: Map<String, Value>) -> Self {
        self.arguments = Some(arguments);
        self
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

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallToolResult {
    #[serde(default)]
    pub content: Vec<Content>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
}

impl CallToolResult {
    pub fn success(content: Vec<Content>) -> Self {
        Self {
            content,
            structured_content: None,
            is_error: Some(false),
        }
    }

    pub fn error(content: Vec<Content>) -> Self {
        Self {
            content,
            structured_content: None,
            is_error: Some(true),
        }
    }

    pub fn structured(value: Value) -> Self {
        Self {
            content: vec![Content::text(value.to_string())],
            structured_content: Some(value),
            is_error: Some(false),
        }
    }

    pub fn structured_error(value: Value) -> Self {
        Self {
            content: vec![Content::text(value.to_string())],
            structured_content: Some(value),
            is_error: Some(true),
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
}
