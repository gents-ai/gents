use std::{net::SocketAddr, path::Path, sync::Arc};

use anyhow::{ensure, Context as _};
use commonware_codec::{Copying, DecodeExt as _, Encode as _};
use defra_node::{
    EmbeddedVeraConfig, EmbeddedVeraDevice, EmbeddedVeraTransport, Mldsa65FinalityConfig,
};
use vera_embedded::{Device, DeviceTransportAnchor, DeviceTransportEvidence, PublicKey, Switching};
use vera_node::{EmbeddedConfig, Mldsa65ActivationPin};

use super::{
    device_transport::DeviceTransportKeys,
    embedded_vera::{self, WorkerKeyring},
    host_switching::load_stable_deployment_with,
    node_dir, transport_staging, vera_dir, VeraBackup, VeraDeploymentAnchor,
};
use crate::{identity::NodeIdentity, local::store_key::StoreKey};

/// Select an authenticated promoted role locally before contacting the recorded incumbent.
pub(super) async fn prepare(
    data: &Path,
    key: &StoreKey,
    node: &Arc<dyn NodeIdentity>,
    anchor: &VeraDeploymentAnchor,
    backup: &VeraBackup,
    rpc_listen: Option<SocketAddr>,
) -> anyhow::Result<Option<EmbeddedVeraConfig>> {
    let mut public = EmbeddedConfig::backup(
        node_dir(data),
        backup.record.clone(),
        backup.listen,
        backup.active,
    )?;
    let scope = DeviceTransportAnchor {
        genesis_id: anchor.genesis_id,
        device: backup.device,
        admission: backup.admission,
        minimum_height: 0,
    };
    public.transport.device_anchor = Some(scope);
    let public = tokio::task::spawn_blocking(move || {
        Ok::<_, anyhow::Error>(public.has_promoted_active_intent()?.then_some(public))
    })
    .await??;
    let Some(mut public) = public else {
        return Ok(None);
    };

    let rpc_listen = rpc_listen.context("the promoted Vera device has no recorded RPC listener")?;
    let pins = anchor
        .finality_transition
        .clone()
        .context("the promoted Vera device has no independently pinned finality schedule")?;
    let evidence: DeviceTransportEvidence = serde_json::from_value(backup.evidence.clone())?;
    let floor = pins
        .required_through
        .get()
        .checked_mul(pins.epoch_length.get())
        .context("the Vera finality proof floor is out of range")?;
    let scope = DeviceTransportAnchor {
        minimum_height: floor.max(evidence.height()),
        ..scope
    };
    let peers = backup
        .peers
        .iter()
        .map(|peer| {
            Ok(Device {
                key: PublicKey::decode(Copying(peer.key.as_slice()))?,
                address: peer.address,
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let home = data
        .parent()
        .context("the Vera backup has no home directory")?;
    let keys = DeviceTransportKeys::for_home(home, key);
    let worker = WorkerKeyring::for_home(&vera_dir(data), key);
    let consensus_key = super::validate_consensus_key(&anchor.consensus_key)?;
    let chain = anchor.deployment;
    let expected_epoch = pins.epoch_length;
    let pin = Mldsa65ActivationPin {
        epoch: pins.activation_epoch,
        commitment: pins.activation_commitment.into(),
        archive: None,
    };
    let recovered = tokio::task::spawn_blocking(move || {
        let installed = vera_node::read_solo_public_genesis(&public.data_dir)?;
        let vera_node::DeviceRole::Backup(recorded) = &public.role else {
            anyhow::bail!("promotion recovery requires the paired backup record");
        };
        ensure!(
            installed.genesis_id == scope.genesis_id
                && installed.chain_id == chain
                && installed.record == recorded.record
                && installed.blocks_per_epoch == expected_epoch
                && hex::encode(installed.consensus_key.encode()) == consensus_key,
            "the installed Vera genesis differs from the promoted device's paired deployment"
        );
        let stable = load_stable_deployment_with(&worker, &installed)?;
        let (device, seed) = keys.promoted_role_credentials(scope)?;
        public.switching = Some(Switching::new(device, peers));
        public.transport.device = Some(seed);
        public.transport.device_anchor = Some(scope);
        public.transport.validator = Some(
            transport_staging::load_seed(&worker.open_existing()?, scope)?
                .context("the promoted Vera device has no staged validator transport key")?,
        );
        public.finality_pin = Some(pin);
        let recovered = public
            .recover_promoted_active(Some(stable.keys().clone()))?
            .context("the promoted Vera term changed during recovery")?;
        Ok::<_, anyhow::Error>(recovered)
    })
    .await??;
    ensure!(
        matches!(recovered.role, vera_node::DeviceRole::Active),
        "Vera did not select its active role"
    );
    let deployment = recovered
        .deployment
        .context("the recovered active Vera deployment has no validator keys")?;
    let finality = Mldsa65FinalityConfig {
        activation_commitment: pins.activation_commitment,
        activation_epoch: pins.activation_epoch,
        epoch_length: pins.epoch_length,
        required_through: pins.required_through,
        evidence_dir: node_dir(data).join("committee-evidence"),
    };
    let config_transport = EmbeddedVeraTransport::PairedActive {
        transport: recovered.transport,
        finality,
    };
    let mut config = embedded_vera::configuration(
        data,
        None,
        embedded_vera::deployment(node.did(), Some(&anchor.account), false),
        config_transport,
        key,
        node,
    );
    config.device = EmbeddedVeraDevice::Active {
        deployment: Box::new(deployment),
        switching: recovered.switching,
    };
    config.listen = backup.listen;
    config.rpc_listen = Some(rpc_listen);
    Ok(Some(config))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::KeyIdentity;

    #[tokio::test]
    async fn ordinary_backup_skips_local_promotion_without_opening_credentials(
    ) -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        let data = home.path().join("data");
        std::fs::create_dir_all(node_dir(&data))?;
        let node: Arc<dyn NodeIdentity> = Arc::new(KeyIdentity::generate()?);
        let owner = identity::Did::new(KeyIdentity::generate()?.did())?;
        let deployment = embedded_vera::deployment(node.did(), Some(&owner), false);
        let active = "127.0.0.1:1".parse()?;
        let record = deployment.deal(active)?.record().to_vec();
        let anchor = VeraDeploymentAnchor {
            account: owner,
            host_node: "fixture-host".into(),
            group: "fixture-group".into(),
            deployment: deployment.chain_id,
            consensus_key: String::new(),
            genesis_id: [17; 32],
            finality_transition: None,
            rpc_urls: Vec::new(),
        };
        let backup = VeraBackup {
            record,
            active,
            listen: "127.0.0.1:0".parse()?,
            peers: Vec::new(),
            proof_rpc: "http://127.0.0.1:1".into(),
            device: [18; 32],
            admission: 1,
            evidence: serde_json::Value::Null,
        };
        let key = StoreKey::from_host(&[19; 32])?;
        assert!(prepare(&data, &key, &node, &anchor, &backup, None)
            .await?
            .is_none());
        assert!(!DeviceTransportKeys::has_custody(home.path())?);
        assert!(!vera_dir(&data).join("keys").exists());
        Ok(())
    }
}
