use std::sync::Arc;

use anyhow::anyhow;
use defra_node::Node as EmbeddedNode;
use serde::Serialize;

use crate::mcp::health::{HealthStatus, ServiceHealth, ServiceHealthMap};
use crate::mcp::pool::McpPool;
use gents_loop::tool_call_lifecycle::FailureClass;

#[derive(Clone)]
pub struct MetaToolContext {
    pub actor: identity::Did,
    pub node: Arc<EmbeddedNode>,
    pub mcp_pool: McpPool,
    pub health: ServiceHealthMap,
    pub local_hostname: String,
    pub local_subnet: Option<String>,
    pub node_did: String,
    pub allowed_mcp_service_ids: Vec<String>,
    pub remote_tools: gents_documents::RemoteTools,
    pub configuration: gents_inference::resolved::ResolvedConfiguration,
}

impl MetaToolContext {
    pub(super) fn service_selection(
        &self,
        service_id: &str,
    ) -> Option<&gents_documents::RemoteServiceTools> {
        self.remote_tools
            .selected_service(service_id, &self.allowed_mcp_service_ids)
    }

    pub(super) fn is_tool_allowed(&self, service_id: &str, tool_name: &str) -> bool {
        self.service_selection(service_id)
            .is_some_and(|service| service.tool_names.iter().any(|name| name == tool_name))
    }

    pub(super) async fn list_tools(
        &self,
        service_id: &str,
        service: &ResolvedMcpService,
    ) -> anyhow::Result<gents_protocol::mcp::ListToolsResult> {
        let selection = self
            .service_selection(service_id)
            .ok_or_else(|| anyhow!("MCP service is not selected"))?;
        let current = lookup_service(self, service_id).await?;
        anyhow::ensure!(
            current == *service,
            "MCP service route changed before discovery"
        );
        let connect = timeout(
            selection.connect_timeout_secs,
            crate::mcp::pool::MCP_CONNECT_TIMEOUT_SECS,
        )?;
        let discovery = timeout(
            selection.discovery_timeout_secs,
            crate::mcp::pool::MCP_LIST_TOOLS_TIMEOUT_SECS,
        )?;
        nuclei::time::timeout(
            discovery,
            self.mcp_pool.list_tools_with_limits(
                service_id,
                &service.endpoint,
                outbound_node_did(service, self),
                connect,
                discovery,
            ),
        )
        .await
        .map_err(|_| {
            anyhow!(
                "MCP discovery on '{service_id}' timed out after {}s",
                discovery.as_secs()
            )
        })?
    }

    pub(super) fn blocked_service_error(
        &self,
        service_id: &str,
        tool_name: &str,
    ) -> Option<StructuredToolError> {
        (!self.is_tool_allowed(service_id, tool_name)).then(|| {
            StructuredToolError::tool_not_allowed(
                service_id,
                tool_name,
                self.allowed_mcp_service_ids.clone(),
            )
        })
    }
}

#[derive(Debug)]
pub struct MetaToolError(MetaToolErrorKind);

#[derive(Debug)]
enum MetaToolErrorKind {
    Other(anyhow::Error),
    Structured(Box<StructuredToolError>),
}

impl MetaToolError {
    pub(super) fn structured(error: StructuredToolError) -> Self {
        Self(MetaToolErrorKind::Structured(Box::new(error)))
    }

    pub(super) fn into_dispatch_error(self) -> gents_loop::tool::ToolError {
        match self.0 {
            MetaToolErrorKind::Structured(error) => gents_loop::tool::ToolError::ReportedFailure {
                class: error.lifecycle_failure_class(),
                text: error.to_result_text(),
            },
            MetaToolErrorKind::Other(error) => gents_loop::tool::ToolError::ToolCallError(
                Box::new(MetaToolError(MetaToolErrorKind::Other(error))),
            ),
        }
    }
}

impl std::fmt::Display for MetaToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            MetaToolErrorKind::Other(error) => write!(f, "{error:#}"),
            MetaToolErrorKind::Structured(error) => f.write_str(&error.to_result_text()),
        }
    }
}

