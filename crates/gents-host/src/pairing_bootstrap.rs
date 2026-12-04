use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::Result;
use gents::defra_node::PincConfig;
use gents_p2p::p2p_reconcile::enrollment_candidate::PendingPairing;
use gents_protocol::enrollment::EnrollmentRequestRecord;
use gents_store::identity::NodeIdentity;
use gents_store::local::document_acp::Pairing;
use gents_store::local::home::{HomeServing, NodeProjection, ServedHome};

pub struct PairingBootstrap {
    session: PendingPairing,
    temporary: ServedHome,
}

impl PairingBootstrap {
    pub async fn start(
        identity: Arc<dyn NodeIdentity>,
        account: identity::Did,
        offer: &str,
        listen: SocketAddr,
        peer: PincConfig,
    ) -> Result<Self> {
        let directory = tempfile::Builder::new()
            .prefix("gents-pairing-")
            .tempdir()?;
        let mut temporary = ServedHome::open_with_identity(
            directory.path().to_owned(),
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
        temporary.hold_tempdir(directory);
        let session =
            PendingPairing::request(temporary.node.clone(), identity, account, offer, listen)
                .await?;
        Ok(Self { session, temporary })
    }

    pub fn request(&self) -> &EnrollmentRequestRecord {
        self.session.signed_request()
    }

    pub async fn wait(self) -> Result<Pairing> {
        let result = self.session.wait().await;
        let shutdown = self.temporary.node.shutdown().await;
        let pairing = result?;
        shutdown?;
        Ok(pairing)
    }
}
