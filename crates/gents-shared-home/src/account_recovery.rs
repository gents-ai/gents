//! The recovery itself, which reads and signs Vera's term change.

use std::io::Write as _;
use std::path::Path;

use gents_protocol::operations::p2p::{AccountRecoveryReceipt, ACCOUNT_RECOVERY_PATH};
use gents_store::client_journal::paths::DesktopPaths;
use gents_store::config_client::account_recovery::{AccountRecoveryError, RecoveryExpectation};
use gents_store::config_client::runtime_endpoints::discovery_client;
use gents_store::config_client::{ConfigAccess, ConfigClientError, GraphqlEndpoint};
use gents_store::local::document_acp::DocumentAcpError;
use gents_store::local::file_lock::FileLock;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

const TERM_SIGNING_NAMESPACE: &[u8] = b"vera/term/v1\0";

/// The account's own client and the account it signs for.
pub type Account<'a> = (&'a ConfigAccess, &'a identity::Did);

mod hex_fixed {
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<const N: usize, S>(
        bytes: &[u8; N],
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&format!("0x{}", hex::encode(bytes)))
    }

    pub(super) fn deserialize<'de, const N: usize, D>(deserializer: D) -> Result<[u8; N], D::Error>
    where
        D: Deserializer<'de>,
    {
        let text = String::deserialize(deserializer)?;
        let stripped = text
            .strip_prefix("0x")
            .or_else(|| text.strip_prefix("0X"))
            .unwrap_or(&text);
        let decoded = hex::decode(stripped).map_err(serde::de::Error::custom)?;
        decoded.try_into().map_err(|bytes: Vec<u8>| {
            serde::de::Error::custom(format!("expected {N} bytes, got {}", bytes.len()))
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TermCutWire {
    height: u64,
    #[serde(with = "hex_fixed")]
    block: [u8; 32],
}

/// Wire-compatible proposal for a Vera term change (`vera_domain::TermChange`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountRecoveryProposal {
    #[serde(with = "hex_fixed")]
    genesis_id: [u8; 32],
    term: u64,
    #[serde(with = "hex_fixed")]
    holder: [u8; 32],
    cut: TermCutWire,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AccountTermApproval {
    signer: u16,
    #[serde(with = "hex_fixed")]
    signature: [u8; 64],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    webauthn: Option<serde_json::Value>,
}

/// Wire-compatible operator approval of a Vera term change
/// (`vera_domain::TermCertificate`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountRecoveryApproval {
    change: AccountRecoveryProposal,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    approvals: Vec<AccountTermApproval>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    devices: Vec<serde_json::Value>,
}

impl AccountRecoveryProposal {
    /// Hex-encoded deployment genesis block identifier.
    pub fn genesis_hex(&self) -> String {
        hex::encode(self.genesis_id)
    }

    /// Hex-encoded transport key of the backup device proposed to become active.
    pub fn holder_key(&self) -> String {
        hex::encode(self.holder)
    }

    /// The new term number this recovery proposes.
    pub fn term(&self) -> u64 {
        self.term
    }

    /// The block height at which the recovery cuts the chain.
    pub fn cut_height(&self) -> u64 {
        self.cut.height
    }

    /// Hex-encoded digest of the cut block.
    pub fn cut_block_hex(&self) -> String {
        hex::encode(self.cut.block)
    }

    /// SHA-256 signing digest matching `vera_domain::TermChange::signing_digest`.
    pub fn signing_digest(&self) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(TERM_SIGNING_NAMESPACE);
        hasher.update(self.genesis_id);
        hasher.update(self.term.to_be_bytes());
        hasher.update(self.holder);
        hasher.update(self.cut.height.to_be_bytes());
        hasher.update(self.cut.block);
        hasher.finalize().into()
    }

    pub async fn approve(
        self,
        (owner, account): Account<'_>,
    ) -> Result<AccountRecoveryApproval, DocumentAcpError> {
        let signature = owner
            .sign_as_account(account, &self.signing_digest())
            .await
            .map_err(|source| DocumentAcpError::NotMoved(Box::new(source)))?;
        self.approval_from_signature(signature)
    }

    pub(super) fn approval_from_signature(
        self,
        signature: Vec<u8>,
    ) -> Result<AccountRecoveryApproval, DocumentAcpError> {
        let signature: [u8; 64] = signature.try_into().map_err(|_| {
            DocumentAcpError::NotMoved("the account's signature is not 64 bytes".into())
        })?;
        Ok(AccountRecoveryApproval {
            change: self,
            approvals: vec![AccountTermApproval {
                signer: 0,
                signature,
                webauthn: None,
            }],
            devices: Vec::new(),
        })
    }

    #[cfg(feature = "vera")]
    pub(crate) fn from_term_change(change: vera_embedded::TermChange) -> Self {
        Self {
            genesis_id: change.genesis_id.0,
            term: change.term,
            holder: change.holder.0,
            cut: TermCutWire {
                height: change.cut.height,
                block: change.cut.block.0,
            },
        }
    }

    #[cfg(feature = "vera")]
    pub(crate) fn to_term_change(self) -> Result<vera_embedded::TermChange, DocumentAcpError> {
        let value =
            serde_json::to_value(self).map_err(|_| DocumentAcpError::InvalidRecoveryApproval)?;
        serde_json::from_value(value).map_err(|_| DocumentAcpError::InvalidRecoveryApproval)
    }
}

#[cfg(feature = "vera")]
impl AccountRecoveryApproval {
    pub(crate) fn into_verified_term_certificate(
        self,
        caller: &identity::Did,
    ) -> Result<vera_embedded::TermCertificate, DocumentAcpError> {
        let [signature] = self.approvals.as_slice() else {
            return Err(DocumentAcpError::InvalidRecoveryApproval);
        };
        if !self.devices.is_empty()
            || signature.signer != 0
            || signature.webauthn.is_some()
            || vera_crypto::actor::verify_digest(
                caller.as_str(),
                &self.change.signing_digest(),
                &signature.signature,
            )
            .is_err()
        {
            return Err(DocumentAcpError::InvalidRecoveryApproval);
        }
        Ok(vera_embedded::TermCertificate::by_operators(
            self.change.to_term_change()?,
            vec![vera_embedded::TermApproval {
                signer: 0,
                signature: signature.signature.into(),
                webauthn: None,
            }],
        ))
    }

    #[cfg(test)]
    pub(crate) fn corrupt_first_signature_byte(&mut self) {
        self.approvals[0].signature[0] ^= 1;
    }
}

/// What the account key signed: one holder and cut per account, genesis and
/// term.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct RecordedRecoveryVote {
    account: String,
    genesis: String,
    term: u64,
    holder: String,
    cut_height: u64,
    cut_block: String,
}

