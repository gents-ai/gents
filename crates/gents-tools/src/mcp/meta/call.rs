use anyhow::{anyhow, Context as _};
use gents_loop::tool::Tool;
use gents_loop::tool::ToolDefinition;
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::mcp::health::HealthStatus;
use crate::mcp::pool::{
    decide_mcp_call_response, decide_mcp_task_creation, McpCallOptions, McpCallResponseAction,
    McpCallResponseKind, McpCallRetryPolicy, McpTaskCreationAction, McpToolRetryMetadata,
};
use gents_protocol::mcp::{CallToolResponse, CallToolResult, CreateTaskResult, TASKS_EXTENSION_ID};
use gents_session::mcp::identity_headers::McpCallIdentity;

use super::shared::{
    enforce_health_gate, lookup_service, MetaToolContext, MetaToolError, StructuredToolError,
};
use super::task::{
    format_call_tool_result, mcp_task_handoff, run_inline_mcp_task, settle_inline_task,
    InlineTaskTarget, McpTaskPromotion,
};

/// Bound a delegated tool result before it enters the caller's provider context.
pub(super) const CALL_TOOL_MAX_BYTES: usize = 50 * 1024;
pub(super) const CALL_TOOL_MAX_LINES: usize = 2_000;
pub const CALL_TOOL_NAME: &str = "call_tool";

#[derive(Debug, Deserialize)]
pub struct CallToolArgs {
    pub(super) service_id: String,
    pub(super) tool_name: String,
    pub(super) arguments: serde_json::Value,
}

#[derive(Clone)]
pub struct CallToolTool {
    ctx: MetaToolContext,
}

impl CallToolTool {
    pub fn new(ctx: MetaToolContext) -> Self {
        Self { ctx }
    }
}

pub fn selected_tool_identity(tool_name: &str, args: &str) -> Option<(String, String)> {
    if tool_name != CALL_TOOL_NAME {
        return None;
    }
    let args = gents_loop::tool::parse_tool_args::<CallToolArgs>(args).ok()?;
    if args.service_id.trim().is_empty() || args.tool_name.trim().is_empty() {
        return None;
    }
    Some((args.service_id, args.tool_name))
}

fn call_identity(context: &gents_loop::tool::ToolCallEnvelope) -> Option<McpCallIdentity> {
    let runtime = context.runtime()?;
    let request_id = runtime.request_id?.trim().to_owned();
    let agent_did = runtime.agent_did?.trim().to_owned();
    (!request_id.is_empty() && !agent_did.is_empty()).then_some(McpCallIdentity {
        request_id,
        agent_did,
    })
}

impl Tool for CallToolTool {
    const NAME: &'static str = CALL_TOOL_NAME;

    type Error = MetaToolError;
    type Args = CallToolArgs;
    type Output = String;

