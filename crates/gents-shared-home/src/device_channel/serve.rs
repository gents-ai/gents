//! Serving the letters other devices of the home write to this one.

use std::sync::Arc;

use crate::{ApprovalError, TakeOverError};
use defra_node::defra_pinc::{InboundStream, StreamHandler};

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
        let nonces = Nonces::new(desk.nonces_path());
        Self { desk, nonces }
    }

    /// The signed answer to the sealed letter `bytes`, read at `now`; none
    /// for bytes that are no letter at all or that fail sender authentication
    /// (`Verdict::Unlisted` / `Verdict::Forged`), so unauthenticated senders
    /// cannot probe membership or obtain signed answers.
    pub(super) async fn answer(&self, bytes: &[u8], now: u64, peer: &str) -> Option<Vec<u8>> {
        let sealed = Sealed::parse(bytes).ok()?;
        let (letter, signed) = sealed.open::<Ask>().ok()?;
        let own = self.desk.own_key();
        let listed = self.desk.listed(&letter.from).await;
        let verdict = admit(
            listed,
            signed,
            letter.to == own && letter.home == self.desk.home(),
            admission::fresh(letter.written, now),
            self.nonces.seen(&letter.from, &letter.nonce, now).await,
            listed
                && signed
                && letter
                    .body
                    .names(&letter.from, &own, self.desk.as_ref())
                    .await,
            letter.body.kind(),
        );
        if matches!(verdict, Verdict::Unlisted | Verdict::Forged) {
            tracing::warn!(?verdict, from = %letter.from, "dropped an unauthenticated device-channel letter");
            return None;
        }
        let body = match verdict {
            Verdict::Accept => match self
                .nonces
                .accept_and_persist(&letter.from, &letter.nonce, now)
                .await
            {
                Ok(true) => {
                    self.act(letter.from.clone(), letter.written, letter.body, peer)
                        .await
                }
                Ok(false) => Answer::Refused {
                    verdict: Verdict::Replayed,
                },
                Err(reason) => {
                    tracing::warn!(
                        %reason,
                        from = %letter.from,
                        "refusing to act because device-channel nonce persistence failed"
                    );
                    Answer::Declined { reason }
                }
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
            Ask::RefreshAddress {
                address,
                vera_address,
            } => match self
                .desk
                .refresh_peer_address(
                    from.clone(),
                    peer.to_owned(),
                    address,
                    vera_address,
                    written,
                )
                .await
            {
                Ok(()) => Answer::RefreshedAddress {
                    book: self.desk.relayable_addresses(&from).await,
                },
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
            Ask::VoterEnrollment { expires_at } => {
                match self.desk.voter_enrollment(expires_at).await {
                    Ok(request) => Answer::VoterEnrollment {
                        request: Box::new(request),
                    },
                    Err(error) => Answer::Declined {
                        reason: error.to_string(),
                    },
                }
            }
            Ask::TransportEnrollment { context, retained } => {
                match self.desk.transport_enrollment(context, retained).await {
                    Ok(staged) => Answer::TransportEnrollment {
                        key_id: staged.key_id,
                        proof: hex::encode(staged.enrollment.encode()),
                    },
                    Err(error) => Answer::Declined {
                        reason: error.to_string(),
                    },
                }
            }
            Ask::TransportBinding { context, evidence } => {
                match serde_json::from_value(*evidence) {
                    Ok(evidence) => {
                        match self.desk.install_transport_binding(context, evidence).await {
                            Ok(()) => Answer::TransportInstalled,
                            Err(error) => Answer::Declined {
                                reason: error.to_string(),
                            },
                        }
                    }
                    Err(error) => Answer::Declined {
                        reason: error.to_string(),
                    },
                }
            }
            Ask::ApproveTerm { change } => match self.desk.approve_term(&from, &change).await {
                Ok(approval) => Answer::Approved { approval },
                Err(ApprovalError::ApprovedOther(change)) => {
                    Answer::ApprovedOther { change: *change }
                }
                Err(error) => Answer::Declined {
                    reason: error.to_string(),
                },
            },
            Ask::ApproveHybridTerm { change } => {
                match self.desk.approve_hybrid_term(&from, &change).await {
                    Ok(approval) => Answer::HybridApproved {
                        approval: Box::new(approval),
                    },
                    Err(ApprovalError::ApprovedOther(change)) => {
                        Answer::ApprovedOther { change: *change }
                    }
                    Err(error) => Answer::Declined {
                        reason: error.to_string(),
                    },
                }
            }
            Ask::TakeOver { certificate } => {
                takeover_answer(self.desk.take_over(*certificate).await)
            }
            Ask::TakeOverHybrid { certificate } => {
                takeover_answer(self.desk.take_over_hybrid(*certificate).await)
            }
            Ask::HybridRoute { challenge } => match self.desk.hybrid_route(challenge).await {
                Ok(route) => Answer::HybridRoute {
                    route: Box::new(route),
                },
                Err(error) => Answer::Declined {
                    reason: error.to_string(),
                },
            },
        }
    }
}

fn takeover_answer(answer: Result<(), TakeOverError>) -> Answer {
    match answer {
        Ok(()) => Answer::TookOver,
        Err(TakeOverError::Refused(reason)) => Answer::Declined { reason },
        Err(error @ TakeOverError::Unconfirmed(_)) => {
            tracing::warn!(%error, "a takeover another device asked for did not confirm");
            Answer::Unconfirmed {
                reason: error.to_string(),
            }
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
