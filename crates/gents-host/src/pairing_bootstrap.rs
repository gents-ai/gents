use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use gents::defra_node::PincConfig;
use gents_p2p::p2p_reconcile::enrollment_candidate::PendingPairing;
use gents_protocol::enrollment::{decode_listen_address, EnrollmentRequestRecord};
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
        Self::start_with_address(
            home,
            identity,
            account,
            offer,
            peer,
            |_| Ok(listen),
            record_route,
        )
        .await
    }

    /// Select an address for a first request or reuse the address in its protected checkpoint.
    pub async fn start_with_address(
        home: &Path,
        identity: Arc<dyn NodeIdentity>,
        account: identity::Did,
        offer: &str,
        peer: PincConfig,
        select_address: impl FnOnce(Option<SocketAddr>) -> Result<SocketAddr>,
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
        let pending = async {
            let checkpoint = home.pairing_checkpoint()?;
            let saved_address = checkpoint
                .read()?
                .map(|(_, request, _)| {
                    request
                        .candidate_listen
                        .as_deref()
                        .and_then(decode_listen_address)
                        .context("the saved pairing has no Vera listen address")
                })
                .transpose()?;
            let listen = select_address(saved_address)?;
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
            Ok::<_, anyhow::Error>((checkpoint, session))
        }
        .await;
        match pending {
            Ok((checkpoint, session)) => Ok(Self {
                session,
                home,
                checkpoint,
            }),
            Err(error) => {
                if let Err(shutdown) = home.node.shutdown().await {
                    tracing::warn!(%shutdown, "could not stop pairing transport after a failed start");
                }
                Err(error)
            }
        }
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

    #[tokio::test]
    async fn a_native_shared_home_approves_a_restarted_joining_device() -> anyhow::Result<()> {
        qualify_native_pairing(false).await
    }

    #[tokio::test]
    async fn native_pairing_recovers_a_staged_approval_after_expiry() -> anyhow::Result<()> {
        qualify_native_pairing(true).await
    }

    async fn qualify_native_pairing(recover_after_expiry: bool) -> anyhow::Result<()> {
        use std::time::Duration;

        use gents_p2p::p2p_reconcile::ensure_enrollment_network;
        use gents_p2p::p2p_reconcile::pairing_stream::{PairingStreamHandler, PROTOCOL};
        use gents_p2p::test_support::enrollment::sign_pairing_publication;
        use gents_store::local::document_acp::finish_prepared_pairing;
        use gents_store::test_support::shared_home::{account_access, account_key, DeviceHome};

        let directory = tempfile::tempdir()?;
        let (account, _) = account_key(directory.path(), "account.key").await?;
        let account_did = identity::Did::new(account.did())?;
        let active_identity = Arc::new(KeyIdentity::generate()?);
        let joining_identity = Arc::new(KeyIdentity::generate()?);
        let active =
            DeviceHome::new(directory.path(), "active", 41, active_identity.clone()).await?;
        active.create_active(&account).await?;
        let active_peer = PincConfig {
            bind: std::net::UdpSocket::bind("127.0.0.1:0")?.local_addr()?,
            secret_key_path: Some(directory.path().join("active-pinc.key")),
            peer_key: gents::defra_node::PeerKeySource::File,
            ..PincConfig::default()
        };
        let serve = || async {
            let handler = Arc::new(PairingStreamHandler::new(active_identity.clone()));
            let (node, url) = active
                .serve_with(|builder| {
                    builder
                        .with_pinc(active_peer.clone())
                        .with_stream_protocol(PROTOCOL, handler.clone())
                })
                .await?;
            handler.attach(&node);
            Ok::<_, anyhow::Error>((node, url))
        };
        let (node, url) = serve().await?;
        let owner = account_access(&url, &account, &node)?;
        let network = ensure_enrollment_network(&node, active_identity.as_ref(), "Shared home")
            .await?
            .expect("the active device can publish its enrollment network");
        let offer = EnrollmentOfferIssuer::new(
            node.clone(),
            active_identity.clone(),
            gents_p2p::node_access::operations(&node).unwrap(),
            network.network_id,
            active_identity.did().to_owned(),
            "client".to_owned(),
        )
        .mint_valid_for(chrono::Duration::seconds(if recover_after_expiry {
            30
        } else {
            3600
        }))
        .await?;
        let joining_home = directory.path().join("joining");
        let peer_port = std::net::UdpSocket::bind("127.0.0.1:0")?.local_addr()?;
        let peer = PincConfig {
            bind: peer_port,
            secret_key_path: Some(directory.path().join("candidate-pinc.key")),
            peer_key: gents::defra_node::PeerKeySource::File,
            ..PincConfig::default()
        };
        let joining = PairingBootstrap::start(
            &joining_home,
            joining_identity.clone(),
            account_did.clone(),
            &offer.token,
            peer_port,
            peer.clone(),
            |_| Ok(()),
        )
        .await?;
        let request = joining.request().clone();
        let store = GraphqlEnrollmentStore::new(node.clone(), active_identity.clone());
        let pending = found_on_node(
            &node,
            "the Vera home observes the joining device",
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
        joining.home.node.shutdown().await?;
        drop(joining);
        let joining = PairingBootstrap::start(
            &joining_home,
            joining_identity.clone(),
            account_did.clone(),
            &offer.token,
            peer_port,
            peer.clone(),
            |_| Ok(()),
        )
        .await?;
        assert_eq!(joining.request(), &request);

        let (_, group) = gents_store::local::document_acp::recorded_device_group(&active.data)?
            .expect("the shared home's device group is recorded");
        let device = identity::Did::new(joining_identity.did())?;
        let document = owner
            .set_shared_device_membership(&group, &device, true)
            .await?;
        let evidence = owner
            .device_registration_evidence(&device, &document)
            .await?;
        let prepared = store
            .prepare_pending_pairing(
                &active.data,
                &request.request_id,
                &request.request_digest,
                evidence,
            )
            .await?;
        let audience = gents_store::local::document_acp::node_delegation_audience(&node)
            .expect("the active device has a delegation audience");
        let signed = prepared
            .challenge()
            .approve(&owner, &account_did, &audience, &request)
            .await?
            .approval;
        let (node, pairing, checkpoint) = if recover_after_expiry {
            let expiry = chrono::DateTime::parse_from_rfc3339(&request.expires_at)?;
            let signer = active_identity.clone();
            let staged_request = request.clone();
            let publication = finish_prepared_pairing(prepared, signed, move |sealed| async move {
                sign_pairing_publication(signer.as_ref(), &staged_request, sealed).await
            })
            .await?;
            assert!(
                chrono::Utc::now() < expiry,
                "staged while the offer is live"
            );
            assert!(store.load_projection().await?.active.is_empty());
            joining.home.node.shutdown().await?;
            drop(joining);
            drop(store);
            node.shutdown().await?;
            drop(node);

            // Advance past the signed wall-clock deadline before either node reopens.
            let until_expiry = expiry.signed_duration_since(chrono::Utc::now());
            if let Ok(wait) = until_expiry.to_std() {
                tokio::time::sleep(wait).await;
            }
            assert!(chrono::Utc::now() >= expiry);
            let (node, _) = serve().await?;
            let store = GraphqlEnrollmentStore::new(node.clone(), active_identity.clone());
            let joining = PairingBootstrap::start(
                &joining_home,
                joining_identity.clone(),
                account_did,
                &offer.token,
                peer_port,
                peer,
                |_| Ok(()),
            )
            .await?;
            assert_eq!(joining.request(), &request);
            let (answer, outcome) = tokio::join!(
                joining.wait(),
                store.resume_pairing_approval(active.data.clone(), request.clone()),
            );
            assert_eq!(outcome?.state, "approved");
            assert!(store.load_projection().await?.active.iter().any(|entry| {
                entry.request == request
                    && entry.decision == publication.decision
                    && entry.revision == publication.revision
            }));
            let (pairing, checkpoint) = answer?;
            (node, pairing, checkpoint)
        } else {
            let (answer, outcome) = tokio::join!(
                joining.wait(),
                store.approve_prepared_pairing(prepared, signed, Duration::from_secs(3600)),
            );
            assert_eq!(outcome?.state, "approved");
            let (pairing, checkpoint) = answer?;
            (node, pairing, checkpoint)
        };
        let staged = DeviceHome::new(
            directory.path(),
            "staged-backup",
            42,
            joining_identity.clone(),
        )
        .await?;
        staged.create_paired(pairing).await?;
        let staged_data = staged.data.clone();
        drop(staged);
        let backup = DeviceHome::new(directory.path(), "backup", 42, joining_identity).await?;
        std::fs::remove_dir(&backup.data)?;
        std::fs::rename(staged_data, &backup.data)?;
        let (reopened, _) = backup.serve().await?;
        let embedded = reopened
            .embedded_vera()
            .expect("the installed backup opens with Vera");
        assert!(!embedded.is_active().await);
        reopened.shutdown().await?;
        checkpoint.clear()?;
        assert!(checkpoint.read()?.is_none());
        node.shutdown().await?;
        Ok(())
    }
}
