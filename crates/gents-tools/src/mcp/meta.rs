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

/// Lean `MCPHealth.Recovery.Listing`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(serde::Deserialize), serde(rename_all = "snake_case"))]
enum Listing {
    Listed,
    Unconfigured,
    Unavailable,
    StoreUnavailable,
}

/// Lean `MCPHealth.Recovery.Presentation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(serde::Serialize), serde(rename_all = "snake_case"))]
enum Presentation {
    Flat,
    Discovery,
    Omit,
    FailBuild,
}

/// Lean `MCPHealth.Recovery.presentation`.
fn presentation(required: bool, listing: Listing) -> Presentation {
    match listing {
        Listing::Listed => Presentation::Flat,
        Listing::Unavailable if !required => Presentation::Discovery,
        Listing::Unconfigured if !required => Presentation::Omit,
        Listing::Unconfigured | Listing::Unavailable | Listing::StoreUnavailable => {
            Presentation::FailBuild
        }
    }
}

pub async fn build_meta_tools(
    mut ctx: MetaToolContext,
) -> anyhow::Result<Vec<Box<dyn gents_loop::tool::ToolDyn>>> {
    ctx.mcp_pool = ctx.mcp_pool.for_agent(ctx.actor.as_str());
    let mut tools: Vec<Box<dyn gents_loop::tool::ToolDyn>> = Vec::new();
    let mut discovery = false;
    let mut unlisted = Vec::new();
    for selection in &ctx.remote_tools.services {
        let Some(selection) = ctx.service_selection(&selection.mcp_service_id) else {
            continue;
        };
        if selection.style == gents_documents::RemoteToolStyle::Discovery {
            discovery = true;
            continue;
        }
        let listed = match shared::lookup_service(&ctx, &selection.mcp_service_id).await {
            Err(error) => Err((Listing::Unconfigured, error)),
            Ok(service) => async {
                shared::enforce_health_gate(&ctx.health, &selection.mcp_service_id).await?;
                ctx.list_tools(&selection.mcp_service_id, &service).await
            }
            .await
            .map_err(|error| (Listing::Unavailable, error)),
        };
        let listing = match &listed {
            Ok(_) => Listing::Listed,
            Err((_, error))
                if gents_store::config_client::is_transient_store_failure_in(error.as_ref()) =>
            {
                Listing::StoreUnavailable
            }
            Err((listing, _)) => *listing,
        };
        let presentation = presentation(selection.required, listing);
        let catalog = match listed {
            Ok(catalog) => catalog,
            Err((_, error)) if presentation == Presentation::FailBuild => return Err(error),
            Err((_, error)) => {
                tracing::warn!(service_id = %selection.mcp_service_id, ?presentation, error = %error, "optional flat MCP catalog unavailable");
                if presentation == Presentation::Discovery {
                    discovery = true;
                    unlisted.push(selection.mcp_service_id.clone());
                }
                continue;
            }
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
        tools.push(Box::new(DiscoverToolsTool::with_unlisted(
            ctx.clone(),
            unlisted,
        )));
        tools.push(Box::new(DescribeToolTool::new(ctx.clone())));
        tools.push(Box::new(CallToolTool::new(ctx)));
    }
    Ok(tools)
}
