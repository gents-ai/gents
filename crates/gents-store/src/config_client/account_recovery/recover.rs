//! The recovery itself, which reads and signs Vera's term change.

use std::io::Write as _;
use std::path::Path;

use gents_protocol::operations::p2p::{ACCOUNT_RECOVERY_PATH, AccountRecoveryReceipt};
use serde::{Deserialize, Serialize};

use super::super::{ConfigAccess, ConfigClientError, GraphqlEndpoint};
use super::{AccountRecoveryError, RecoveryExpectation};
use crate::client_journal::paths::DesktopPaths;
use crate::local::document_acp::AccountRecoveryProposal;
use crate::local::file_lock::FileLock;

/// What the account key signed: one holder and cut per account, genesis and
/// term.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RecordedRecoveryVote {
    account: String,
    genesis: String,
    term: u64,
    holder: String,
    cut_height: u64,
    cut_block: String,
}

impl GraphqlEndpoint {
    /// Recover the shared home this endpoint reaches on its device with the
    /// account key this endpoint holds, journaling the vote under `paths`.
    pub async fn recover_home_with_account(
        &self,
        paths: &DesktopPaths,
        expected: &RecoveryExpectation,
    ) -> Result<AccountRecoveryReceipt, AccountRecoveryError> {
        let owner = ConfigAccess::Graphql(self.clone());
        let account = owner
            .client_held_signer_did()
            .ok_or(AccountRecoveryError::NoAccountKey)
            .and_then(|did| {
                identity::Did::new(did).map_err(|_| AccountRecoveryError::NoAccountKey)
            })?;
        let base = self.url().strip_suffix("/api/v0/graphql").ok_or_else(|| {
            ConfigClientError::GraphqlApiBase {
                graphql: self.to_string(),
            }
        })?;
        let held_genesis = self
            .delegation_audience
            .record()
            .audience
            .and_then(|audience| audience.genesis_id);
        let client = super::super::runtime_endpoints::discovery_client().await?;
        let status_url = format!("{base}/status");
        let url = format!("{base}{ACCOUNT_RECOVERY_PATH}");

        let status: serde_json::Value = answer(
            self.send_resolving(|e| e.authorize(client.get(&status_url)))
                .await??,
        )
        .await?;
        let status_genesis = status
            .pointer("/delegation_audience/genesis_id")
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or(AccountRecoveryError::StatusGenesisMissing)?;
        let proposal: AccountRecoveryProposal = answer(
            self.send_resolving(|e| e.authorize(client.get(&url)))
                .await??,
        )
        .await?;
        verify_proposal(&proposal, status_genesis, held_genesis.as_deref(), expected)?;

        let vote = journal_recovery_proposal(paths, &account, &proposal).await?;

        let approval = proposal
            .approve((&owner, &account))
            .await
            .map_err(AccountRecoveryError::Sign)?;
        let receipt: AccountRecoveryReceipt = answer(
            self.send_resolving(|e| Ok(e.authorize(client.post(&url))?.json(&approval)))
                .await??,
        )
        .await?;
        let confirms = receipt.active
            && receipt.genesis == vote.genesis
            && receipt.holder == vote.holder
            && receipt.term == vote.term
            && receipt.cut_height == vote.cut_height
            && receipt.cut_block == vote.cut_block;
        if !confirms {
            return Err(AccountRecoveryError::ReceiptMismatch(receipt));
        }
        Ok(receipt)
    }
}

pub(crate) async fn journal_recovery_proposal(
    paths: &DesktopPaths,
    account: &identity::Did,
    proposal: &AccountRecoveryProposal,
) -> Result<RecordedRecoveryVote, AccountRecoveryError> {
    let vote = RecordedRecoveryVote {
        account: account.to_string(),
        genesis: proposal.genesis_hex(),
        term: proposal.term(),
        holder: proposal.holder_key(),
        cut_height: proposal.cut_height(),
        cut_block: proposal.cut_block_hex(),
    };
    let votes = paths.account_recovery_votes_path();
    let lock = paths.account_recovery_votes_lock_path();
    let recorded = vote.clone();
    nuclei::task::spawn_blocking(move || record_recovery_vote(&votes, &lock, &recorded))
        .join()
        .await
        .map_err(|error| AccountRecoveryError::Journal {
            path: paths.account_recovery_votes_path().display().to_string(),
            source: std::io::Error::other(error.to_string()),
        })??;
    Ok(vote)
}

