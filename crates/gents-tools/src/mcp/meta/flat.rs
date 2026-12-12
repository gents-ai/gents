use super::{CallToolArgs, CallToolTool, MetaToolContext};
use gents_documents::{RemoteToolStyle, RemoteTools};
use gents_loop::tool::{BoxFuture, Tool, ToolDefinition, ToolDyn, ToolError};

pub fn flat_tool_name(service: &str, tool: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update((service.len() as u64).to_be_bytes());
    hash.update(service.as_bytes());
    hash.update(tool.as_bytes());
    format!("mcp_{:x}", hash.finalize())[..64].to_string()
}

pub fn selected_remote_identity(
    name: &str,
    args: &str,
    remote: &RemoteTools,
) -> Option<(String, String)> {
    if let Some(identity) = super::selected_tool_identity(name, args) {
        return Some(identity);
    }
    let mut matches = remote
        .services
        .iter()
        .filter(|service| service.style == RemoteToolStyle::Flat)
        .flat_map(|service| service.tool_names.iter().map(move |tool| (service, tool)))
        .filter(|(service, tool)| flat_tool_name(&service.mcp_service_id, tool) == name);
    let (service, tool) = matches.next()?;
    matches
        .next()
        .is_none()
        .then(|| (service.mcp_service_id.clone(), tool.clone()))
}

pub(crate) fn presented_tool_names(remote: &RemoteTools, allowed: &[String]) -> Vec<String> {
    let mut names = Vec::new();
    let mut discovery = false;
    for service in &remote.services {
        let Some(service) = remote.selected_service(&service.mcp_service_id, allowed) else {
            continue;
        };
        match service.style {
            RemoteToolStyle::Discovery => discovery = true,
            RemoteToolStyle::Flat => names.extend(
                service
                    .tool_names
                    .iter()
                    .map(|tool| flat_tool_name(&service.mcp_service_id, tool)),
            ),
        }
    }
    if discovery {
        names.extend(
            gents_protocol::tool_names::META_TOOL_NAMES
                .iter()
                .map(|name| name.to_string()),
        );
    }
    names
}

fn definition(name: String, service: &str, tool: &gents_protocol::mcp::Tool) -> ToolDefinition {
    ToolDefinition {
        name,
        description: format!(
            "{} (service {}, tool {})",
            tool.description.as_deref().unwrap_or_default(),
            service,
            tool.name
        ),
        parameters: serde_json::Value::Object(tool.input_schema.clone()),
    }
}

pub(super) struct FlatRemoteTool {
    pub(super) name: String,
    pub(super) service_id: String,
    pub(super) tool_name: String,
    pub(super) context: MetaToolContext,
}

impl FlatRemoteTool {
    async fn catalog(
        &self,
    ) -> anyhow::Result<std::sync::Arc<gents_protocol::mcp::ListToolsResult>> {
        let ctx = &self.context;
        let service = super::shared::lookup_service(ctx, &self.service_id).await?;
        if let Some(catalog) = ctx
            .mcp_pool
            .flat_catalog(
                &self.service_id,
                &service.endpoint,
                service.outbound_node_did(ctx),
            )
            .await
        {
            return Ok(catalog);
        }
        super::shared::enforce_health_gate(&ctx.health, &self.service_id).await?;
        ctx.list_tools(&self.service_id, &service)
            .await
            .map(std::sync::Arc::new)
    }
}

impl ToolDyn for FlatRemoteTool {
    fn hidden(&self) -> bool {
        false
    }
    fn name(&self) -> String {
        self.name.clone()
    }
    fn definition<'a>(&'a self, prompt: String) -> BoxFuture<'a, ToolDefinition> {
        Box::pin(async move {
            self.definition_for(prompt, &gents_loop::tool::ToolCallEnvelope::default())
                .await
        })
    }
    fn definition_for<'a>(
        &'a self,
        _prompt: String,
        context: &'a gents_loop::tool::ToolCallEnvelope,
    ) -> BoxFuture<'a, ToolDefinition> {
        Box::pin(async move {
            let group = context
                .definition_group::<nuclei::sync::OnceCell<_>>(&self.service_id)
                .await;
            let catalog = group.get_or_init(|| async {
                match self.catalog().await {
                    Ok(catalog) => Some(catalog),
                    Err(error) => {
                        tracing::warn!(service_id = %self.service_id, %error, "flat MCP catalog refresh failed");
                        None
                    }
                }
            }).await;
            if let Some(tool) = catalog.as_ref().and_then(|catalog| {
                catalog
                    .tools
                    .iter()
                    .find(|tool| tool.name == self.tool_name)
            }) {
                return definition(self.name(), &self.service_id, tool);
            }
            ToolDefinition {
                name: self.name(),
                description: format!(
                    "{} on {} is currently unavailable. Do not call it.",
                    self.tool_name, self.service_id
                ),
                parameters: serde_json::json!({"type":"object", "properties":{}, "additionalProperties":false}),
            }
        })
    }
    fn call<'a>(
        &'a self,
        args: String,
        context: &'a gents_loop::tool::ToolCallEnvelope,
    ) -> BoxFuture<'a, Result<String, ToolError>> {
        Box::pin(async move {
            let arguments = gents_loop::tool::parse_tool_args(&args)?;
            Tool::call(
                &CallToolTool::new(self.context.clone()),
                CallToolArgs {
                    service_id: self.service_id.clone(),
                    tool_name: self.tool_name.clone(),
                    arguments,
                },
                context,
            )
            .await
            .map_err(CallToolTool::into_dyn_error)
        })
    }

    fn admit(
        &self,
        args: &str,
        context: &gents_loop::tool::ToolCallEnvelope,
    ) -> Result<(), ToolError> {
        let Ok(arguments) = gents_loop::tool::parse_tool_args::<serde_json::Value>(args) else {
            return Ok(());
        };
        Tool::admit(
            &CallToolTool::new(self.context.clone()),
            &CallToolArgs {
                service_id: self.service_id.clone(),
                tool_name: self.tool_name.clone(),
                arguments,
            },
            context,
        )
        .map_err(CallToolTool::into_dyn_error)
    }
}
