mod call;
mod describe;
mod discover;
mod flat;
mod shared;
pub mod task;
pub(crate) use flat::presented_tool_names;
pub use flat::selected_remote_identity;
pub(crate) use gents_session::mcp::flat_tool_name;
#[cfg(test)]
mod native_policy_tests;
#[cfg(test)]
pub(crate) mod tests;

pub use call::selected_tool_identity;
pub use call::{CallToolArgs, CallToolTool, CALL_TOOL_NAME};
pub use describe::{DescribeToolArgs, DescribeToolTool};
pub use discover::{DiscoverToolsArgs, DiscoverToolsTool};
pub use shared::{MetaToolContext, MetaToolError};
pub use task::{
    cancel_remote_task_best_effort, effective_task_deadline, mcp_input_question_title,
    run_mcp_task_poll_loop, with_mcp_task_background_binding, with_mcp_task_handoff,
    withdraw_open_mcp_question, withdraw_recovered_mcp_question, McpTaskAttentionContext,
    McpTaskBackgroundBinding, McpTaskHandoff, McpTaskPromotion, MCP_TASK_CANCEL_TIMEOUT,
};

pub async fn build_meta_tools(
    mut ctx: MetaToolContext,
) -> anyhow::Result<Vec<Box<dyn gents_loop::tool::ToolDyn>>> {
    ctx.mcp_pool = ctx.mcp_pool.for_agent(ctx.actor.as_str());
    let mut tools: Vec<Box<dyn gents_loop::tool::ToolDyn>> = Vec::new();
    let mut discovery = false;
    for selection in &ctx.remote_tools.services {
        let Some(selection) = ctx.service_selection(&selection.mcp_service_id) else {
            continue;
        };
        if selection.style == gents_documents::RemoteToolStyle::Discovery {
            discovery = true;
            continue;
        }
        let catalog = async {
            shared::enforce_health_gate(&ctx.health, &selection.mcp_service_id).await?;
            let service = shared::lookup_service(&ctx, &selection.mcp_service_id).await?;
            ctx.list_tools(&selection.mcp_service_id, &service).await
        }
        .await;
        let catalog = match catalog {
            Ok(catalog) => catalog,
            Err(error)
                if !selection.required
                    && !gents_store::config_client::is_transient_store_failure_in(
                        error.as_ref(),
                    ) =>
            {
                tracing::warn!(service_id = %selection.mcp_service_id, error = %error, "optional flat MCP catalog unavailable");
                continue;
            }
            Err(error) => return Err(error),
        };
        for tool in catalog.tools {
            if !ctx.is_tool_allowed(&selection.mcp_service_id, tool.name.as_ref()) {
                continue;
            }
            let name = flat_tool_name(&selection.mcp_service_id, tool.name.as_ref());
            anyhow::ensure!(
                !tools.iter().any(|tool| tool.name() == name),
                "duplicate flat MCP tool {name}"
            );
            tools.push(Box::new(flat::FlatRemoteTool {
                name,
                service_id: selection.mcp_service_id.clone(),
                tool_name: tool.name.to_string(),
                context: ctx.clone(),
            }));
        }
    }
    if discovery {
        tools.push(Box::new(DiscoverToolsTool::new(ctx.clone())));
        tools.push(Box::new(DescribeToolTool::new(ctx.clone())));
        tools.push(Box::new(CallToolTool::new(ctx)));
    }
    Ok(tools)
}
