use anyhow::{Context, Result};
use gents_client_ops::acp_adapter::{serve_stdio, AcpAdapter};
use gents_observe::client_inference::{load_inference_setup_state, AgentView};
use gents_observe::client_runtime::discover_standard_runtime;
use gents_service::home_state::{
    home_graphql_endpoint, resolve_graphql_endpoint, resolve_home_dir,
};
use gents_store::config_client::ConfigAccess;

use crate::cli::args::AcpArgs;

pub(crate) async fn run(args: AcpArgs) -> Result<()> {
    let (access, node_did, local_home) = match args.graphql.as_deref() {
        Some(graphql) => {
            let endpoint = resolve_graphql_endpoint(Some(graphql), args.home.as_deref()).await?;
            let status =
                gents_store::runtime_status::fetch_runtime_connection_payload(graphql).await?;
            let node_did = status["node_did"]
                .as_str()
                .filter(|did| !did.is_empty())
                .context("the runtime did not identify its Node")?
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

fn resolve_agent_handle(agents: &[AgentView], node_did: &str, requested: &str) -> Result<String> {
    let requested = requested.trim();
    let enabled: Vec<&AgentView> = agents.iter().filter(|agent| agent.enabled).collect();
    if let Some(exact) = enabled.iter().find(|agent| agent.agent_did == requested) {
        return Ok(exact.agent_did.clone());
    }
    let named: Vec<&AgentView> = enabled
        .iter()
        .copied()
        .filter(|agent| agent.display_name.trim().eq_ignore_ascii_case(requested))
        .collect();
    match named.as_slice() {
        [one] => Ok(one.agent_did.clone()),
        many if many.len() > 1 => anyhow::bail!(
            "agent name {requested:?} is ambiguous on node {node_did}; pass `--agent` with a DID"
        ),
        _ => anyhow::bail!(
            "agent {requested} is not an enabled Agent of node {node_did}; run `gents config agent list`"
        ),
    }
}
