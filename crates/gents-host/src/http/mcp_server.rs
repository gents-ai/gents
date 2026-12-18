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
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value};

const QUERY_DESCRIPTION: &str = "Read documents as the caller: argv:[fields], [find], [count], [search], [explain], [help,COMMAND]. Caller-signed DefraDB bearer required on every call. Supply collection and options; count aggregates every matching row; find returns a bounded ordered page; search ranks BM25 keywords or vectors. Explain inspects a native plan; executing it requires options.mode:execute.";
const WRITE_DESCRIPTION: &str = "Preview/apply application create/update/delete within an exact collection grant. argv:[help] gives syntax. Caller-signed DefraDB bearer required on every call; preview returns its bound next_call.";

#[derive(Debug, Deserialize, JsonSchema)]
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
        let schema = serde_json::to_value(schemars::schema_for!(McpQueryArgs))
            .ok()
            .and_then(|value| value.as_object().cloned())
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
