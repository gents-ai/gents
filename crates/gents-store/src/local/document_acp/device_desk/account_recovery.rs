use serde::{Deserialize, Serialize};
use vera_embedded::{TermCertificate, TermChange};

use super::super::{terms, Account};
use super::{recorded_deployment, switch, DocumentAcpError, HomeDesk, Result, SharedDevice};

#[derive(Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AccountRecoveryProposal(pub(in crate::local::document_acp) TermChange);

#[derive(Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AccountRecoveryApproval(TermCertificate);

impl AccountRecoveryProposal {
    /// Hex-encoded deployment genesis block identifier.
    pub fn genesis_hex(&self) -> String {
        hex::encode(self.0.genesis_id.as_slice())
    }

    /// Hex-encoded transport key of the backup device proposed to become active.
    pub fn holder_key(&self) -> String {
        hex::encode(self.0.holder.as_slice())
    }

    /// The new term number this recovery proposes.
    pub fn term(&self) -> u64 {
        self.0.term
    }

    /// The block height at which the recovery cuts the chain.
    pub fn cut_height(&self) -> u64 {
        self.0.cut.height
    }

    /// Hex-encoded digest of the cut block.
    pub fn cut_block_hex(&self) -> String {
        hex::encode(self.0.cut.block.as_slice())
    }

    pub async fn approve(self, account: Account<'_>) -> Result<AccountRecoveryApproval> {
        terms::by_account(self.0, account)
            .await
            .map(AccountRecoveryApproval)
    }
}

impl HomeDesk {
    pub async fn account_recovery_proposal(
        &self,
        caller: &identity::Did,
    ) -> Result<AccountRecoveryProposal> {
        let _switching = self.switching.lock().await;
        self.recovery_proposal(caller).await
    }

    pub async fn recover_with_account_approval(
        &self,
        caller: &identity::Did,
        approval: AccountRecoveryApproval,
    ) -> Result<gents_protocol::operations::p2p::AccountRecoveryReceipt> {
        let _switching = self.switching.lock().await;
        let certificate = approval.0;
        let [signature] = certificate.approvals.as_slice() else {
            return Err(DocumentAcpError::InvalidRecoveryApproval);
        };
        if !certificate.devices.is_empty()
            || signature.signer != 0
            || signature.webauthn.is_some()
            || vera_crypto::actor::verify_digest(
                caller.as_str(),
                &certificate.change.signing_digest(),
                signature.signature.as_slice(),
            )
            .is_err()
        {
            return Err(DocumentAcpError::InvalidRecoveryApproval);
        }
        if self.recovery_proposal(caller).await?.0 != certificate.change {
            return Err(DocumentAcpError::RecoveryProposalChanged);
        }
        let expected_change = certificate.change;
        let node = self.node()?;
        switch::take_over(&self.data, &node, certificate).await?;
        self.set_active(true);
        let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
        let active = hosted.is_active().await;
        let installed = hosted
            .term_certificate()
            .await
            .ok()
            .flatten()
            .map(|cert| cert.change)
            .unwrap_or(expected_change);
        Ok(gents_protocol::operations::p2p::AccountRecoveryReceipt {
            active,
            genesis: hex::encode(installed.genesis_id.as_slice()),
            holder: hex::encode(installed.holder.as_slice()),
            term: installed.term,
            cut_height: installed.cut.height,
            cut_block: hex::encode(installed.cut.block.as_slice()),
        })
    }