    async fn definition(&self, _prompt: String) -> ToolDefinition {
        ToolDefinition {
            name: Self::NAME.to_string(),
            description: "Invoke a tool on an MCP data service. Use discover_tools to \
                find available services and tools, then describe_tool to get the compact \
                input contract, then call_tool with the exact argument object. Native direct \
                tools such as file or bash tools are called directly, not through call_tool."
                .to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "service_id": {
                        "type": "string",
                        "description": "The service_id of the MCP data service; not a native tool namespace."
                    },
                    "tool_name": {
                        "type": "string",
                        "description": "The name of the tool to invoke."
                    },
                    "arguments": {
                        "type": "object",
                        "description": "The exact tool arguments object from describe_tool's contract. Required fields appear as /arguments/<field> paths."
                    }
                },
                "required": ["service_id", "tool_name", "arguments"]
            }),
        }
    }

    fn admit(
        &self,
        args: &Self::Args,
        _context: &gents_loop::tool::ToolCallEnvelope,
    ) -> Result<(), Self::Error> {
        match self
            .ctx
            .blocked_service_error(&args.service_id, &args.tool_name)
        {
            Some(error) => Err(MetaToolError::structured(error)),
            None => Ok(()),
        }
    }

    async fn call(
        &self,
        args: Self::Args,
        context: &gents_loop::tool::ToolCallEnvelope,
    ) -> Result<Self::Output, Self::Error> {
        Tool::admit(self, &args, context)?;

        let arguments =
            match normalize_arguments(&args.service_id, &args.tool_name, &args.arguments) {
                Ok(arguments) => arguments,
                Err(error) => return Err(MetaToolError::structured(*error)),
            };

        let Value::Object(argument_object) = &arguments else {
            unreachable!("normalize_arguments only returns object arguments")
        };

        let health = enforce_health_gate(&self.ctx.health, &args.service_id)
            .await
            .context("call_tool")?;

        let service = lookup_service(&self.ctx, &args.service_id)
            .await
            .context("call_tool")?;
        let outbound_node_did = super::shared::outbound_node_did(&service, &self.ctx);

        let selection = self
            .ctx
            .service_selection(&args.service_id)
            .ok_or_else(|| anyhow!("MCP service is not selected"))?;
        let mut call_timeout = super::shared::timeout(selection.timeout_secs, 300)?;
        if matches!(health.as_ref().map(|h| h.status), Some(HealthStatus::Stale)) {
            call_timeout =
                call_timeout.min(super::shared::timeout(selection.stale_timeout_secs, 120)?);
        }
        let connect_timeout = super::shared::timeout(
            selection.connect_timeout_secs,
            crate::mcp::pool::MCP_CONNECT_TIMEOUT_SECS,
        )?;

        let retry_metadata = match self
            .preflight_arguments(
                &args.service_id,
                &service.endpoint,
                &args.tool_name,
                argument_object,
                outbound_node_did,
            )
            .await
        {
            Ok(metadata) => metadata,
            Err(error) => return Err(MetaToolError::structured(*error)),
        };

        let current = lookup_service(&self.ctx, &args.service_id)
            .await
            .context("rechecking MCP service before tool dispatch")?;
        if current != service {
            return Err(anyhow!("MCP service route changed after argument preflight").into());
        }
        let call_outcome = nuclei::time::timeout(
            call_timeout,
            self.ctx.mcp_pool.call_tool_with_protocol_options(
                &args.service_id,
                &service.endpoint,
                &args.tool_name,
                arguments,
                McpCallOptions {
                    node_did: outbound_node_did,
                    connect_timeout,
                    retry_policy: McpCallRetryPolicy::for_metadata(retry_metadata),
                    identity: outbound_node_did.and_then(|_| call_identity(context)),
                },
            ),
        )
        .await
        .map_err(|_| {
            anyhow!(
                "service '{}' timed out after {}s",
                args.service_id,
                call_timeout.as_secs()
            )
        })?
        .context("MCP call_tool")?;

        match classify_call_response(
            &args.service_id,
            &args.tool_name,
            call_outcome.tasks_advertised,
            call_outcome.response,
        ) {
            Ok(CallDisposition::Complete(result)) => {
                format_call_tool_result(&args.service_id, &args.tool_name, &result)
            }
            Ok(CallDisposition::Task(task)) => {
                let creation_action = decide_mcp_task_creation(task.status);
                match creation_action {
                    McpTaskCreationAction::SettleInlineCompleted
                    | McpTaskCreationAction::SettleInlineFailed => {
                        settle_inline_task(
                            InlineTaskTarget {
                                ctx: &self.ctx,
                                service: &service,
                                service_id: &args.service_id,
                                tool_name: &args.tool_name,
                                connect_timeout,
                                call_timeout,
                            },
                            &task,
                            creation_action,
                        )
                        .await
                    }
                    McpTaskCreationAction::RunInBackground
                    | McpTaskCreationAction::RunInBackgroundWithAttention => {
                        let promotion = McpTaskPromotion {
                            service_id: args.service_id,
                            tool_name: args.tool_name,
                            resolved_service: service,
                            connect_timeout,
                            initial_task: task,
                            ctx: self.ctx.clone(),
                        };
                        let already_background =
                            context.runtime().is_some_and(|scope| scope.background);
                        if !already_background {
                            if let Some(handoff) = mcp_task_handoff(context) {
                                match handoff.promote(promotion) {
                                    Ok(()) => return Ok(String::new()),
                                    Err(promotion) => {
                                        return run_inline_mcp_task(*promotion, context).await;
                                    }
                                }
                            }
                        }
                        run_inline_mcp_task(promotion, context).await
                    }
                }
            }
            Err(error) => Err(MetaToolError::structured(*error)),
        }
    }

    fn into_dyn_error(error: Self::Error) -> gents_loop::tool::ToolError {
        error.into_dispatch_error()
    }
}

