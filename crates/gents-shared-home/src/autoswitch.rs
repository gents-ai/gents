//! Moving a shared home's active role without anyone asking (`DeviceSwitch`
//! in the Lean model): the active device hands it to the most caught-up
//! backup that answers when it sleeps or quits, and stays active when none
//! does; a backup takes it over when the active device is gone, approved by
//! another backup that answers or, on the last device, by the account key.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use gents_store::local::document_acp::{embedded_vera, DocumentAcpError, DEPLOYMENT_RECORD};
use gents_store::local::store_key::StoreKey;
use serde::{Deserialize, Serialize};
use vera_embedded::{TermCertificate, TermChange};

use super::role;
use super::switch::{self, begin_handover_follow, follow_begun};
use super::terms::{
    self, after_refusal, approvers, by_account, next_account_change, refusal_of, Approvers, Next,
};
use super::Account;
use super::{DevicePeer, Result, TakeOverError};

/// `DeviceSwitch.Candidate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Candidate<K> {
    pub(crate) key: K,
    pub(crate) height: u64,
}

/// `DeviceSwitch.better`.
fn better<'a, K>(a: &'a Candidate<K>, b: &'a Candidate<K>) -> &'a Candidate<K>
where
    K: Ord,
{
    if b.height > a.height {
        b
    } else if a.height > b.height {
        a
    } else if b.key < a.key {
        b
    } else {
        a
    }
}

/// `DeviceSwitch.chosen`.
pub(crate) fn chosen<K>(candidates: &[Candidate<K>]) -> Option<&Candidate<K>>
where
    K: Ord,
{
    let (first, rest) = candidates.split_first()?;
    Some(rest.iter().fold(first, better))
}

/// `DeviceSwitch.leads`.
pub(crate) fn leads<K>(own: &Candidate<K>, others: &[Candidate<K>]) -> bool
where
    K: Ord + Clone,
{
    let mut all = vec![own.clone()];
    all.extend_from_slice(others);
    chosen(&all) == Some(own)
}

/// `DeviceSwitch.Leave`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Leave {
    HandOver,
    Stay,
}

/// `DeviceSwitch.onLeave`.
pub(crate) fn on_leave(backup_answers: bool) -> Leave {
    if backup_answers {
        Leave::HandOver
    } else {
        Leave::Stay
    }
}

/// `DeviceSwitch.activeGone`.
pub(crate) fn active_gone(stale: bool, answers: bool) -> bool {
    stale && !answers
}

/// `DeviceSwitch.Delivery`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Delivery {
    TookOver,
    Refused,
    Unanswered,
}

/// `DeviceSwitch.AfterDelivery`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AfterDelivery {
    Follow,
    Resume,
}

/// `DeviceSwitch.afterDelivery`.
pub(crate) fn after_delivery(delivery: Delivery) -> AfterDelivery {
    match delivery {
        Delivery::TookOver | Delivery::Unanswered => AfterDelivery::Follow,
        Delivery::Refused => AfterDelivery::Resume,
    }
}

/// What a device did when the home's active role was to move.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Moved {
    /// The role stays where it was.
    Stayed,
    /// The device with this transport key holds the role now.
    To(String),
}

/// Peers that answered, with candidate heights or active term evidence.
#[derive(Default)]
struct Standings {
    backups: Vec<Candidate<String>>,
    active: Vec<(String, Option<Box<TermCertificate>>)>,
}

async fn standings(peers: &[Arc<dyn DevicePeer>]) -> Standings {
    let answers = futures::future::join_all(
        peers
            .iter()
            .map(|peer| async move { (peer.key().to_owned(), peer.standing().await) }),
    )
    .await;
    let mut result = Standings::default();
    for (key, standing) in answers {
        match standing {
            Ok(standing) if standing.active => result.active.push((key, standing.certificate)),
            Ok(standing) => result.backups.push(Candidate {
                key,
                height: standing.height,
            }),
            Err(error) => tracing::info!(%key, %error, "a device of the home did not answer"),
        }
    }
    result
}

fn peer<'a>(peers: &'a [Arc<dyn DevicePeer>], key: &str) -> Result<&'a Arc<dyn DevicePeer>> {
    peers
        .iter()
        .find(|peer| peer.key() == key)
        .ok_or(DocumentAcpError::DevicesDamaged)
}

