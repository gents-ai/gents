use std::io::Write as _;
use std::path::Path;

use anyhow::{ensure, Context as _, Result};
use gents_host::http_client::endpoint_get_json;
use gents_protocol::operations::p2p::{AccountRecoveryReceipt, ACCOUNT_RECOVERY_PATH};
use gents_service::home_state::{cli_identity_paths, resolve_graphql_endpoint, resolve_home_dir};
use gents_store::config_client::ConfigAccess;
use gents_store::local::document_acp::AccountRecoveryProposal;
use gents_store::local::file_lock::FileLock;
use serde::{Deserialize, Serialize};

use crate::cli::args::RecoverDeviceArgs;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RecordedRecoveryVote {
    account: String,
    genesis: String,
    term: u64,
    holder: String,
    cut_height: u64,
    cut_block: String,
}

fn record_recovery_vote(
    votes_path: &Path,
    lock_path: &Path,
    candidate: &RecordedRecoveryVote,
) -> Result<()> {
    let parent = votes_path
        .parent()
        .context("account recovery vote path has no parent directory")?;
    std::fs::create_dir_all(parent)
        .with_context(|| format!("creating client directory {}", parent.display()))?;
    let lock_file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)
        .with_context(|| format!("opening recovery vote lock {}", lock_path.display()))?;
    let _guard = FileLock::exclusive(lock_file)
        .with_context(|| format!("locking recovery votes {}", lock_path.display()))?;

    let mut votes: Vec<RecordedRecoveryVote> = match std::fs::read(votes_path) {
        Ok(bytes) => serde_json::from_slice(&bytes).with_context(|| {
            format!(
                "refusing to sign recovery because client vote journal {} is damaged",
                votes_path.display()
            )
        })?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "refusing to sign recovery because client vote journal {} could not be read",
                    votes_path.display()
                )
            });
        }
    };

    if let Some(existing) = votes.iter().find(|entry| {
        entry.account == candidate.account
            && entry.genesis == candidate.genesis
            && entry.term == candidate.term
    }) {
        ensure!(
            existing == candidate,
            "refusing to sign conflicting account recovery for genesis {} term {}: already signed for holder {} at cut {} ({})",
            candidate.genesis,
            candidate.term,
            existing.holder,
            existing.cut_height,
            existing.cut_block
        );
        return Ok(());
    }

    votes.push(candidate.clone());
    let encoded = serde_json::to_vec_pretty(&votes)?;
    let mut staged = tempfile::Builder::new()
        .prefix("account-recovery-votes.")
        .suffix(".tmp")
        .tempfile_in(parent)?;
    staged.write_all(&encoded)?;
    staged.as_file().sync_all()?;
    staged
        .persist(votes_path)
        .map_err(|error| error.error)
        .with_context(|| format!("persisting recovery vote journal {}", votes_path.display()))?;
    #[cfg(unix)]
    std::fs::File::open(parent)?.sync_all()?;
    Ok(())
}

fn normalize_hex(value: &str) -> String {
    value
        .trim()
        .strip_prefix("0x")
        .or_else(|| value.trim().strip_prefix("0X"))
        .unwrap_or(value.trim())
        .to_ascii_lowercase()
}

fn verify_proposal(
    proposal: &AccountRecoveryProposal,
    status_genesis: &str,
    expected_genesis: Option<&str>,
    expected_holder: Option<&str>,
) -> Result<()> {
    let genesis = proposal.genesis_hex();
    let holder = proposal.holder_key();
    ensure!(
        normalize_hex(status_genesis) == genesis,
        "refusing to sign recovery: proposed genesis {genesis} does not match runtime status genesis {}",
        normalize_hex(status_genesis)
    );
    if let Some(expected_genesis) = expected_genesis {
        ensure!(
            normalize_hex(expected_genesis) == genesis,
            "refusing to sign recovery: proposed genesis {genesis} does not match --expected-genesis {}",
            normalize_hex(expected_genesis)
        );
    }
    if let Some(expected_holder) = expected_holder {
        ensure!(
            normalize_hex(expected_holder) == holder,
            "refusing to sign recovery: proposed holder {holder} does not match --expected-holder {}",
            normalize_hex(expected_holder)
        );
    }
    Ok(())
}

