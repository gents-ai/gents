use anyhow::{ensure, Context as _, Result};
use gents_host::http_client::{endpoint_get_json, endpoint_send};
use gents_protocol::operations::p2p::{AccountRecoveryReceipt, ACCOUNT_RECOVERY_PATH};
use gents_service::home_state::resolve_graphql_endpoint;
use gents_store::config_client::ConfigAccess;
use gents_store::local::document_acp::AccountRecoveryProposal;

use crate::cli::args::RecoverDeviceArgs;

fn normalize_hex(value: &str) -> String {
    value
        .trim()
        .strip_prefix("0x")
        .or_else(|| value.trim().strip_prefix("0X"))
        .unwrap_or(value.trim())
        .to_ascii_lowercase()
}

fn verify_proposal(
    proposal: &AccountRecoveryProposal,
    status_genesis: Option<&str>,
    expected_genesis: Option<&str>,
    expected_holder: Option<&str>,
) -> Result<()> {
    let genesis = proposal.genesis_hex();
    let holder = proposal.holder_key();
    if let Some(status_genesis) = status_genesis {
        ensure!(
            normalize_hex(status_genesis) == genesis,
            "refusing to sign recovery: proposed genesis {genesis} does not match runtime status genesis {}",
            normalize_hex(status_genesis)
        );
    }
    if let Some(expected_genesis) = expected_genesis {
        ensure!(
            normalize_hex(expected_genesis) == genesis,
            "refusing to sign recovery: proposed genesis {genesis} does not match --expected-genesis {}",
            normalize_hex(expected_genesis)
        );
    }
    if let Some(expected_holder) = expected_holder {
        ensure!(
            normalize_hex(expected_holder) == holder,
            "refusing to sign recovery: proposed holder {holder} does not match --expected-holder {}",
            normalize_hex(expected_holder)
        );
    }
    Ok(())
}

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
    let status_url =
        reqwest::Url::parse(&gents::client_runtime::runtime_status_url(endpoint.url())?)?;
    let mut url = status_url.clone();
    let base = url
        .path()
        .strip_suffix("/status")
        .context("invalid runtime URL")?;
    url.set_path(&format!("{base}{ACCOUNT_RECOVERY_PATH}"));
    let client = tokio::task::spawn_blocking(|| {
        gents_protocol::graphql::store_http_client_builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
    })
    .await??;
    let status_genesis = endpoint_get_json::<serde_json::Value, _>(&endpoint, |endpoint| {
        endpoint.authorize(client.get(status_url.clone()))
    })
    .await
    .ok()
    .and_then(|status| {
        status
            .get("delegation_audience")
            .and_then(|audience| audience.get("genesis_id"))
            .and_then(|id| id.as_str())
            .map(str::to_owned)
    });
    let proposal = endpoint_get_json::<AccountRecoveryProposal, _>(&endpoint, |endpoint| {
        endpoint.authorize(client.get(url.clone()))
    })
    .await?;
    verify_proposal(
        &proposal,
        status_genesis.as_deref(),
        args.expected_genesis.as_deref(),
        args.expected_holder.as_deref(),
    )?;
    let receipt = AccountRecoveryReceipt {
        active: true,
        genesis: proposal.genesis_hex(),
        holder: proposal.holder_key(),
        term: proposal.term(),
        cut_height: proposal.cut_height(),
        cut_block: proposal.cut_block_hex(),
    };
    let approval = proposal.approve((&owner, &account)).await?;
    endpoint_send(&endpoint, |endpoint| {
        endpoint.authorize(client.post(url.clone()).json(&approval))
    })
    .await?;
    crate::print_json(&receipt)
}