impl std::error::Error for MetaToolError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.0 {
            MetaToolErrorKind::Other(error) => Some(error.root_cause()),
            MetaToolErrorKind::Structured(_) => None,
        }
    }
}

impl From<anyhow::Error> for MetaToolError {
    fn from(error: anyhow::Error) -> Self {
        Self(MetaToolErrorKind::Other(error))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(super) struct StructuredToolError {
    pub(super) ok: bool,
    pub(super) failure_class: &'static str,
    pub(super) path: String,
    pub(super) message: String,
    pub(super) retryable: bool,
    pub(super) service_id: String,
    pub(super) tool_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) requested_tool_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) available_tools: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) allowed_mcp_service_ids: Option<Vec<String>>,
}

impl StructuredToolError {
    fn lifecycle_failure_class(&self) -> FailureClass {
        match self.failure_class {
            "invalid_tool_arguments" | "invalid_json_arguments" | "arguments_not_object" => {
                FailureClass::ArgumentInvalid
            }
            "tool_not_allowed" => FailureClass::PolicyDenied,
            "service_unavailable"
            | "tool_not_found"
            | "resource_not_found"
            | "service_schema_drift" => FailureClass::ServiceUnavailable,
            "tool_timeout"
            | "deadline_or_inference_failure"
            | "mcp_input_required_unsupported"
            | "mcp_unsolicited_task"
            | "mcp_task_invalid_result"
            | "mcp_task_id_mismatch"
            | "mcp_task_unexpected_status" => FailureClass::External,
            _ => FailureClass::ToolReturnedError,
        }
    }

    pub(super) fn invalid_tool_arguments(
        service_id: &str,
        tool_name: &str,
        path: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            ok: false,
            failure_class: "invalid_tool_arguments",
            path: path.into(),
            message: message.into(),
            retryable: true,
            service_id: service_id.to_string(),
            tool_name: tool_name.to_string(),
            requested_tool_name: None,
            available_tools: None,
            allowed_mcp_service_ids: None,
        }
    }

    pub(super) fn tool_not_found(
        service_id: &str,
        tool_name: &str,
        available_tools: Vec<String>,
    ) -> Self {
        Self {
            ok: false,
            failure_class: "tool_not_found",
            path: "/tool_name".to_string(),
            message: format!("tool '{tool_name}' was not found on service '{service_id}'"),
            retryable: true,
            service_id: service_id.to_string(),
            tool_name: tool_name.to_string(),
            requested_tool_name: None,
            available_tools: Some(available_tools),
            allowed_mcp_service_ids: None,
        }
    }

    pub(super) fn describe_tool_not_found(
        service_id: &str,
        requested_tool_name: &str,
        available_tools: Vec<String>,
    ) -> Self {
        let alternatives = if available_tools.is_empty() {
            "no tools are currently advertised".to_string()
        } else {
            format!("available tools: {}", available_tools.join(", "))
        };

        Self {
            ok: false,
            failure_class: "tool_not_found",
            path: "/tool_name".to_string(),
            message: format!(
                "tool '{requested_tool_name}' was not found on service '{service_id}'; {alternatives}"
            ),
            retryable: true,
            service_id: service_id.to_string(),
            tool_name: requested_tool_name.to_string(),
            requested_tool_name: Some(requested_tool_name.to_string()),
            available_tools: Some(available_tools),
            allowed_mcp_service_ids: None,
        }
    }

    pub(super) fn service_unavailable(
        service_id: &str,
        requested_tool_name: &str,
        message: impl Into<String>,
        retryable: bool,
    ) -> Self {
        Self {
            ok: false,
            failure_class: "service_unavailable",
            path: "/service_id".to_string(),
            message: message.into(),
            retryable,
            service_id: service_id.to_string(),
            tool_name: requested_tool_name.to_string(),
            requested_tool_name: Some(requested_tool_name.to_string()),
            available_tools: None,
            allowed_mcp_service_ids: None,
        }
    }

    pub(super) fn tool_not_allowed(
        service_id: &str,
        requested_tool_name: &str,
        allowed_mcp_service_ids: Vec<String>,
    ) -> Self {
        Self {
            ok: false,
            failure_class: "tool_not_allowed",
            path: "/service_id".to_string(),
            message: format!(
                "tool '{requested_tool_name}' on service '{service_id}' is not selected for this agent; allowed services: {}",
                allowed_mcp_service_ids.join(", ")
            ),
            retryable: false,
            service_id: service_id.to_string(),
            tool_name: requested_tool_name.to_string(),
            requested_tool_name: Some(requested_tool_name.to_string()),
            available_tools: None,
            allowed_mcp_service_ids: Some(allowed_mcp_service_ids),
        }
    }

    pub(super) fn unsupported_protocol_response(
        service_id: &str,
        tool_name: &str,
        failure_class: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            ok: false,
            failure_class,
            path: "/resultType".to_string(),
            message: message.into(),
            retryable: false,
            service_id: service_id.to_string(),
            tool_name: tool_name.to_string(),
            requested_tool_name: None,
            available_tools: None,
            allowed_mcp_service_ids: None,
        }
    }

    pub(super) fn to_result_text(&self) -> String {
        gents_session::session::output_render::render(
            self,
            &[
                "message",
                "available_tools",
                "allowed_mcp_service_ids",
                "retryable",
                "ok",
                "failure_class",
                "path",
                "service_id",
                "tool_name",
            ],
        )
        .expect("MCP error fields serialize")
    }
}

