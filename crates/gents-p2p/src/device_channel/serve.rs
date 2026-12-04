//! Serving the letters other devices of the home write to this one.

use std::sync::Arc;

use defra_node::defra_pinc::{InboundStream, StreamHandler};
use gents_store::local::document_acp::{ApprovalError, TakeOverError};

use super::admission::{self, Nonces};
use super::letter::{Answer, Ask, Letter, Sealed};
use super::{admit, Desk, Verdict};

/// Serves the channel's stream protocol for this device's `desk`.
pub struct DeviceChannelHandler {
    desk: Arc<dyn Desk>,
    nonces: Nonces,
}

impl DeviceChannelHandler {
    pub fn new(desk: Arc<dyn Desk>) -> Self {
        Self {
            desk,
            nonces: Nonces::default(),
        }
    }

    /// The signed answer to the sealed letter `bytes`, read at `now`; none
    /// for bytes that are no letter at all.
    pub(super) async fn answer(&self, bytes: &[u8], now: u64, peer: &str) -> Option<Vec<u8>> {
        let sealed = Sealed::parse(bytes).ok()?;
        let (letter, signed) = sealed.open::<Ask>().ok()?;
        let own = self.desk.own_key();
        let verdict = admit(
            self.desk.listed(&letter.from).await,
            signed,
            letter.to == own && letter.home == self.desk.home(),
            admission::fresh(letter.written, now),
            self.nonces.seen(&letter.from, &letter.nonce, now),
            letter.body.names(&letter.from, &own),
            letter.body.kind(),
        );
        let body = match verdict {
            Verdict::Accept if self.nonces.accept(&letter.from, &letter.nonce, now) => {
                self.act(letter.from.clone(), letter.written, letter.body, peer)
                    .await
            }
            Verdict::Accept => Answer::Refused {
                verdict: Verdict::Replayed,
            },
            verdict => {
                tracing::warn!(?verdict, from = %letter.from, "refused a letter from a device of the home");
                Answer::Refused { verdict }
            }
        };
        let answer = Letter {
            home: self.desk.home().to_owned(),
            from: own,
            to: letter.from,
            nonce: admission::nonce(),
            written: now,
            answers: Some(letter.nonce),
            body,
        };
        Sealed::seal(&answer, |bytes| self.desk.sign(bytes)).ok()
    }

    async fn act(&self, from: String, written: u64, ask: Ask, peer: &str) -> Answer {
        match ask {
            Ask::RefreshAddress { address } => match self
                .desk
                .refresh_peer_address(from, peer.to_owned(), address, written)
                .await
            {
                Ok(()) => Answer::RefreshedAddress,
                Err(error) => Answer::Declined {
                    reason: error.to_string(),
                },
            },
            Ask::Standing => match self.desk.standing().await {
                Ok(standing) => Answer::Standing { standing },
                Err(error) => Answer::Declined {
                    reason: error.to_string(),
                },
            },
            Ask::ApproveTerm { change } => match self.desk.approve_term(&change).await {
                Ok(approval) => Answer::Approved { approval },
                Err(ApprovalError::ApprovedOther(change)) => {
                    Answer::ApprovedOther { change: *change }
                }
                Err(error) => Answer::Declined {
                    reason: error.to_string(),
                },
            },
            Ask::TakeOver { certificate } => match self.desk.take_over(*certificate).await {
                Ok(()) => Answer::TookOver,
                Err(TakeOverError::Refused(reason)) => Answer::Declined { reason },
                Err(error @ TakeOverError::Unconfirmed(_)) => {
                    tracing::warn!(%error, "a takeover another device asked for did not finish");
                    Answer::Declined {
                        reason: error.to_string(),
                    }
                }
            },
        }
    }
}

#[async_trait::async_trait]
impl StreamHandler for DeviceChannelHandler {
    async fn handle(&self, stream: &mut InboundStream) {
        let request = stream.request.release();
        let Some(answer) = self
            .answer(&request, admission::now(), stream.peer.as_str())
            .await
        else {
            return;
        };
        if let Err(error) = stream.send.write_all(&answer).await {
            tracing::warn!(%error, "an answer to another device of the home was not sent");
            return;
        }
        if let Err(error) = stream.send.finish().await {
            tracing::warn!(%error, "an answer to another device of the home was not finished");
        }
    }
}
