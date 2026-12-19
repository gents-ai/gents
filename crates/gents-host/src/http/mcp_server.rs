use std::collections::BTreeSet;

use async_trait::async_trait;
use axum::http::HeaderMap;
use axum::Router;
use gents_protocol::mcp::{
    CallToolRequestParams, CallToolResult, Content, JsonRpcError, ListToolsResult,
    ServerCapabilities, ServerInfo, Tool,
};
use gents_session::defra_tools::defra_query::{CollectionScope, QueryParams};
use gents_store::config_client::{ConfigClientError, GraphqlEndpoint};
use gents_tools::mcp::server::{mcp_router, McpServerHandler};
use serde::Deserialize;
use serde_json::{Map, Value};

const MCP_QUERY_ARGS_SCHEMA_JSON: &str = include_str!("../../schemas/mcp_query_args.schema.json");

fn mcp_query_args_schema() -> Value {
    serde_json::from_str(MCP_QUERY_ARGS_SCHEMA_JSON)
        .expect("pre-baked mcp_query_args.schema.json is valid JSON")
}

#[cfg(feature = "schema-gen")]
pub fn live_prebaked_schemas() -> std::collections::BTreeMap<String, Value> {
    std::collections::BTreeMap::from([(
        "mcp_query_args.schema.json".to_owned(),
        schemars::schema_for!(McpQueryArgs).to_value(),
    )])
}

const QUERY_DESCRIPTION: &str = "Read documents as the caller: argv:[fields], [find], [count], [search], [explain], [help,COMMAND]. Caller-signed DefraDB bearer required on every call. Supply collection and options; count aggregates every matching row; find returns a bounded ordered page; search ranks BM25 keywords or vectors. Explain inspects a native plan; executing it requires options.mode:execute.";
const WRITE_DESCRIPTION: &str = "Preview/apply application create/update/delete within an exact collection grant. argv:[help] gives syntax. Caller-signed DefraDB bearer required on every call; preview returns its bound next_call.";

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct McpQueryArgs {
    argv: Vec<String>,
    #[serde(default)]
    collection: Option<String>,
    #[serde(default)]
    options: Map<String, Value>,
}

#[derive(Clone)]
pub struct McpServiceOptions {
    pub scope: CollectionScope,
    pub write_collections: BTreeSet<String>,
}

#[derive(Clone)]
pub struct DefraQueryMcp {
    graphql: String,
    options: McpServiceOptions,
}

impl DefraQueryMcp {
    fn new(graphql: String, options: McpServiceOptions) -> Self {
        Self { graphql, options }
    }

    fn tools(&self) -> Vec<Tool> {
        let schema = mcp_query_args_schema()
            .as_object()
            .cloned()
            .unwrap_or_default();
        let mut tools = vec![Tool::new("query", QUERY_DESCRIPTION, schema.clone())];
        if !self.options.write_collections.is_empty() {
            tools.push(Tool::new("write", WRITE_DESCRIPTION, schema));
        }
        tools
    }

    fn has_tool(&self, name: &str) -> bool {
        match name {
            "query" => true,
            "write" => !self.options.write_collections.is_empty(),
            _ => false,
        }
    }

