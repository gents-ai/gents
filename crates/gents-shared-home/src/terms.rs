//! Moving a shared home's active role to another of the account's devices
//! (`TermApproval` in the Lean model, `tla/TermApproval.tla`).
//!
//! A switch starts a term, which a certificate approves: the outgoing and
//! the incoming device approve a handover between them, each with its
//! transport key, and the account key approves the switch of a device left
//! alone. The certificate is then given to the incoming device, which takes
//! the home over (`Node::take_over_embedded_vera`), and to the outgoing one,
//! which follows it (`HostedNode::follow`).

use gents_store::config_client::ConfigAccess;
use gents_store::local::document_acp::{embedded_vera, DocumentAcpError};
use serde::{Deserialize, Serialize};
use vera_embedded::{DeviceApproval, TermApproval, TermCertificate, TermChange};

use super::{ApprovalError, Result};

/// A device of the account asked to approve a term change with its
/// transport key: this device's own node, or another device reached over the
/// channel between the account's devices (`DevicePeer`).
#[async_trait::async_trait]
pub trait TermApprover: Send + Sync {
    async fn approve_term(
        &self,
        change: &TermChange,
    ) -> std::result::Result<DeviceApproval, ApprovalError>;
}

#[async_trait::async_trait]
impl TermApprover for defra_node::EmbeddedVeraNode {
    async fn approve_term(
        &self,
        change: &TermChange,
    ) -> std::result::Result<DeviceApproval, ApprovalError> {
        defra_node::EmbeddedVeraNode::approve_term(self, change)
            .await
            .map_err(ApprovalError::of_node)
    }
}

/// `TermApproval.Approvers`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Approvers {
    Devices,
    Account,
}

/// `TermApproval.approvers`.
pub(crate) fn approvers(another_at_hand: bool) -> Approvers {
    if another_at_hand {
        Approvers::Devices
    } else {
        Approvers::Account
    }
}

/// `TermApproval.Refusal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Refusal {
    ApprovedOther,
    Other,
}

/// `TermApproval.Next`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Next {
    NextTermByAccount,
    Resume,
}

/// `TermApproval.afterRefusal`.
pub(crate) fn after_refusal(refusal: Refusal, account_held: bool) -> Next {
    match (refusal, account_held) {
        (Refusal::ApprovedOther, true) => Next::NextTermByAccount,
        (Refusal::ApprovedOther, false) | (Refusal::Other, _) => Next::Resume,
    }
}

/// Why a device did not approve a change, and the change it approved for
/// the term instead.
pub(super) fn refusal_of(error: &ApprovalError) -> (Refusal, Option<TermChange>) {
    match error {
        ApprovalError::ApprovedOther(approved) => (Refusal::ApprovedOther, Some(**approved)),
        ApprovalError::Refused(_)
        | ApprovalError::AnsweredRefused(_)
        | ApprovalError::Unreached(_) => (Refusal::Other, None),
    }
}

/// The account's own client and the account it signs for.
pub type Account<'a> = (&'a ConfigAccess, &'a identity::Did);

/// `TermApproval.nextAccountTerm`.
pub(crate) fn next_account_term(
    proposed: u64,
    approved: Option<u64>,
    max_term: u64,
) -> Option<u64> {
    let base = approved.map_or(proposed, |approved| approved.max(proposed));
    (base < max_term).then(|| base + 1)
}

pub(super) fn next_account_change(
    change: TermChange,
    approved: Option<TermChange>,
) -> Result<TermChange> {
    let term = next_account_term(change.term, approved.map(|a| a.term), u64::MAX)
        .ok_or(DocumentAcpError::TermExhausted)?;
    Ok(TermChange { term, ..change })
}

/// The account key's certificate of `change`: the account is the
/// deployment's only operator.
pub(super) async fn by_account(
    change: TermChange,
    (owner, account): Account<'_>,
) -> Result<TermCertificate> {
    let signature = owner
        .sign_as_account(account, &change.signing_digest())
        .await
        .map_err(|source| DocumentAcpError::NotMoved(Box::new(source)))?;
    let signature: [u8; 64] = signature.try_into().map_err(|_| {
        DocumentAcpError::NotMoved("the account's signature is not 64 bytes".into())
    })?;
    Ok(TermCertificate::by_operators(
        change,
        vec![TermApproval {
            signer: 0,
            signature: signature.into(),
            webauthn: None,
        }],
    ))
}

