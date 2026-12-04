use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use defra_node::defra_pinc::{InboundStream, Priority, StreamHandler, StreamProtocol};
use gents_store::local::document_acp::HomeDesk;
use serde::{Deserialize, Serialize};
use vera_embedded::{SubmissionError, SubmissionForwardFuture, SubmissionForwarder};

use super::admission::{self, Nonces};
use super::letter::{Letter, Sealed};
use super::RemoteDevice;

pub const SUBMISSION_PROTOCOL: StreamProtocol = StreamProtocol {
    tag: b"/gents/vera-submission/1",
    priority: Priority::Replication,
    // Vera's signed request limit is 12 MiB plus 4 KiB. Hex and the signed
    // letter fit in a 26 MiB frame, within PINC's 32 MiB replication share.
    max_message: 26 * 1024 * 1024,
    deadline: Duration::from_secs(10),
};
const MAX_REPLY: usize = 4096;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Submit {
    genesis: [u8; 32],
    term: u64,
    wire: String,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
enum Reply {
    Submitted { id: String },
    Rejected { code: i64, message: String },
    Unavailable,
}

pub struct DeviceSubmissionRelay {
    desk: Arc<HomeDesk>,
    node: OnceLock<Weak<defra_node::Node>>,
    nonces: Nonces,
}

impl DeviceSubmissionRelay {
    pub fn new(desk: Arc<HomeDesk>) -> Self {
        Self {
            desk,
            node: OnceLock::new(),
            nonces: Nonces::default(),
        }
    }

    pub fn attach(&self, node: &Arc<defra_node::Node>) {
        let _ = self.node.set(Arc::downgrade(node));
    }

    fn node(&self) -> Option<Arc<defra_node::Node>> {
        self.node.get().and_then(Weak::upgrade)
    }

    async fn answer(&self, request: &[u8]) -> Option<Vec<u8>> {
        let (letter, signed) = Sealed::parse(request).ok()?.open::<Submit>().ok()?;
        let now = admission::now();
        let own = self.desk.own_key();
        let node = self.node()?;
        let hosted = node.embedded_vera()?;
        if !signed
            || letter.to != own
            || letter.home != self.desk.home()
            || letter.answers.is_some()
            || !admission::fresh(letter.written, now)
            || letter.body.genesis != hosted.genesis_id()
            || !self.desk.listed(&letter.from).await
            || !self.nonces.accept(&letter.from, &letter.nonce, now)
        {
            return None;
        }
        let body = match hosted
            .submit_forwarded(
                letter.body.term,
                letter.body.wire,
                SUBMISSION_PROTOCOL.deadline,
            )
            .await
        {
            Ok(id) => Reply::Submitted { id },
            Err(SubmissionError::Rpc { code, message }) => Reply::Rejected { code, message },
            Err(_) => Reply::Unavailable,
        };
        Sealed::seal(
            &Letter {
                home: letter.home,
                from: own,
                to: letter.from,
                nonce: admission::nonce(),
                written: now,
                answers: Some(letter.nonce),
                body,
            },
            |bytes| self.desk.sign(bytes),
        )
        .ok()
    }
}

fn unavailable(message: impl Into<String>) -> SubmissionError {
    SubmissionError::Transport {
        retryable: true,
        message: message.into(),
    }
}

impl SubmissionForwarder for DeviceSubmissionRelay {
    fn forward(&self, wire: String) -> SubmissionForwardFuture<'_> {
        Box::pin(async move {
            let node = self
                .node()
                .ok_or_else(|| unavailable("the local device stopped"))?;
            let hosted = node
                .embedded_vera()
                .ok_or_else(|| unavailable("the local device has no embedded Vera node"))?;
            let term = hosted
                .term()
                .await
                .map_err(|error| unavailable(error.to_string()))?;
            let active = self
                .desk
                .active_peer_key()
                .await
                .map_err(|error| unavailable(error.to_string()))?
                .ok_or_else(|| unavailable("a verified active device is unavailable"))?;
            let peer = self
                .desk
                .listed_peers_with_addresses()
                .await
                .map_err(|error| unavailable(error.to_string()))?
                .into_iter()
                .find(|device| device.key == active)
                .and_then(|device| device.peer_address)
                .ok_or_else(|| unavailable("the active device has no enrolled peer route"))?;
            if hosted
                .term()
                .await
                .map_err(|error| unavailable(error.to_string()))?
                != term
            {
                return Err(unavailable(
                    "the active term changed while resolving its peer route",
                ));
            }
            let remote = RemoteDevice::new(&node, self.desk.clone(), active, peer);
            let reply = remote
                .ask_signed(
                    &SUBMISSION_PROTOCOL,
                    MAX_REPLY,
                    Submit {
                        genesis: hosted.genesis_id(),
                        term,
                        wire,
                    },
                )
                .await
                .map_err(|error| unavailable(error.to_string()))?;
            match reply {
                Reply::Submitted { id } => Ok(id),
                Reply::Rejected { code, message } => Err(SubmissionError::Rpc { code, message }),
                Reply::Unavailable => Err(unavailable(
                    "the recipient refused submission in the requested active term",
                )),
            }
        })
    }
}

#[async_trait::async_trait]
impl StreamHandler for DeviceSubmissionRelay {
    async fn handle(&self, stream: &mut InboundStream) {
        let Some(answer) = self.answer(&stream.request).await else {
            return;
        };
        let _ = stream.request.release();
        if stream.send.write_all(&answer).await.is_ok() {
            let _ = stream.send.finish().await;
        }
    }
}
