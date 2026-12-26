use anyhow::{ensure, Context as _, Result};
use gents_shared_home::{
    complete_pairing, device_channel::RemoteDevice,
    device_transport::enroll_local_validator_transport, HomeDesk,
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
            HomeDesk::open_async(data, store_key.duplicate())
                .await?
                .context("this home has no device desk")?,
        );
        let account = nuclei::task::spawn_blocking({
            let desk = std::sync::Arc::clone(&desk);
            move || desk.shared_account()
        })
        .await?;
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
            let peer = RemoteDevice::new(node, desk.clone(), device.key, address);
            complete_pairing(node, &owner, &account, &desk, &peer).await?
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