pub(super) use crate::mcp::registry::{resolve_mcp_service as resolve_service, ResolvedMcpService};

pub(super) fn outbound_node_did<'a>(
    service: &ResolvedMcpService,
    ctx: &'a MetaToolContext,
) -> Option<&'a str> {
    service.send_node_did.then_some(ctx.node_did.as_str())
}

pub(super) async fn lookup_service(
    ctx: &MetaToolContext,
    service_id: &str,
) -> anyhow::Result<ResolvedMcpService> {
    anyhow::ensure!(
        ctx.service_selection(service_id).is_some(),
        "MCP service is not selected"
    );
    let access =
        gents_store::config_client::ConfigAccess::local_as(ctx.node.clone(), ctx.actor.clone());
    let entry = access.transact_readonly("mcp.authorize_service", |txn| {
        Box::pin(async move {
            if let gents_inference::resolved::ResolvedConfiguration::Documents(selection) = &ctx.configuration {
                anyhow::ensure!(
                    selection.actor == ctx.actor && Arc::ptr_eq(&selection.node, &ctx.node),
                    "MCP configuration actor does not match the selected agent"
                );
                let documents = &selection.documents;
                let chain_doc = |target: gents_store::collection::Collection| -> anyhow::Result<&gents_inference::resolved::SelectedConfigurationDocument> {
                    let mut matches = documents.iter().filter(|doc| doc.collection == target);
                    let doc = matches
                        .next()
                        .ok_or_else(|| anyhow::anyhow!("MCP configuration chain is unavailable"))?;
                    anyhow::ensure!(
                        matches.next().is_none() && !doc.doc_id.is_empty(),
                        "MCP configuration chain is invalid"
                    );
                    Ok(doc)
                };
                let mut rows = Vec::with_capacity(3);
                for collection in [
                    gents_store::collection::Collection::Agent,
                    gents_store::collection::Collection::AgentContext,
                    gents_store::collection::Collection::Tools,
                ] {
                    let document = chain_doc(collection)?;
                    macro_rules! read {
                        ($view:expr) => {
                            txn.read_view(&$view).await?.into_iter()
                                .map(serde_json::to_value)
                                .collect::<std::result::Result<Vec<_>, _>>()?
                        };
                    }
                    let values = match collection {
                        gents_store::collection::Collection::Agent => read!(
                            gents_documents::views::agents::AgentList::new(&ctx.node_did)
                                .doc_ids(vec![document.doc_id.clone()])
                        ),
                        gents_store::collection::Collection::AgentContext => read!(
                            gents_documents::views::config::AgentContextList::new(&ctx.node_did)
                                .doc_ids(vec![document.doc_id.clone()])
                        ),
                        gents_store::collection::Collection::Tools => read!(
                            gents_documents::views::config::ToolsList::new(&ctx.node_did)
                                .doc_ids(vec![document.doc_id.clone()])
                        ),
                        _ => unreachable!("MCP configuration chain collections are fixed"),
                    };
                    anyhow::ensure!(matches!(values.as_slice(), [row] if row["_docID"].as_str() == Some(document.doc_id.as_str())), "MCP configuration is unavailable");
                    rows.push(values[0].clone());
                }
                let [agent, context, tools] = rows.as_slice() else { unreachable!() };
                anyhow::ensure!(
                    agent["node_did"].as_str() == Some(ctx.node_did.as_str())
                        && context["node_did"].as_str() == Some(ctx.node_did.as_str())
                        && tools["node_did"].as_str() == Some(ctx.node_did.as_str())
                        && agent["agent_did"].as_str() == Some(ctx.actor.as_str())
                        && agent["context_id"].as_str().is_some()
                        && agent["context_id"] == context["context_id"]
                        && context["tools_id"].as_str().is_some()
                        && context["tools_id"] == tools["tools_id"],
                    "MCP configuration was rebound"
                );
                let remote: gents_documents::RemoteTools = if tools["remote"].is_null() {
                    Default::default()
                } else {
                    serde_json::from_value(tools["remote"].clone())?
                };
                anyhow::ensure!(remote == ctx.remote_tools, "MCP tool selection changed");
            }
            let services = txn.read_configuration_view(&ctx.node_did, &gents_documents::views::mcp::ServiceInventory {
                node_did: &ctx.node_did,
                service_id: Some(service_id),
                enabled_only: true,
            }).await?
                .into_iter().map(|row| row.config).collect::<Vec<_>>();
            crate::mcp::registry::validate_services(&services, &ctx.node_did)?;
            Ok::<_, anyhow::Error>(services)
        })
    }).await?
    .into_iter()
    .next()
    .ok_or_else(|| anyhow!("service '{service_id}' is not configured or enabled for this node"))?;
    resolve_service(&entry, &ctx.local_hostname, ctx.local_subnet.as_deref())
}

