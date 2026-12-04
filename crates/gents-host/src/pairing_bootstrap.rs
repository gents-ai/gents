use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use gents::defra_node::PincConfig;
use gents_p2p::p2p_reconcile::enrollment_candidate::PendingPairing;
use gents_protocol::enrollment::EnrollmentRequestRecord;
use gents_store::identity::NodeIdentity;
use gents_store::local::document_acp::{Pairing, PairingCheckpoint};
use gents_store::local::home::{HomeServing, NodeProjection, ServedHome};

pub struct PairingBootstrap {
    session: PendingPairing,
    home: ServedHome,
    checkpoint: PairingCheckpoint,
}

impl PairingBootstrap {
    pub async fn start(
        home: &Path,
        identity: Arc<dyn NodeIdentity>,
        account: identity::Did,
        offer: &str,
        listen: SocketAddr,
        peer: PincConfig,
        record_route: impl FnOnce(&EnrollmentRequestRecord) -> Result<()>,
    ) -> Result<Self> {
        let home = ServedHome::open_with_identity(
            home.join("pending-pairing"),
            identity.clone(),
            true,
            HomeServing {
                configure: Some(Arc::new(move |_, builder| builder.with_pinc(peer.clone()))),
                ..HomeServing::default()
            },
            NodeProjection {
                tool_policy: Arc::new(gents_tools::surface::ToolCeiling::meta_only()),
                plugins: Vec::new(),
                composition: gents_store::node_extension::Extensions::none(),
            },
        )
        .await?;
        let checkpoint = home.pairing_checkpoint()?;
        let session = PendingPairing::start(
            home.node.clone(),
            identity,
            account,
            offer,
            listen,
            Some(&checkpoint),
            record_route,
        )
        .await?;
        Ok(Self {
            session,
            home,
            checkpoint,
        })
    }

    pub fn request(&self) -> &EnrollmentRequestRecord {
        self.session.signed_request()
    }

    pub async fn wait(self) -> Result<(Pairing, PairingCheckpoint)> {
        let result = self
            .session
            .wait_with_checkpoint(Some(&self.checkpoint))
            .await;
        let shutdown = self.home.node.shutdown().await;
        let pairing = result?;
        shutdown?;
        Ok((pairing, self.checkpoint))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_p2p::p2p_reconcile::{EnrollmentOfferIssuer, GraphqlEnrollmentStore};
    use gents_p2p::test_support::enrollment::{signed_enrollment_offer, wait_for_peer_identity};
    use gents_protocol::enrollment::EnrollmentDecisionKind;
    use gents_store::identity::KeyIdentity;
    use gents_store::test_support::found_on_node;

    #[tokio::test]
    async fn fresh_pairing_transport_publishes_and_receives_its_decision() {
        let host = gents::support::test_p2p_db("pairing-bootstrap-host").await;
        wait_for_peer_identity(&host.node).await;
        let network = "pairing-bootstrap";
        signed_enrollment_offer(
            &host.node,
            network,
            "Pairing bootstrap",
            host.node_identity.as_ref(),
            "bootstrap-challenge".to_owned(),
        )
        .await;
        let offer = EnrollmentOfferIssuer::new(
            host.node.clone(),
            host.node_identity.clone(),
            gents_p2p::node_access::operations(&host.node).unwrap(),
            network.to_owned(),
            host.node_identity.did().to_owned(),
            "client".to_owned(),
        )
        .mint()
        .await
        .unwrap();
        let candidate = Arc::new(KeyIdentity::generate().unwrap());
        let account = identity::Did::new(host.node_identity.did()).unwrap();
        let keys = tempfile::tempdir().unwrap();
        let port = std::net::UdpSocket::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let peer = PincConfig {
            bind: port,
            secret_key_path: Some(keys.path().join("p2p-key")),
            peer_key: gents::defra_node::PeerKeySource::File,
            ..PincConfig::default()
        };
        let joining = PairingBootstrap::start(
            keys.path(),
            candidate.clone(),
            account.clone(),
            &offer.token,
            port,
            peer.clone(),
            |_| Ok(()),
        )
        .await
        .unwrap();
        let request = joining.request().clone();
        assert_eq!(request.candidate_did, candidate.did());
        assert_eq!(
            request.candidate_listen.as_deref(),
            Some(port.to_string().as_str())
        );
        let store = GraphqlEnrollmentStore::new(host.node.clone(), host.node_identity.clone());
        let pending = found_on_node(
            &host.node,
            "the request arrives from the fresh device",
            async || {
                store
                    .load_projection()
                    .await
                    .unwrap()
                    .pending
                    .into_iter()
                    .find(|pending| pending.request.request_id == request.request_id)
            },
        )
        .await;
        assert_eq!(pending.request, request);
        joining.home.node.shutdown().await.unwrap();
        drop(joining);

        let joining = PairingBootstrap::start(
            keys.path(),
            candidate,
            account,
            &offer.token,
            port,
            peer,
            |_| Ok(()),
        )
        .await
        .unwrap();
        assert_eq!(joining.request(), &request);
        let (result, decision) = tokio::join!(
            joining.wait(),
            store.decide_request(&request.request_id, EnrollmentDecisionKind::Denied),
        );
        assert_eq!(decision.unwrap().state, "denied");
        assert!(
            matches!(result, Err(error) if error.to_string() == "the active device denied pairing")
        );
    }
}
