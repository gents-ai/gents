use std::io::{ErrorKind, Read as _, Write as _};
use std::net::{Ipv4Addr, SocketAddr};
use std::num::NonZeroU64;
use std::path::Path;

use anyhow::{Context as _, ensure};
use defra_node::{
    EmbeddedVeraConfig, EmbeddedVeraDevice, EmbeddedVeraTransport, Mldsa65FinalityConfig,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use vera_embedded::DeviceTransportEvidence;

use super::{AuthenticatedHostPeer, authenticated_switching, load_stable_deployment};
use crate::identity::NodeIdentity;
use crate::local::document_acp::{
    VeraBackup,
    device_transport::DeviceTransportKeys,
    live_pairing::{
        AuthenticatedHostAdmission, InstalledPairingHost, PairingFinality, recorded_host_admission,
    },
    node_dir,
};
use crate::local::store_key::StoreKey;
use vera_node::{DeviceRole, EmbeddedConfig, Mldsa65ActivationPin};

const MODE: &str = "vera-host-switching.json";
const MAX_BYTES: u64 = vera_node::HybridTermAuthorization::RPC_RESPONSE_BYTES as u64;

pub(in crate::local::document_acp) fn has_host_mode(data: &Path) -> std::io::Result<bool> {
    data.join(MODE).try_exists()
}

#[derive(Deserialize)]
struct ApprovedReplacement {
    embedded_backup: VeraBackup,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct HostMode {
    genesis_id: [u8; 32],
    device: [u8; 32],
    admission: u64,
    address: SocketAddr,
    evidence: DeviceTransportEvidence,
    signature: Vec<u8>,
}

impl HostMode {
    fn signing_payload(&self) -> Vec<u8> {
        let genesis = hex::encode(self.genesis_id);
        let device = hex::encode(self.device);
        let admission = self.admission.to_string();
        let address = self.address.to_string();
        gents_protocol::enrollment::canonical_domain_payload(
            "gents-vera-host-switching-v1",
            [
                genesis.as_str(),
                device.as_str(),
                admission.as_str(),
                address.as_str(),
            ],
        )
    }

    async fn authenticate(
        &self,
        data: &Path,
        key: &StoreKey,
        host: &dyn NodeIdentity,
        installed: &InstalledPairingHost,
    ) -> anyhow::Result<(
        AuthenticatedHostAdmission,
        AuthenticatedHostPeer,
        Mldsa65FinalityConfig,
    )> {
        ensure!(
            self.genesis_id == installed.genesis.genesis_id
                && host
                    .verify(host.did(), &self.signing_payload(), &self.signature)
                    .await?,
            "the original host did not authorize this Vera switching route"
        );
        let (PairingFinality::Transition(trust), Some(pins)) =
            (&installed.finality, &installed.anchor.finality_transition)
        else {
            anyhow::bail!("switchable Vera startup requires an installed ML-DSA activation pin");
        };
        let local = recorded_host_admission(data)?
            .context("enroll the original Vera host before migrating custody")?;
        ensure!(
            local.request.device != self.device,
            "the replacement is the original Vera host"
        );
        let floor = pins
            .activation_epoch
            .get()
            .checked_mul(pins.epoch_length.get())
            .context("the Vera activation revision is out of range")?;
        let through = local.evidence.height().max(self.evidence.height()) / pins.epoch_length.get();
        ensure!(
            trust.refresh_through(through).await?,
            "the local Vera checkpoint schedule does not cover both device admissions"
        );
        let home = data
            .parent()
            .context("the Vera host has no home directory")?;
        let keys = DeviceTransportKeys::for_home(home, key);
        let own = local
            .verify(&installed.anchor, host, &keys, floor, &installed.finality)
            .await?;
        let peer = AuthenticatedHostPeer::verify(
            &installed.genesis,
            self.device,
            self.address,
            self.admission,
            &self.evidence,
            floor,
            &installed.finality,
        )?;
        let finality = Mldsa65FinalityConfig {
            activation_commitment: pins.activation_commitment,
            activation_epoch: pins.activation_epoch,
            epoch_length: pins.epoch_length,
            required_through: pins
                .required_through
                .max(NonZeroU64::new(through).unwrap_or(pins.activation_epoch)),
            evidence_dir: node_dir(data).join("committee-evidence"),
        };
        Ok((own, peer, finality))
    }
}

pub(in crate::local::document_acp) struct PreparedHostMode(Vec<u8>);

pub(in crate::local::document_acp) async fn prepare_host_mode(
    data: &Path,
    key: &StoreKey,
    host: &dyn NodeIdentity,
    installed: &InstalledPairingHost,
    replacement: &Path,
    address: SocketAddr,
) -> anyhow::Result<PreparedHostMode> {
    let admission: ApprovedReplacement = read_record(replacement)?
        .context("the approved replacement admission file does not exist")?;
    let replacement = admission.embedded_backup;
    ensure!(
        replacement.record == installed.genesis.record,
        "the replacement was paired to another Vera deployment"
    );
    let path = data.join(MODE);
    let mode = if let Some(mode) = read_record::<HostMode>(&path)? {
        ensure!(
            (mode.device, mode.admission, mode.address)
                == (replacement.device, replacement.admission, address),
            "the stored Vera switching mode names a different replacement or address"
        );
        mode
    } else {
        let mut mode = HostMode {
            genesis_id: installed.genesis.genesis_id,
            device: replacement.device,
            admission: replacement.admission,
            address,
            evidence: serde_json::from_value(replacement.evidence)?,
            signature: Vec::new(),
        };
        mode.signature = host.sign(&mode.signing_payload()).await?;
        mode
    };
    mode.authenticate(data, key, host, installed).await?;
    let bytes = serde_json::to_vec(&mode)?;
    ensure!(
        bytes.len() as u64 <= MAX_BYTES,
        "the Vera switching mode record is too large"
    );
    Ok(PreparedHostMode(bytes))
}

impl PreparedHostMode {
    /// Publish before Vera records migration and removes its legacy key files.
    pub(in crate::local::document_acp) fn persist(self, data: &Path) -> anyhow::Result<()> {
        let mut staged = tempfile::NamedTempFile::new_in(data)?;
        staged.write_all(&self.0)?;
        staged.as_file().sync_all()?;
        staged.persist(data.join(MODE))?;
        #[cfg(unix)]
        std::fs::File::open(data)?.sync_all()?;
        Ok(())
    }
}

pub(in crate::local::document_acp) async fn prepare_recorded_host(
    mut config: EmbeddedVeraConfig,
    data: &Path,
    key: &StoreKey,
    host: &dyn NodeIdentity,
) -> anyhow::Result<EmbeddedVeraConfig> {
    let Some(mode) = read_record::<HostMode>(&data.join(MODE))? else {
        return Ok(config);
    };
    let installed = InstalledPairingHost::read(data)?;
    ensure!(
        vera_node::has_migrated_legacy_solo_custody(
            &config.data_dir,
            installed.genesis.genesis_id.into()
        )
        .context("Vera host custody migration is incomplete")?,
        "complete the Vera host custody migration before starting this home"
    );
    let (own, peer, finality) = mode.authenticate(data, key, host, &installed).await?;
    if config.rpc_listen.is_none() {
        config.rpc_listen = Some(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));
    }
    let (switching, transport) =
        authenticated_switching(&config, &installed.genesis, own, peer, &finality)?;
    let mut public = EmbeddedConfig::new(
        config.data_dir.clone(),
        installed.genesis.identity()?,
        config.listen,
    );
    public.switching = Some(switching);
    public.transport = transport;
    public.finality_pin = Some(Mldsa65ActivationPin {
        epoch: finality.activation_epoch,
        commitment: finality.activation_commitment.into(),
        archive: None,
    });
    let (public, recovered) = tokio::task::spawn_blocking(move || {
        let recovered = public.recover_retired_backup()?;
        Ok::<_, vera_node::EmbedError>((public, recovered))
    })
    .await??;
    if let Some(recovered) = recovered {
        let DeviceRole::Backup(backup) = recovered.role else {
            anyhow::bail!("retired Vera recovery did not select a backup");
        };
        config.device = EmbeddedVeraDevice::Backup {
            record: backup.record,
            active: backup.active,
            switching: recovered.switching,
        };
        config.transport = EmbeddedVeraTransport::PairedBackup {
            transport: recovered.transport,
            finality: Some(finality),
        };
    } else {
        let deployment = load_stable_deployment(data, key, &installed.genesis)?;
        config.device = EmbeddedVeraDevice::Active {
            deployment: Box::new(deployment),
            switching: public.switching,
        };
        config.transport = EmbeddedVeraTransport::PairedActive {
            transport: public.transport,
            finality,
        };
    }
    Ok(config)
}

fn read_record<T: DeserializeOwned>(path: &Path) -> anyhow::Result<Option<T>> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_BYTES,
        "the Vera switching record is too large"
    );
    Ok(Some(serde_json::from_slice(&bytes)?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetiredTermRequest {
    change: vera_embedded::TermChange,
    evidence: vera_embedded::HybridTermEvidence,
}

/// Approve the nominated successor at the stopped original host's retired cut.
pub async fn approve_stopped_retired_term(
    home: &Path,
    host: &dyn NodeIdentity,
    request: &Path,
) -> anyhow::Result<vera_embedded::HybridDeviceApproval> {
    let request = read_record::<RetiredTermRequest>(request)
        .context("read the proposed retired Vera term")?
        .context("the retired Vera term request does not exist")?;
    let (claim, config) = stopped_original(home, host).await?;
    Ok(tokio::task::spawn_blocking(move || {
        let _claim = claim;
        config.approve_stopped_retired_hybrid_term(&request.change, request.evidence)
    })
    .await??)
}

/// Authenticate the running successor and record Follow on a stopped original home.
pub async fn recover_stopped_retired_follow(
    home: &Path,
    host: &dyn NodeIdentity,
    successor_rpc: String,
) -> anyhow::Result<vera_embedded::TermChange> {
    let successor_rpc =
        reqwest::Url::parse(&super::super::external_vera::parse_rpc_url(&successor_rpc)?)?;
    ensure!(
        successor_rpc.scheme() == "http"
            && successor_rpc.path() == "/"
            && successor_rpc.query().is_none()
            && successor_rpc.fragment().is_none(),
        "the successor must serve Vera at its direct HTTP listener root"
    );
    let (claim, config) = stopped_original(home, host).await?;
    tokio::spawn(async move {
        let (claim, config, query) = tokio::task::spawn_blocking(move || {
            let result = match config.verify_stopped_retired_hybrid_follow()? {
                Some(change) => Ok(change),
                None => Err(config.prepare_stopped_retired_hybrid_follow()?),
            };
            Ok::<_, vera_node::EmbedError>((claim, config, result))
        })
        .await??;
        let _claim = claim;
        let query = match query {
            Ok(change) => return Ok(change),
            Err(query) => query,
        };
        let reply = vera_embedded::VeraClient::new_direct(successor_rpc.as_str())?
            .answer_hybrid_term_query(&query)
            .await
            .context("ask the successor to authenticate its Vera route")?;
        let authorization = serde_json::from_value(reply)?;
        Ok(config
            .accept_stopped_retired_hybrid_follow(authorization)
            .await?)
    })
    .await?
}

async fn stopped_original(
    home: &Path,
    host: &dyn NodeIdentity,
) -> anyhow::Result<(crate::local::home::StoreLock, EmbeddedConfig)> {
    use crate::local::{home as home_store, store_key};

    let data = home_store::default_data_dir(home);
    let claim = home_store::acquire_store(home, &data, home_store::STORE_RELEASE_WAIT)
        .await
        .context("claim the stopped original Vera host")?;
    let mode = read_record::<HostMode>(&data.join(MODE))?
        .context("the original Vera host has no signed switching mode")?;
    let installed = InstalledPairingHost::read(&data)?;
    let directory = node_dir(&data);
    ensure!(
        vera_node::has_migrated_legacy_solo_custody(
            &directory,
            installed.genesis.genesis_id.into()
        )?,
        "the original Vera host's custody migration is incomplete"
    );
    let init = home_store::read_init_config::<serde_json::Value, serde_json::Value>(home)?
        .context("the original Vera host is not initialized")?;
    let key = init
        .store_encryption
        .context("the original Vera host has no recorded store key custody")?
        .load(&store_key::home_key_file(home), &data)?;
    let (own, peer, finality) = mode.authenticate(&data, &key, host, &installed).await?;
    let (switching, transport) = own.into_transport(vec![peer.device], Default::default());
    let mut config = vera_node::EmbeddedConfig::new(
        directory,
        installed.genesis.identity()?,
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
    );
    config.switching = Some(switching);
    config.transport = transport;
    config.finality_pin = Some(vera_node::Mldsa65ActivationPin {
        epoch: finality.activation_epoch,
        commitment: finality.activation_commitment.into(),
        archive: None,
    });
    Ok((claim, config))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_approval_rejects_oversized_requests() -> anyhow::Result<()> {
        let request = tempfile::NamedTempFile::new()?;
        request.as_file().set_len(MAX_BYTES + 1)?;
        let error = read_record::<RetiredTermRequest>(request.path())
            .err()
            .context("an oversized request must fail before JSON decoding")?;
        assert!(error.to_string().contains("too large"));
        Ok(())
    }
}
