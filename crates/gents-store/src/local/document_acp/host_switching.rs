use std::net::SocketAddr;
use std::path::Path;

use anyhow::{Context as _, ensure};
use commonware_codec::{Copying, DecodeExt as _};
use defra_node::keyring::{self, Keyring as _};
use defra_node::{
    EmbeddedVeraConfig, EmbeddedVeraDevice, EmbeddedVeraTransport, Mldsa65FinalityConfig,
};
use vera_embedded::{
    Device, DeviceTransportEvidence, FinalityTrust, HostTransport, PublicKey, Switching,
};
use vera_node::{SoloDeployment, SoloKeys, SoloPublicGenesis};
use zeroize::Zeroizing;

use super::{embedded_vera::WorkerKeyring, live_pairing::AuthenticatedHostAdmission};
use crate::local::store_key::StoreKey;

mod mode;
pub use mode::{approve_stopped_retired_term, recover_stopped_retired_follow};
pub(super) use mode::{has_host_mode, prepare_host_mode, prepare_recorded_host};

/// An operator-selected consensus route for a device whose admission was independently
/// verified. Vera authenticates the device's identity when it connects at the address.
pub struct AuthenticatedHostPeer {
    genesis: [u8; 32],
    device: Device,
}

impl AuthenticatedHostPeer {
    pub fn verify(
        genesis: &SoloPublicGenesis,
        device: [u8; 32],
        address: SocketAddr,
        admission: u64,
        evidence: &DeviceTransportEvidence,
        minimum_revision: u64,
        trust: &impl FinalityTrust,
    ) -> anyhow::Result<Self> {
        ensure!(
            !address.ip().is_unspecified() && !address.ip().is_multicast() && address.port() != 0,
            "the Vera successor needs a reachable consensus address"
        );
        let binding = evidence
            .verify(&genesis.genesis_id, &device, minimum_revision, trust)?
            .context("the successor has no certified Vera device binding")?;
        ensure!(
            binding.admission == admission,
            "the successor's admission changed"
        );
        Ok(Self {
            genesis: genesis.genesis_id,
            device: Device {
                key: PublicKey::decode(Copying(device.as_slice()))?,
                address,
            },
        })
    }
}

/// Persist the original stable validator key and historical consensus share before
/// adopting the installed deployment. Called while migration holds the node directory.
pub fn store_stable_deployment(
    data: &Path,
    key: &StoreKey,
    installed: &SoloPublicGenesis,
    deployment: &SoloDeployment,
) -> anyhow::Result<()> {
    ensure!(
        deployment.record() == installed.record.as_slice(),
        "the exported Vera deployment differs from the installed genesis"
    );
    deployment.verify_custody()?;
    let name = stable_key_name(installed);
    let keyring = WorkerKeyring::for_home(&super::vera_dir(data), key);
    let validator = deployment.keys().validator_key();
    let share = deployment.keys().share();
    ensure!(
        validator.len() == 32,
        "the Vera validator key is not 32 bytes"
    );
    let mut credentials = Zeroizing::new(Vec::with_capacity(validator.len() + share.len()));
    credentials.extend_from_slice(&validator);
    credentials.extend_from_slice(&share);
    match keyring.create(&name, &credentials) {
        Ok(()) => Ok(()),
        Err(keyring::Error::AlreadyExists(_)) => {
            ensure!(
                keyring.get(&name)?.as_slice() == credentials.as_slice(),
                "the keyring holds different Vera validator credentials for this genesis"
            );
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

/// Reopen protected stable credentials against the installed genesis verbatim.
pub fn load_stable_deployment(
    data: &Path,
    key: &StoreKey,
    installed: &SoloPublicGenesis,
) -> anyhow::Result<SoloDeployment> {
    let keyring = WorkerKeyring::for_home(&super::vera_dir(data), key);
    load_stable_deployment_with(&keyring, installed)
}

pub(super) fn load_stable_deployment_with(
    keyring: &WorkerKeyring,
    installed: &SoloPublicGenesis,
) -> anyhow::Result<SoloDeployment> {
    let keyring = keyring.open_existing()?;
    let credentials = keyring.get(&stable_key_name(installed))?;
    let (validator, share) = credentials
        .split_at_checked(32)
        .context("the stored Vera validator key is incomplete")?;
    let keys = SoloKeys::decode(validator, share)?;
    let deployment = SoloDeployment::new(installed.record.clone(), keys);
    deployment.verify_custody()?;
    Ok(deployment)
}

fn stable_key_name(installed: &SoloPublicGenesis) -> String {
    format!(
        "vera-stable-deployment-{}",
        hex::encode(installed.genesis_id)
    )
}

/// Assemble the active role without dealing a deployment or opening a network listener.
pub fn configure_switchable_host(
    mut config: EmbeddedVeraConfig,
    installed: &SoloPublicGenesis,
    deployment: SoloDeployment,
    host: AuthenticatedHostAdmission,
    peer: AuthenticatedHostPeer,
    finality: Mldsa65FinalityConfig,
) -> anyhow::Result<EmbeddedVeraConfig> {
    ensure!(
        deployment.record() == installed.record.as_slice(),
        "the switchable role does not match the installed Vera genesis"
    );
    let (switching, transport) =
        authenticated_switching(&config, installed, host, peer, &finality)?;
    config.device = EmbeddedVeraDevice::Active {
        deployment: Box::new(deployment),
        switching: Some(switching),
    };
    config.transport = EmbeddedVeraTransport::PairedActive {
        transport,
        finality,
    };
    Ok(config)
}

fn authenticated_switching(
    config: &EmbeddedVeraConfig,
    installed: &SoloPublicGenesis,
    host: AuthenticatedHostAdmission,
    peer: AuthenticatedHostPeer,
    finality: &Mldsa65FinalityConfig,
) -> anyhow::Result<(Switching, HostTransport)> {
    ensure!(
        peer.genesis == installed.genesis_id,
        "the successor does not match the installed Vera genesis"
    );
    ensure!(
        config.rpc_listen.is_some(),
        "a switchable Vera host requires a local RPC listener"
    );
    let pin = vera_node::read_mldsa65_activation_pin(&config.data_dir)?
        .context("the switchable Vera host requires a local finality activation pin")?;
    ensure!(
        finality.activation_epoch == pin.epoch
            && finality.activation_commitment == pin.commitment.0
            && finality.epoch_length == installed.blocks_per_epoch
            && finality.required_through >= finality.activation_epoch
            && finality
                .required_through
                .get()
                .checked_mul(finality.epoch_length.get())
                .is_some(),
        "the switchable host's finality pins do not match the installed deployment"
    );
    let peer_key = peer.device.key.clone();
    let (switching, transport) = host.into_transport(
        vec![peer.device],
        HostTransport {
            allow_backups: true,
            ..Default::default()
        },
    );
    ensure!(
        transport
            .device_anchor
            .is_some_and(|anchor| anchor.genesis_id == installed.genesis_id)
            && switching.device_key.public_key() != peer_key,
        "the switchable host needs distinct devices from the installed deployment"
    );
    Ok((switching, transport))
}