/// Recover the shared home `endpoint` reaches on its device with the
/// account key `endpoint` holds, journaling the vote under `paths`.
pub async fn recover_home_with_account(
    endpoint: &GraphqlEndpoint,
    paths: &DesktopPaths,
    expected: &RecoveryExpectation,
) -> Result<AccountRecoveryReceipt, AccountRecoveryError> {
    let owner = ConfigAccess::Graphql(endpoint.clone());
    let account = owner
        .client_held_signer_did()
        .ok_or(AccountRecoveryError::NoAccountKey)
        .and_then(|did| identity::Did::new(did).map_err(|_| AccountRecoveryError::NoAccountKey))?;
    let base = endpoint
        .url()
        .strip_suffix("/api/v0/graphql")
        .ok_or_else(|| ConfigClientError::GraphqlApiBase {
            graphql: endpoint.to_string(),
        })?;
    let held_genesis = endpoint.held_genesis_id();
    let client = discovery_client().await?;
    let status_url = format!("{base}/status");
    let url = format!("{base}{ACCOUNT_RECOVERY_PATH}");

    let status: serde_json::Value = answer(
        endpoint
            .send_resolving(|e| e.authorize(client.get(&status_url)))
            .await??,
    )
    .await?;
    let status_genesis = status
        .pointer("/delegation_audience/genesis_id")
        .and_then(serde_json::Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or(AccountRecoveryError::StatusGenesisMissing)?;
    let proposal: AccountRecoveryProposal = answer(
        endpoint
            .send_resolving(|e| e.authorize(client.get(&url)))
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
        endpoint
            .send_resolving(|e| Ok(e.authorize(client.post(&url))?.json(&approval)))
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
pub(super) fn verify_proposal(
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
