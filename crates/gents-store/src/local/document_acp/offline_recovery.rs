use std::{path::Path, sync::Arc};

use anyhow::{ensure, Context as _, Result};
use gents_protocol::operations::p2p::AccountRecoveryReceipt;

use super::{role, switch, terms, AccountRecoveryProposal, Open, SharedDevice, VeraConnection};
use crate::client_journal::paths::DesktopPaths;
use crate::config_client::{
    account_recovery::{journal_recovery_proposal, verify_proposal, RecoveryExpectation},
    ClientSigningCapability,
};
use crate::identity::NodeIdentity;
use crate::local::store_key::StoreKey;

pub(crate) async fn recover_locked(
    data: &Path,
    key: &StoreKey,
    node: &Arc<dyn NodeIdentity>,
    signer: &ClientSigningCapability,
    paths: &DesktopPaths,
    expected: &RecoveryExpectation,
) -> Result<AccountRecoveryReceipt> {
    let record = super::recorded_deployment(data)?.context("this home has no Vera deployment")?;
    let VeraConnection::Shared {
        account,
        device: SharedDevice::Backup { .. },
    } = &record.connection
    else {
        anyhow::bail!("offline recovery requires a shared Vera backup");
    };
    ensure!(
        record.pending.is_none(),
        "this home has a pending role switch"
    );
    ensure!(
        signer.did() == account.as_str(),
        "the account signer does not own this home"
    );

    let (config, _) = super::vera_config(data, key, Open::Serve, false, node)?;
    let pending = matches!(record.pending, Some(role::PendingSwitch::Active));
    let session = match defra_node::EmbeddedVeraRecovery::open(&config).await {
        Err(defra_node::Error::EmbeddedVera(vera_embedded::Error::Host(error)))
            if pending
                && matches!(
                    error.term_refusal(),
                    Some(vera_embedded::TermRefusal::NotCertified)
                ) =>
        {
            switch::run_blocking_record(data, role::abandon).await?;
            let (config, _) = super::vera_config(data, key, Open::Serve, false, node)?;
            defra_node::EmbeddedVeraRecovery::open(&config).await?
        }
        result => result?,
    };
    let result = recover(data, session.host(), signer, account, paths, expected).await;
    let closed = session.close().await;
    let receipt = result?;
    closed?;
    Ok(receipt)
}

async fn recover(
    data: &Path,
    host: &vera_embedded::HostedNode,
    signer: &ClientSigningCapability,
    account: &identity::Did,
    paths: &DesktopPaths,
    expected: &RecoveryExpectation,
) -> Result<AccountRecoveryReceipt> {
    if host.is_active().await {
        let installed = host
            .term_certificate()
            .await?
            .context("the recovery certificate was not installed")?;
        let proposal = AccountRecoveryProposal(installed.change);
        verify_proposal(&proposal, &hex::encode(host.genesis_id()), None, expected)?;
        journal_recovery_proposal(paths, account, &proposal).await?;
        return finish(data, proposal, switch::holder_of(&installed)).await;
    }

    let change = host.takeover_change().await?;
    let proposal = AccountRecoveryProposal(change);
    verify_proposal(&proposal, &hex::encode(host.genesis_id()), None, expected)?;
    journal_recovery_proposal(paths, account, &proposal).await?;
    let signature = signer.sign(change.signing_digest().to_vec()).await?;
    let certificate = terms::account_certificate(change, signature)?;
    let holder = switch::holder_of(&certificate);

    switch::run_blocking_record(data, |data| role::begin(data, role::PendingSwitch::Active))
        .await?;
    if let Err(error) = host.take_over(certificate).await {
        if error.node_runs() || host.complete_switch().await.is_err() {
            let error = switch::run_blocking_record(data, move |data| {
                Ok(switch::failed_takeover(data, error))
            })
            .await?;
            return Err(error.into());
        }
    }
    let installed = host
        .term_certificate()
        .await?
        .context("the recovery certificate was not installed")?;
    ensure!(
        host.is_active().await && installed.change == change,
        "the recovered host does not confirm the approved term"
    );
    finish(data, proposal, holder).await
}

async fn finish(
    data: &Path,
    proposal: AccountRecoveryProposal,
    holder: String,
) -> Result<AccountRecoveryReceipt> {
    switch::run_blocking_record(data, move |data| {
        role::finish_with_holder(data, SharedDevice::Active, Some(&holder))
    })
    .await?;
    Ok(AccountRecoveryReceipt {
        active: true,
        genesis: proposal.genesis_hex(),
        holder: proposal.holder_key(),
        term: proposal.term(),
        cut_height: proposal.cut_height(),
        cut_block: proposal.cut_block_hex(),
    })
}
