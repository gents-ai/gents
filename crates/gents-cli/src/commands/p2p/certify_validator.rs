use anyhow::{ensure, Context as _, Result};
use gents_shared_home::{
    device_channel::RemoteDevice,
    device_transport::{enroll_local_validator_transport, enroll_validator_transport},
    enroll_voter, HomeDesk,
};
use gents_store::config_client::ConfigAccess;

use crate::cli::args::CertifyValidatorArgs;

pub(super) async fn run(args: CertifyValidatorArgs) -> Result<()> {
    let resolved = gents_client_ops::access::resolve_local_operator_access(
        args.home.as_deref(),
        Some(&args.device),
    )
    .await?
    .context("stop the active home's app before certifying a transport key")?;
    let node = resolved
        .access
        .local_node()
        .context("stop the active home's app before certifying a transport key")?;
    let result = async {
        let data = gents_service::home_state::default_data_dir(&resolved.home);
        let store_key = &resolved.store_key;
        let owner = ConfigAccess::Graphql(resolved.endpoint);
        let desk = std::sync::Arc::new(
            HomeDesk::open(&data, store_key)?.context("this home has no device desk")?,
        );
        let account = desk.shared_account()?;
        ensure!(
            owner.signs_as_account(&account),
            "the client must hold the home's account key"
        );
        desk.attach(node);
        ensure!(
            desk.standing().await?.active,
            "certify transport keys from the active home"
        );
        let certified = if args.device == desk.own_key() {
            enroll_local_validator_transport(node, &owner, &account, &desk).await?
        } else {
            let device = desk
                .listed_peers_with_addresses()
                .await?
                .into_iter()
                .find(|peer| peer.key == args.device)
                .context("the shared home does not list that backup")?;
            let address = device
                .peer_address
                .context("the paired backup has no device channel address")?;
            let peer = RemoteDevice::new(node, desk, device.key, address);
            let certified = enroll_validator_transport(node, &owner, &account, &peer).await?;
            enroll_voter(node, &owner, &account, &peer).await?;
            certified
        };
        crate::print_json(&serde_json::json!({
            "device": args.device,
            "transport_key_id": hex::encode(certified.key_id),
        }))
    }
    .await;
    let stopped = node.shutdown().await.context("stop the local home");
    result.and(stopped)
}