pub(super) async fn recover_device(args: RecoverDeviceArgs) -> Result<()> {
    ensure!(
        args.confirm_data_loss,
        "Pass --confirm-data-loss to recover this home after the active device is lost. Changes the backup never received may be lost."
    );
    if args
        .graphql
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty())
    {
        ensure!(
            args.expected_genesis
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty())
                && args
                    .expected_holder
                    .as_deref()
                    .is_some_and(|value| !value.trim().is_empty()),
            "When passing --graphql explicitly, pass both --expected-genesis and --expected-holder so the account key signs only the intended shared home and backup device."
        );
    }
    let home_dir = resolve_home_dir(args.home.as_deref());
    let client_paths = cli_identity_paths(&home_dir)?;
    let endpoint = resolve_graphql_endpoint(args.graphql.as_deref(), args.home.as_deref()).await?;
    let owner = ConfigAccess::Graphql(endpoint.clone());
    let account = owner
        .client_held_signer_did()
        .context("Connect from the client that holds the shared home's account key.")?;
    let account = identity::Did::new(account)?;
    let status_url =
        reqwest::Url::parse(&gents::client_runtime::runtime_status_url(endpoint.url())?)?;
    let mut url = status_url.clone();
    let base = url
        .path()
        .strip_suffix("/status")
        .context("invalid runtime URL")?;
    url.set_path(&format!("{base}{ACCOUNT_RECOVERY_PATH}"));
    let client = tokio::task::spawn_blocking(|| {
        gents_protocol::graphql::store_http_client_builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
    })
    .await??;
    let status = endpoint_get_json::<serde_json::Value, _>(&endpoint, |endpoint| {
        endpoint.authorize(client.get(status_url.clone()))
    })
    .await
    .context("fetching runtime status to verify deployment genesis")?;
    let status_genesis = status
        .get("delegation_audience")
        .and_then(|audience| audience.get("genesis_id"))
        .and_then(|id| id.as_str())
        .filter(|id| !id.is_empty())
        .context("runtime status did not report delegation_audience.genesis_id")?;
    let proposal = endpoint_get_json::<AccountRecoveryProposal, _>(&endpoint, |endpoint| {
        endpoint.authorize(client.get(url.clone()))
    })
    .await?;
    verify_proposal(
        &proposal,
        status_genesis,
        args.expected_genesis.as_deref(),
        args.expected_holder.as_deref(),
    )?;
    let vote = RecordedRecoveryVote {
        account: account.to_string(),
        genesis: proposal.genesis_hex(),
        term: proposal.term(),
        holder: proposal.holder_key(),
        cut_height: proposal.cut_height(),
        cut_block: proposal.cut_block_hex(),
    };
    let votes_path = client_paths.account_recovery_votes_path();
    let lock_path = client_paths.account_recovery_votes_lock_path();
    let vote_to_record = vote.clone();
    tokio::task::spawn_blocking(move || {
        record_recovery_vote(&votes_path, &lock_path, &vote_to_record)
    })
    .await??;

    let approval = proposal.approve((&owner, &account)).await?;
    let receipt = endpoint_get_json::<AccountRecoveryReceipt, _>(&endpoint, |endpoint| {
        endpoint.authorize(client.post(url.clone()).json(&approval))
    })
    .await?;
    ensure!(
        receipt.active
            && receipt.genesis == vote.genesis
            && receipt.holder == vote.holder
            && receipt.term == vote.term
            && receipt.cut_height == vote.cut_height
            && receipt.cut_block == vote.cut_block,
        "runtime recovery receipt did not confirm the signed proposal: {receipt:?}"
    );
    crate::print_json(&receipt)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_vote(holder: &str, cut_height: u64) -> RecordedRecoveryVote {
        RecordedRecoveryVote {
            account: "did:key:zAccount".to_owned(),
            genesis: "aa".repeat(32),
            term: 3,
            holder: holder.to_owned(),
            cut_height,
            cut_block: "bb".repeat(32),
        }
    }

    #[test]
    fn recovery_vote_journal_allows_idempotent_retry_and_refuses_conflict_or_corruption() {
        let dir = tempfile::tempdir().expect("tempdir");
        let votes = dir.path().join("account-recovery-votes.json");
        let lock = dir.path().join("account-recovery-votes.lock");

        let first = sample_vote("holder-a", 12);
        record_recovery_vote(&votes, &lock, &first).expect("initial vote persists");
        record_recovery_vote(&votes, &lock, &first).expect("idempotent retry succeeds");

        let conflict_holder = sample_vote("holder-b", 12);
        let err = record_recovery_vote(&votes, &lock, &conflict_holder)
            .expect_err("conflicting holder for same term must be refused");
        assert!(err.to_string().contains("conflicting account recovery"));

        let conflict_cut = sample_vote("holder-a", 13);
        let err = record_recovery_vote(&votes, &lock, &conflict_cut)
            .expect_err("conflicting cut for same term must be refused");
        assert!(err.to_string().contains("conflicting account recovery"));

        std::fs::write(&votes, b"{not valid json").expect("corrupt journal");
        let err = record_recovery_vote(&votes, &lock, &first)
            .expect_err("damaged vote journal must fail closed");
        assert!(err.to_string().contains("damaged"));
    }
}
