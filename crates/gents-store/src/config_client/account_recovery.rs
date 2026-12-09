//! Recovering a shared home on a surviving device with the account key, from
//! any client that holds it: read what the device proposes, check it names the
//! home and the device the client expects, record the vote so the key never
//! signs two recoveries of one term, sign, and check the device's receipt.

use gents_protocol::operations::p2p::AccountRecoveryReceipt;

use super::ConfigClientError;
use crate::local::document_acp::DocumentAcpError;

#[cfg(feature = "vera")]
mod recover;
#[cfg(feature = "vera")]
pub(crate) use recover::{journal_recovery_proposal, verify_proposal};

/// What the client expects the recovery to name, each in hexadecimal: the
/// home's genesis and the transport key of the device that takes the home.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecoveryExpectation {
    pub genesis: Option<String>,
    pub holder: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum AccountRecoveryError {
    #[error(fmt = gents_protocol::error_chain::held)]
    Configuration(#[from] ConfigClientError),
    #[error("connect from the client that holds the shared home's account key")]
    NoAccountKey,
    #[error("the runtime status did not report the home's genesis")]
    StatusGenesisMissing,
    #[error("refusing to sign recovery: the device proposes genesis {proposed}, {source_name} name {expected}")]
    GenesisMismatch {
        proposed: String,
        expected: String,
        source_name: &'static str,
    },
    #[error(
        "refusing to sign recovery: the device proposes holder {proposed}, expected {expected}"
    )]
    HolderMismatch { proposed: String, expected: String },
    #[error("refusing to sign conflicting account recovery for genesis {genesis} term {term}: already signed for holder {holder} at cut {cut_height} ({cut_block})")]
    ConflictingVote {
        genesis: String,
        term: u64,
        holder: String,
        cut_height: u64,
        cut_block: String,
    },
    #[error("refusing to sign recovery because the client vote journal {path} is damaged")]
    DamagedJournal {
        path: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("recording the account recovery vote in {path}")]
    Journal {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("signing the account recovery")]
    Sign(#[source] DocumentAcpError),
    #[error("the device refused the recovery (HTTP {status}): {message}")]
    Refused {
        status: reqwest::StatusCode,
        message: String,
    },
    #[error("sending the account recovery")]
    Http(#[from] reqwest::Error),
    #[error("the device's recovery receipt does not confirm the signed proposal: {0:?}")]
    ReceiptMismatch(AccountRecoveryReceipt),
}