/// Undo the handover `hosted` announced and report `error`: no certificate
/// was issued, so the outgoing device proposes again.
async fn resumed(
    hosted: &defra_node::EmbeddedVeraNode,
    error: DocumentAcpError,
) -> DocumentAcpError {
    if let Err(resume) = hosted.resume().await {
        tracing::warn!(error = %resume, "the home's node did not propose again after a handover was given up");
    }
    error
}

/// On the active device, whose running node is `node`: hand the home over
/// to the listed device with transport key `successor` (lowercase
/// hexadecimal), which `incoming` asks for its approval, and return the
/// certificate to give it and this device.
///
/// This device and the successor approve the change. A successor that
/// approved another change for the term never approves this one: the switch
/// moves to the next term, which the account key approves when `account`
/// is at hand. Any other refusal gives the switch up, and this device
/// proposes again.
pub async fn hand_over(
    node: &defra_node::Node,
    successor: &str,
    incoming: &dyn TermApprover,
    account: Option<Account<'_>>,
) -> Result<TermCertificate> {
    hand_over_bounded(node, successor, incoming, account, None).await
}

/// [`hand_over`] with an optional `deadline` bounding the peer approval RPC so
/// a timeout before a certificate is assembled always resumes proposals cleanly
/// rather than abandoning Vera in a paused handover state.
pub(crate) async fn hand_over_bounded(
    node: &defra_node::Node,
    successor: &str,
    incoming: &dyn TermApprover,
    account: Option<Account<'_>>,
    deadline: Option<nuclei::time::Instant>,
) -> Result<TermCertificate> {
    let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
    let change = hosted
        .hand_over(&embedded_vera::device_key(successor)?)
        .await
        .map_err(|source| DocumentAcpError::NotMoved(Box::new(source)))?;
    match approvers(true) {
        Approvers::Account => match account {
            Some(account) => by_account(change, account).await,
            None => Err(resumed(hosted, DocumentAcpError::MoveNeedsAccount).await),
        },
        Approvers::Devices => {
            let own = match TermApprover::approve_term(hosted, &change).await {
                Ok(own) => own,
                Err(error) => {
                    return Err(resumed(hosted, DocumentAcpError::NotMoved(Box::new(error))).await)
                }
            };
            let peer_answer = match deadline {
                Some(deadline) => {
                    match nuclei::time::timeout_at(deadline, incoming.approve_term(&change)).await {
                        Ok(answer) => answer,
                        Err(_) => Err(ApprovalError::Unreached(Box::new(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "peer term approval exceeded handover budget",
                        )))),
                    }
                }
                None => incoming.approve_term(&change).await,
            };
            let error = match peer_answer {
                Ok(theirs) => return Ok(TermCertificate::by_devices(change, vec![own, theirs])),
                Err(error) => error,
            };
            let (refusal, approved) = refusal_of(&error);
            match (after_refusal(refusal, account.is_some()), account) {
                (Next::NextTermByAccount, Some(account)) => {
                    let change = match next_account_change(change, approved) {
                        Ok(change) => change,
                        Err(error) => return Err(resumed(hosted, error).await),
                    };
                    by_account(change, account).await
                }
                _ => Err(resumed(hosted, DocumentAcpError::NotMoved(Box::new(error))).await),
            }
        }
    }
}

/// On a backup left alone, whose running node is `node`: the certificate,
/// approved by the account key through its own client, that makes this
/// device active without a handover, for the change its node names for
/// itself (`HostedNode::takeover_change`). Blocks the lost active device
/// finalized and this device never received are lost to the switch.
pub async fn take_over_alone(
    node: &defra_node::Node,
    account: Account<'_>,
) -> Result<TermCertificate> {
    by_account(account_takeover_change(node).await?, account).await
}

pub(super) async fn account_takeover_change(node: &defra_node::Node) -> Result<TermChange> {
    match approvers(false) {
        Approvers::Account => node
            .embedded_vera()
            .ok_or(DocumentAcpError::Unavailable)?
            .takeover_change()
            .await
            .map_err(|source| DocumentAcpError::NotMoved(Box::new(source))),
        Approvers::Devices => Err(DocumentAcpError::MoveNeedsAccount),
    }
}

#[cfg(test)]
mod tests;
