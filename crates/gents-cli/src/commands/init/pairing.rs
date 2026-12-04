use std::net::SocketAddr;

use anyhow::{ensure, Context, Result};
use gents::defra_node::{defra_pinc, PeerKeySource, PincConfig};
use gents_host::pairing_bootstrap::PairingBootstrap;
use gents_protocol::enrollment::{decode_listen_address, decode_offer};
use gents_service::args::{ToolCeilingArg, ToolPackageArg};
use gents_service::network_settings::NetworkSettings;
use gents_service::state::StoredInitConfig;
use gents_store::local::backend_protection::FreshBackendStore;
use gents_store::local::document_acp::DocumentAcp;
use gents_store::local::home::P2P_SECRET_KEY_FILE_NAME;

use super::{
    clear_init_pending, default_data_dir, initialize_home_store, load_or_create_home_identity,
    lock_init_store, read_init_config, reserve_fresh_bootstrap, resolve_home_dir,
    write_init_config, HomeIdentityOptions, InitClientIdentity,
};
use crate::cli::{IdentityBackendArg, JoinDeviceArgs};

pub(crate) async fn join_device(args: JoinDeviceArgs) -> Result<()> {
    decode_offer(&args.offer).context("the pairing invitation is invalid")?;
    ensure!(
        decode_listen_address(&args.listen.to_string()).is_some(),
        "give the device a concrete Vera listen address with a nonzero port"
    );
    let home = resolve_home_dir(args.home.as_deref());
    let data = default_data_dir(&home);
    let lock = lock_init_store(&home, &data, false).await?;
    ensure!(
        read_init_config(&home)?.is_none(),
        "this home is already initialized"
    );
    let fresh = FreshBackendStore::observe(&data, &lock).await?;
    let client = InitClientIdentity::choose(&home, args.desktop_home)?;
    let node = load_or_create_home_identity(HomeIdentityOptions {
        home: &home,
        node_name: &args.node_name,
        key_path: None,
        identity_backend: IdentityBackendArg::File,
        keychain_label: None,
        secure_enclave_label: None,
    })?;
    let mut network = NetworkSettings::read(&home)?;
    let bind = network.p2p_bind_addr.unwrap_or_else(|| args.listen.ip());
    ensure!(
        network.p2p_public_addrs.is_empty() || network.p2p_port.unwrap_or(0) != 0,
        "set a stable P2P port in network settings before advertising forwarded addresses"
    );
    let peer = PincConfig {
        bind: SocketAddr::new(bind, network.p2p_port.unwrap_or(0)),
        public_addrs: network.p2p_public_addrs.clone(),
        allowlist: defra_pinc::PincAllowlistConfig::AcceptAll,
        hubs: gents_p2p::device_hub::node_hubs(&network.p2p_hubs, &[]),
        secret_key_path: Some(home.join(P2P_SECRET_KEY_FILE_NAME)),
        peer_key: PeerKeySource::File,
        ..PincConfig::default()
    };
    let bootstrap = PairingBootstrap::start(
        &home,
        node.identity.clone(),
        args.account.clone(),
        &args.offer,
        args.listen,
        peer,
        |request| {
            if network.p2p_port.unwrap_or(0) == 0 {
                let (_, addresses) = defra_pinc::parse_public_peer_addr(&request.candidate_ticket)?;
                let socket = addresses
                    .iter()
                    .find_map(|address| address.as_str().parse::<SocketAddr>().ok())
                    .context("the device advertised no reachable PINC address")?;
                network.p2p_port = Some(socket.port());
            }
            network.p2p_bind_addr = Some(bind);
            network.persist(&home)?;
            Ok(())
        },
    )
    .await?;
    let request = bootstrap.request();
    let request_id = request.request_id.clone();
    eprintln!(
        "On the account client, run gents runtime p2p enrollment pair-device {} --device {}",
        request_id, request.candidate_did
    );
    let (pairing, checkpoint) = bootstrap.wait().await?;

    reserve_fresh_bootstrap(&home).await?;
    let mut stored = StoredInitConfig {
        home: home.to_string_lossy().into_owned(),
        node_name: args.node_name,
        node_did: node.node_identity_did,
        key_path: node.key_path,
        identity_backend: node.identity_backend,
        keychain_label: node.keychain_label,
        secure_enclave_label: node.secure_enclave_label,
        tool_package: Some(ToolPackageArg::Minimal),
        tool_ceiling: ToolCeilingArg::MetaOnly,
        tool_root: None,
        store_encryption: None,
        document_acp: DocumentAcp::Vera,
        client_identity: client.recorded,
        registry: None,
    };
    let key = initialize_home_store(
        &home,
        &data,
        gents_host::args::store_key_custody(None),
        &mut stored,
    )
    .await?;
    fresh
        .initialize_paired(&key, &node.identity, pairing)
        .await?;
    write_init_config(&home, &stored)?;
    clear_init_pending(&home)?;
    if let Err(error) = checkpoint.clear() {
        tracing::warn!(%error, "could not clear the completed pairing checkpoint");
    }
    crate::print_json(&serde_json::json!({
        "home": home,
        "account": args.account.as_str(),
        "node_did": stored.node_did,
        "request_id": request_id,
        "role": "backup",
    }))
}