impl CallToolTool {
    async fn preflight_arguments(
        &self,
        service_id: &str,
        endpoint: &str,
        tool_name: &str,
        arguments: &Map<String, Value>,
        node_did: Option<&str>,
    ) -> Result<McpToolRetryMetadata, Box<StructuredToolError>> {
        let service = super::shared::ResolvedMcpService {
            endpoint: endpoint.to_string(),
            send_node_did: node_did.is_some(),
        };
        let list_result = match self.ctx.list_tools(service_id, &service).await {
            Ok(result) => result,
            Err(error) => {
                return Err(Box::new(StructuredToolError::service_unavailable(
                    service_id,
                    tool_name,
                    format!("MCP catalog unavailable: {error:#}"),
                    true,
                )));
            }
        };

        let available_tools = list_result
            .tools
            .iter()
            .filter(|tool| self.ctx.is_tool_allowed(service_id, tool.name.as_ref()))
            .map(|tool| tool.name.to_string())
            .collect::<Vec<_>>();
        let Some(tool) = list_result.tools.iter().find(|tool| tool.name == tool_name) else {
            return Err(Box::new(StructuredToolError::tool_not_found(
                service_id,
                tool_name,
                available_tools,
            )));
        };

        validate_arguments_against_schema(service_id, tool_name, arguments, &tool.input_schema)?;

        Ok(McpToolRetryMetadata::from_annotations(
            tool.annotations.as_ref(),
        ))
    }
}

#[derive(Debug)]
enum CallDisposition {
    Complete(CallToolResult),
    Task(CreateTaskResult),
}

fn classify_call_response(
    service_id: &str,
    tool_name: &str,
    tasks_advertised: bool,
    response: CallToolResponse,
) -> Result<CallDisposition, Box<StructuredToolError>> {
    match (
        decide_mcp_call_response(tasks_advertised, McpCallResponseKind::of(&response)),
        response,
    ) {
        (McpCallResponseAction::DeliverResult, CallToolResponse::Complete(result)) => {
            Ok(CallDisposition::Complete(result))
        }
        (McpCallResponseAction::HandleTask, CallToolResponse::Task(task)) => {
            Ok(CallDisposition::Task(task))
        }
        (
            McpCallResponseAction::RejectInputRequiredUnsupported,
            CallToolResponse::InputRequired(input_required),
        ) => {
            let mut request_keys: Vec<&str> = input_required
                .input_requests
                .as_ref()
                .map(|requests| requests.keys().map(String::as_str).collect())
                .unwrap_or_default();
            request_keys.sort_unstable();
            let detail = if request_keys.is_empty() {
                String::new()
            } else {
                format!(" (requested inputs: {})", request_keys.join(", "))
            };
            Err(Box::new(
                StructuredToolError::unsupported_protocol_response(
                    service_id,
                    tool_name,
                    "mcp_input_required_unsupported",
                    format!(
                        "tool '{tool_name}' on service '{service_id}' returned MCP input_required{detail}, which this runtime does not yet support"
                    ),
                ),
            ))
        }
        (McpCallResponseAction::RejectUnsolicitedTask, CallToolResponse::Task(task)) => Err(
            Box::new(StructuredToolError::unsupported_protocol_response(
                service_id,
                tool_name,
                "mcp_unsolicited_task",
                format!(
                    "tool '{tool_name}' on service '{service_id}' returned unsolicited MCP task '{}' without client opt-in for '{TASKS_EXTENSION_ID}'",
                    task.task_id
                ),
            )),
        ),
        (action, response) => unreachable!(
            "decide_mcp_call_response returned {action:?} for {:?}",
            McpCallResponseKind::of(&response)
        ),
    }
}