    async fn recovery_proposal(&self, caller: &identity::Did) -> Result<AccountRecoveryProposal> {
        let data = self.data.clone();
        let path = data.join(super::super::DEPLOYMENT_RECORD);
        let deployment = tokio::task::spawn_blocking(move || recorded_deployment(&data))
            .await
            .map_err(|source| DocumentAcpError::Inspect {
                path,
                source: std::io::Error::other(source),
            })??
            .ok_or(DocumentAcpError::NotShared)?;
        if deployment.connection.shared_account() != Some(caller) {
            return Err(DocumentAcpError::MoveNeedsAccount);
        }
        if deployment.pending.is_some() {
            return Err(DocumentAcpError::HomeMoving);
        }
        let super::VeraConnection::Shared {
            device: SharedDevice::Backup { .. },
            ..
        } = deployment.connection
        else {
            return Err(DocumentAcpError::NotBackup);
        };
        let node = self.node()?;
        terms::account_takeover_change(&node)
            .await
            .map(AccountRecoveryProposal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::document_acp::embedded_vera;
    use crate::local::document_acp::pairing::tests::{Paired, POLICY};
    use crate::local::document_acp::sealed_bulletin::{
        BulletinKeyError, BulletinSetup, SealedBulletinKeys,
    };
    use crate::test_support::found_on_node;
    use vera::vera_rs::SealedBulletinError;

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_backup_accepts_only_the_accounts_approval_of_its_current_recovery_proposal(
    ) -> anyhow::Result<()> {
        let paired = Paired::start_with_bulletin(true).await?;
        let paired = paired.reopen_only_backup().await?;
        assert_no_legacy_validator_secrets(&paired.backup_home.data);
        let account = paired.account()?;
        let backup = HomeDesk::open(&paired.backup_home.data, &paired.backup_home.key)?
            .expect("paired backup has a home desk");
        backup.attach(&paired.backup);
        let other = identity::Did::new(paired.backup_home.identity.did())?;
        assert!(matches!(
            backup.account_recovery_proposal(&other).await,
            Err(DocumentAcpError::MoveNeedsAccount)
        ));
        let proposal = backup.account_recovery_proposal(&account).await?;
        let stale = AccountRecoveryProposal(TermChange {
            term: proposal.0.term + 1,
            ..proposal.0
        })
        .approve((&paired.owner, &account))
        .await?;
        assert!(matches!(
            backup.recover_with_account_approval(&account, stale).await,
            Err(DocumentAcpError::RecoveryProposalChanged)
        ));

        let mut approval = proposal.approve((&paired.owner, &account)).await?;
        let mut forged = approval.0.clone();
        forged.approvals[0].signature.0[0] ^= 1;
        assert!(matches!(
            backup
                .recover_with_account_approval(&account, AccountRecoveryApproval(forged))
                .await,
            Err(DocumentAcpError::InvalidRecoveryApproval)
        ));
        assert!(!backup.standing().await?.active);

        let wire = serde_json::to_vec(&approval)?;
        approval = serde_json::from_slice(&wire)?;
        let approved_term = approval.0.change;
        let receipt = backup
            .recover_with_account_approval(&account, approval)
            .await?;
        assert!(receipt.active);
        assert_eq!(receipt.term, approved_term.term);
        assert!(backup.standing().await?.active);
        assert!(matches!(
            backup.account_recovery_proposal(&account).await,
            Err(DocumentAcpError::NotBackup)
        ));

        BulletinSetup::EnrollSigningKey
            .apply(
                &paired.backup,
                &paired.backup_home.data,
                paired.backup_home.identity.as_ref(),
                Some(&paired.owner),
            )
            .await?;
        drop(backup);
        let paired = paired.restart(true).await?;
        assert_no_legacy_validator_secrets(&paired.backup_home.data);
        let successor = paired.backup.vera_acp().expect("successor ACP");
        let actor = successor.self_did().expect("successor actor");
        let policy = successor
            .add_policy(
                &actor,
                &POLICY.replacen("name: paired", "name: recovered", 1),
                None,
            )
            .await?;
        let follower = paired.active.vera_acp().expect("former holder ACP");
        found_on_node(
            &paired.active,
            "the former holder verifies the new policy",
            async || {
                follower
                    .get_policy(&policy)
                    .await
                    .ok()
                    .flatten()
                    .map(|_| ())
            },
        )
        .await;
        for (node, active) in [(&paired.active, false), (&paired.backup, true)] {
            let hosted = node.embedded_vera().expect("shared home runs Vera");
            assert_eq!(hosted.is_active().await, active);
            assert!(embedded_vera::sealed_bulletin(hosted.record())?);
            let installed = hosted
                .term_certificate()
                .await?
                .expect("certified recovery");
            assert_eq!(installed.change, approved_term);
        }

        verify_encrypted_publication(&paired).await?;
        paired.stop().await
    }

    fn assert_no_legacy_validator_secrets(data: &std::path::Path) {
        let runtime = crate::local::document_acp::node_dir(data);
        for name in ["validator.key", "secrets.json"] {
            let error = runtime
                .join(name)
                .symlink_metadata()
                .expect_err("replacement has no historical validator secret");
            assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
        }
    }

    async fn verify_encrypted_publication(paired: &Paired) -> anyhow::Result<()> {
        let publisher = SealedBulletinKeys::for_home(
            &paired.backup,
            &paired.backup_home.data,
            &paired.backup_home.key,
        )?;
        let reader = SealedBulletinKeys::for_home(
            &paired.active,
            &paired.active_home.data,
            &paired.active_home.key,
        )?;
        let device: [u8; 32] = hex::decode(paired.key_of(&paired.active_home)?)?
            .try_into()
            .expect("32-byte transport public key");
        let namespace = "recovered-bulletin";
        let version = std::num::NonZeroU64::MIN;
        let plaintext = b"bulletin payload after recovery";
        publisher.register_namespace(namespace).await?;
        publisher.enable_namespace(namespace).await?;
        let possession = found_on_node(
            &paired.active,
            "the former holder can stage a reader for the new namespace",
            async || {
                reader
                    .stage_home_reader(
                        &paired.active_home.data,
                        &paired.active_home.key,
                        namespace,
                        version,
                    )
                    .await
                    .ok()
            },
        )
        .await;
        let fence = publisher
            .set_reader_with_fence(namespace, device, Some(&possession))
            .await?;
        let post = publisher
            .prepare_post_after(namespace, &[device], plaintext, &fence)
            .await?;
        assert!(!post
            .encode()?
            .windows(plaintext.len())
            .any(|chunk| chunk == plaintext));
        let published = publisher.publish_with_revision(&post).await?;
        assert_eq!(publisher.publish_post(&post).await?, published.id);
        let opened = found_on_node(
            &paired.active,
            "the former holder opens the certified post",
            async || {
                reader
                    .open_post_after(namespace, &published.id, &device, version, &published.fence)
                    .await
                    .ok()
                    .flatten()
            },
        )
        .await;
        assert_eq!(opened, plaintext);

        let mut wrong_branch = published.fence.clone();
        wrong_branch.block_hash[0] ^= 1;
        assert!(matches!(
            reader.open_post_after(namespace, &published.id, &device, version, &wrong_branch).await,
            Err(BulletinKeyError::Bulletin(SealedBulletinError::DiscardedFence(revision)))
                if revision == wrong_branch.revision
        ));

        let withdrawal = publisher
            .set_reader_with_fence(namespace, device, None)
            .await?;
        assert!(matches!(
            publisher
                .prepare_post_after(namespace, &[device], plaintext, &withdrawal)
                .await,
            Err(BulletinKeyError::Bulletin(
                SealedBulletinError::InvalidRecipients
            ))
        ));
        Ok(())
    }
}
