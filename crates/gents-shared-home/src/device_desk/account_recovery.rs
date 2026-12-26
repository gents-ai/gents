use gents_store::local::document_acp::{
    recorded_deployment, DocumentAcpError, SharedDevice, DEPLOYMENT_RECORD,
};

use super::super::terms;
use super::{switch, HomeDesk, Result};
use crate::{AccountRecoveryApproval, AccountRecoveryProposal};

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
        let certificate = approval.into_verified_term_certificate(caller)?;
        if self.recovery_proposal(caller).await?.to_term_change()? != certificate.change {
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
        let path = data.join(DEPLOYMENT_RECORD);
        let deployment = nuclei::task::spawn_blocking(move || recorded_deployment(&data))
            .join()
            .await
            .map_err(|source| DocumentAcpError::Inspect {
                path,
                source: std::io::Error::other(source.to_string()),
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
            .map(AccountRecoveryProposal::from_term_change)
    }
}

#[cfg(test)]
mod tests {
    use vera_embedded::TermChange;

    use super::*;
    use crate::pairing::tests::{
        announced_address, assert_no_legacy_validator_secrets, verify_encrypted_publication,
        Paired, POLICY,
    };
    use anyhow::Context as _;
    use gents_store::local::document_acp::{embedded_vera, sealed_bulletin::BulletinSetup};
    use gents_store::test_support::found_on_node;

    #[nuclei::test(threads = 4)]
    async fn a_backup_accepts_only_the_accounts_approval_of_its_current_recovery_proposal(
    ) -> anyhow::Result<()> {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .try_init();
        let paired = Paired::start_with_bulletin(true)
            .await
            .context("pair the bulletin-enabled homes")?;
        paired
            .enroll_transport()
            .await
            .context("certify both devices' hybrid transport")?;
        let paired = paired
            .restart(false)
            .await
            .context("load both devices' certified transport keys")?;
        // The running backup already has a verified state. A stopped backup
        // uses the offline recovery flow before it opens ACP.
        paired.active.shutdown().await.context("stop the holder")?;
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
        let current = proposal.to_term_change()?;
        let stale = AccountRecoveryProposal::from_term_change(TermChange {
            term: current.term + 1,
            ..current
        })
        .approve((&paired.owner, &account))
        .await?;
        assert!(matches!(
            backup.recover_with_account_approval(&account, stale).await,
            Err(DocumentAcpError::RecoveryProposalChanged)
        ));

        let mut approval = proposal.approve((&paired.owner, &account)).await?;
        let mut forged = approval.clone();
        forged.corrupt_first_signature_byte();
        assert!(matches!(
            backup.recover_with_account_approval(&account, forged).await,
            Err(DocumentAcpError::InvalidRecoveryApproval)
        ));
        assert!(!backup.standing().await?.active);

        let wire = serde_json::to_vec(&approval)?;
        approval = serde_json::from_slice(&wire)?;
        let approved_term = current;
        let receipt = backup
            .recover_with_account_approval(&account, approval)
            .await
            .context("promote with the account approval")?;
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
        let paired = paired
            .restart(true)
            .await
            .context("restart after promotion")?;
        assert_no_legacy_validator_secrets(&paired.backup_home.data);
        let former = paired
            .active
            .embedded_vera()
            .context("former holder Vera")?;
        if former.is_active().await {
            // A successor learned after ACP opens is handled by the server's
            // demotion watcher. Drive its store operation in this fixture.
            let certificate =
                nuclei::time::timeout(gents_store::test_support::STALL_CEILING, former.demoted())
                    .await
                    .context("wait for the former holder to learn the successor")?
                    .context("the former holder stopped before learning the successor")?;
            let desk = HomeDesk::open(&paired.active_home.data, &paired.active_home.key)?
                .context("former holder's home desk")?;
            desk.attach(&paired.active);
            desk.follow_demotion(certificate)
                .await
                .context("follow the account-approved successor")?;
        }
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

        // Replicated policy state does not establish the term channel used
        // for a fenced read. Observe the successor on that channel first.
        assert_eq!(
            announced_address(&paired.active).await?,
            paired.backup_home.listen()?
        );
        verify_encrypted_publication(&paired).await?;
        paired.stop().await
    }
}