fn normalize_arguments(
    service_id: &str,
    tool_name: &str,
    arguments: &Value,
) -> Result<Value, Box<StructuredToolError>> {
    match arguments {
        Value::Object(_) => Ok(arguments.clone()),
        other => Err(Box::new(StructuredToolError::invalid_tool_arguments(
            service_id,
            tool_name,
            "/arguments",
            format!(
                "call_tool.arguments must be a JSON object, got {}",
                json_type_name(other)
            ),
        ))),
    }
}

fn validate_arguments_against_schema(
    service_id: &str,
    tool_name: &str,
    arguments: &Map<String, Value>,
    schema: &Map<String, Value>,
) -> Result<(), Box<StructuredToolError>> {
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for raw_field in required {
            let Some(field) = raw_field.as_str() else {
                continue;
            };
            if !arguments.contains_key(field) {
                return Err(Box::new(StructuredToolError::invalid_tool_arguments(
                    service_id,
                    tool_name,
                    format!("/arguments/{field}"),
                    format!("missing required argument '{field}'"),
                )));
            }
        }
    }

    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return Ok(());
    };

    if schema.get("additionalProperties").and_then(Value::as_bool) == Some(false) {
        for field in arguments.keys() {
            if !properties.contains_key(field) {
                return Err(Box::new(StructuredToolError::invalid_tool_arguments(
                    service_id,
                    tool_name,
                    format!("/arguments/{field}"),
                    format!("unknown argument '{field}'"),
                )));
            }
        }
    }

    for (field, field_schema) in properties {
        let Some(value) = arguments.get(field) else {
            continue;
        };
        let Some(expected_types) = schema_types(field_schema) else {
            continue;
        };
        if expected_types
            .iter()
            .any(|expected| value_matches_schema_type(value, expected))
        {
            continue;
        }

        return Err(Box::new(StructuredToolError::invalid_tool_arguments(
            service_id,
            tool_name,
            format!("/arguments/{field}"),
            format!(
                "argument '{field}' must be {}, got {}",
                expected_types.join(" or "),
                json_type_name(value)
            ),
        )));
    }

    Ok(())
}

fn schema_types(schema: &Value) -> Option<Vec<String>> {
    match schema.get("type") {
        Some(Value::String(value)) => Some(vec![value.to_string()]),
        Some(Value::Array(values)) => {
            let types = values
                .iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect::<Vec<_>>();
            (!types.is_empty()).then_some(types)
        }
        _ => None,
    }
}

