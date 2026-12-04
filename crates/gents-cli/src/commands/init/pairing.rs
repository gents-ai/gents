use std::net::{IpAddr, SocketAddr, TcpListener, UdpSocket};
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
    default_data_dir, initialize_home_store, load_or_create_home_identity, lock_init_store,
    read_init_config, resolve_home_dir, HomeIdentityOptions, InitClientIdentity,
};
use crate::cli::{IdentityBackendArg, JoinDeviceArgs};

mod install;
use install::Install;

/// Initialize a new backup from the invitation issued by the active device.
#[derive(Clone)]
pub struct JoinSharedHome {
    pub home: PathBuf,
    pub invitation: String,
    pub account: String,
    pub listen: Option<SocketAddr>,
    pub node_name: String,
    pub client_identity: Option<PathBuf>,
    pub store_key_custody: gents_store::local::store_key::StoreKeyCustodyChoice,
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
            listen: Some(args.listen),
            node_name: args.node_name,
            client_identity: client.recorded.map(PathBuf::from),
            store_key_custody: gents_host::args::store_key_custody(None),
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
        store_key_custody,
    } = options;
    ensure!(!node_name.trim().is_empty(), "give the device a name");
    let account = identity::Did::new(account)?;
    let offer = decode_offer(&invitation).context("the pairing invitation is invalid")?;
    ensure!(
        gents_store::identity::verify_did_signature(
            &offer.admin_did,
            &offer.signing_payload(),
            &offer.admin_sig,
        )?,
        "the pairing invitation signature is invalid"
    );
    if let Some(listen) = listen {
        ensure!(
            decode_listen_address(&listen.to_string()).is_some(),
            "give the device a concrete Vera listen address with a nonzero port"
        );
    }
    let data = default_data_dir(&home);
    let lock = lock_init_store(&home, &data, false).await?;
    let existing = read_init_config(&home)?;
    let installation = Install::load(&home, &account, &invitation, &node_name).await?;
    ensure!(
        existing.is_none() || installation.is_some(),
        "this home is already initialized"
    );
    let node = load_or_create_home_identity(HomeIdentityOptions {
        home: &home,
        node_name: &node_name,
        key_path: None,
        identity_backend: IdentityBackendArg::File,
        keychain_label: None,
        secure_enclave_label: None,
    })?;
    if let (Some(installation), Some(stored)) = (&installation, &existing) {
        if let Some(completed) = installation
            .resume_ready(&home, &data, &lock, stored, &node.identity)
            .await?
        {
            if let Err(error) =
                gents_store::local::home::ServedHome::clear_retained_pairing_checkpoint(
                    &home.join("pending-pairing"),
                )
                .await
            {
                tracing::warn!(%error, "could not clear the completed pairing checkpoint");
            }
            return Ok(completed);
        }
    }
    FreshBackendStore::observe(&data, &lock).await?;
    let mut network = NetworkSettings::read(&home)?;
    let direct_ip = || direct_interface(&offer.server_ticket);
    let bind = match (network.p2p_bind_addr, listen) {
        (Some(bind), _) => bind,
        (None, Some(listen)) => listen.ip(),
        (None, None) => match network.reach_me_at {
            Some(address) => address.ip(),
            None => direct_ip()?,
        },
    };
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
    let configured_reach = network.reach_me_at;
    let bootstrap = PairingBootstrap::start_with_address(
        &home,
        node.identity.clone(),
        account.clone(),
        &invitation,
        peer,
        |saved| {
            if let Some(address) = listen.or(saved).or(configured_reach) {
                TcpListener::bind(address).with_context(|| {
                    format!("The Vera listen address {address} is unavailable on this device.")
                })?;
                return Ok(address);
            }
            let interface = direct_ip()?;
            Ok(TcpListener::bind(SocketAddr::new(interface, 0))?.local_addr()?)
        },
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
    let request = bootstrap.request().clone();
    on_request(&request);
    let (pairing, checkpoint) = bootstrap.wait().await?;
    let installation = Install::record(
        installation,
        &home,
        &account,
        &invitation,
        &node_name,
        &request,
    )
    .await?;
    let mut stored = existing.unwrap_or_else(|| StoredInitConfig {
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
    });
    let key = initialize_home_store(&home, &data, store_key_custody, &mut stored).await?;
    let completed = installation
        .build(&home, &data, &key, &node.identity, pairing)
        .await?;
    if let Err(error) = checkpoint.clear() {
        tracing::warn!(%error, "could not clear the completed pairing checkpoint");
    }
    Ok(completed)
}

/// Use the kernel's route to a direct peer to select the local interface.
/// PINC relay addresses cannot establish a dialable Vera consensus address.
fn direct_interface(ticket: &str) -> Result<IpAddr> {
    let (_, addresses) = defra_pinc::parse_public_peer_addr(ticket)?;
    for peer in addresses
        .iter()
        .filter_map(|address| address.as_str().parse::<SocketAddr>().ok())
    {
        let wildcard = if peer.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        };
        let Ok(route) = UdpSocket::bind(wildcard) else {
            continue;
        };
        if route.connect(peer).is_ok() {
            let local = route.local_addr()?.ip();
            if !local.is_unspecified() {
                return Ok(local);
            }
        }
    }
    anyhow::bail!("The invitation has no reachable direct address. Configure the device's Vera address or join from the same network.")
}
