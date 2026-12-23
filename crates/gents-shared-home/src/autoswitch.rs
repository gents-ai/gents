//! Moving a shared home's active role without anyone asking (`DeviceSwitch`
//! in the Lean model): the active device hands it to the most caught-up
//! backup that answers when it sleeps or quits, and stays active when none
//! does; a backup takes it over when the active device is gone, approved by
//! another backup that answers or, on the last device, by the account key.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use super::hybrid_switch;
use gents_store::local::document_acp::{embedded_vera, DocumentAcpError, DEPLOYMENT_RECORD};
use gents_store::local::store_key::StoreKey;
use serde::{Deserialize, Serialize};
use vera_embedded::{TermAuthorization, TermCertificate, TermChange};

use super::role;
use super::switch::{self, begin_handover_follow, follow_begun};
use super::terms::{
    self, after_refusal, approvers, by_account, next_account_change, refusal_of, Approvers, Next,
};
use super::Account;
use super::{DevicePeer, Result, TakeOverError};

/// `DeviceSwitch.Eligibility`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Eligibility {
    Unenrolled,
    Pending,
    Eligible,
}

/// `DeviceSwitch.withTransport`.
pub(crate) fn with_transport(eligibility: Eligibility, ready: bool) -> Eligibility {
    match (eligibility, ready) {
        (Eligibility::Eligible, false) => Eligibility::Pending,
        _ => eligibility,
    }
}

/// `DeviceSwitch.Candidate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Candidate<K> {
    pub(crate) key: K,
    pub(crate) height: u64,
    pub(crate) eligibility: Eligibility,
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
    candidates
        .iter()
        .filter(|candidate| candidate.eligibility == Eligibility::Eligible)
        .reduce(better)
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

/// `DeviceSwitch.requestFollowRoute`.
fn request_follow_route(delivery: Delivery) -> bool {
    delivery == Delivery::TookOver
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

async fn standings(
    peers: &[Arc<dyn DevicePeer>],
    hosted: &defra_node::EmbeddedVeraNode,
    cut: u64,
) -> Standings {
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
            Ok(standing) => {
                let eligibility = with_transport(
                    eligibility(hosted, &key, cut).await,
                    standing.takeover_ready,
                );
                result.backups.push(Candidate {
                    key,
                    height: standing.height,
                    eligibility,
                });
            }
            Err(error) => tracing::info!(%key, %error, "a device of the home did not answer"),
        }
    }
    result
}

async fn eligibility(hosted: &defra_node::EmbeddedVeraNode, key: &str, cut: u64) -> Eligibility {
    let Ok(device) = embedded_vera::device_key(key) else {
        return Eligibility::Unenrolled;
    };
    if matches!(hosted.successor_voter(&device, cut).await, Ok(Some(true))) {
        return Eligibility::Eligible;
    }
    let Ok(device) = super::device_state::key_bytes(&device) else {
        return Eligibility::Unenrolled;
    };
    match hosted.device_voter(&device).await {
        Ok(None) => Eligibility::Unenrolled,
        _ => Eligibility::Pending,
    }
}

fn verified_height(node: &defra_node::Node) -> u64 {
    use acp::RemotePolicies as _;
    node.vera_acp()
        .and_then(|provider| provider.light_client_status().ok())
        .map_or(0, |status| status.height)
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
/// active when none answers. `account` approves a classical switch in a later
/// term when the successor approved another change (`TermApproval.afterRefusal`).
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
    let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
    let cut = verified_height(node);
    let Standings { backups, .. } = match deadline {
        Some(deadline) => {
            match nuclei::time::timeout_at(deadline, standings(peers, hosted, cut)).await {
                Ok(result) => result,
                Err(_) => return Ok(Moved::Stayed),
            }
        }
        None => standings(peers, hosted, cut).await,
    };
    let successor = match (on_leave(!backups.is_empty()), chosen(&backups)) {
        (Leave::HandOver, Some(successor)) => successor.key.clone(),
        _ => return Ok(Moved::Stayed),
    };
    let incoming = peer(peers, &successor)?;
    if deadline.is_some_and(|deadline| deadline <= nuclei::time::Instant::now()) {
        return Ok(Moved::Stayed);
    }
    let mut certificate =
        terms::hand_over_bounded(node, &successor, &approvers_of(peers), account, deadline).await?;
    let active = match begin_handover_follow(data, &certificate).await {
        Ok(active) => active,
        Err(error) => {
            if let Err(settle_error) = resume_unjournaled(data, resumed(hosted)).await {
                tracing::warn!(
                    error = %settle_error,
                    "proposals stay paused after handover recording failed before sending"
                );
            }
            return Err(error);
        }
    };
    // Give delivery at least 2s once a certificate has been journaled
    // so a healthy local peer can confirm, while staying bounded.
    let delivery_deadline = deadline
        .map(|deadline| deadline.max(nuclei::time::Instant::now() + Duration::from_secs(2)));
    let take_over_answer = match delivery_deadline {
        Some(delivery_deadline) => {
            match nuclei::time::timeout_at(
                delivery_deadline,
                hybrid_switch::deliver(incoming.as_ref(), &certificate),
            )
            .await
            {
                Ok(answer) => answer,
                Err(_) => Err(TakeOverError::Unconfirmed(Box::new(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "handover delivery exceeded budget",
                )))),
            }
        }
        None => hybrid_switch::deliver(incoming.as_ref(), &certificate).await,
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
            let term = certificate.change().term;
            let route_ready = if request_follow_route(delivery) {
                let route =
                    hybrid_switch::follow_route(hosted, incoming.as_ref(), &mut certificate);
                let result = match delivery_deadline {
                    Some(deadline) => nuclei::time::timeout_at(deadline, route)
                        .await
                        .unwrap_or_else(|_| {
                            Err(DocumentAcpError::NotMoved(Box::new(std::io::Error::new(
                                std::io::ErrorKind::TimedOut,
                                "handover route exceeded delivery budget",
                            ))))
                        }),
                    None => route.await,
                };
                match result {
                    Ok(()) => true,
                    Err(error) => {
                        tracing::warn!(%error, "could not obtain the successor's RPC route before following its term");
                        false
                    }
                }
            } else {
                false
            };
            follow_begun(data, node, certificate, active, false).await?;
            if delivery == Delivery::TookOver && route_ready {
                let data = data.to_path_buf();
                let _ =
                    nuclei::task::spawn_blocking(move || role::clear_pending_handover(&data, term))
                        .await;
            }
            Ok(Moved::To(successor))
        }
        AfterDelivery::Resume => {
            resume_unjournaled(data, resumed(hosted)).await?;
            Ok(Moved::Stayed)
        }
    }
}

