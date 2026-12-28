//! A letter between two devices of a shared home and its signed form.

use crate::{signed_by, RelayedAddress, Standing};
use serde::{Deserialize, Serialize};
use vera_embedded::{
    AdministrativeRequest, DeviceApproval, DeviceTransportEnrollmentContext, HybridDeviceApproval,
    HybridRpcRoute, HybridTermCertificate, TermCertificate, TermChange,
};

use super::admission::AskKind;
use super::Verdict;

/// What one device asks another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "ask", rename_all = "snake_case", deny_unknown_fields)]
pub enum Ask {
    Standing,
    RefreshAddress {
        address: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        vera_address: Option<std::net::SocketAddr>,
    },
    ApproveTerm {
        change: TermChange,
    },
    ApproveHybridTerm {
        change: TermChange,
    },
    TakeOverHybrid {
        certificate: Box<HybridTermCertificate>,
    },
    HybridRoute {
        challenge: [u8; 32],
    },
    TakeOver {
        certificate: Box<TermCertificate>,
    },
    /// The device's voter key enrolment, valid until `expires_at`, for the
    /// account key to approve. The answer changes nothing by itself: the
    /// enrolment proves the device holds the key and names only itself.
    VoterEnrollment {
        expires_at: u64,
    },
    TransportEnrollment {
        context: DeviceTransportEnrollmentContext,
        retained: Option<[u8; 32]>,
    },
    TransportBinding {
        context: DeviceTransportEnrollmentContext,
        evidence: Box<serde_json::Value>,
    },
}

impl Ask {
    pub(super) fn kind(&self) -> AskKind {
        match self {
            Self::Standing => AskKind::Standing,
            Self::VoterEnrollment { .. } => AskKind::VoterEnrollment,
            Self::TransportEnrollment { .. } => AskKind::TransportEnrollment,
            Self::TransportBinding { .. } => AskKind::TransportBinding,
            Self::RefreshAddress { .. } => AskKind::RefreshAddress,
            Self::ApproveTerm { .. } => AskKind::ApproveTerm,
            Self::ApproveHybridTerm { .. } => AskKind::ApproveHybridTerm,
            Self::TakeOverHybrid { .. } => AskKind::TakeOverHybrid,
            Self::HybridRoute { .. } => AskKind::HybridRoute,
            Self::TakeOver { .. } => AskKind::TakeOver,
        }
    }

    /// A term approval can also name a listed successor the incumbent nominates.
    /// Takeover and transport requests must name the recipient.
    pub(super) async fn names(&self, from: &str, to: &str, desk: &dyn super::Desk) -> bool {
        match self {
            Self::Standing
            | Self::RefreshAddress { .. }
            | Self::VoterEnrollment { .. }
            | Self::HybridRoute { .. } => true,
            Self::TransportEnrollment { context, .. } | Self::TransportBinding { context, .. } => {
                hex::encode(context.device) == to
            }
            Self::ApproveTerm { change } | Self::ApproveHybridTerm { change } => {
                let holder = hex::encode(change.holder.as_slice());
                super::admission::approval_names(
                    holder == from,
                    holder == to,
                    holder != from && holder != to && desk.is_incumbent(from).await,
                    holder != from && holder != to && desk.listed(&holder).await,
                )
            }
            Self::TakeOver { certificate } => {
                hex::encode(certificate.change.holder.as_slice()) == to
            }
            Self::TakeOverHybrid { certificate } => {
                hex::encode(certificate.change.holder.as_slice()) == to
            }
        }
    }
}

/// What the device asked answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case", deny_unknown_fields)]
pub enum Answer {
    Standing {
        standing: Standing,
    },
    /// The address was kept; `book` holds the addresses the device asked
    /// holds of the home's other devices.
    RefreshedAddress {
        book: Vec<RelayedAddress>,
    },
    Approved {
        approval: DeviceApproval,
    },
    HybridApproved {
        approval: Box<HybridDeviceApproval>,
    },
    HybridRoute {
        route: Box<HybridRpcRoute>,
    },
    ApprovedOther {
        change: TermChange,
    },
    TookOver,
    VoterEnrollment {
        request: Box<AdministrativeRequest>,
    },
    TransportEnrollment {
        key_id: [u8; 32],
        proof: String,
    },
    TransportInstalled,
    /// The device did not confirm that it took the home over and may already
    /// have switched; the sender must remain fenced and reconcile rather than
    /// resume.
    Unconfirmed {
        reason: String,
    },
    /// The device did not do what the letter asked, and why.
    Declined {
        reason: String,
    },
    /// The device did not act on the letter at all.
    Refused {
        verdict: Verdict,
    },
}

/// A letter: who writes to whom, in which home, when, under which nonce,
/// and, for an answer, the nonce of the letter it answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Letter<T> {
    pub(super) home: String,
    pub(super) from: String,
    pub(super) to: String,
    pub(super) nonce: String,
    pub(super) written: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) answers: Option<String>,
    pub(super) body: T,
}

/// A letter's bytes and its sender's signature of them, as they travel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Sealed {
    pub(super) letter: String,
    pub(super) signature: String,
}

impl Sealed {
    /// `letter`, signed by `sign`.
    pub(super) fn seal<T>(
        letter: &Letter<T>,
        sign: impl FnOnce(&[u8]) -> String,
    ) -> serde_json::Result<Vec<u8>>
    where
        T: Serialize,
    {
        let letter = serde_json::to_string(letter)?;
        let signature = sign(letter.as_bytes());
        serde_json::to_vec(&Self { letter, signature })
    }

    pub(super) fn parse(bytes: &[u8]) -> serde_json::Result<Self> {
        serde_json::from_slice(bytes)
    }

    /// The letter, and whether its claimed sender signed it.
    pub(super) fn open<T>(&self) -> serde_json::Result<(Letter<T>, bool)>
    where
        T: for<'de> Deserialize<'de>,
    {
        let letter: Letter<T> = serde_json::from_str(&self.letter)?;
        let signed = signed_by(&letter.from, self.letter.as_bytes(), &self.signature);
        Ok((letter, signed))
    }
}
