use std::{path::Path, sync::Arc};

use anyhow::{ensure, Context as _, Result};
use gents_protocol::operations::p2p::AccountRecoveryReceipt;

use gents_store::client_journal::paths::DesktopPaths;
use gents_store::config_client::ClientSigningCapability;
use gents_store::identity::NodeIdentity;
use gents_store::local::backend_protection::ProtectedBackendStore;
use gents_store::local::document_acp::{
    recorded_deployment, vera_config_for_serve, HostAnswer as _, PendingSwitch, SharedDevice,
    VeraConnection,
};
use gents_store::local::store_key::StoreKey;

use super::account_recovery::{journal_recovery_proposal, verify_proposal};
use super::{role, switch, AccountRecoveryProposal, RecoveryExpectation};

pub async fn recover_locked(
    store: &ProtectedBackendStore<'_>,
    key: &StoreKey,
    node: &Arc<dyn NodeIdentity>,
    signer: &ClientSigningCapability,
    paths: &DesktopPaths,
    expected: &RecoveryExpectation,
    edge: &edge::Edge,
) -> Result<AccountRecoveryReceipt> {
    let data = store.data_path();
    let record = recorded_deployment(data)?.context("this home has no Vera deployment")?;
    let VeraConnection::Shared {
        account,
        device: SharedDevice::Backup { .. },
    } = &record.connection
    else {
        anyhow::bail!("offline recovery requires a shared Vera backup");
    };
    let pending = matches!(record.pending, Some(PendingSwitch::Active));
    ensure!(
        record.pending.is_none() || pending,
        "this home has a pending follow"
    );
    ensure!(
        signer.did() == account.as_str(),
        "the account signer does not own this home"
    );

    let hooks = crate::lifecycle();
    let config = vera_config_for_serve(data, key, node, hooks.as_ref())?;
    let session = match defra_node::EmbeddedVeraRecovery::open(&config, edge).await {
        Err(defra_node::Error::EmbeddedVera(error))
            if pending
                && matches!(
                    error.term_refusal(),
                    Some(vera_embedded::TermRefusal::NotCertified)
                ) =>
        {
            switch::run_blocking_record(data, role::abandon).await?;
            let config = vera_config_for_serve(data, key, node, hooks.as_ref())?;
            defra_node::EmbeddedVeraRecovery::open(&config, edge).await?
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
        let proposal = AccountRecoveryProposal::from_term_change(installed.change);
        verify_proposal(&proposal, &hex::encode(host.genesis_id()), None, expected)?;
        journal_recovery_proposal(paths, account, &proposal).await?;
        return finish(data, proposal, switch::holder_of(&installed)).await;
    }

    let change = host.takeover_change().await?;
    let proposal = AccountRecoveryProposal::from_term_change(change);
    verify_proposal(&proposal, &hex::encode(host.genesis_id()), None, expected)?;
    journal_recovery_proposal(paths, account, &proposal).await?;
    let signature = NodeIdentity::sign(signer, &proposal.signing_digest()).await?;
    let certificate = proposal
        .approval_from_signature(signature)?
        .into_verified_term_certificate(account)?;
    let holder = switch::holder_of(&certificate);
    switch::run_blocking_record(data, |data| role::begin(data, PendingSwitch::Active)).await?;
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
    use acp::{DocumentACP as _, Subject};

    use super::*;
    use crate::pairing::tests::{
        assert_no_legacy_validator_secrets, verify_encrypted_publication, Paired, POLICY,
    };
    use gents_store::config_client::ConfigAccess;
    use gents_store::local::document_acp::{
        embedded_vera, sealed_bulletin::BulletinSetup, vera_dir,
    };
    use gents_store::test_support::{found_on_node, test_edge};

    #[nuclei::test(threads = 4)]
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
        let (pending_policy, pending_sequence) = embedded_vera::journal_policy_create(
            &home.data,
            &home.key,
            Arc::clone(&home.identity),
            deployment,
            &pending_yaml,
            acp::PolicyNonce([0x72; 32]),
        )
        .await?;
        role::begin(&home.data, PendingSwitch::Active)?;

        let journal = tempfile::tempdir()?;
        let paths = DesktopPaths::from_root(journal.path());
        let store = ProtectedBackendStore::open(&home.data, &home.key, &home.lock).await?;
        let receipt = recover_locked(
            &store,
            &home.key,
            &home.identity,
            &signer,
            &paths,
            &expected,
            &test_edge(),
        )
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
        found_on_node(
            &paired.active,
            "the former holder reconnects over hybrid transport",
            async || {
                let hosted = paired.active.embedded_vera()?;
                let status = hosted.transport_status().await.ok()??;
                (status.hybrid_signer
                    && status.peers.iter().any(|peer| {
                        Some(peer.peer.as_str()) == expected.holder.as_deref()
                            && peer.connected == Some(vera_embedded::TransportSuite::Hybrid)
                    }))
                .then_some(())
            },
        )
        .await;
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
        let root = vera_dir(&stopped.backup_home.data);
        let keyring = embedded_vera::WorkerKeyring::for_home(&root, &stopped.backup_home.key);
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
