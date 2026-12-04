use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{ensure, Context, Result};
use gents::defra_node::{defra_pinc, PeerKeySource, PincConfig};
use gents_host::pairing_bootstrap::PairingBootstrap;
use gents_protocol::enrollment::{decode_listen_address, decode_offer, EnrollmentRequestRecord};
use gents_service::args::{ToolCeilingArg, ToolPackageArg};
use gents_service::network_settings::NetworkSettings;
use gents_service::state::StoredInitConfig;
use gents_store::local::backend_protection::FreshBackendStore;
use gents_store::local::document_acp::DocumentAcp;
use gents_store::local::home::P2P_SECRET_KEY_FILE_NAME;
use serde::Serialize;

use super::{
    clear_init_pending, default_data_dir, initialize_home_store, load_or_create_home_identity,
    lock_init_store, read_init_config, reserve_fresh_bootstrap, resolve_home_dir,
    write_init_config, HomeIdentityOptions, InitClientIdentity,
};
use crate::cli::{IdentityBackendArg, JoinDeviceArgs};

/// Initialize a new backup from the invitation issued by the active device.
pub struct JoinSharedHome {
    pub home: PathBuf,
    pub invitation: String,
    pub account: String,
    pub listen: SocketAddr,
    pub node_name: String,
    pub client_identity: Option<PathBuf>,
}

#[derive(Serialize)]
pub struct JoinedSharedHome {
    pub home: PathBuf,
    pub account: String,
    pub node_did: String,
    pub request_id: String,
    pub role: &'static str,
}

pub(crate) async fn join_device(args: JoinDeviceArgs) -> Result<()> {
    let home = resolve_home_dir(args.home.as_deref());
    let client = InitClientIdentity::choose(&home, args.desktop_home)?;
    let result = join_shared_home(
        JoinSharedHome {
            home,
            invitation: args.offer,
            account: args.account.to_string(),
            listen: args.listen,
            node_name: args.node_name,
            client_identity: client.recorded.map(PathBuf::from),
        },
        |request| {
            eprintln!(
                "On the account client, run gents runtime p2p enrollment pair-device {} --device {}",
                request.request_id, request.candidate_did
            );
        },
    )
    .await?;
    crate::print_json(&result)
}

/// Report the signed request once the active home has received it, then wait
/// for the sealed result and initialize the protected backup store.
pub async fn join_shared_home(
    options: JoinSharedHome,
    on_request: impl FnOnce(&EnrollmentRequestRecord),
) -> Result<JoinedSharedHome> {
    let JoinSharedHome {
        home,
        invitation,
        account,
        listen,
        node_name,
        client_identity,
    } = options;
    let account = identity::Did::new(account)?;
    decode_offer(&invitation).context("the pairing invitation is invalid")?;
    ensure!(
        decode_listen_address(&listen.to_string()).is_some(),
        "give the device a concrete Vera listen address with a nonzero port"
    );
    let data = default_data_dir(&home);
    let lock = lock_init_store(&home, &data, false).await?;
    ensure!(
        read_init_config(&home)?.is_none(),
        "this home is already initialized"
    );
    let fresh = FreshBackendStore::observe(&data, &lock).await?;
    let node = load_or_create_home_identity(HomeIdentityOptions {
        home: &home,
        node_name: &node_name,
        key_path: None,
        identity_backend: IdentityBackendArg::File,
        keychain_label: None,
        secure_enclave_label: None,
    })?;
    let mut network = NetworkSettings::read(&home)?;
    let bind = network.p2p_bind_addr.unwrap_or_else(|| listen.ip());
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
        account.clone(),
        &invitation,
        listen,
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
    on_request(request);
    let (pairing, checkpoint) = bootstrap.wait().await?;

    reserve_fresh_bootstrap(&home).await?;
    let mut stored = StoredInitConfig {
        home: home.to_string_lossy().into_owned(),
        node_name,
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
        client_identity: client_identity.map(|path| path.to_string_lossy().into_owned()),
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
    Ok(JoinedSharedHome {
        home,
        account: account.to_string(),
        node_did: stored.node_did,
        request_id,
        role: "backup",
    })
}
