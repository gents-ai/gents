//! Preflight for destination-local staging under the protected home lock.

use std::sync::Arc;
use std::{
    io::Read as _,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{ensure, Context as _};
use commonware_codec::Encode as _;
use vera_embedded::{
    DeviceTransportAnchor, DeviceTransportEvidence, HostConfig, HostDevice, HostTransport,
    Mldsa65ActivationPin, Switching, TermChange,
};

use super::{
    device_transport::DeviceTransportKeys, embedded_vera, ensure_present, node_dir,
    recorded_connection, validate_consensus_key, VeraBackup, VeraConnection, VeraDeploymentAnchor,
};
use crate::local::{home as home_store, store_key};

struct StoppedBackup {
    claim: home_store::StoreLock,
    data: PathBuf,
    anchor: VeraDeploymentAnchor,
    backup: Box<VeraBackup>,
}

/// Claim an initialized backup and stage its local voter key.
pub async fn stage_backup_voter_key(
    home: &Path,
    node: &Arc<dyn crate::identity::NodeIdentity>,
    key_id: Option<[u8; 32]>,
) -> anyhow::Result<vera_embedded::StagedVoterKey> {
    let StoppedBackup {
        claim: _claim,
        data,
        anchor,
        backup,
    } = claim_stopped_backup(home, "voter key staging").await?;
    let key = store_key::open_home_store_key(home, &data).await?;
    let config = embedded_vera::prepare_backup(&data, &key, node, &anchor, &backup, true).await?;
    Ok(defra_node::stage_embedded_backup_voter(config, key_id).await?)
}

async fn claim_stopped_backup(home: &Path, operation: &str) -> anyhow::Result<StoppedBackup> {
    let data = home_store::default_data_dir(home);
    let claim = home_store::acquire_store(home, &data, home_store::STORE_RELEASE_WAIT)
        .await
        .context("claim the stopped Vera backup home")?;
    let Some(VeraConnection::EmbeddedBackup { anchor, backup, .. }) = recorded_connection(&data)?
    else {
        anyhow::bail!("{operation} requires an initialized embedded Vera backup");
    };
    ensure_present(&data)?;
    let installed = vera_embedded::read_solo_public_genesis(&node_dir(&data))
        .context("read the installed Vera backup genesis")?;
    ensure!(
        installed.genesis_id == anchor.genesis_id
            && installed.chain_id == anchor.deployment
            && hex::encode(installed.consensus_key.encode())
                == validate_consensus_key(&anchor.consensus_key)?,
        "installed Vera backup genesis differs from the home's deployment anchor"
    );
    Ok(StoppedBackup {
        claim,
        data,
        anchor,
        backup,
    })
}

/// Install a public holder proof in the stopped backup's cache at its exact takeover cut.
pub async fn install_backup_device_proof(
    home: &Path,
    change: &Path,
    evidence: &Path,
) -> anyhow::Result<TermChange> {
    let StoppedBackup {
        claim,
        data,
        anchor,
        backup,
    } = claim_stopped_backup(home, "device proof installation").await?;
    let home = home.to_owned();
    let change = change.to_owned();
    let evidence = evidence.to_owned();
    tokio::task::spawn_blocking(move || {
        let _claim = claim;
        let backup = *backup;
        let change: TermChange = serde_json::from_slice(&read_bounded(&change, 4096)?)?;
        ensure!(
            change.genesis_id.0 == anchor.genesis_id && change.holder.0 == backup.device,
            "the proposed change must name this backup's admitted Vera device"
        );
        let evidence = read_bounded(
            &evidence,
            vera_node::HybridTermAuthorization::RPC_RESPONSE_BYTES,
        )?;
        let pins = anchor
            .finality_transition
            .as_ref()
            .context("device proof installation requires independent Vera finality pins")?;
        let floor = pins
            .required_through
            .get()
            .checked_mul(pins.epoch_length.get())
            .context("the backup's certified revision floor is out of range")?;
        let original: DeviceTransportEvidence = serde_json::from_value(backup.evidence)?;
        let scope = DeviceTransportAnchor {
            genesis_id: anchor.genesis_id,
            device: backup.device,
            admission: backup.admission,
            minimum_height: floor.max(original.height()),
        };
        let init = home_store::read_init_config::<serde_json::Value, serde_json::Value>(&home)?
            .context("the Vera backup home is not initialized")?;
        let key = init
            .store_encryption
            .context("the Vera backup has no existing store key custody")?
            .load(&store_key::home_key_file(&home), &data)?;
        let (device, seed) =
            DeviceTransportKeys::for_home(&home, &key).promoted_role_credentials(scope)?;
        let config = HostConfig {
            data_dir: node_dir(&data),
            deployment: embedded_vera::deployment(&init.node_did, Some(&anchor.account), false),
            device: HostDevice::Backup {
                record: backup.record,
                active: backup.active,
                switching: Some(Switching::new(device, Vec::new())),
            },
            transport: HostTransport {
                device: Some(seed),
                device_anchor: Some(scope),
                ..Default::default()
            },
            listen: backup.listen,
            dialable: None,
            start_deadline: Duration::ZERO,
            stop_deadline: Duration::ZERO,
        };
        let pin = Mldsa65ActivationPin {
            epoch: pins.activation_epoch,
            commitment: pins.activation_commitment.into(),
            archive: None,
        };
        config.install_stopped_backup_device_transport_proof(pin, &change, &evidence)?;
        Ok(change)
    })
    .await?
}

fn read_bounded(path: &Path, max: usize) -> anyhow::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .with_context(|| format!("open {}", path.display()))?
        .take(max as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= max,
        "{} exceeds its proof size limit",
        path.display()
    );
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::read_bounded;

    #[test]
    fn installer_input_limit_is_inclusive() -> anyhow::Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        std::fs::write(file.path(), b"proof")?;
        assert_eq!(read_bounded(file.path(), 5)?, b"proof");
        assert!(read_bounded(file.path(), 4).is_err());
        Ok(())
    }
}