pub(super) fn extract_text(result: &gents_protocol::mcp::CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|c| c.as_text())
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_elapsed(last_seen: chrono::DateTime<chrono::Utc>) -> String {
    let seconds = chrono::Utc::now()
        .signed_duration_since(last_seen)
        .num_seconds()
        .max(0);

    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3600 {
        format!("{}m", seconds / 60)
    } else if seconds < 86_400 {
        format!("{}h", seconds / 3600)
    } else {
        format!("{}d", seconds / 86_400)
    }
}

pub(super) fn format_health_status(health: Option<&ServiceHealth>) -> String {
    match health {
        Some(health) => match (&health.status, &health.last_error) {
            (HealthStatus::Unreachable, Some(error)) => format!(
                "{} (last seen {} ago, error: {})",
                health.status,
                format_elapsed(health.last_seen),
                error
            ),
            _ => format!(
                "{} (last seen {} ago)",
                health.status,
                format_elapsed(health.last_seen)
            ),
        },
        None => "unknown (awaiting first health check)".to_string(),
    }
}

pub(super) async fn enforce_health_gate(
    health_map: &ServiceHealthMap,
    service_id: &str,
) -> anyhow::Result<Option<ServiceHealth>> {
    let health = health_map.get(service_id).await;
    if let Some(health) = &health {
        match health.status {
            HealthStatus::Unreachable => {
                let suffix = health
                    .last_error
                    .as_deref()
                    .map(|error| format!(" (last error: {error})"))
                    .unwrap_or_default();
                anyhow::bail!("service '{service_id}' is currently unreachable{suffix}");
            }
            HealthStatus::Stale => {
                tracing::warn!(
                    service_id = %service_id,
                    last_seen = %health.last_seen,
                    "service heartbeat is stale; attempting tool request anyway"
                );
            }
            HealthStatus::Healthy => {}
        }
    }

    Ok(health)
}

pub(super) fn timeout(value: Option<i64>, default: u64) -> anyhow::Result<std::time::Duration> {
    let seconds = value.map(u64::try_from).transpose()?.unwrap_or(default);
    anyhow::ensure!(seconds > 0, "MCP timeout must be positive");
    Ok(std::time::Duration::from_secs(seconds))
}
