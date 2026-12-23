use std::{path::Path, sync::Arc};

use gents_protocol::operations::p2p::AccountRecoveryReceipt;

use gents_store::client_journal::paths::DesktopPaths;
use gents_store::config_client::ClientSigningCapability;
use gents_store::identity::NodeIdentity;
use gents_store::local::backend_protection::ProtectedBackendStore;
use gents_store::local::document_acp::{
    embedded_vera, recorded_deployment, vera_config_for_serve, DocumentAcpError, HostAnswer as _,
    PendingSwitch, SharedDevice, VeraConnection,
};
use gents_store::local::store_key::StoreKey;

use super::account_recovery::{journal_recovery_proposal, verify_proposal};
use super::{role, switch, AccountRecoveryError, AccountRecoveryProposal, RecoveryExpectation};

#[derive(Debug, thiserror::Error)]
pub enum OfflineRecoveryError {
    #[error(transparent)]
    Home(#[from] DocumentAcpError),
    #[error(transparent)]
    Account(#[from] AccountRecoveryError),
    #[error(transparent)]
    Host(#[from] vera_embedded::Error),
    #[error(transparent)]
    Node(#[from] defra_node::Error),
    #[error("signing the offline recovery certificate")]
    Sign(#[from] gents_store::identity::IdentityError),
    #[error("the recovery certificate was not installed")]
    NoCertificate,
    #[error("the recovered host does not confirm the approved term")]
    Unconfirmed,
    #[error("the proposed holder is not a certified voter at the recovery cut; recover on an eligible device")]
    Ineligible,
    #[error("the proposed holder's certified transport key is not loaded; complete its transport enrollment before recovering")]
    TransportNotReady,
}

type Result<T> = std::result::Result<T, OfflineRecoveryError>;

async fn recovery_config(
    data: &Path,
    key: &StoreKey,
    node: &Arc<dyn NodeIdentity>,
) -> Result<defra_node::EmbeddedVeraConfig> {
    let key = key.duplicate();
    let node = Arc::clone(node);
    Ok(switch::run_blocking_record(data, move |data| {
        vera_config_for_serve(data, &key, &node, crate::lifecycle().as_ref())
    })
    .await?)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum RecoveryVoter {
    Unverified,
    NotListed,
    Listed,
}

impl From<Option<bool>> for RecoveryVoter {
    fn from(listed: Option<bool>) -> Self {
        match listed {
            None => Self::Unverified,
            Some(false) => Self::NotListed,
            Some(true) => Self::Listed,
        }
    }
}

fn may_journal_recovery(voter: RecoveryVoter) -> bool {
    voter == RecoveryVoter::Listed
}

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
    let record = switch::run_blocking_record(data, recorded_deployment)
        .await?
        .ok_or(DocumentAcpError::NotShared)?;
    let VeraConnection::Shared {
        account,
        device: SharedDevice::Backup { .. },
    } = &record.connection
    else {
        return Err(DocumentAcpError::NotBackup.into());
    };
    let pending = matches!(record.pending, Some(PendingSwitch::Active));
    if record.pending.is_some() && !pending {
        return Err(DocumentAcpError::HomeMoving.into());
    }
    if signer.did() != account.as_str() {
        return Err(DocumentAcpError::MoveNeedsAccount.into());
    }

    let config = recovery_config(data, key, node).await?;
    let session = match defra_node::EmbeddedVeraRecovery::open(&config, edge).await {
        Err(error) if pending => {
            if !role::settle_refused(data, key, node, &error).await? {
                return Err(error.into());
            }
            let config = recovery_config(data, key, node).await?;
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
            .ok_or(OfflineRecoveryError::NoCertificate)?;
        let proposal = AccountRecoveryProposal::from_term_change(installed.change);
        verify_proposal(&proposal, &hex::encode(host.genesis_id()), None, expected)?;
        journal_recovery_proposal(paths, account, &proposal).await?;
        return finish(data, proposal, switch::holder_of(&installed)).await;
    }

    let change = host.takeover_change().await?;
    let proposal = AccountRecoveryProposal::from_term_change(change);
    verify_proposal(&proposal, &hex::encode(host.genesis_id()), None, expected)?;
    let holder = embedded_vera::device_key(&proposal.holder_key())?;
    if !may_journal_recovery(
        host.successor_voter(&holder, change.cut.height)
            .await?
            .into(),
    ) {
        return Err(OfflineRecoveryError::Ineligible);
    }
    if !super::terms::takeover_transport_ready(host, &holder).await? {
        return Err(OfflineRecoveryError::TransportNotReady);
    }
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
        .ok_or(OfflineRecoveryError::NoCertificate)?;
    if !host.is_active().await || installed.change != change {
        return Err(OfflineRecoveryError::Unconfirmed);
    }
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
    use anyhow::{Context as _, Result};

    use super::*;
    use crate::pairing::tests::{
        assert_no_legacy_validator_secrets, verify_encrypted_publication, Paired, POLICY,
    };
    use gents_store::config_client::ConfigAccess;
    use gents_store::local::document_acp::{
        embedded_vera, sealed_bulletin::BulletinSetup, vera_dir,
    };
    use gents_store::test_support::{found_on_node, test_edge};

    #[test]
    fn the_recovery_journal_admission_matches_the_model() {
        gents_lean_vocab::families::device_role_may_journal_recovery::replay::<RecoveryVoter>(
            |input| may_journal_recovery(input.voter),
        );
    }

    #[nuclei::test(threads = 4)]
    async fn an_ineligible_cut_never_consumes_the_accounts_vote_for_the_term() -> Result<()> {
        let paired = Paired::start_unenrolled().await?;
        let ConfigAccess::Graphql(owner) = &paired.owner else {
            anyhow::bail!("the fixture must hold the account's client signer");
        };
        let signer = owner.held_client_signing_capability()?.clone();
        let backup = paired.backup.embedded_vera().context("backup Vera")?;
        let old_cut = backup.takeover_change().await?;
        let expected = RecoveryExpectation {
            genesis: Some(hex::encode(backup.genesis_id())),
            holder: Some(paired.key_of(&paired.backup_home)?),
        };
        let journal = tempfile::tempdir()?;
        let paths = DesktopPaths::from_root(journal.path());
        let stopped = paired.stop_both().await?;
        {
            let home = &stopped.backup_home;
            let store = ProtectedBackendStore::open(&home.data, &home.key, &home.lock).await?;
            let error = recover_locked(
                &store,
                &home.key,
                &home.identity,
                &signer,
                &paths,
                &expected,
                &test_edge(),
            )
            .await
            .expect_err("an unenrolled backup cannot recover the home");
            assert!(matches!(error, OfflineRecoveryError::Ineligible));
            assert!(!paths.account_recovery_votes_path().exists());
        }
        let paired = stopped.open(false).await?;
        paired
            .enrolls_backup(&paired.backup_home, &paired.backup)
            .await?;
        let stopped = paired.stop_both().await?;
        let home = &stopped.backup_home;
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
        .await?;
        assert!(receipt.active);
        assert_eq!(receipt.term, old_cut.term);
        assert!(receipt.cut_height > old_cut.cut.height);
        assert!(paths.account_recovery_votes_path().is_file());
        Ok(())
    }

    #[nuclei::test(threads = 4)]
    async fn a_certified_transport_without_a_local_install_never_journals_a_vote() -> Result<()> {
        use crate::device_state::{administer, approved, REQUEST_LIFETIME};
        let paired = Paired::start().await?;
        let ConfigAccess::Graphql(owner) = &paired.owner else {
            anyhow::bail!("the fixture must hold the account's client signer");
        };
        let signer = owner.held_client_signing_capability()?.clone();
        let desk = crate::HomeDesk::open(&paired.backup_home.data, &paired.backup_home.key)?
            .context("backup desk")?;
        desk.attach(&paired.backup);
        let active = paired.active.embedded_vera().context("active Vera")?;
        let backup = paired.backup.embedded_vera().context("backup Vera")?;
        let holder = paired.key_of(&paired.backup_home)?;
        let device = hex::decode(&holder)?
            .try_into()
            .expect("32-byte device key");
        let context = active.device_transport_context(device).await?;
        for offset in 1..=crate::devices::MAX_SHARED_HOME_DEVICES + 1 {
            let mut stale = context.clone();
            stale.admission = context.admission.wrapping_add(offset as u64);
            assert!(matches!(
                desk.stage_validator_transport(stale, None).await,
                Err(crate::DocumentAcpError::DevicesDamaged)
            ));
        }
        let staged = desk
            .stage_validator_transport(context.clone(), None)
            .await?;
        let expires = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs()
            + REQUEST_LIFETIME.as_secs();
        let request = active
            .device_transport_request(&staged.enrollment, expires)
            .await?;
        let signed = approved(&paired.owner, &paired.account()?, request).await?;
        administer(active, &signed)
            .await
            .map_err(|unsettled| unsettled.error)?;
        found_on_node(
            &paired.backup,
            "the certified transport binding reaches the backup",
            async || {
                backup
                    .current_device_transport_evidence(&context)
                    .await
                    .ok()
                    .flatten()
                    .map(|_| ())
            },
        )
        .await;
        let expected = RecoveryExpectation {
            genesis: Some(hex::encode(backup.genesis_id())),
            holder: Some(holder),
        };
        drop(desk);
        let stopped = paired.stop_both().await?;
        let home = &stopped.backup_home;
        let journal = tempfile::tempdir()?;
        let paths = DesktopPaths::from_root(journal.path());
        let store = ProtectedBackendStore::open(&home.data, &home.key, &home.lock).await?;
        let error = recover_locked(
            &store,
            &home.key,
            &home.identity,
            &signer,
            &paths,
            &expected,
            &test_edge(),
        )
        .await
        .expect_err("certified transport without a loaded credential cannot recover");
        assert!(matches!(error, OfflineRecoveryError::TransportNotReady));
        assert!(!paths.account_recovery_votes_path().exists());
        Ok(())
    }

    #[nuclei::test(threads = 4)]
    async fn a_former_creator_recovers_after_an_uncertified_attempt() -> Result<()> {
        let paired = Paired::start().await?;
        paired.connected().await?;
        let backup_key = paired.key_of(&paired.backup_home)?;
        let vera_embedded::TermAuthorization::Classical(certificate) = crate::hand_over(
            &paired.active,
            &backup_key,
            &[paired.backup.embedded_vera().context("backup Vera")? as &dyn crate::TermApprover],
            None,
        )
        .await?
        else {
            anyhow::bail!("expected a classical fixture certificate")
        };
        switch::take_over(
            &paired.backup_home.data,
            &paired.backup,
            certificate.clone(),
        )
        .await?;
        switch::follow(&paired.active_home.data, &paired.active, certificate).await?;
        let ConfigAccess::Graphql(owner) = &paired.owner else {
            anyhow::bail!("the fixture must hold the account's client signer");
        };
        let signer = owner.held_client_signing_capability()?.clone();
        let expected = RecoveryExpectation {
            genesis: Some(hex::encode(
                paired
                    .active
                    .embedded_vera()
                    .context("former holder Vera")?
                    .genesis_id(),
            )),
            holder: Some(paired.key_of(&paired.active_home)?),
        };
        paired.active.shutdown().await?;
        paired.backup.shutdown().await?;
        drop(paired.active);
        drop(paired.backup);
        let home = &paired.active_home;
        assert!(
            !recorded_deployment(&home.data)?
                .context("creator record")?
                .joined
        );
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
        .await?;
        assert!(receipt.active);
        assert_eq!(Some(&receipt.holder), expected.holder.as_ref());
        let record = recorded_deployment(&home.data)?.context("recovered creator record")?;
        assert!(record.pending.is_none());
        assert!(matches!(
            record.connection,
            VeraConnection::Shared {
                device: SharedDevice::Active,
                ..
            }
        ));
        Ok(())
    }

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
