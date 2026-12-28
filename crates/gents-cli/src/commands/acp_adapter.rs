use anyhow::{Context, Result};
use gents_client_ops::acp_adapter::{serve_stdio, AcpAdapter};
use gents_observe::client_inference::load_inference_setup_state;
use gents_observe::client_runtime::discover_standard_runtime;
use gents_service::home_state::{
    home_graphql_endpoint, resolve_graphql_endpoint, resolve_home_dir,
};
use gents_store::config_client::ConfigAccess;

use crate::cli::args::AcpArgs;
use crate::commands::start::resolve_agent_handle;

pub(crate) async fn run(args: AcpArgs) -> Result<()> {
    let (access, node_did, local_home) = match args.graphql.as_deref() {
        Some(graphql) => {
            let endpoint = resolve_graphql_endpoint(Some(graphql), args.home.as_deref()).await?;
            let node_did = endpoint
                .runtime_node_did()
                .filter(|did| !did.is_empty())
                .context("the runtime endpoint did not identify its Node")?
                .to_owned();
            (ConfigAccess::Graphql(endpoint), node_did, None)
        }
        None => {
            let home = resolve_home_dir(args.home.as_deref());
            let runtime = discover_standard_runtime(&home).await?;
            let endpoint = home_graphql_endpoint(&home, &runtime.graphql).await?;
            (
                ConfigAccess::Graphql(endpoint),
                runtime.node_did,
                Some(home),
            )
        }
    };

    let agent_did = match args.agent.as_deref() {
        Some(requested) => {
            let setup = load_inference_setup_state(&access, &node_did).await?;
            Some(resolve_agent_handle(&setup.agents, &node_did, requested)?)
        }
        None => None,
    };

    let adapter = AcpAdapter::new(access, node_did, agent_did, local_home);
    serve_stdio(adapter).await
}
