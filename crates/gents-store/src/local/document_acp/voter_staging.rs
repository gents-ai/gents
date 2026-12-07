//! Preflight for destination-local staging under the protected home lock.

use std::path::Path;
use std::sync::Arc;

use anyhow::{ensure, Context as _};
use commonware_codec::Encode as _;

use super::{
    ensure_present, node_dir, recorded_connection, validate_consensus_key, VeraConnection,
};

/// Claim an initialized backup and stage its local voter key.
pub async fn stage_backup_voter_key(
    home: &Path,
    node: &Arc<dyn crate::identity::NodeIdentity>,
    key_id: Option<[u8; 32]>,
) -> anyhow::Result<vera_embedded::StagedVoterKey> {
    use crate::local::{home as home_store, store_key};

    let data = home_store::default_data_dir(home);
    let _claim = home_store::acquire_store(home, &data, home_store::STORE_RELEASE_WAIT)
        .await
        .context("claim the stopped Vera backup home")?;
    let Some(VeraConnection::EmbeddedBackup { anchor, backup, .. }) = recorded_connection(&data)?
    else {
        anyhow::bail!("voter key staging requires an initialized embedded Vera backup");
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
    let key = store_key::open_home_store_key(home, &data).await?;
    let config =
        super::embedded_vera::prepare_backup(&data, &key, node, &anchor, &backup, true).await?;
    Ok(defra_node::stage_embedded_backup_voter(config, key_id).await?)
}
