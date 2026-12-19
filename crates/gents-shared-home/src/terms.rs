//! Moving a shared home's active role to another of the account's devices
//! (`TermApproval` in the Lean model, `tla/TermApproval.tla`).
//!
//! A switch starts a term, which a certificate approves: a majority of the
//! home's listed devices, and never fewer than two, each with its transport
//! key, or the account key for a device left alone. Every listed device
//! that answers is asked, and the count needed is the one the node
//! verifies the certificate with. The certificate is then given to the
//! incoming device, which takes
//! the home over (`Node::take_over_embedded_vera`), and to the outgoing one,
//! which follows it (`HostedNode::follow`).

use gents_store::local::document_acp::{embedded_vera, DocumentAcpError};
use serde::{Deserialize, Serialize};
use vera_embedded::{DeviceApproval, TermCertificate, TermChange};

use super::{Account, AccountRecoveryProposal, ApprovalError, Result};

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
    account: Account<'_>,
) -> Result<TermCertificate> {
    AccountRecoveryProposal::from_term_change(change)
        .approve(account)
        .await?
        .into_verified_term_certificate(account.1)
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

/// `TermApproval.enoughApprovals`.
fn enough_approvals(required: usize, received: usize) -> bool {
    received >= required
}

/// The certificate of `change`, approved by this device's `hosted` node and
/// by the `others` as they answer, until they are the majority of listed
/// devices the node verifies it with. With too few approvals the
/// error is the approval of another change when a device reported one, and
/// otherwise the first refusal.
pub(super) async fn by_majority(
    hosted: &defra_node::EmbeddedVeraNode,
    change: TermChange,
    others: &[&dyn TermApprover],
) -> std::result::Result<TermCertificate, ApprovalError> {
    let own = TermApprover::approve_term(hosted, &change).await?;
    let required = hosted
        .term_approvals_required(&change)
        .await
        .map_err(ApprovalError::of_node)?;
    let mut answers: futures::stream::FuturesUnordered<_> = others
        .iter()
        .map(|other| other.approve_term(&change))
        .collect();
    let mut approvals = vec![own];
    let mut refusals = Vec::new();
    while !enough_approvals(required, approvals.len()) {
        match futures::StreamExt::next(&mut answers).await {
            Some(Ok(approval)) => approvals.push(approval),
            Some(Err(error)) => refusals.push(error),
            None => break,
        }
    }
    drop(answers);
    if enough_approvals(required, approvals.len()) {
        return Ok(TermCertificate::by_devices(change, approvals));
    }
    let other = refusals
        .iter()
        .position(|error| matches!(error, ApprovalError::ApprovedOther(_)))
        .unwrap_or(0);
    Err(if refusals.is_empty() {
        ApprovalError::Refused("too few of the home's devices were asked".to_owned())
    } else {
        refusals.swap_remove(other)
    })
}

/// On the active device, whose running node is `node`: hand the home over
/// to the listed device with transport key `successor` (lowercase
/// hexadecimal) and return the certificate to give it and this device. The
/// `others` are the home's other devices, the successor among them, each
/// asked for its approval.
///
/// A device that approved another change for the term never approves this
/// one: when that leaves too few approvals the switch moves to the next
/// term, which the account key approves when `account` is at hand. Any
/// other shortfall gives the switch up, and this device proposes again.
pub async fn hand_over(
    node: &defra_node::Node,
    successor: &str,
    others: &[&dyn TermApprover],
    account: Option<Account<'_>>,
) -> Result<TermCertificate> {
    hand_over_bounded(node, successor, others, account, None).await
}

/// [`hand_over`] with an optional `deadline` bounding the approval RPCs so
/// a timeout before a certificate is assembled always resumes proposals cleanly
/// rather than abandoning Vera in a paused handover state.
pub(crate) async fn hand_over_bounded(
    node: &defra_node::Node,
    successor: &str,
    others: &[&dyn TermApprover],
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
            let collected = by_majority(hosted, change, others);
            let answer = match deadline {
                Some(deadline) => match nuclei::time::timeout_at(deadline, collected).await {
                    Ok(answer) => answer,
                    Err(_) => Err(ApprovalError::Unreached(Box::new(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "term approvals exceeded handover budget",
                    )))),
                },
                None => collected.await,
            };
            let error = match answer {
                Ok(certificate) => return Ok(certificate),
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
        Approvers::Account => {
            let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
            let change = hosted
                .takeover_change()
                .await
                .map_err(|source| DocumentAcpError::NotMoved(Box::new(source)))?;
            let holder = embedded_vera::device_key(&hex::encode(change.holder.as_slice()))?;
            if hosted
                .successor_voter(&holder, change.cut.height)
                .await
                .map_err(|source| DocumentAcpError::NotMoved(Box::new(source)))?
                != Some(true)
            {
                return Err(DocumentAcpError::NotMoved(Box::new(
                    ApprovalError::Refused("the successor is not eligible at the cut".into()),
                )));
            }
            Ok(change)
        }
        Approvers::Devices => Err(DocumentAcpError::MoveNeedsAccount),
    }
}

#[cfg(test)]
mod tests;