async fn resumed(hosted: &defra_node::EmbeddedVeraNode) -> Result<()> {
    hosted
        .resume()
        .await
        .map_err(|source| DocumentAcpError::NotMoved(Box::new(source)))
}

/// Resume proposals once the journal holds no handover. The watcher
/// redelivers a journaled certificate, and a journal write that reported an
/// error may still have replaced the record, so proposals stay paused until
/// the record is known to be clear.
async fn resume_unjournaled(
    data: &Path,
    resume: impl std::future::Future<Output = Result<()>>,
) -> Result<()> {
    let data = data.to_path_buf();
    nuclei::task::spawn_blocking(move || role::abandon(&data))
        .join()
        .await
        .map_err(|source| {
            DocumentAcpError::NotMoved(Box::new(std::io::Error::other(source.to_string())))
        })??;
    resume.await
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

/// The `peers` as the devices a term change asks for approval.
fn approvers_of(peers: &[Arc<dyn DevicePeer>]) -> Vec<&dyn super::TermApprover> {
    peers
        .iter()
        .map(|peer| peer.as_ref() as &dyn super::TermApprover)
        .collect()
}

/// The certificate of `change`, approved by this device's `hosted` node and
/// the majority of listed devices among the `others`, or, for a classical
/// switch, in the next term by `account` when a device approved another
/// change and the account is at hand.
async fn by_devices(
    hosted: &defra_node::EmbeddedVeraNode,
    others: &[Arc<dyn DevicePeer>],
    change: TermChange,
    account: Option<Account<'_>>,
) -> Result<TermAuthorization> {
    let (scheme, error) = match terms::by_majority(hosted, change, &approvers_of(others)).await {
        Ok(certificate) => return Ok(certificate),
        Err(error) => error,
    };
    let (refusal, approved) = refusal_of(&error);
    match (after_refusal(scheme, refusal, account.is_some()), account) {
        (Next::NextTermByAccount, Some(account)) => {
            by_account(next_account_change(change, approved)?, account)
                .await
                .map(Into::into)
        }
        _ => Err(DocumentAcpError::NotMoved(Box::new(error))),
    }
}

pub(crate) async fn probe_backups(
    data: &Path,
    node: &defra_node::Node,
    backups: &[Arc<dyn DevicePeer>],
    freshness: Duration,
) -> Result<Option<(u64, Vec<Candidate<String>>)>> {
    if !stale(node, freshness) {
        return Ok(None);
    }
    let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
    let cut = verified_height(node);
    let Standings {
        backups: others,
        mut active,
    } = standings(backups, hosted, cut).await;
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
    Ok(Some((cut, others)))
}

/// On a backup of the shared home at `data`, whose running node is `node`
/// and whose store key is `key`: when its newest block is older than
/// `freshness` and the `active` device does not answer, take the home over
/// if this device leads among itself and the `backups` that answer. Every
/// backup that answers is asked to approve the takeover with this device;
/// with none, `account` approves it (`take_over_alone`).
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
    let Some((cut, others)) = probe_backups(data, node, backups, freshness).await? else {
        return Ok(Moved::Stayed);
    };
    let own_key = {
        let data = data.to_path_buf();
        let key = key.duplicate();
        let path = data.join(DEPLOYMENT_RECORD);
        nuclei::task::spawn_blocking(move || {
            Ok::<_, DocumentAcpError>(embedded_vera::transport_key(&embedded_vera::held(
                &data, &key,
            )?))
        })
        .join()
        .await
        .map_err(|source| DocumentAcpError::Inspect {
            path,
            source: std::io::Error::other(source.to_string()),
        })??
    };
    let own_device = embedded_vera::device_key(&own_key)?;
    let own = Candidate {
        eligibility: with_transport(
            eligibility(hosted, &own_key, cut).await,
            terms::takeover_transport_ready(hosted, &own_device)
                .await
                .unwrap_or(false),
        ),
        key: own_key,
        height: cut,
    };
    if !leads(&own, &others) {
        return Ok(Moved::Stayed);
    }
    let certificate = match (approvers(!others.is_empty()), account) {
        (Approvers::Devices, account) => {
            let change = terms::verified_takeover_change(hosted).await?;
            by_devices(hosted, backups, change, account).await?
        }
        (_, Some(account)) => terms::take_over_alone(node, account).await?.into(),
        _ => return Err(DocumentAcpError::MoveNeedsAccount),
    };
    switch::take_over_authorized(data, node, certificate).await?;
    Ok(Moved::To(own.key))
}

#[cfg(test)]
mod tests;
