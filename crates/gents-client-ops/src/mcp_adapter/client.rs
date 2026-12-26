//! The adapter's own enrolled client: its key, its approval by the home's User
//! and the digest of the bearer token remote callers present.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use gents_observe::client_runtime::discover_standard_runtime;
use gents_protocol::client_access::{
    ClientAccessDecision, ClientAccessReceipt, ClientAccessState, DecideClientAccess,
};
use gents_protocol::digest::{lower_hex, sha256_digest};
use gents_protocol::runtime_connection::RuntimeConnection;
use gents_service::home_state::{cli_identity_paths, home_graphql_endpoint};
use gents_store::client_journal::paths::DesktopPaths;
use gents_store::client_journal::principal_identity::PrincipalIdentity;
use gents_store::client_journal::runtime_access;
use gents_store::client_journal::runtime_directory::RuntimeDirectory;
use gents_store::config_client::runtime_endpoints::RuntimeEndpoints;
use gents_store::config_client::GraphqlEndpoint;
use gents_store::identity::NodeIdentity as _;

pub const CLIENT_LABEL: &str = "MCP adapter";

/// The folder holding the adapter's identity for `home`: beside the home's own
/// client identity, never the same key.
pub fn adapter_paths(home: &Path) -> Result<DesktopPaths> {
    Ok(DesktopPaths::from_root(
        cli_identity_paths(home)?.root().join("mcp"),
    ))
}

pub(super) fn token_path(paths: &DesktopPaths) -> PathBuf {
    paths.root().join("token.digest")
}

fn endpoint_as(
    identity: &PrincipalIdentity,
    node_did: &str,
    graphql: &str,
) -> Result<GraphqlEndpoint> {
    Ok(gents_observe::lifecycle_hooks::compose_endpoint(
        RuntimeEndpoints::new(identity.client_signing_capability()?)
            .endpoint(node_did, graphql)?
            .with_client_signed_agent_creates(),
    )?)
}

/// Asks the runtime for access as the adapter's client and leaves the request
/// pending for the User, unless it is already approved.
pub async fn request(
    paths: &DesktopPaths,
    node_did: &str,
    graphql: &str,
) -> Result<ClientAccessReceipt> {
    paths.ensure_root_dirs().await?;
    let identity = PrincipalIdentity::load_or_create(paths).await?;
    let endpoint = endpoint_as(&identity, node_did, graphql)?;
    let directory = RuntimeDirectory::open(paths.runtime_directory_path()).await?;
    let saved = runtime_access::saved(&directory, node_did).ok();
    if let Some(mut connection) = saved.filter(|saved| saved.access_request.is_some()) {
        connection.graphql = graphql.to_owned();
        let receipt = match runtime_access::access_status(&directory, &endpoint, connection).await?
        {
            runtime_access::AccessStatus::Answered { receipt, .. }
            | runtime_access::AccessStatus::RequestedAgain(receipt) => receipt,
        };
        if matches!(
            receipt.state,
            ClientAccessState::Pending | ClientAccessState::Approved
        ) {
            return Ok(receipt);
        }
    }
    runtime_access::request_access(
        &directory,
        &endpoint,
        RuntimeConnection {
            node_did: node_did.to_owned(),
            label: CLIENT_LABEL.to_owned(),
            graphql: graphql.to_owned(),
            local_node_home: None,
            access_request: None,
            access_state: None,
        },
    )
    .await
}

/// Replaces the bearer token and returns the new one, which is shown once:
/// only its digest is kept.
pub async fn issue_token(paths: &DesktopPaths) -> Result<String> {
    let token = lower_hex(rand::random::<[u8; 32]>());
    let digest = sha256_digest(&token);
    let path = token_path(paths);
    nuclei::task::spawn_blocking(move || {
        gents_service::native_service::atomic_write_with_mode(&path, digest.as_bytes(), Some(0o600))
    })
    .await
    .context("saving the MCP token digest")?;
    Ok(token)
}

#[derive(Debug, Clone)]
pub struct Connected {
    pub node_did: String,
    pub client_did: String,
    pub token: String,
}

/// Enrolls the adapter with `home`'s running runtime, approves it as the
/// home's User and issues a new token. Running it is the User's approval.
pub async fn connect(home: &Path) -> Result<Connected> {
    let runtime = discover_standard_runtime(home).await?;
    let paths = adapter_paths(home)?;
    let mut receipt = request(&paths, &runtime.node_did, &runtime.graphql).await?;
    if receipt.state == ClientAccessState::Pending {
        receipt = decide(
            home,
            &runtime.graphql,
            &receipt,
            ClientAccessDecision::Approve,
        )
        .await?;
    }
    anyhow::ensure!(
        receipt.state == ClientAccessState::Approved,
        "the runtime did not approve the MCP adapter's access"
    );
    Ok(Connected {
        node_did: runtime.node_did,
        client_did: receipt.client_did,
        token: issue_token(&paths).await?,
    })
}

/// Withdraws the adapter's access and forgets its token. The token goes first,
/// so a runtime that cannot be reached still leaves the adapter closed.
pub async fn revoke(home: &Path) -> Result<ClientAccessReceipt> {
    let paths = adapter_paths(home)?;
    match nuclei::fs::remove_file(token_path(&paths)).await {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(error).context("removing the MCP token digest")
        }
        _ => {}
    }
    let runtime = discover_standard_runtime(home).await?;
    let directory = RuntimeDirectory::open(paths.runtime_directory_path()).await?;
    let request = runtime_access::saved(&directory, &runtime.node_did)?
        .access_request
        .context("the MCP adapter was never connected to this runtime")?;
    let receipt = ClientAccessReceipt {
        request_id: request.request_id,
        node_did: request.node_did,
        client_did: request.client_did,
        state: ClientAccessState::Approved,
    };
    decide(
        home,
        &runtime.graphql,
        &receipt,
        ClientAccessDecision::Revoke,
    )
    .await
}

async fn decide(
    home: &Path,
    graphql: &str,
    receipt: &ClientAccessReceipt,
    decision: ClientAccessDecision,
) -> Result<ClientAccessReceipt> {
    Ok(home_graphql_endpoint(home, graphql)
        .await?
        .decide_runtime_access(&DecideClientAccess {
            node_did: receipt.node_did.clone(),
            request_id: receipt.request_id.clone(),
            decision,
        })
        .await?)
}

/// The adapter's signed endpoint on the runtime it was connected to.
pub fn endpoint(paths: &DesktopPaths, node_did: &str, graphql: &str) -> Result<GraphqlEndpoint> {
    let identity = PrincipalIdentity::load_existing(paths)
        .context("the MCP adapter has no identity yet; run `gents runtime mcp connect` first")?;
    endpoint_as(&identity, node_did, graphql)
}
