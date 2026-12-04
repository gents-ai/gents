//! Pre-admission pairing carries signed records over an authenticated PINC
//! stream without granting a candidate permission to replicate documents.

use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use anyhow::{Context, Result};
use defra_node::defra_pinc::{InboundStream, Priority, StreamHandler, StreamProtocol};
use defra_node::Node;
use gents_protocol::enrollment::{
    EnrollmentDecisionRecord, EnrollmentOfferRecord, EnrollmentRequestRecord,
    MAX_SEALED_ANSWER_CHARACTERS,
};
use gents_store::identity::NodeIdentity;
use serde::{Deserialize, Serialize};

use super::GraphqlEnrollmentStore;

const MAX_MESSAGE: usize = MAX_SEALED_ANSWER_CHARACTERS + 8 * 1024;
pub const PROTOCOL: StreamProtocol = StreamProtocol {
    tag: b"/gents/pairing/1",
    priority: Priority::Control,
    max_message: MAX_MESSAGE,
    deadline: Duration::from_secs(10),
};

#[derive(Serialize, Deserialize)]
enum Message {
    Submit(EnrollmentRequestRecord),
    Read(EnrollmentRequestRecord),
}

#[derive(Serialize, Deserialize)]
enum Reply {
    Recorded,
    Decision(Option<EnrollmentDecisionRecord>),
    Refused,
}

pub struct PairingStreamHandler {
    node: OnceLock<Weak<Node>>,
    identity: Arc<dyn NodeIdentity>,
}

impl PairingStreamHandler {
    pub fn new(identity: Arc<dyn NodeIdentity>) -> Self {
        Self {
            node: OnceLock::new(),
            identity,
        }
    }

    pub fn attach(&self, node: &Arc<Node>) {
        let _ = self.node.set(Arc::downgrade(node));
    }

    async fn answer(&self, stream: &mut InboundStream) -> Result<Reply> {
        let request = stream.request.release();
        let message: Message = serde_json::from_slice(&request)?;
        let node = self
            .node
            .get()
            .and_then(Weak::upgrade)
            .context("pairing home is unavailable")?;
        let store = GraphqlEnrollmentStore::new(node, self.identity.clone());
        let peer = stream.peer.as_str();
        match message {
            Message::Submit(request) => {
                store.submit_bootstrap(&request, peer).await?;
                Ok(Reply::Recorded)
            }
            Message::Read(request) => {
                Ok(Reply::Decision(store.read_bootstrap(&request, peer).await?))
            }
        }
    }
}

#[async_trait::async_trait]
impl StreamHandler for PairingStreamHandler {
    async fn handle(&self, stream: &mut InboundStream) {
        let reply = match self.answer(stream).await {
            Ok(reply) => reply,
            Err(error) => {
                tracing::debug!(%error, "refused a pairing stream request");
                Reply::Refused
            }
        };
        let result = async {
            let bytes = serde_json::to_vec(&reply)?;
            stream.send.write_all(&bytes).await?;
            stream.send.finish().await?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        if let Err(error) = result {
            tracing::debug!(%error, "could not send pairing stream reply");
        }
    }
}

async fn exchange(node: &Node, offer: &EnrollmentOfferRecord, message: Message) -> Result<Reply> {
    let reply = tokio::time::timeout(PROTOCOL.deadline, async {
        let request = serde_json::to_vec(&message)?;
        let (mut send, mut recv) = node
            .open_p2p_stream(&offer.server_ticket, &PROTOCOL, request)
            .await?;
        send.finish().await?;
        let bytes = recv.read_to_end(MAX_MESSAGE).await?;
        Ok::<_, anyhow::Error>(serde_json::from_slice::<Reply>(&bytes)?)
    })
    .await
    .context("timed out contacting the pairing home")??;
    anyhow::ensure!(
        !matches!(reply, Reply::Refused),
        "the active home refused the pairing exchange"
    );
    Ok(reply)
}

pub(super) async fn submit(
    node: &Node,
    offer: &EnrollmentOfferRecord,
    request: &EnrollmentRequestRecord,
) -> Result<()> {
    anyhow::ensure!(
        matches!(
            exchange(node, offer, Message::Submit(request.clone())).await?,
            Reply::Recorded
        ),
        "the active home did not record the pairing request"
    );
    Ok(())
}

pub(super) async fn decision(
    node: &Node,
    offer: &EnrollmentOfferRecord,
    request: &EnrollmentRequestRecord,
) -> Result<Option<EnrollmentDecisionRecord>> {
    match exchange(node, offer, Message::Read(request.clone())).await? {
        Reply::Decision(decision) => Ok(decision),
        _ => anyhow::bail!("the active home sent an unexpected pairing reply"),
    }
}
