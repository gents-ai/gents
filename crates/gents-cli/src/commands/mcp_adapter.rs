use std::sync::Arc;

use anyhow::Result;
use gents_client_ops::mcp_adapter::{client, serve, Adapter};
use gents_observe::client_runtime::discover_standard_runtime;
use gents_service::home_state::resolve_home_dir;
use gents_store::config_client::ConfigAccess;
use serde_json::json;

use crate::cli::args::RuntimeMcpCommand;
use crate::print_json;

pub(crate) async fn dispatch(command: RuntimeMcpCommand) -> Result<()> {
    match command {
        RuntimeMcpCommand::Connect(args) => {
            let connected = client::connect(&resolve_home_dir(args.home.as_deref())).await?;
            print_json(&json!({
                "node_did": connected.node_did,
                "client_did": connected.client_did,
                "token": connected.token,
                "next": "gents runtime mcp serve",
            }))
        }
        RuntimeMcpCommand::Serve(args) => {
            let home = resolve_home_dir(args.runtime.home.as_deref());
            let runtime = discover_standard_runtime(&home).await?;
            let paths = client::adapter_paths(&home)?;
            let endpoint = client::endpoint(&paths, &runtime.node_did, &runtime.graphql)?;
            let adapter = Adapter::new(ConfigAccess::Graphql(endpoint), runtime.node_did);
            serve(
                Arc::new(adapter),
                &paths,
                args.listen,
                gents_host::serve::wait_for_shutdown_signal(),
            )
            .await
        }
        RuntimeMcpCommand::Revoke(args) => {
            let receipt = client::revoke(&resolve_home_dir(args.home.as_deref())).await?;
            print_json(&json!({
                "node_did": receipt.node_did,
                "client_did": receipt.client_did,
                "state": receipt.state,
            }))
        }
    }
}