    fn caller(&self, headers: &HeaderMap) -> Result<GraphqlEndpoint, JsonRpcError> {
        let authorization = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|header| header.to_str().ok());
        caller_endpoint(&self.graphql, authorization)
            .ok_or_else(|| {
                JsonRpcError::invalid_request(
                    "a caller-signed DefraDB Bearer authorization is required on every call",
                    None,
                )
            })?
            .map_err(|error| JsonRpcError::invalid_request(error.to_string(), None))
    }

    async fn call_query(
        &self,
        args: McpQueryArgs,
        headers: &HeaderMap,
    ) -> Result<String, JsonRpcError> {
        let params = QueryParams {
            argv: args.argv,
            collection: args.collection,
            options: args.options,
        };
        let access = gents_store::config_client::ConfigAccess::Graphql(self.caller(headers)?);
        let value =
            gents_session::defra_tools::defra_query::execute_command(&access, &params, &self.options.scope)
                .await
                .map_err(|error| {
                    JsonRpcError::internal_error(
                        serde_json::json!({"error": format!("{error:#}"), "recovery": {"tool": "query", "args": {"argv": ["help"]}}})
                            .to_string(),
                        None,
                    )
                })?;
        gents_session::defra_tools::defra_query::render_result(value)
            .map_err(|error| JsonRpcError::internal_error(error.to_string(), None))
    }

    async fn call_write(
        &self,
        args: McpQueryArgs,
        headers: &HeaderMap,
    ) -> Result<String, JsonRpcError> {
        let endpoint = self.caller(headers)?;
        let tool = gents_plugin_exec::application_write::WriteTool::new(
            gents_store::config_client::ConfigAccess::Graphql(endpoint),
            self.options.write_collections.clone(),
            None,
        );
        let call = gents_plugin_exec::application_write::WriteParams {
            argv: args.argv,
            collection: args.collection,
            options: args.options,
        };
        gents_loop::tool::Tool::call(&tool, call, &gents_loop::tool::ToolCallEnvelope::default())
            .await
            .map_err(|error| JsonRpcError::internal_error(error.to_string(), None))
    }
}

/// HttpAccess.lean `mcpQueryReadsAs`: the tools hold no principal of their
/// own and forward the bearer the caller presented, so native ACP decides for
/// that caller; a call without one is refused before any document access.
fn caller_endpoint(
    graphql: &str,
    authorization: Option<&str>,
) -> Option<Result<GraphqlEndpoint, ConfigClientError>> {
    authorization
        .map(|authorization| GraphqlEndpoint::with_delegated_authorization(graphql, authorization))
}

#[async_trait]
impl McpServerHandler for DefraQueryMcp {
    fn server_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::with_tools())
            .with_instructions("Document access through query, and through write when explicitly exposed; call argv:[help] for commands. Every call requires caller-signed DefraDB bearer authorization and acts as that caller.")
    }

    async fn list_tools(&self, _headers: &HeaderMap) -> Result<ListToolsResult, JsonRpcError> {
        Ok(ListToolsResult::with_all_items(self.tools()))
    }

    async fn call_tool(
        &self,
        params: CallToolRequestParams,
        headers: &HeaderMap,
    ) -> Result<CallToolResult, JsonRpcError> {
        if !self.has_tool(&params.name) {
            return Err(JsonRpcError::invalid_params(
                format!("no tool is named {}", params.name),
                None,
            ));
        }
        let args: McpQueryArgs =
            serde_json::from_value(Value::Object(params.arguments.unwrap_or_default()))
                .map_err(|error| JsonRpcError::invalid_params(error.to_string(), None))?;
        let text = match params.name.as_str() {
            "query" => self.call_query(args, headers).await?,
            "write" => self.call_write(args, headers).await?,
            _ => unreachable!("checked by has_tool"),
        };
        Ok(CallToolResult::success(vec![Content::text(text)]))
    }
}

