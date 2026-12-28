//! The signed device channel carries votes and certificates. Each node reads
//! the membership and key proofs at the certified cut from its own Vera host.

use defra_node::EmbeddedVeraNode;
use futures::StreamExt as _;
use gents_store::local::document_acp::DocumentAcpError;
use vera_embedded::{HybridFollowRoute, HybridTermCertificate, TermAuthorization, TermChange};

use super::terms::{enough_approvals, ApprovalScheme};
use super::{ApprovalError, DevicePeer, Result, TakeOverError, TermApprover};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum HolderBinding {
    VerifiedPresent,
    VerifiedAbsent,
    Unavailable,
}

fn approval_scheme(binding: HolderBinding) -> ApprovalScheme {
    match binding {
        HolderBinding::VerifiedPresent => ApprovalScheme::Hybrid,
        HolderBinding::VerifiedAbsent => ApprovalScheme::Classical,
        HolderBinding::Unavailable => ApprovalScheme::Refuse,
    }
}

pub(super) async fn enrolled(
    hosted: &EmbeddedVeraNode,
    change: &TermChange,
) -> std::result::Result<bool, ApprovalError> {
    let binding = hosted
        .device_transport_enrolled_at_least(&change.holder.0, change.cut.height)
        .await;
    let observed = match &binding {
        Ok(true) => HolderBinding::VerifiedPresent,
        Ok(false) => HolderBinding::VerifiedAbsent,
        Err(_) => HolderBinding::Unavailable,
    };
    match approval_scheme(observed) {
        ApprovalScheme::Hybrid => Ok(true),
        ApprovalScheme::Classical => Ok(false),
        ApprovalScheme::Refuse => {
            Err(binding
                .err()
                .map(ApprovalError::of_node)
                .unwrap_or_else(|| {
                    ApprovalError::Refused(
                        "the holder's transport binding could not be verified".into(),
                    )
                }))
        }
    }
}

#[cfg(test)]
#[test]
fn the_majority_approval_scheme_matches_the_model() {
    gents_lean_vocab::families::term_approval_approval_scheme::replay::<
        ApprovalScheme,
        HolderBinding,
    >(|input| approval_scheme(input.binding));
}

pub(super) async fn collect(
    hosted: &EmbeddedVeraNode,
    change: TermChange,
    others: &[&dyn TermApprover],
) -> std::result::Result<TermAuthorization, ApprovalError> {
    let required = hosted
        .term_approvals_required(&change)
        .await
        .map_err(ApprovalError::of_node)?;
    let own = TermApprover::approve_hybrid_term(hosted, &change).await?;
    let mut votes = std::collections::BTreeMap::from([(own.device, own)]);
    let mut answers: futures::stream::FuturesUnordered<_> = others
        .iter()
        .map(|peer| peer.approve_hybrid_term(&change))
        .collect();
    let mut refusal = None;
    while !enough_approvals(required, votes.len()) {
        let Some(answer) = answers.next().await else {
            return Err(refusal.unwrap_or_else(|| {
                ApprovalError::Refused("too few certified devices approved this switch".into())
            }));
        };
        let vote = match answer {
            Ok(vote) => vote,
            Err(error) => {
                if refusal.is_none() || matches!(error, ApprovalError::ApprovedOther(_)) {
                    refusal = Some(error);
                }
                continue;
            }
        };
        if votes.contains_key(&vote.device) {
            continue;
        }
        match hosted.verify_hybrid_approval(&change, &vote).await {
            Ok(_) => {
                votes.insert(vote.device, vote);
            }
            Err(error) => tracing::warn!(%error, "could not verify hybrid term approval"),
        }
    }
    let certificate = HybridTermCertificate {
        change,
        devices: votes.into_values().collect(),
    };
    hosted
        .certify_hybrid_term(certificate)
        .await
        .map(Into::into)
        .map_err(ApprovalError::of_node)
}

pub(super) async fn deliver(
    peer: &dyn DevicePeer,
    authorization: &TermAuthorization,
) -> std::result::Result<(), TakeOverError> {
    match authorization {
        TermAuthorization::Classical(certificate) => peer.take_over(certificate).await,
        TermAuthorization::Hybrid(signed) => peer.take_over_hybrid(&signed.certificate).await,
        TermAuthorization::Account(_) => Err(TakeOverError::Refused(
            "account recovery is local to the backup".into(),
        )),
    }
}

pub(super) async fn follow_route(
    hosted: &EmbeddedVeraNode,
    peer: &dyn DevicePeer,
    authorization: &mut TermAuthorization,
) -> Result<()> {
    let TermAuthorization::Hybrid(signed) = authorization else {
        return Ok(());
    };
    // In-process clients keep their local endpoint when the holder changes.
    let Some(endpoint) = hosted.hybrid_rpc() else {
        return Ok(());
    };
    let challenge = endpoint
        .challenge()
        .map_err(|source| DocumentAcpError::NotMoved(Box::new(source)))?;
    let statement = peer
        .hybrid_route(challenge.0)
        .await
        .map_err(|source| DocumentAcpError::NotMoved(Box::new(source)))?;
    signed.rpc = Some(HybridFollowRoute {
        challenge,
        statement,
    });
    Ok(())
}