/// On the active device of the shared home at `data`, whose running node is
/// `node`, as it sleeps or quits: hand the home to the most caught-up of the
/// `peers` that answers as a backup, the two devices approving, or stay
/// active when none answers. `account` approves the switch in a later term
/// when the successor approved another change (`TermApproval.afterRefusal`).
pub async fn leave(
    data: &Path,
    node: &defra_node::Node,
    peers: &[Arc<dyn DevicePeer>],
    account: Option<Account<'_>>,
) -> Result<Moved> {
    leave_bounded(data, node, peers, account, None).await
}

/// [`leave`] bounded by `budget` for its remote RPCs so sleep and shutdown
/// deadlines never cancel mid-protocol after Vera has paused proposals: any
/// timeout before a certificate is assembled resumes proposals cleanly, and
/// once a certificate is journaled the outgoing fence is never dropped.
pub(crate) async fn leave_bounded(
    data: &Path,
    node: &defra_node::Node,
    peers: &[Arc<dyn DevicePeer>],
    account: Option<Account<'_>>,
    budget: Option<Duration>,
) -> Result<Moved> {
    let deadline = budget.map(|budget| nuclei::time::Instant::now() + budget);
    let Standings { backups, .. } = match deadline {
        Some(deadline) => match nuclei::time::timeout_at(deadline, standings(peers)).await {
            Ok(result) => result,
            Err(_) => return Ok(Moved::Stayed),
        },
        None => standings(peers).await,
    };
    let successor = match (on_leave(!backups.is_empty()), chosen(&backups)) {
        (Leave::HandOver, Some(successor)) => successor.key.clone(),
        _ => return Ok(Moved::Stayed),
    };
    let incoming = peer(peers, &successor)?;
    let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
    let certificate =
        terms::hand_over_bounded(node, &successor, incoming.as_ref(), account, deadline).await?;
    let active = match begin_handover_follow(data, &certificate).await {
        Ok(active) => active,
        Err(error) => {
            if let Err(resume_error) = hosted.resume().await {
                tracing::warn!(
                    error = %resume_error,
                    "failed to resume proposals after handover recording failed before sending"
                );
            }
            return Err(error);
        }
    };
    let take_over_answer = match deadline {
        Some(deadline) => {
            // Give delivery at least 2s once a certificate has been journaled
            // so a healthy local peer can confirm, while staying bounded.
            let delivery_deadline =
                deadline.max(nuclei::time::Instant::now() + Duration::from_secs(2));
            match nuclei::time::timeout_at(delivery_deadline, incoming.take_over(&certificate))
                .await
            {
                Ok(answer) => answer,
                Err(_) => Err(TakeOverError::Unconfirmed(Box::new(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "handover delivery exceeded budget",
                )))),
            }
        }
        None => incoming.take_over(&certificate).await,
    };
    let delivery = match take_over_answer {
        Ok(()) => Delivery::TookOver,
        Err(TakeOverError::Refused(reason)) => {
            tracing::warn!(%reason, "the successor refused to take the home over");
            Delivery::Refused
        }
        Err(error @ TakeOverError::Unconfirmed(_)) => {
            tracing::warn!(%error, "the successor did not confirm it took the home over");
            Delivery::Unanswered
        }
    };
    match after_delivery(delivery) {
        AfterDelivery::Follow => {
            let term = certificate.change.term;
            follow_begun(data, node, certificate, active, false).await?;
            if delivery == Delivery::TookOver {
                let data = data.to_path_buf();
                let _ =
                    nuclei::task::spawn_blocking(move || role::clear_pending_handover(&data, term))
                        .await;
            }
            Ok(Moved::To(successor))
        }
        AfterDelivery::Resume => {
            let data = data.to_path_buf();
            nuclei::task::spawn_blocking(move || role::abandon(&data))
                .join()
                .await
                .map_err(|source| {
                    DocumentAcpError::NotMoved(Box::new(std::io::Error::other(source.to_string())))
                })??;
            hosted
                .resume()
                .await
                .map_err(|source| DocumentAcpError::NotMoved(Box::new(source)))?;
            Ok(Moved::Stayed)
        }
    }
}

/// Whether the newest block `node` verified is at least `freshness` old.
pub(crate) fn is_chain_stale(node: &defra_node::Node, freshness: Duration) -> bool {
    stale(node, freshness)
}

/// Whether the newest block `node` verified is at least `freshness` old.
fn stale(node: &defra_node::Node, freshness: Duration) -> bool {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    gents_store::local::document_acp::node_provider_time(node)
        .is_none_or(|newest| now.saturating_sub(newest) >= freshness.as_secs())
}

