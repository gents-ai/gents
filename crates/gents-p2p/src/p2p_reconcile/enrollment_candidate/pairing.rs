use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::ensure;
use defra_node::Node;
use gents_protocol::enrollment::{EnrollmentDecisionRecord, EnrollmentRequestRecord};
use gents_store::identity::NodeIdentity;
use gents_store::local::document_acp::{open_pairing, DocumentAcpError, Pairing, PairingKey};

use super::{read_candidate_decision, request_enrollment_sealed_to, CandidateDecisionError};

pub struct PendingPairing {
    node: Arc<Node>,
    identity: Arc<dyn NodeIdentity>,
    account: identity::Did,
    request: EnrollmentRequestRecord,
    key: PairingKey,
}

impl PendingPairing {
    /// Keep the one-time sealing secret in memory for the lifetime of the request.
    pub async fn request(
        node: Arc<Node>,
        identity: Arc<dyn NodeIdentity>,
        account: identity::Did,
        offer_token: &str,
        listen: SocketAddr,
    ) -> anyhow::Result<Self> {
        ensure!(
            node.node_identity_did() == Some(identity.did()),
            "pairing requires the local node identity"
        );
        ensure!(
            account.as_str() != identity.did(),
            "the shared home's account and node identities must differ"
        );
        let key = PairingKey::generate()?;
        let request = request_enrollment_sealed_to(
            &node,
            identity.as_ref(),
            offer_token,
            Some(key.public_key()),
            Some(listen),
        )
        .await?;
        Ok(Self {
            node,
            identity,
            account,
            request,
            key,
        })
    }

    pub fn signed_request(&self) -> &EnrollmentRequestRecord {
        &self.request
    }

    pub async fn decision(
        &self,
    ) -> Result<Option<EnrollmentDecisionRecord>, CandidateDecisionError> {
        read_candidate_decision(&self.node, self.identity.as_ref(), &self.request).await
    }

    pub async fn open(
        self,
        decision: &EnrollmentDecisionRecord,
    ) -> Result<Pairing, DocumentAcpError> {
        open_pairing(
            self.key,
            &self.request,
            decision,
            &self.account,
            self.identity.as_ref(),
        )
        .await
    }
}
