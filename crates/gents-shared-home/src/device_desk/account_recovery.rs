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
        switch::take_over(&self.data, &node, &self.key, certificate).await?;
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
    use crate::pairing::tests::Paired;

    #[nuclei::test(threads = 4)]
    async fn a_backup_accepts_only_the_accounts_approval_of_its_current_recovery_proposal(
    ) -> anyhow::Result<()> {
        let paired = Paired::start().await?;
        let account = paired.account()?;
        let backup = HomeDesk::open(&paired.backup_home.data, &paired.backup_home.key)?
            .expect("paired backup has a home desk");
        backup.attach(&paired.backup);
        let other = identity::Did::new(paired.backup_home.identity.did())?;
        assert!(matches!(
            backup.account_recovery_proposal(&other).await,
            Err(DocumentAcpError::MoveNeedsAccount)
        ));
        paired.active.shutdown().await?;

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
        backup
            .recover_with_account_approval(&account, approval)
            .await?;
        assert!(backup.standing().await?.active);
        assert!(matches!(
            backup.account_recovery_proposal(&account).await,
            Err(DocumentAcpError::NotBackup)
        ));

        paired.backup.shutdown().await?;
        Ok(())
    }
}
