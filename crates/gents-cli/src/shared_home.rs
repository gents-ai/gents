//! Account-authorized shared Vera home operations for client adapters.

use anyhow::{Context, Result};
use gents_host::http_client::{endpoint_get_json, endpoint_send};
use gents_store::config_client::{ConfigAccess, GraphqlEndpoint};
use gents_store::local::document_acp::AccountRecoveryProposal;

mod pairing;
pub use crate::commands::init::pairing::{join_shared_home, JoinSharedHome, JoinedSharedHome};
pub use pairing::pair_device;

/// Recover a backup after the operator has confirmed possible data loss.
pub async fn recover_device(endpoint: &GraphqlEndpoint) -> Result<()> {
    let owner = ConfigAccess::Graphql(endpoint.clone());
    let account = owner
        .client_held_signer_did()
        .context("Connect from the client that holds the shared home's account key.")?;
    let account = identity::Did::new(account)?;
    let (client, url) =
        operation_endpoint(endpoint, gents_host::http::account_recovery::PATH).await?;
    let proposal = endpoint_get_json::<AccountRecoveryProposal, _>(endpoint, |endpoint| {
        endpoint.authorize(client.get(url.clone()))
    })
    .await?;
    let approval = proposal.approve((&owner, &account)).await?;
    endpoint_send(endpoint, |endpoint| {
        endpoint.authorize(client.post(url.clone()).json(&approval))
    })
    .await?;
    Ok(())
}

/// Withdraw the device selected by the account operator.
pub async fn remove_shared_device(owner: &ConfigAccess, group: &str, device: &str) -> Result<()> {
    use gents_host::http::device_removal::{RemovalPlan, RemovalTarget, PATH};

    let ConfigAccess::Graphql(endpoint) = owner else {
        anyhow::bail!("Connect as the account that owns the shared home.");
    };
    let (client, url) = operation_endpoint(endpoint, PATH).await?;
    let target = RemovalTarget {
        group: group.to_owned(),
        device: identity::Did::new(device)?,
    };
    let plan: RemovalPlan = endpoint_get_json(endpoint, |endpoint| {
        endpoint.authorize(client.get(url.clone()).query(&target))
    })
    .await?;
    match plan {
        RemovalPlan::Embedded(Some(proposal)) => {
            let bound = owner
                .request_bound_audience()
                .await?
                .context("The runtime has no verified Vera deployment.")?;
            let approval = proposal
                .approve(owner, group, &target.device, &bound)
                .await?;
            endpoint_send(endpoint, |endpoint| {
                endpoint.authorize(client.post(url.clone()).json(&approval))
            })
            .await?;
        }
        RemovalPlan::Embedded(None) => {}
        RemovalPlan::External => {
            owner
                .set_shared_device_membership(&target.group, &target.device, false)
                .await?;
        }
    }
    Ok(())
}

async fn operation_endpoint(
    endpoint: &GraphqlEndpoint,
    path: &str,
) -> Result<(reqwest::Client, reqwest::Url)> {
    let mut url = reqwest::Url::parse(&gents::client_runtime::runtime_status_url(endpoint.url())?)?;
    let base = url
        .path()
        .strip_suffix("/status")
        .context("invalid runtime URL")?;
    url.set_path(&format!("{base}{path}"));
    let client = tokio::task::spawn_blocking(|| {
        gents_protocol::graphql::store_http_client_builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
    })
    .await??;
    Ok((client, url))
}
