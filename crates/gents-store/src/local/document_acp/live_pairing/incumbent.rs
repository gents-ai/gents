use std::io::{ErrorKind, Read as _, Write as _};
use std::net::SocketAddr;
use std::path::Path;

use anyhow::{ensure, Context as _};
use serde::{Deserialize, Serialize};
use vera_embedded::{
    Device, DeviceKey, DeviceTransportAnchor, DeviceTransportEvidence, FinalityTrust,
    HostTransport, Switching, TransportSeed,
};

use super::{
    super::{
        embedded_vera::WorkerKeyring,
        host_switching::{load_stable_deployment, prepare_host_mode, store_stable_deployment},
    },
    DeviceTransportKeys, InstalledPairingHost, LivePairingHost, VeraDeploymentAnchor,
    VeraJoinRequest,
};
use crate::identity::NodeIdentity;
use crate::local::{home, store_key};

pub(super) const ADMISSION_RECORD: &str = "vera-host-admission.json";
const ADMISSION_MAX_BYTES: usize = vera_node::HybridTermAuthorization::RPC_RESPONSE_BYTES;

/// Public pairing provenance saved in the home data directory at
/// `vera-host-admission.json`. Private credentials stay in the home keyring.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VeraHostAdmission {
    pub anchor: VeraDeploymentAnchor,
    pub request: VeraJoinRequest,
    pub admission: u64,
    pub evidence: DeviceTransportEvidence,
}

/// A certified host admission backed by the protected keys on this device.
pub struct AuthenticatedHostAdmission {
    anchor: DeviceTransportAnchor,
    device: DeviceKey,
    transport: TransportSeed,
}

impl VeraHostAdmission {
    /// Verify against the installed deployment, its recorded account and scope,
    /// and a finality verifier anchored independently of this admission record.
    /// The protected credentials must already exist.
    pub async fn verify(
        &self,
        expected: &VeraDeploymentAnchor,
        host: &dyn NodeIdentity,
        keys: &DeviceTransportKeys,
        minimum_revision: u64,
        trust: &impl FinalityTrust,
    ) -> anyhow::Result<AuthenticatedHostAdmission> {
        expected.validate()?;
        ensure!(
            self.anchor == *expected && self.request.genesis_id == expected.genesis_id,
            "the host admission belongs to another Vera deployment or account"
        );
        ensure!(
            self.request.node.as_str() == host.did(),
            "the host admission belongs to another Node"
        );
        self.request.verify_signature(host).await?;
        let anchor = DeviceTransportAnchor {
            genesis_id: expected.genesis_id,
            device: self.request.device,
            admission: self.admission,
            minimum_height: minimum_revision,
        };
        let (device, transport) =
            keys.certified_existing_credentials(anchor, &self.evidence, trust)?;
        Ok(AuthenticatedHostAdmission {
            anchor: DeviceTransportAnchor {
                minimum_height: self.evidence.height(),
                ..anchor
            },
            device,
            transport,
        })
    }
}

impl AuthenticatedHostAdmission {
    /// Attach the certified device keys to existing in-memory host transport settings.
    pub fn into_transport(
        self,
        peers: Vec<Device>,
        mut transport: HostTransport,
    ) -> (Switching, HostTransport) {
        transport.device = Some(self.transport);
        transport.device_anchor = Some(self.anchor);
        (Switching::new(self.device, peers), transport)
    }
}

