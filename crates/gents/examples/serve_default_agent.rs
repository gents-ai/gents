use std::path::PathBuf;

use anyhow::Result;
use gents::runtime::embedded::EmbeddedHome;
use gents::{DocumentRuntimeOptions, Gents};
use gents_session::mcp::pool::McpPool;
use gents_tools::surface::ToolCeiling;
use nuclei::sync::watch;

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_string())
}

#[allow(
    clippy::disallowed_methods,
    reason = "example entry point owns the process EdgeRuntime"
)]
fn main() -> Result<()> {
    tracing_subscriber::fmt().with_target(false).init();
    let config = gents_store::edge_runtime::gents_edge_config(
        "serve-default-agent",
        gents_store::edge_runtime::GENTS_EDGE_STACK_SIZE,
    );
    let runtime = edge::EdgeRuntime::start(config)?;
    let edge = runtime.edge().clone();
    gents_protocol::graphql::install_process_edge(edge.clone());
    let run_edge = edge.clone();
    let result = edge.block_on(async move {
        let home_dir = PathBuf::from(
            std::env::args()
                .nth(1)
                .unwrap_or_else(|| "./var/gents-home".to_owned()),
        );
        let node_name = env_or("GENTS_NAME", "demo");
        let home = if home_dir.join("node.key").exists() {
            EmbeddedHome::open_retained(&home_dir).await?
        } else {
            EmbeddedHome::create_retained(&home_dir).await?
        };
        let node = home.node.clone();
        let identity = home.node_identity.clone();
        let graphql = home.graphql_endpoint().to_owned();
        let agent = Gents::from_default_agent_documents(
            node,
            identity.clone(),
            DocumentRuntimeOptions {
                mcp_pool: Some(McpPool::with_edge(run_edge.clone())),
                local_hostname: Some("localhost".to_string()),
                tool_ceiling: ToolCeiling::readonly(),
                ..Default::default()
            },
        )
        .await?;

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        drop(run_edge.spawn(async move {
            if nuclei::signal::ctrl_c().await.is_ok() {
                let _ = shutdown_tx.send(true);
            }
        }));

        tracing::info!(
            node_name,
            node_did = agent.node_did(),
            graphql = %graphql,
            "serving default behavior"
        );

        agent.run(shutdown_rx).await
    })?;
    let _ = runtime.shutdown();
    result
}