async fn answer<T>(response: net::http::Response) -> Result<T, AccountRecoveryError>
where
    T: for<'de> Deserialize<'de>,
{
    let status = response.status();
    if status.is_success() {
        return Ok(response.json().await?);
    }
    let body = response.text().await.unwrap_or_default();
    let message = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|value| {
            value
                .get("error")
                .and_then(|e| e.as_str())
                .map(str::to_owned)
        })
        .unwrap_or(body);
    Err(AccountRecoveryError::Refused { status, message })
}

fn normalize_hex(value: &str) -> String {
    let value = value.trim();
    value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
        .unwrap_or(value)
        .to_ascii_lowercase()
}

/// Sign only for the genesis the runtime's status names, the one this
/// client's delegations to the home already named (`held_genesis`), and the
/// expected one, and for the expected holder.
pub(crate) fn verify_proposal(
    proposal: &AccountRecoveryProposal,
    status_genesis: &str,
    held_genesis: Option<&str>,
    expected: &RecoveryExpectation,
) -> Result<(), AccountRecoveryError> {
    let genesis = proposal.genesis_hex();
    let holder = proposal.holder_key();
    let genesis_sources = std::iter::once(("runtime status", status_genesis))
        .chain(held_genesis.map(|g| ("client's delegations", g)))
        .chain(expected.genesis.as_deref().map(|g| ("expected genesis", g)));
    for (source_name, expected_genesis) in genesis_sources {
        if normalize_hex(expected_genesis) != genesis {
            return Err(AccountRecoveryError::GenesisMismatch {
                proposed: genesis,
                expected: normalize_hex(expected_genesis),
                source_name,
            });
        }
    }
    if let Some(expected_holder) = expected.holder.as_deref() {
        if normalize_hex(expected_holder) != holder {
            return Err(AccountRecoveryError::HolderMismatch {
                proposed: holder,
                expected: normalize_hex(expected_holder),
            });
        }
    }
    Ok(())
}

pub(super) fn record_recovery_vote(
    votes_path: &Path,
    lock_path: &Path,
    candidate: &RecordedRecoveryVote,
) -> Result<(), AccountRecoveryError> {
    let journal = |source| AccountRecoveryError::Journal {
        path: votes_path.display().to_string(),
        source,
    };
    let parent = votes_path
        .parent()
        .ok_or_else(|| journal(std::io::Error::other("the vote journal has no directory")))?;
    std::fs::create_dir_all(parent).map_err(journal)?;
    let lock_file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)
        .map_err(journal)?;
    let _guard = FileLock::exclusive(lock_file).map_err(journal)?;

    let mut votes: Vec<RecordedRecoveryVote> = match std::fs::read(votes_path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|source| {
            AccountRecoveryError::DamagedJournal {
                path: votes_path.display().to_string(),
                source,
            }
        })?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(journal(error)),
    };
    if let Some(existing) = votes.iter().find(|entry| {
        entry.account == candidate.account
            && entry.genesis == candidate.genesis
            && entry.term == candidate.term
    }) {
        if existing == candidate {
            return Ok(());
        }
        return Err(AccountRecoveryError::ConflictingVote {
            genesis: candidate.genesis.clone(),
            term: candidate.term,
            holder: existing.holder.clone(),
            cut_height: existing.cut_height,
            cut_block: existing.cut_block.clone(),
        });
    }
    votes.push(candidate.clone());
    let encoded = serde_json::to_vec_pretty(&votes).map_err(|source| {
        AccountRecoveryError::DamagedJournal {
            path: votes_path.display().to_string(),
            source,
        }
    })?;
    let mut staged = tempfile::Builder::new()
        .prefix("account-recovery-votes.")
        .suffix(".tmp")
        .tempfile_in(parent)
        .map_err(journal)?;
    staged.write_all(&encoded).map_err(journal)?;
    staged.as_file().sync_all().map_err(journal)?;
    staged
        .persist(votes_path)
        .map_err(|error| journal(error.error))?;
    #[cfg(unix)]
    std::fs::File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(journal)?;
    Ok(())
}

#[cfg(test)]
mod tests;