fn value_matches_schema_type(value: &Value, expected: &str) -> bool {
    match expected {
        "array" => value.is_array(),
        "boolean" => value.is_boolean(),
        "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
        "null" => value.is_null(),
        "number" => value.is_number(),
        "object" => value.is_object(),
        "string" => value.is_string(),
        _ => true,
    }
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Array(_) => "array",
        Value::Bool(_) => "boolean",
        Value::Null => "null",
        Value::Number(number) if number.is_i64() || number.is_u64() => "integer",
        Value::Number(_) => "number",
        Value::Object(_) => "object",
        Value::String(_) => "string",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use serde_json::json;

    use crate::mcp::health::{HealthStatus, ServiceHealth, ServiceHealthMap};
    use crate::mcp::pool::McpPool;
    use gents_lean_vocab::families::contracts_tool_preflight as preflight;

    #[test]
    fn runtime_call_identity_comes_from_the_tool_envelope() {
        fn context(
            request_id: Option<&str>,
            agent_did: Option<&str>,
        ) -> gents_loop::tool::ToolCallEnvelope {
            gents_loop::tool::ToolCallEnvelope::new(Some(
                gents_loop::tool_call_lifecycle::runtime::CurrentToolRuntimeContext {
                    deadline_at: None,
                    cancellation_token: nuclei::sync::CancellationToken::new(),
                    workspace_cwd: None,
                    session_id: None,
                    live_output: None,
                    background: false,
                    correlation: None,
                    source_fields: Default::default(),
                    requester_did: None,
                    node_did: None,
                    agent_did: agent_did.map(str::to_owned),
                    request_id: request_id.map(str::to_owned),
                },
            ))
        }

        assert_eq!(
            call_identity(&context(Some(" request-1 "), Some(" did:key:agent "))),
            Some(McpCallIdentity {
                request_id: "request-1".to_string(),
                agent_did: "did:key:agent".to_string(),
            })
        );
        assert_eq!(call_identity(&context(Some("request-1"), None)), None);
        assert_eq!(
            call_identity(&context(Some(" "), Some("did:key:agent"))),
            None
        );
    }

    fn search_schema() -> Map<String, Value> {
        json!({
            "type": "object",
            "properties": {
                "query": { "type": "string" },
                "limit": { "type": "integer" }
            },
            "required": ["query"]
        })
        .as_object()
        .expect("object schema")
        .clone()
    }

    #[nuclei::test]
    async fn generated_tool_preflight_cases_match_health_and_schema_gates() {
        for case in gents_lean_vocab::families::contracts_tool_preflight::cases::<String, String>()
        {
            let (decision, failure_class) = actual_preflight_contract(&case.input).await;
            case.check(preflight::ToolPreflightOutput {
                decision,
                failure_class,
            });
        }
    }

    async fn actual_preflight_contract(
        case: &preflight::ToolPreflightInput<String, String>,
    ) -> (String, Option<String>) {
        let health_map = ServiceHealthMap::new();
        health_map
            .set_for_test(
                "x-data",
                ServiceHealth {
                    status: rust_health_status(&case.health),
                    last_seen: Utc::now(),
                    last_error: (case.health == "unreachable")
                        .then(|| "probe timed out".to_string()),
                },
            )
            .await;

        if enforce_health_gate(&health_map, "x-data").await.is_err() {
            return ("block".to_string(), Some("serviceUnavailable".to_string()));
        }

        match case.schema_status.as_str() {
            "unchecked" => ("dispatch".to_string(), None),
            "valid" => {
                let arguments = json!({ "query": "amy", "limit": 5 })
                    .as_object()
                    .expect("arguments")
                    .clone();
                let result = validate_arguments_against_schema(
                    "x-data",
                    "search_bookmarks",
                    &arguments,
                    &search_schema(),
                );
                assert!(
                    result.is_ok(),
                    "{} should pass schema validation",
                    case.name
                );
                ("dispatch".to_string(), None)
            }
            "invalid" => {
                let arguments = json!({ "limit": 5 })
                    .as_object()
                    .expect("arguments")
                    .clone();
                let error = validate_arguments_against_schema(
                    "x-data",
                    "search_bookmarks",
                    &arguments,
                    &search_schema(),
                )
                .expect_err("generated invalid-schema case should fail validation");
                assert_eq!(error.failure_class, "invalid_tool_arguments");
                ("block".to_string(), Some("argumentInvalid".to_string()))
            }
            other => panic!("unknown Lean schema status {other:?}"),
        }
    }

    fn rust_health_status(value: &str) -> HealthStatus {
        match value {
            "healthy" => HealthStatus::Healthy,
            "stale" => HealthStatus::Stale,
            "unreachable" => HealthStatus::Unreachable,
            other => panic!("unknown Lean health status {other:?}"),
        }
    }

    #[nuclei::test]
    async fn disallowed_service_returns_before_argument_validation() {
        let (db, _runtime) = super::super::tests::test_node().await;
        let node = db.node.clone();
        let node_did = node.node_identity_did().unwrap().to_owned();
        let tool = CallToolTool::new(MetaToolContext {
            configuration: gents_inference::resolved::ResolvedConfiguration::Static,
            actor: identity::Did::new(&node_did).unwrap(),
            node,
            mcp_pool: McpPool::new(),
            health: ServiceHealthMap::new(),
            local_hostname: "studio-1".to_string(),
            local_subnet: None,
            node_did,
            allowed_mcp_service_ids: vec!["x-data".to_string()],
            remote_tools: super::super::tests::remote_selection(&["x-data"], &["search_posts"]),
        });

        let error = tool
            .call(
                CallToolArgs {
                    service_id: "observability-mcp".to_string(),
                    tool_name: "query_metrics".to_string(),
                    arguments: json!("not an object"),
                },
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .expect_err("disallowed service should return a typed failure");
        let value: Value = serde_json::from_str(&error.to_string()).expect("structured json");

        assert_eq!(value["ok"], false);
        assert_eq!(value["failure_class"], "tool_not_allowed");
        assert_eq!(value["path"], "/service_id");
        assert_eq!(value["retryable"], false);
        assert_eq!(value["service_id"], "observability-mcp");
        assert_eq!(value["tool_name"], "query_metrics");
        assert_eq!(value["allowed_mcp_service_ids"], json!(["x-data"]));
    }

    #[test]
    fn rejects_missing_required_field_from_mcp_schema() {
        let arguments = json!({}).as_object().expect("arguments").clone();
        let error = validate_arguments_against_schema(
            "x-data",
            "search_bookmarks",
            &arguments,
            &search_schema(),
        )
        .expect_err("missing query should fail");

        assert_eq!(error.failure_class, "invalid_tool_arguments");
        assert_eq!(error.path, "/arguments/query");
        assert!(error.retryable);
        assert_eq!(error.service_id, "x-data");
        assert_eq!(error.tool_name, "search_bookmarks");
    }

    #[test]
    fn rejects_non_object_arguments_before_mcp_call() {
        let error = normalize_arguments("x-data", "search_bookmarks", &json!("query=amy"))
            .expect_err("plain string arguments should fail");

        assert_eq!(error.failure_class, "invalid_tool_arguments");
        assert_eq!(error.path, "/arguments");
        assert!(error.message.contains("must be a JSON object"));
    }

    #[test]
    fn rejects_obvious_schema_type_mismatch() {
        let arguments = json!({ "query": "amy", "limit": "5" })
            .as_object()
            .expect("arguments")
            .clone();
        let error = validate_arguments_against_schema(
            "x-data",
            "search_bookmarks",
            &arguments,
            &search_schema(),
        )
        .expect_err("string limit should fail");

        assert_eq!(error.failure_class, "invalid_tool_arguments");
        assert_eq!(error.path, "/arguments/limit");
        assert!(error.message.contains("integer"));
    }

    #[test]
    fn rejects_unknown_arguments_when_schema_disallows_additional_properties() {
        let schema = json!({
            "type": "object",
            "properties": {
                "repo_name": { "type": "string" },
                "top_n": { "type": "integer" }
            },
            "additionalProperties": false
        })
        .as_object()
        .expect("object schema")
        .clone();
        let arguments = json!({ "limit": 2 })
            .as_object()
            .expect("arguments")
            .clone();
        let error = validate_arguments_against_schema(
            "coding-session-store",
            "coding_overview",
            &arguments,
            &schema,
        )
        .expect_err("unknown field should fail");

        assert_eq!(error.failure_class, "invalid_tool_arguments");
        assert_eq!(error.path, "/arguments/limit");
        assert!(error.message.contains("unknown argument"));
    }

    #[test]
    fn oversized_mcp_result_is_capped_and_truncation_is_signalled() {
        use gents_loop::truncation::{truncate_text, TruncationLimits, TruncationMode};

        let big_line = "x".repeat(200);
        let lines: Vec<String> = (0..500).map(|_| big_line.clone()).collect();
        let big_text = lines.join("\n");

        let limits = TruncationLimits {
            max_bytes: CALL_TOOL_MAX_BYTES,
            max_lines: CALL_TOOL_MAX_LINES,
        };
        let (capped, _trigger, was_truncated) =
            truncate_text(&big_text, TruncationMode::Head, &limits);

        assert!(was_truncated, "oversized result must be truncated");
        assert!(
            capped.len() < big_text.len(),
            "capped output must be smaller than original: capped={}, original={}",
            capped.len(),
            big_text.len()
        );
        assert!(
            capped.len() < CALL_TOOL_MAX_BYTES * 2,
            "capped output should be near the cap, got {}",
            capped.len()
        );
        assert!(
            capped.contains("[Showing lines"),
            "honest truncation marker must be present: {capped}"
        );
        assert!(
            capped.contains("bytes total"),
            "total byte count must be reported: {capped}"
        );
    }

    #[test]
    fn unwrap_complete_response_fails_closed_for_input_required_and_unsolicited_task() {
        use gents_protocol::mcp::{CreateTaskResult, InputRequiredResult, TaskStatus};

        let mut input_requests = Map::new();
        input_requests.insert(
            "confirm".to_owned(),
            json!({ "method": "elicitation/create" }),
        );
        let mrtr_err = classify_call_response(
            "wrasse",
            "approve_deploy",
            true,
            CallToolResponse::InputRequired(InputRequiredResult {
                result_type: "input_required".to_owned(),
                input_requests: Some(input_requests),
                request_state: Some("secret-opaque-state-token".to_owned()),
                meta: None,
            }),
        )
        .expect_err("input_required must fail closed");
        assert_eq!(mrtr_err.failure_class, "mcp_input_required_unsupported");
        assert!(mrtr_err.message.contains("confirm"), "{}", mrtr_err.message);
        assert!(
            !mrtr_err.message.contains("secret-opaque-state-token"),
            "opaque requestState must not be echoed to the model: {}",
            mrtr_err.message
        );

        let task_err = classify_call_response(
            "wrasse",
            "approve_deploy",
            false,
            CallToolResponse::Task(CreateTaskResult {
                result_type: "task".to_owned(),
                task_id: "task-77".to_owned(),
                status: TaskStatus::Working,
                status_message: None,
                created_at: "2026-07-28T10:00:00Z".to_owned(),
                last_updated_at: "2026-07-28T10:00:00Z".to_owned(),
                ttl_ms: None,
                poll_interval_ms: Some(1000),
                input_requests: None,
                result: None,
                error: None,
                meta: None,
            }),
        )
        .expect_err("unsolicited task must fail closed");
        assert_eq!(task_err.failure_class, "mcp_unsolicited_task");
        assert!(task_err.message.contains("task-77"), "{}", task_err.message);
        assert!(
            task_err.message.contains(TASKS_EXTENSION_ID),
            "{}",
            task_err.message
        );

        let handled = classify_call_response(
            "wrasse",
            "approve_deploy",
            true,
            CallToolResponse::Task(CreateTaskResult {
                result_type: "task".to_owned(),
                task_id: "task-88".to_owned(),
                status: TaskStatus::Working,
                status_message: None,
                created_at: "2026-07-28T10:00:00Z".to_owned(),
                last_updated_at: "2026-07-28T10:00:00Z".to_owned(),
                ttl_ms: None,
                poll_interval_ms: Some(1000),
                input_requests: None,
                result: None,
                error: None,
                meta: None,
            }),
        )
        .expect("advertised task must be handled");
        assert!(matches!(handled, CallDisposition::Task(task) if task.task_id == "task-88"));
    }
}