/// Read the recorded provenance. A caller must verify the signed request and
/// certified evidence against the installed deployment before using it to open a role.
pub fn recorded_host_admission(data: &Path) -> anyhow::Result<Option<VeraHostAdmission>> {
    let file = match std::fs::File::open(data.join(ADMISSION_RECORD)) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.take((ADMISSION_MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= ADMISSION_MAX_BYTES,
        "Vera host admission record is too large"
    );
    Ok(Some(serde_json::from_slice(&bytes)?))
}

/// Admit the running host's locally protected device key under its existing
/// deployment and operator policy.
pub async fn enroll_host(
    home: &Path,
    host: &dyn NodeIdentity,
    account: &dyn NodeIdentity,
) -> anyhow::Result<VeraHostAdmission> {
    let data = home::default_data_dir(home);
    let pairing = LivePairingHost::for_home(&data, host, account).await?;
    let key = store_key::open_home_store_key(home, &data).await?;
    pairing
        .enroll_incumbent(&data, &DeviceTransportKeys::for_home(home, &key))
        .await
}

/// Move the stopped host's original validator credentials into protected home custody.
pub async fn migrate_host_custody(
    home: &Path,
    host: &dyn NodeIdentity,
    replacement_admission: &Path,
    replacement_peer: SocketAddr,
) -> anyhow::Result<[u8; 32]> {
    let data = home::default_data_dir(home);
    let claim = home::acquire_store(home, &data, home::STORE_RELEASE_WAIT)
        .await
        .context("claim the stopped Vera host home")?;
    super::super::ensure_present(&data)?;
    let installed = InstalledPairingHost::read(&data)?;
    ensure!(
        installed.peer_port.is_some(),
        "the original Vera host needs a fixed consensus port for switching"
    );
    let init = home::read_init_config::<serde_json::Value, serde_json::Value>(home)?
        .context("the Vera host home is not initialized")?;
    let key = init
        .store_encryption
        .context("the Vera host has no recorded store key custody")?
        .load(&store_key::home_key_file(home), &data)?;
    let worker_keys =
        WorkerKeyring::for_home(&super::super::vera_dir(&data), &key).open_existing()?;
    let validator_transport = defra_node::read_embedded_validator_transport_key(&worker_keys)?;
    let mode = prepare_host_mode(
        &data,
        &key,
        host,
        &installed,
        replacement_admission,
        replacement_peer,
    )
    .await?;
    let pins = installed
        .anchor
        .finality_transition
        .context("switchable Vera startup needs the local activation pin")?;
    let pin = vera_node::Mldsa65ActivationPin {
        epoch: pins.activation_epoch,
        commitment: pins.activation_commitment.into(),
        archive: None,
    };
    let genesis = installed.genesis;
    let genesis_id = genesis.genesis_id;
    tokio::task::spawn_blocking(move || {
        let _claim = claim;
        vera_node::migrate_legacy_mldsa65_solo_custody(
            &super::node_dir(&data),
            genesis_id.into(),
            pin,
            &validator_transport,
            |observed, legacy| {
                ensure!(
                    observed.0 == genesis_id,
                    "the Vera genesis changed during custody migration"
                );
                if let Some(legacy) = legacy {
                    let deployment =
                        vera_node::SoloDeployment::new(genesis.record.clone(), legacy.clone());
                    store_stable_deployment(&data, &key, &genesis, &deployment)?;
                }
                let stored = load_stable_deployment(&data, &key, &genesis)?;
                mode.persist(&data)?;
                Ok(stored.keys().clone())
            },
        )
    })
    .await??;
    Ok(genesis_id)
}

impl LivePairingHost<'_> {
    pub(super) async fn enroll_incumbent(
        &self,
        data: &Path,
        keys: &DeviceTransportKeys,
    ) -> anyhow::Result<VeraHostAdmission> {
        let (_, state, _) = self.administration(0).await?;
        ensure!(
            self.host.did() != self.account.did()
                && [self.host.did(), self.account.did()].iter().all(|did| state
                    .policy
                    .keys
                    .iter()
                    .any(|operator| operator == *did)),
            "host enrollment requires the recorded host and account operators"
        );
        let request = VeraJoinRequest::stage(keys, self.anchor.genesis_id, self.host).await?;
        let challenge = self.challenge(&request).await?;
        let enrollment = keys.stage(&challenge.transport)?;
        let (admission, evidence) = self.certify_enrollment(&request, &enrollment).await?;
        let record = VeraHostAdmission {
            anchor: challenge.anchor,
            request,
            admission,
            evidence,
        };
        let directory = data.to_owned();
        let bytes = serde_json::to_vec(&record)?;
        ensure!(
            bytes.len() <= ADMISSION_MAX_BYTES,
            "Vera host admission record is too large"
        );
        tokio::task::spawn_blocking(move || publish(&directory, &bytes))
            .await?
            .context("record the certified Vera host admission")?;
        Ok(record)
    }
}

fn publish(data: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut staged = tempfile::NamedTempFile::new_in(data)?;
    staged.write_all(bytes)?;
    staged.as_file().sync_all()?;
    staged.persist(data.join(ADMISSION_RECORD))?;
    #[cfg(unix)]
    std::fs::File::open(data)?.sync_all()?;
    Ok(())
}
