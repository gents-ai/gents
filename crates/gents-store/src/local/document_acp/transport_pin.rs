use std::{
    io::Read as _,
    num::NonZeroU64,
    path::{Path, PathBuf},
};

use anyhow::{ensure, Context as _};
use commonware_codec::Encode as _;
use serde::Deserialize;
use serde_json::value::RawValue;
use vera_node::{Mldsa65ActivationPin, SoloPublicGenesis};

use super::{
    ensure_present, live_pairing::InstalledPairingHost, node_dir, recorded_deployment,
    VeraConnection, VeraFinalityCheckpoint,
};
use crate::local::home;

const MAX_PROOFS: usize = 64;
const MAX_PROOF_BYTES: usize = vera_node::HybridTermAuthorization::RPC_RESPONSE_BYTES;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TransportProofBundle<'a> {
    #[serde(borrow)]
    proofs: Vec<&'a RawValue>,
}

/// Enable capture of the initial validator transport proof on the stopped original host.
pub async fn prepare_transport_pin(
    home: &Path,
    activation_epoch: NonZeroU64,
    commitment: [u8; 32],
) -> anyhow::Result<[u8; 32]> {
    let (claim, data) = claim_transport_home(home).await?;
    let directory = node_dir(&data);
    let genesis = InstalledPairingHost::read(&data)?.genesis.genesis_id;
    tokio::task::spawn_blocking(move || {
        let _claim = claim;
        vera_node::prepare_solo_transport_pin(
            &directory,
            genesis.into(),
            activation_epoch,
            commitment.into(),
        )?;
        Ok(genesis)
    })
    .await?
}

/// Install exact transport proofs on an initialized, stopped hybrid Vera home.
pub async fn install_transport_pin(
    home: &Path,
    activation_epoch: NonZeroU64,
    commitment: [u8; 32],
    through_epoch: NonZeroU64,
    bundle: &Path,
) -> anyhow::Result<[u8; 32]> {
    let (claim, data) = claim_transport_home(home).await?;
    let directory = node_dir(&data);
    let (installed, finality) = installed_transport_scope(&data)?;
    let genesis = installed.genesis_id;
    let bundle = bundle.to_owned();
    tokio::task::spawn_blocking(move || {
        let _claim = claim;
        let proofs = read_bundle(&bundle, activation_epoch, through_epoch)?;
        vera_node::install_solo_transport_pin(
            &directory,
            genesis.into(),
            activation_epoch,
            commitment.into(),
            through_epoch,
            finality,
            &proofs,
        )?;
        Ok(genesis)
    })
    .await?
}

/// Export a stopped original host's public transport proof in the install bundle format.
pub async fn export_retired_transport_proof(home: &Path) -> anyhow::Result<serde_json::Value> {
    let data = home::default_data_dir(home);
    tokio::task::spawn_blocking(move || {
        ensure_present(&data)?;
        let directory = node_dir(&data);
        let host = InstalledPairingHost::read(&data)?;
        let finality = finality_pin(host.anchor.finality_transition);
        let proof = vera_node::export_retired_solo_transport_proof(
            &directory,
            host.genesis.genesis_id.into(),
            finality,
        )?;
        Ok(serde_json::json!({ "proofs": [proof] }))
    })
    .await?
}

async fn claim_transport_home(home: &Path) -> anyhow::Result<(home::StoreLock, PathBuf)> {
    let data = home::default_data_dir(home);
    let claim = home::acquire_store(home, &data, home::STORE_RELEASE_WAIT)
        .await
        .context("claim the stopped Vera home")?;
    ensure_present(&data)?;
    Ok((claim, data))
}

fn installed_transport_scope(
    data: &Path,
) -> anyhow::Result<(SoloPublicGenesis, Option<Mldsa65ActivationPin>)> {
    let recorded =
        recorded_deployment(data)?.context("the home has no recorded Vera deployment")?;
    let (installed, finality) = match recorded.connection {
        VeraConnection::Host {
            hybrid_transport: true,
            ..
        } => {
            let host = InstalledPairingHost::read(data)?;
            (host.genesis, host.anchor.finality_transition)
        }
        VeraConnection::EmbeddedBackup { anchor, backup, .. } => {
            anchor.validate()?;
            let installed = vera_node::read_solo_public_genesis(&node_dir(data))?;
            ensure!(
                installed.genesis_id == anchor.genesis_id
                    && installed.chain_id == anchor.deployment
                    && installed.record == backup.record
                    && hex::encode(installed.consensus_key.encode())
                        == super::validate_consensus_key(&anchor.consensus_key)?
                    && anchor
                        .finality_transition
                        .as_ref()
                        .is_none_or(|pin| pin.epoch_length == installed.blocks_per_epoch),
                "the installed backup genesis differs from its paired Vera deployment"
            );
            (installed, anchor.finality_transition)
        }
        _ => {
            anyhow::bail!("transport pin installation requires a hybrid Vera host or paired backup")
        }
    };
    ensure!(
        hex::encode(installed.consensus_key.encode()) == recorded.consensus_key,
        "the installed Vera genesis differs from the recorded consensus key"
    );
    Ok((installed, finality_pin(finality)))
}

fn finality_pin(finality: Option<VeraFinalityCheckpoint>) -> Option<Mldsa65ActivationPin> {
    finality.map(|pins| Mldsa65ActivationPin {
        epoch: pins.activation_epoch,
        commitment: pins.activation_commitment.into(),
        archive: None,
    })
}

fn read_bundle(
    path: &Path,
    activation: NonZeroU64,
    through: NonZeroU64,
) -> anyhow::Result<Vec<Vec<u8>>> {
    let limit = through
        .get()
        .checked_sub(activation.get())
        .and_then(|span| span.checked_add(1))
        .context("the Vera transport epoch range is invalid")?
        .min(MAX_PROOFS as u64) as usize;
    let maximum = (limit * (MAX_PROOF_BYTES + 1) + 64) as u64;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(maximum + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= maximum,
        "the Vera transport proof bundle is too large"
    );
    let bundle: TransportProofBundle<'_> = serde_json::from_slice(&bytes)?;
    ensure!(
        !bundle.proofs.is_empty() && bundle.proofs.len() <= limit,
        "the transport bundle has an invalid number of proofs"
    );
    bundle
        .proofs
        .into_iter()
        .map(|proof| {
            let bytes = proof.get().as_bytes();
            ensure!(
                bytes.len() <= MAX_PROOF_BYTES,
                "a Vera transport proof exceeds the size limit"
            );
            Ok(bytes.to_vec())
        })
        .collect()
}
