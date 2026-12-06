use anyhow::{ensure, Context as _, Result};
use gents_host::http::account_recovery::PATH;
use gents_host::http_client::{endpoint_get_json, endpoint_send};
use gents_service::home_state::resolve_graphql_endpoint;
use gents_store::config_client::ConfigAccess;
use gents_store::local::document_acp::AccountRecoveryProposal;

use crate::cli::args::RecoverDeviceArgs;

pub(super) async fn recover_device(args: RecoverDeviceArgs) -> Result<()> {
    ensure!(
        args.confirm_data_loss,
        "Pass --confirm-data-loss to recover this home after the active device is lost. Changes the backup never received may be lost."
    );
    let endpoint = resolve_graphql_endpoint(args.graphql.as_deref(), args.home.as_deref()).await?;
    let owner = ConfigAccess::Graphql(endpoint.clone());
    let account = owner
        .client_held_signer_did()
        .context("Connect from the client that holds the shared home's account key.")?;
    let account = identity::Did::new(account)?;
    let mut url = reqwest::Url::parse(&gents::client_runtime::runtime_status_url(endpoint.url())?)?;
    let base = url
        .path()
        .strip_suffix("/status")
        .context("invalid runtime URL")?;
    url.set_path(&format!("{base}{PATH}"));
    let client = tokio::task::spawn_blocking(|| {
        gents_protocol::graphql::store_http_client_builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
    })
    .await??;
    let proposal = endpoint_get_json::<AccountRecoveryProposal, _>(&endpoint, |endpoint| {
        endpoint.authorize(client.get(url.clone()))
    })
    .await?;
    let approval = proposal.approve((&owner, &account)).await?;
    endpoint_send(&endpoint, |endpoint| {
        endpoint.authorize(client.post(url.clone()).json(&approval))
    })
    .await?;
    crate::print_json(&serde_json::json!({ "active": true }))
}
