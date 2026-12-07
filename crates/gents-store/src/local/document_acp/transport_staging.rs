use std::{path::Path, sync::Arc};

use anyhow::{ensure, Context as _};
use commonware_codec::Encode as _;
use defra_node::{keyring, EmbeddedVeraTransport};
use sha2::{Digest as _, Sha256};
use vera_crypto::mldsa65::SigningKey;
use vera_embedded::{DeviceTransportAnchor, TransportSeed};
use vera_modules::vera::mldsa65::ValidatorKeyEnrollment;
use zeroize::Zeroizing;

use super::{embedded_vera, ensure_present, node_dir, recorded_connection, VeraConnection};
use crate::{
    identity::NodeIdentity,
    local::{home, store_key},
};

/// Public proof for the destination-local validator transport credential.
#[derive(Debug)]
pub struct StagedValidatorTransportKey {
    pub key_id: [u8; 32],
    pub enrollment: ValidatorKeyEnrollment,
}

/// Stage one protected validator transport credential for this paired backup's admission.
/// Retrying with a newer operator sequence reuses the same key.
pub async fn stage_backup_validator_transport_key(
    home: &Path,
    node: &Arc<dyn NodeIdentity>,
) -> anyhow::Result<StagedValidatorTransportKey> {
    let data = home::default_data_dir(home);
    let claim = home::acquire_store(home, &data, home::STORE_RELEASE_WAIT)
        .await
        .context("claim the stopped Vera backup home")?;
    let Some(VeraConnection::EmbeddedBackup {
        anchor,
        backup,
        device_registration,
        ..
    }) = recorded_connection(&data)?
    else {
        anyhow::bail!("validator transport staging requires a paired Vera backup");
    };
    let device = identity::Did::new(node.did())?;
    crate::config_client::verified_publisher_node(device_registration, &device, &anchor.account)
        .context("the local Node is outside the paired Vera account")?;
    ensure_present(&data)?;
    let installed = vera_embedded::read_solo_public_genesis(&node_dir(&data))?;
    ensure!(
        installed.genesis_id == anchor.genesis_id
            && installed.chain_id == anchor.deployment
            && hex::encode(installed.consensus_key.encode()) == anchor.consensus_key,
        "the installed genesis does not match the paired backup"
    );
    let init = home::read_init_config::<serde_json::Value, serde_json::Value>(home)?
        .context("the Vera backup is not initialized")?;
    let key = init
        .store_encryption
        .context("the Vera backup has no recorded store key custody")?
        .load(&store_key::home_key_file(home), &data)?;
    let config = embedded_vera::prepare_backup(&data, &key, node, &anchor, &backup, true).await?;
    let EmbeddedVeraTransport::PairedBackup {
        transport,
        finality: Some(_),
    } = &config.transport
    else {
        anyhow::bail!("validator transport staging requires a pinned Vera backup");
    };
    let scope = transport
        .device_anchor
        .context("the backup admission is not verified")?;
    let keyring = Arc::clone(&config.keyring);
    let context = defra_node::embedded_backup_validator_enrollment(config).await?;
    ensure!(
        context.genesis.0 == scope.genesis_id,
        "the holder changed Vera deployments"
    );
    tokio::task::spawn_blocking(move || {
        let _claim = claim;
        let seed = stage_seed(keyring.as_ref(), scope)?;
        let signing_key = SigningKey::from_seed(&seed.encode());
        let enrollment = ValidatorKeyEnrollment::sign_transport(
            &scope.genesis_id,
            context.sequence,
            context.address.into(),
            context
                .identity
                .as_ref()
                .try_into()
                .context("invalid stable Vera identity")?,
            context.admission,
            &signing_key,
            &mut commonware_utils::sys_rng(),
        )?;
        Ok(StagedValidatorTransportKey {
            key_id: Sha256::digest(enrollment.public_key).into(),
            enrollment,
        })
    })
    .await?
}

fn candidate_name(scope: DeviceTransportAnchor) -> String {
    let mut digest = Sha256::new();
    digest.update(scope.genesis_id);
    digest.update(scope.device);
    digest.update(scope.admission.to_be_bytes());
    format!(
        "vera-validator-transport-stage-{}",
        hex::encode(digest.finalize())
    )
}

pub(super) fn load_seed(
    keyring: &dyn keyring::Keyring,
    scope: DeviceTransportAnchor,
) -> anyhow::Result<Option<TransportSeed>> {
    let seed = match keyring.get(&candidate_name(scope)) {
        Ok(bytes) => bytes,
        Err(keyring::Error::NotFound(_)) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let seed = seed
        .as_slice()
        .try_into()
        .context("invalid Vera validator transport seed length")?;
    Ok(Some(TransportSeed::new(Zeroizing::new(seed))))
}

fn stage_seed(
    keyring: &dyn keyring::Keyring,
    scope: DeviceTransportAnchor,
) -> anyhow::Result<TransportSeed> {
    if let Some(seed) = load_seed(keyring, scope)? {
        return Ok(seed);
    }
    let candidate = TransportSeed::generate()
        .map_err(|_| anyhow::anyhow!("cannot generate Vera validator transport seed"))?;
    match keyring.create(&candidate_name(scope), candidate.encode().as_ref()) {
        Ok(()) => Ok(candidate),
        Err(keyring::Error::AlreadyExists(_)) => {
            load_seed(keyring, scope)?.context("the competing transport key is unavailable")
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::store_key::StoreKey;

    #[test]
    fn stage_reuses_one_protected_key_only_for_the_paired_admission() -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        let key = StoreKey::from_host(&[24; 32])?;
        let keyring = embedded_vera::WorkerKeyring::for_home(home.path(), &key);
        let scope = DeviceTransportAnchor {
            genesis_id: [17; 32],
            device: [42; 32],
            admission: 2,
            minimum_height: 200,
        };
        assert!(load_seed(&keyring, scope)?.is_none());
        let first = stage_seed(&keyring, scope)?;
        assert_eq!(
            stage_seed(&keyring, scope)?.public_key(),
            first.public_key()
        );
        let advanced = DeviceTransportAnchor {
            minimum_height: 300,
            ..scope
        };
        assert_eq!(
            load_seed(&keyring, advanced)?.unwrap().public_key(),
            first.public_key()
        );
        let new_admission = DeviceTransportAnchor {
            admission: 3,
            ..scope
        };
        assert!(load_seed(&keyring, new_admission)?.is_none());
        assert_ne!(
            stage_seed(&keyring, new_admission)?.public_key(),
            first.public_key()
        );
        let foreign_genesis = DeviceTransportAnchor {
            genesis_id: [18; 32],
            ..scope
        };
        assert!(load_seed(&keyring, foreign_genesis)?.is_none());
        Ok(())
    }
}
