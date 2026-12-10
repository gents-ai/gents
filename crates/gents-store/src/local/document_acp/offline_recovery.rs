use std::{path::Path, sync::Arc};

use anyhow::{ensure, Context as _, Result};
use gents_protocol::operations::p2p::AccountRecoveryReceipt;

use super::{
    host_answer::HostAnswer as _, role, switch, terms, AccountRecoveryProposal, Open, SharedDevice,
    VeraConnection,
};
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
    let pending = matches!(record.pending, Some(role::PendingSwitch::Active));
    ensure!(
        record.pending.is_none() || pending,
        "this home has a pending follow"
    );
    ensure!(
        signer.did() == account.as_str(),
        "the account signer does not own this home"
    );

    let runtime = edge::EdgeRuntime::start(edge::EdgeConfig {
        threads: std::num::NonZeroUsize::new(2),
        ..edge::EdgeConfig::default()
    })?;
    let recovered = async {
        let (config, _) = super::vera_config(data, key, Open::Serve, false, node)?;
        let session = match defra_node::EmbeddedVeraRecovery::open(&config, runtime.edge()).await {
            Err(defra_node::Error::EmbeddedVera(vera_embedded::Error::Host(error)))
                if pending
                    && matches!(
                        error.term_refusal(),
                        Some(vera_embedded::TermRefusal::NotCertified)
                    ) =>
            {
                switch::run_blocking_record(data, role::abandon).await?;
                let (config, _) = super::vera_config(data, key, Open::Serve, false, node)?;
                defra_node::EmbeddedVeraRecovery::open(&config, runtime.edge()).await?
            }
            result => result?,
        };
        let result = recover(data, session.host(), signer, account, paths, expected).await;
        let closed = session.close().await;
        let receipt = result?;
        closed?;
        Ok(receipt)
    }
    .await;
    let drained = runtime.shutdown_async().await;
    match recovered {
        Ok(receipt) => {
            drained?;
            Ok(receipt)
        }
        Err(error) => {
            if let Err(shutdown) = drained {
                tracing::warn!(%shutdown, "failed to drain the offline recovery runtime");
            }
            Err(error)
        }
    }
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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use acp::{DocumentACP as _, Subject};

    use super::*;
    use crate::config_client::ConfigAccess;
    use crate::local::backend_protection::ProtectedBackendStore;
    use crate::local::document_acp::pairing::tests::{
        assert_no_legacy_validator_secrets, verify_encrypted_publication, Paired, POLICY,
    };
    use crate::local::document_acp::sealed_bulletin::BulletinSetup;
    use crate::test_support::found_on_node;

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_stale_stopped_backup_recovers_after_an_uncertified_attempt() -> Result<()> {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .with_test_writer()
            .try_init();
        let paired = Paired::start_with_bulletin(true)
            .await
            .context("create and pair the two fresh homes")?;
        paired
            .enroll_transport()
            .await
            .context("certify both device transport keys")?;
        assert_no_legacy_validator_secrets(&paired.backup_home.data);
        let ConfigAccess::Graphql(owner) = &paired.owner else {
            anyhow::bail!("the fixture must hold the account's client signer");
        };
        let signer = owner.held_client_signing_capability()?.clone();
        let hosted = paired.backup.embedded_vera().context("backup Vera")?;
        let genesis = hosted.genesis_id();
        let deployment = hosted.chain_id();
        let expected = RecoveryExpectation {
            genesis: Some(hex::encode(genesis)),
            holder: Some(paired.key_of(&paired.backup_home)?),
        };
        let stopped = paired.stop_both().await?;
        let home = &stopped.backup_home;
        let pending_yaml = POLICY.replacen("name: paired", "name: pending-at-cut", 1);
        let (pending_policy, pending_sequence) =
            super::super::embedded_vera::journal_policy_create(
                &home.data,
                &home.key,
                Arc::clone(&home.identity),
                deployment,
                &pending_yaml,
                acp::PolicyNonce([0x72; 32]),
            )
            .await?;
        role::begin(&home.data, role::PendingSwitch::Active)?;

        // The old head must age past the normal ACP startup window.
        tokio::time::sleep(Duration::from_secs(35)).await;
        let journal = tempfile::tempdir()?;
        let paths = DesktopPaths::from_root(journal.path());
        let receipt = ProtectedBackendStore::open(&home.data, &home.key, &home.lock)
            .await?
            .recover_stopped_home(&home.key, &home.identity, &signer, &paths, &expected)
            .await
            .context("promote the stopped backup at the certified cut")?;
        assert!(receipt.active);
        assert_eq!(receipt.genesis, hex::encode(genesis));
        assert_eq!(Some(&receipt.holder), expected.holder.as_ref());
        assert_no_legacy_validator_secrets(&home.data);

        let paired = stopped
            .open(true)
            .await
            .context("restart the successor and the former holder before Follow")?;
        assert_no_legacy_validator_secrets(&paired.backup_home.data);
        assert!(
            paired
                .backup
                .embedded_vera()
                .context("successor Vera")?
                .is_active()
                .await
        );
        assert!(
            !paired
                .active
                .embedded_vera()
                .context("former holder Vera")?
                .is_active()
                .await
        );
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let Some(hosted) = paired.active.embedded_vera() else {
                    anyhow::bail!("former holder's Vera stopped");
                };
                if let Some(status) = hosted.transport_status().await? {
                    if status.hybrid_signer
                        && status.peers.iter().any(|peer| {
                            Some(peer.peer.as_str()) == expected.holder.as_deref()
                                && peer.connected == Some(vera_embedded::TransportSuite::Hybrid)
                        })
                    {
                        return Ok::<_, anyhow::Error>(());
                    }
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .context("the former holder did not reconnect over hybrid transport")??;
        for (node, role) in [
            (&paired.backup, "successor"),
            (&paired.active, "former holder"),
        ] {
            let certified = node
                .embedded_vera()
                .with_context(|| format!("{role} Vera"))?
                .term_certificate()
                .await?
                .with_context(|| format!("{role} has no recovery certificate"))?
                .change;
            assert_eq!(
                hex::encode(certified.genesis_id.as_slice()),
                receipt.genesis,
                "{role} certified genesis"
            );
            assert_eq!(certified.term, receipt.term, "{role} certified term");
            assert_eq!(
                hex::encode(certified.holder.as_slice()),
                receipt.holder,
                "{role} certified holder"
            );
            assert_eq!(
                certified.cut.height, receipt.cut_height,
                "{role} cut height"
            );
            assert_eq!(
                hex::encode(certified.cut.block.as_slice()),
                receipt.cut_block,
                "{role} certified cut block"
            );
        }
        let follower = paired.active.vera_acp().context("former holder ACP")?;
        found_on_node(
            &paired.active,
            "the former holder verifies the journaled policy",
            async || follower.get_policy(&pending_policy).await.ok().flatten(),
        )
        .await;
        let stopped = paired.stop_both().await?;
        let root = super::super::vera_dir(&stopped.backup_home.data);
        let keyring =
            super::super::embedded_vera::WorkerKeyring::for_home(&root, &stopped.backup_home.key);
        {
            let worker =
                vera::vera_rs::NativeWorker::open(&root.join("worker"), &keyring, deployment)?;
            assert!(worker.pending().is_none());
            assert_eq!(worker.next_sequence(), pending_sequence + 1);
        }
        let paired = stopped
            .open(true)
            .await
            .context("reopen both homes after checking the recovered worker journal")?;
        BulletinSetup::EnrollSigningKey
            .apply(
                &paired.backup,
                &paired.backup_home.data,
                paired.backup_home.identity.as_ref(),
                Some(&paired.owner),
            )
            .await
            .context("enroll the successor's hybrid worker key")?;
        let paired = paired
            .restart(true)
            .await
            .context("restart both homes with the enrolled hybrid worker")?;
        let successor = paired.backup.vera_acp().context("successor ACP")?;
        let actor = successor.self_did().context("successor actor")?;
        let policy = successor
            .add_policy(
                &actor,
                &POLICY.replacen("name: paired", "name: cold-recovered", 1),
                None,
            )
            .await
            .context("finalize a fresh policy using the successor's hybrid worker")?;
        let follower = paired.active.vera_acp().context("former holder ACP")?;
        found_on_node(
            &paired.active,
            "the former holder reads the new policy",
            async || follower.get_policy(&policy).await.ok().flatten(),
        )
        .await;
        let owner = identity::Did::new(actor)?;
        let reader = identity::Did::new(paired.active_home.identity.did().to_owned())?;
        let target = Subject::entity(reader.clone());
        let document = "recovered-acp-object";
        successor
            .register_doc_object(&owner, &policy, "users", document, &[])
            .await
            .context("register a new object under the recovered policy")?;
        assert!(
            successor
                .add_relationship(
                    &owner,
                    target.clone(),
                    &policy,
                    "users",
                    document,
                    "reader",
                    &[]
                )
                .await?
        );
        found_on_node(
            &paired.active,
            "the former holder verifies the new read grant",
            async || {
                follower
                    .check_named_permission(&reader, "read", &policy, "users", document)
                    .await
                    .ok()
                    .filter(|allowed| *allowed)
            },
        )
        .await;
        assert!(
            successor
                .delete_relationship(&owner, target, &policy, "users", document, "reader", &[])
                .await?
        );
        found_on_node(
            &paired.active,
            "the former holder verifies the read grant was revoked",
            async || {
                follower
                    .check_named_permission(&reader, "read", &policy, "users", document)
                    .await
                    .ok()
                    .filter(|allowed| !*allowed)
            },
        )
        .await;

        verify_encrypted_publication(&paired)
            .await
            .context("publish and read back the certified encrypted bulletin")?;
        paired.stop().await
    }
}