pub fn defra_query_mcp_service(graphql: String, options: McpServiceOptions) -> Router {
    mcp_router(DefraQueryMcp::new(graphql, options))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRAPHQL: &str = "http://127.0.0.1:1/api/v0/graphql";

    #[test]
    fn write_is_routed_only_with_write_collections() {
        let read_only = DefraQueryMcp::new(
            GRAPHQL.to_owned(),
            McpServiceOptions {
                scope: CollectionScope::all(),
                write_collections: BTreeSet::new(),
            },
        );
        assert!(read_only.has_tool("query"));
        assert!(!read_only.has_tool("write"));
    }

    #[test]
    fn committed_prebaked_schemas_match_live_schemars() {
        let dir = std::path::PathBuf::from(
            std::env::var_os("CARGO_MANIFEST_DIR").expect("runtime CARGO_MANIFEST_DIR"),
        )
        .join("schemas");
        let expected = live_prebaked_schemas();
        gents_protocol::prebaked_schema::assert_committed_schemas_match(&dir, &expected);
        assert_eq!(
            mcp_query_args_schema(),
            expected["mcp_query_args.schema.json"]
        );
    }

    #[nuclei::test]
    async fn mcp_router_enforces_2026_07_28_contract_and_legacy_initialize_fallback() {
        use gents_protocol::mcp::{
            JSONRPC_HEADER_MISMATCH_CODE, JSONRPC_METHOD_NOT_FOUND_CODE,
            JSONRPC_UNSUPPORTED_PROTOCOL_VERSION_CODE, LEGACY_PROTOCOL_VERSION_2025_06_18,
            LEGACY_PROTOCOL_VERSION_2025_11_25, MCP_METHOD_HEADER, MCP_NAME_HEADER,
            MCP_PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION,
        };

        let router = defra_query_mcp_service(
            GRAPHQL.to_owned(),
            McpServiceOptions {
                scope: CollectionScope::all(),
                write_collections: BTreeSet::new(),
            },
        );
        let (addr, server_task) = gents_store::test_support::spawn_test_router(router).await;
        let url = format!("http://{addr}/");
        let client = net::http::Client::builder(gents_store::test_support::test_edge())
            .build()
            .expect("http client");

        let init_modern_request: Value = client
            .post(&url)
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": { "name": "test", "version": "1" }
                }
            }))
            .send()
            .await
            .expect("initialize")
            .json()
            .await
            .expect("initialize json");
        assert_eq!(
            init_modern_request["result"]["protocolVersion"],
            LEGACY_PROTOCOL_VERSION_2025_11_25
        );

        let legacy: Value = client
            .post(&url)
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "initialize",
                "params": {
                    "protocolVersion": LEGACY_PROTOCOL_VERSION_2025_06_18,
                    "capabilities": {},
                    "clientInfo": { "name": "legacy-client", "version": "1" }
                }
            }))
            .send()
            .await
            .expect("legacy initialize")
            .json()
            .await
            .expect("legacy json");
        assert_eq!(
            legacy["result"]["protocolVersion"],
            LEGACY_PROTOCOL_VERSION_2025_06_18
        );

        let missing_meta = client
            .post(&url)
            .header(MCP_PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .header(MCP_METHOD_HEADER, "server/discover")
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "server/discover",
                "params": {}
            }))
            .send()
            .await
            .expect("missing meta");
        assert_eq!(missing_meta.status().as_u16(), 400);
        let missing_meta_body: Value = missing_meta.json().await.expect("missing meta json");
        assert_eq!(missing_meta_body["error"]["code"], -32602);

        let header_mismatch = client
            .post(&url)
            .header(MCP_PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .header(MCP_METHOD_HEADER, "tools/list")
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "server/discover",
                "params": {
                    "_meta": {
                        "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
                        "io.modelcontextprotocol/clientCapabilities": {}
                    }
                }
            }))
            .send()
            .await
            .expect("header mismatch");
        assert_eq!(header_mismatch.status().as_u16(), 400);
        let mismatch_body: Value = header_mismatch.json().await.expect("mismatch json");
        assert_eq!(mismatch_body["error"]["code"], JSONRPC_HEADER_MISMATCH_CODE);

        let unsupported_version = client
            .post(&url)
            .header(MCP_PROTOCOL_VERSION_HEADER, "2099-01-01")
            .header(MCP_METHOD_HEADER, "server/discover")
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "server/discover",
                "params": {
                    "_meta": {
                        "io.modelcontextprotocol/protocolVersion": "2099-01-01",
                        "io.modelcontextprotocol/clientCapabilities": {}
                    }
                }
            }))
            .send()
            .await
            .expect("unsupported version");
        assert_eq!(unsupported_version.status().as_u16(), 400);
        let unsupported_body: Value = unsupported_version.json().await.expect("unsupported json");
        assert_eq!(
            unsupported_body["error"]["code"],
            JSONRPC_UNSUPPORTED_PROTOCOL_VERSION_CODE
        );
        assert_eq!(unsupported_body["error"]["data"]["requested"], "2099-01-01");

        let unsupported_without_meta = client
            .post(&url)
            .header(MCP_PROTOCOL_VERSION_HEADER, "2099-01-01")
            .header(MCP_METHOD_HEADER, "server/discover")
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 50,
                "method": "server/discover",
                "params": {}
            }))
            .send()
            .await
            .expect("unsupported version without _meta");
        assert_eq!(unsupported_without_meta.status().as_u16(), 400);
        let unsupported_without_meta_body: Value = unsupported_without_meta
            .json()
            .await
            .expect("unsupported without meta json");
        assert_eq!(
            unsupported_without_meta_body["error"]["code"],
            JSONRPC_UNSUPPORTED_PROTOCOL_VERSION_CODE
        );
        assert_eq!(
            unsupported_without_meta_body["error"]["data"]["requested"],
            "2099-01-01"
        );

        let unknown_method = client
            .post(&url)
            .header(MCP_PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .header(MCP_METHOD_HEADER, "unknown/method")
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "unknown/method",
                "params": {
                    "_meta": {
                        "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
                        "io.modelcontextprotocol/clientCapabilities": {}
                    }
                }
            }))
            .send()
            .await
            .expect("unknown method");
        assert_eq!(unknown_method.status().as_u16(), 404);
        let unknown_body: Value = unknown_method.json().await.expect("unknown json");
        assert_eq!(unknown_body["error"]["code"], JSONRPC_METHOD_NOT_FOUND_CODE);

        let bad_tool_name_header = client
            .post(&url)
            .header(MCP_PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .header(MCP_METHOD_HEADER, "tools/call")
            .header(MCP_NAME_HEADER, "wrong_tool")
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {
                    "name": "query",
                    "arguments": {},
                    "_meta": {
                        "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
                        "io.modelcontextprotocol/clientCapabilities": {}
                    }
                }
            }))
            .send()
            .await
            .expect("bad Mcp-Name");
        assert_eq!(bad_tool_name_header.status().as_u16(), 400);
        let bad_name_body: Value = bad_tool_name_header.json().await.expect("bad name json");
        assert_eq!(bad_name_body["error"]["code"], JSONRPC_HEADER_MISMATCH_CODE);

        let discover: Value = client
            .post(&url)
            .header(MCP_PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .header(MCP_METHOD_HEADER, "server/discover")
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 8,
                "method": "server/discover",
                "params": {
                    "_meta": {
                        "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
                        "io.modelcontextprotocol/clientCapabilities": {}
                    }
                }
            }))
            .send()
            .await
            .expect("discover")
            .json()
            .await
            .expect("discover json");
        assert_eq!(discover["result"]["resultType"], "complete");
        assert!(discover["result"]["supportedVersions"]
            .as_array()
            .is_some_and(|versions| versions.iter().any(|v| v == PROTOCOL_VERSION)));

        let listed: Value = client
            .post(&url)
            .header(MCP_PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .header(MCP_METHOD_HEADER, "tools/list")
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 9,
                "method": "tools/list",
                "params": {
                    "_meta": {
                        "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
                        "io.modelcontextprotocol/clientCapabilities": {}
                    }
                }
            }))
            .send()
            .await
            .expect("tools/list")
            .json()
            .await
            .expect("tools/list json");
        assert_eq!(listed["result"]["resultType"], "complete");
        assert_eq!(listed["result"]["cacheScope"], "private");

        server_task.abort();
    }
}

#[cfg(test)]
mod conformance {
    use super::caller_endpoint;

    #[nuclei::test]
    async fn mcp_query_reader_matches_lean() {
        use gents_lean_vocab::families::runtime_reconcile_http_access_mcp_query_reads_as as family;
        for case in family::cases::<String>() {
            let identity = &case.input.identity;
            let presented = (identity != "anonymous").then(|| format!("Bearer {identity}"));
            let forwarded =
                match caller_endpoint("http://127.0.0.1:1/api/v0/graphql", presented.as_deref()) {
                    Some(endpoint) => endpoint.unwrap().runtime_authorization().await.unwrap(),
                    None => None,
                };
            case.check(
                forwarded.and_then(|header| header.strip_prefix("Bearer ").map(str::to_owned)),
            );
        }
    }
}