/// The certificate of `change`, approved by this device's `hosted` node and
/// the backup `other`, or in the next term by `account` when `other`
/// approved another change and the account is at hand.
async fn by_devices(
    hosted: &defra_node::EmbeddedVeraNode,
    other: &dyn DevicePeer,
    change: TermChange,
    account: Option<Account<'_>>,
) -> Result<TermCertificate> {
    let own = super::TermApprover::approve_term(hosted, &change)
        .await
        .map_err(|error| DocumentAcpError::NotMoved(Box::new(error)))?;
    let error = match other.approve_term(&change).await {
        Ok(theirs) => return Ok(TermCertificate::by_devices(change, vec![own, theirs])),
        Err(error) => error,
    };
    let (refusal, approved) = refusal_of(&error);
    match (after_refusal(refusal, account.is_some()), account) {
        (Next::NextTermByAccount, Some(account)) => {
            by_account(next_account_change(change, approved)?, account).await
        }
        _ => Err(DocumentAcpError::NotMoved(Box::new(error))),
    }
}

pub(crate) async fn probe_backups(
    data: &Path,
    node: &defra_node::Node,
    backups: &[Arc<dyn DevicePeer>],
    freshness: Duration,
) -> Result<Option<Vec<Candidate<String>>>> {
    if !stale(node, freshness) {
        return Ok(None);
    }
    let Standings {
        backups: others,
        mut active,
    } = standings(backups).await;
    if !stale(node, freshness) {
        return Ok(None);
    }
    let unique = active.len() == 1;
    if active.len() > 1 {
        tracing::warn!(
            holders = active.len(),
            "multiple active devices answered a shared home probe"
        );
    }
    if let Some((peer, certificate)) = active.pop() {
        if let Some(certificate) = certificate {
            switch::catch_up(data, node, unique, &peer, *certificate).await?;
        }
        return Ok(None);
    }
    Ok(Some(others))
}

/// On a backup of the shared home at `data`, whose running node is `node`
/// and whose store key is `key`: when its newest block is older than
/// `freshness` and the `active` device does not answer, take the home over
/// if this device leads among itself and the `backups` that answer. Another
/// backup that answers approves the takeover with this device; with none,
/// `account` approves it (`take_over_alone`).
pub async fn take_over_when_gone(
    data: &Path,
    node: &defra_node::Node,
    key: &StoreKey,
    active: Option<&dyn DevicePeer>,
    backups: &[Arc<dyn DevicePeer>],
    account: Option<Account<'_>>,
    freshness: Duration,
) -> Result<Moved> {
    let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
    if hosted.is_active().await || !stale(node, freshness) {
        return Ok(Moved::Stayed);
    }
    let answers = match active {
        Some(active) => match active.standing().await {
            Ok(standing) => standing.active,
            // An authenticated signed refusal (e.g., clock skew `Stale`)
            // proves the active device is alive and answering.
            Err(super::ApprovalError::AnsweredRefused(_)) => true,
            Err(_) => false,
        },
        None => false,
    };
    if !active_gone(stale(node, freshness), answers) {
        return Ok(Moved::Stayed);
    }
    let Some(others) = probe_backups(data, node, backups, freshness).await? else {
        return Ok(Moved::Stayed);
    };
    let own_key = {
        let data = data.to_path_buf();
        let key = key.duplicate();
        let path = data.join(DEPLOYMENT_RECORD);
        nuclei::task::spawn_blocking(move || {
            Ok::<_, DocumentAcpError>(embedded_vera::transport_key(
                &embedded_vera::held(&data, &key)?.0,
            ))
        })
        .join()
        .await
        .map_err(|source| DocumentAcpError::Inspect {
            path,
            source: std::io::Error::other(source.to_string()),
        })??
    };
    let own = Candidate {
        key: own_key,
        height: node
            .vera_acp()
            .and_then(|provider| {
                use acp::RemotePolicies as _;
                provider.light_client_status().ok()
            })
            .map_or(0, |status| status.height),
    };
    if !leads(&own, &others) {
        return Ok(Moved::Stayed);
    }
    let certificate = match (approvers(!others.is_empty()), chosen(&others), account) {
        (Approvers::Devices, Some(other), account) => {
            let change = hosted
                .takeover_change()
                .await
                .map_err(|source| DocumentAcpError::NotMoved(Box::new(source)))?;
            by_devices(hosted, peer(backups, &other.key)?.as_ref(), change, account).await?
        }
        (_, _, Some(account)) => terms::take_over_alone(node, account).await?,
        _ => return Err(DocumentAcpError::MoveNeedsAccount),
    };
    switch::take_over(data, node, key, certificate).await?;
    Ok(Moved::To(own.key))
}

#[cfg(test)]
mod tests;
