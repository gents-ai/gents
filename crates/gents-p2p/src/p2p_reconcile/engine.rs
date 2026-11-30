mod desired;
mod enrollment;
mod reconcile;
mod remote_topology;
mod rows;
mod store;
mod sweep;

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use async_trait::async_trait;
use rapidhash::{RapidHashMap, RapidHashSet};
use serde::Deserialize;

use super::{DiffOp, PairingApplied, PairingDesired};

pub use desired::merge_layered_desired;
pub use reconcile::{
    observe_owned_pairing_live_matches, reconcile_peer_tick, update_applied_after_success,
};
pub use remote_topology::teardown_owned_replicators_at_endpoint;
pub use store::{materialize_enrollment_desired_in_txn, GraphqlPairingStateStore};
pub use sweep::run_pairing_reconciler;

#[cfg(test)]
use desired::data_plane_desired_from_pairing_row;
#[cfg(test)]
use rows::PairingStateRow;

/// Limits concurrent peer preparation during a sweep so the number of peers
/// does not create an unbounded number of in-flight transport operations.
pub const MAX_CONCURRENT_PEER_PREPARATIONS: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnrollmentEndpointEntry {
    /// Durable materialization key, not a transport peer id.
    pub desired_id: String,
    pub peer_id: String,
    pub node_did: String,
    pub address: String,
    pub request_digest: String,
    pub authorization_sequence: u64,
    pub authorization_expires_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnrollmentRouteGeneration {
    pub member_did: String,
    pub member_peer: String,
    pub member_ticket: String,
    pub request_digest: String,
    pub authorization_sequence: u64,
    pub authorization_expires_at: String,
}

/// An applied observation carries the generation that finished reconciliation.
/// Clear it before changing routes; fresh signed authority still gates admission.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct EnrollmentMaterialization {
    #[serde(rename = "enrollment_request_digest")]
    pub(super) request_digest: Option<String>,
    #[serde(rename = "enrollment_authorization_sequence")]
    pub(super) authorization_sequence: Option<i64>,
    #[serde(rename = "enrollment_authorization_expires_at")]
    pub(super) authorization_expires_at: Option<String>,
}

impl EnrollmentMaterialization {
    pub(super) fn binds(&self, digest: &str, sequence: u64, expires_at: &str) -> bool {
        self.request_digest.as_deref() == Some(digest)
            && self
                .authorization_sequence
                .and_then(|value| u64::try_from(value).ok())
                == Some(sequence)
            && self.authorization_expires_at.as_deref() == Some(expires_at)
    }
}

impl From<&EnrollmentRouteGeneration> for EnrollmentMaterialization {
    fn from(generation: &EnrollmentRouteGeneration) -> Self {
        Self {
            request_digest: Some(generation.request_digest.clone()),
            authorization_sequence: i64::try_from(generation.authorization_sequence).ok(),
            authorization_expires_at: Some(generation.authorization_expires_at.clone()),
        }
    }
}

impl From<&super::enrollment_reconcile::EnrollmentAuthorizationFence>
    for EnrollmentRouteGeneration
{
    fn from(fence: &super::enrollment_reconcile::EnrollmentAuthorizationFence) -> Self {
        Self {
            member_did: fence.member_did.clone(),
            member_peer: fence.member_peer.clone(),
            member_ticket: fence.member_ticket.clone(),
            request_digest: fence.request_digest.clone(),
            authorization_sequence: fence.authorization_sequence,
            authorization_expires_at: fence.authorization_expires_at.clone(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoadedPairingDesired {
    pub state: Option<PairingDesired>,
    pub enrollment_generation: Option<EnrollmentRouteGeneration>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingTickOutcome {
    pub peer_id: String,
    pub ops_applied: Vec<DiffOp>,
    pub ensured_replicators: Vec<String>,
    pub desired_read_failed: bool,
    pub peer_active: bool,
    pub live_route_matches: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoadedPairingApplied {
    pub doc_id: Option<String>,
    pub state: PairingApplied,
    pub duplicate_doc_ids: Vec<String>,
    pub enrollment: EnrollmentMaterialization,
}

#[derive(Debug, Default)]
pub struct PairingSweepSnapshot {
    pub peer_ids: BTreeSet<String>,
    pub applied: BTreeMap<String, LoadedPairingApplied>,
    pub doc_peers: RapidHashMap<String, String>,
    pub data_plane_doc_peers: Option<RapidHashMap<String, String>>,
}

#[derive(Debug, Default)]
pub struct PairingChangedDocPeers {
    pub matched: RapidHashMap<String, String>,
    pub data_plane_matched: RapidHashMap<String, String>,
    pub ignored_doc_ids: RapidHashSet<String>,
}

#[async_trait]
pub trait PairingStateStore: Send + Sync {
    async fn load_desired(&self, peer_id: &str) -> Result<Option<PairingDesired>>;

    async fn load_desired_with_authority(&self, peer_id: &str) -> Result<LoadedPairingDesired> {
        Ok(LoadedPairingDesired {
            state: self.load_desired(peer_id).await?,
            enrollment_generation: None,
        })
    }

    async fn enrollment_generation_is_current(
        &self,
        _generation: &EnrollmentRouteGeneration,
    ) -> Result<bool> {
        Ok(true)
    }

    async fn peer_enrollment_closed(&self, _peer_id: &str) -> Result<bool> {
        Ok(false)
    }

    async fn load_applied(&self, peer_id: &str) -> Result<LoadedPairingApplied>;

    async fn load_applied_many(
        &self,
        peer_ids: &BTreeSet<String>,
    ) -> Result<BTreeMap<String, LoadedPairingApplied>> {
        let mut applied = BTreeMap::new();
        for peer_id in peer_ids {
            applied.insert(peer_id.clone(), self.load_applied(peer_id).await?);
        }
        Ok(applied)
    }

    async fn load_sweep_snapshot(&self) -> Result<PairingSweepSnapshot> {
        let peer_ids = self.list_peer_ids().await?;
        let applied = self.load_applied_many(&peer_ids).await?;
        let mut doc_peers = RapidHashMap::default();
        for (peer_id, row) in &applied {
            if let Some(doc_id) = &row.doc_id {
                doc_peers.insert(doc_id.clone(), peer_id.clone());
            }
            for doc_id in &row.duplicate_doc_ids {
                doc_peers.insert(doc_id.clone(), peer_id.clone());
            }
        }
        Ok(PairingSweepSnapshot {
            peer_ids,
            applied,
            doc_peers,
            data_plane_doc_peers: None,
        })
    }

    async fn lookup_changed_doc_peers(
        &self,
        _peer_desired_docs: &[String],
        _data_plane_docs: &[String],
        _applied_docs: &[String],
    ) -> Result<Option<PairingChangedDocPeers>> {
        Ok(None)
    }

    async fn persist_applied(&self, peer_id: &str, applied: &LoadedPairingApplied) -> Result<()>;

    async fn list_peer_ids(&self) -> Result<BTreeSet<String>>;

    async fn begin_sweep(&self) -> Result<()> {
        Ok(())
    }

    async fn end_sweep(&self) {}
}

#[cfg(test)]
mod tests;
