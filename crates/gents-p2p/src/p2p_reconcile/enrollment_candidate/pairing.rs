use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{ensure, Context};
use defra_node::Node;
use gents_protocol::enrollment::{
    decode_offer, EnrollmentDecisionKind, EnrollmentDecisionRecord, EnrollmentOfferRecord,
    EnrollmentRequestRecord,
};
use gents_store::identity::NodeIdentity;
use gents_store::local::document_acp::{
    open_pairing, DocumentAcpError, Pairing, PairingCheckpoint, PairingKey,
};

use super::{
    authenticate_enrollment_peer, local_enrollment_ticket, offer_matches_live_schema,
    persisted_request, push_enrollment_request, read_candidate_decision,
    request_enrollment_with_checkpoint, sign_enrollment_request_sealed_to, verify_enrollment_offer,
    write_enrollment_request, CandidateFields,
};
use crate::p2p_reconcile::pairing_stream;

const RECOVERY_WAIT: Duration = Duration::from_secs(30);

pub struct PendingPairing {
    node: Arc<Node>,
    identity: Arc<dyn NodeIdentity>,
    account: identity::Did,
    request: EnrollmentRequestRecord,
    key: PairingKey,
    stream_offer: Option<EnrollmentOfferRecord>,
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
        Self::start(node, identity, account, offer_token, listen, None, |_| {
            Ok(())
        })
        .await
    }

    pub async fn start(
        node: Arc<Node>,
        identity: Arc<dyn NodeIdentity>,
        account: identity::Did,
        offer_token: &str,
        listen: SocketAddr,
        checkpoint: Option<&PairingCheckpoint>,
        record_route: impl FnOnce(&EnrollmentRequestRecord) -> anyhow::Result<()>,
    ) -> anyhow::Result<Self> {
        ensure!(
            node.node_identity_did() == Some(identity.did()),
            "pairing requires the local node identity"
        );
        ensure!(
            account.as_str() != identity.did(),
            "the shared home's account and node identities must differ"
        );
        let offer = decode_offer(offer_token)?;
        let stream = checkpoint.is_some() && !offer_matches_live_schema(&node, &offer).await?;
        if let Some((saved_account, request, key)) = checkpoint
            .map(PairingCheckpoint::read)
            .transpose()?
            .flatten()
        {
            ensure!(
                saved_account == account
                    && request.offer_token == offer_token
                    && request.candidate_did == identity.did()
                    && request.candidate_listen.as_deref() == Some(listen.to_string().as_str()),
                "a different pairing is already pending in this home"
            );
            request.validate_against_offer(&offer)?;
            ensure!(
                identity
                    .verify(
                        identity.did(),
                        &request.signing_payload(),
                        &request.candidate_sig
                    )
                    .await?,
                "the pending pairing request has an invalid signature"
            );
            let p2p =
                crate::node_access::operations(&node).context("this node has no P2P transport")?;
            let candidate_peer = p2p.local_peer_id().await.map_err(anyhow::Error::msg)?;
            let current_ticket = super::local_enrollment_ticket(&p2p, &candidate_peer).await?;
            ensure!(
                request.candidate_peer == candidate_peer
                    && request.candidate_ticket == current_ticket,
                "the pending pairing requires its original PINC identity and address"
            );
            record_route(&request)?;
            let session = Self {
                node,
                identity,
                account,
                request,
                key,
                stream_offer: stream.then(|| offer.clone()),
            };
            if stream {
                authenticate_enrollment_peer(&p2p, session.identity.as_ref(), &offer).await?;
                if chrono::DateTime::parse_from_rfc3339(&session.request.expires_at)?
                    > chrono::Utc::now()
                {
                    pairing_stream::submit(&session.node, &offer, &session.request).await?;
                }
                return Ok(session);
            }
            if session.decision().await?.is_some() {
                return Ok(session);
            }
            authenticate_enrollment_peer(&p2p, session.identity.as_ref(), &offer).await?;
            if chrono::DateTime::parse_from_rfc3339(&session.request.expires_at)?
                > chrono::Utc::now()
            {
                let document = match persisted_request(
                    &session.node,
                    session.identity.as_ref(),
                    &offer,
                    offer_token,
                    &candidate_peer,
                )
                .await?
                {
                    Some((existing, document)) => {
                        ensure!(
                            existing == session.request,
                            "the pending pairing request changed"
                        );
                        document
                    }
                    None => write_enrollment_request(&session.node, &session.request).await?,
                };
                push_enrollment_request(&p2p, &offer, &session.request.request_id, &document)
                    .await?;
            }
            return Ok(session);
        }
        let key = PairingKey::generate()?;
        if stream {
            let p2p =
                crate::node_access::operations(&node).context("this node has no P2P transport")?;
            verify_enrollment_offer(&p2p, identity.as_ref(), &offer).await?;
            super::confirm_network_admin_pin(&node, &offer).await?;
            let peer = p2p.local_peer_id().await.map_err(anyhow::Error::msg)?;
            let ticket = local_enrollment_ticket(&p2p, &peer).await?;
            let request = sign_enrollment_request_sealed_to(
                identity.as_ref(),
                &offer,
                offer_token,
                peer,
                ticket,
                CandidateFields {
                    name: None,
                    sealing_key: Some(key.public_key()),
                    listen: Some(listen.to_string()),
                },
            )
            .await?;
            record_route(&request)?;
            if let Some(checkpoint) = checkpoint {
                checkpoint.save(&account, &request, &key)?;
            }
            pairing_stream::submit(&node, &offer, &request).await?;
            return Ok(Self {
                node,
                identity,
                account,
                request,
                key,
                stream_offer: Some(offer),
            });
        }
        let request = request_enrollment_with_checkpoint(
            &node,
            identity.as_ref(),
            offer_token,
            Some(key.public_key()),
            Some(listen),
            |request| {
                record_route(request)?;
                if let Some(checkpoint) = checkpoint {
                    checkpoint.save(&account, request, &key)?;
                }
                Ok(())
            },
        )
        .await?;
        Ok(Self {
            node,
            identity,
            account,
            request,
            key,
            stream_offer: None,
        })
    }

    pub fn signed_request(&self) -> &EnrollmentRequestRecord {
        &self.request
    }

    pub async fn decision(&self) -> anyhow::Result<Option<EnrollmentDecisionRecord>> {
        let Some(offer) = &self.stream_offer else {
            return Ok(
                read_candidate_decision(&self.node, self.identity.as_ref(), &self.request).await?,
            );
        };
        let decision = pairing_stream::decision(&self.node, offer, &self.request).await?;
        if let Some(decision) = &decision {
            decision.validate_against_request(&self.request)?;
            ensure!(
                self.identity
                    .verify(
                        &decision.signer_did,
                        &decision.signing_payload(),
                        &decision.admin_sig
                    )
                    .await?,
                "the enrollment signature is invalid"
            );
        }
        Ok(decision)
    }

    pub async fn wait(self) -> anyhow::Result<Pairing> {
        self.wait_with_checkpoint(None).await
    }

    pub async fn wait_with_checkpoint(
        self,
        checkpoint: Option<&PairingCheckpoint>,
    ) -> anyhow::Result<Pairing> {
        let expires = chrono::DateTime::parse_from_rfc3339(&self.request.expires_at)?;
        let remaining = expires
            .signed_duration_since(chrono::Utc::now())
            .to_std()
            .unwrap_or_default();
        let limit = if checkpoint.is_some() {
            remaining.max(RECOVERY_WAIT)
        } else {
            remaining
        };
        let mut changes = if self.stream_offer.is_none() {
            Some(gents_store::subscription_source::subscribe_collections(
                &self.node,
                ["NetworkEnrollmentDecision"],
            )?)
        } else {
            None
        };
        let decision = tokio::time::timeout(limit, async {
            loop {
                if let Some(decision) = self.decision().await? {
                    return Ok::<_, anyhow::Error>(decision);
                }
                match &mut changes {
                    Some(changes) => {
                        changes.recv().await.context("the pairing store stopped")?;
                    }
                    None => tokio::time::sleep(Duration::from_secs(1)).await,
                }
            }
        })
        .await
        .context("the pairing answer has not arrived")??;
        if decision.decision == EnrollmentDecisionKind::Denied {
            if let Some(checkpoint) = checkpoint {
                checkpoint.clear()?;
            }
            anyhow::bail!("the active device denied pairing");
        }
        if checkpoint.is_some() {
            let decided = chrono::DateTime::parse_from_rfc3339(&decision.decided_at)?;
            let issued = chrono::DateTime::parse_from_rfc3339(&self.request.issued_at)?;
            let lease = chrono::DateTime::parse_from_rfc3339(&decision.authorization_expires_at)?;
            ensure!(
                (issued..=expires).contains(&decided) && lease > chrono::Utc::now(),
                "the pairing approval is outside the original authorization window"
            );
        }
        Ok(self.open(&decision).await?)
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
