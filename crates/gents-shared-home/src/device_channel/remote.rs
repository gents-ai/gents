//! Asking another device of the home over the channel.

use std::sync::{Arc, Weak};
use std::time::Duration;

use crate::{ApprovalError, DevicePeer, Standing, TakeOverError, TermApprover};
use vera_embedded::{DeviceApproval, TermCertificate, TermChange};

use super::admission::{self, takes_answer};
use super::letter::{Answer, Ask, Letter, Sealed};
use super::{Desk, Verdict, MAX_LETTER, PROTOCOL};

/// Why an ask over the channel got no answer this device takes.
#[derive(Debug, thiserror::Error)]
pub enum ChannelError {
    #[error("this device's node no longer runs")]
    Stopped,
    #[error("the other device was not reached")]
    Transport(#[source] defra_node::Error),
    #[error("the other device's answer did not arrive")]
    Stream(#[source] defra_node::defra_pinc::Error),
    #[error("the device-channel letter is too large")]
    TooLarge,
    #[error("the other device's answer is not a letter")]
    Malformed(#[source] serde_json::Error),
    #[error("the answer is not the other device's to this letter")]
    NotTheAnswer,
    #[error("the other device did not act on the letter: {0:?}")]
    Refused(Verdict),
    #[error("the other device did not do what was asked: {0}")]
    Declined(String),
    #[error("the other device did not confirm the switch: {0}")]
    Unconfirmed(String),
    #[error("the other device answered something else than what was asked")]
    Unexpected,
}

/// Another device of the home, reached at its node's peer address `peer`,
/// which the home's state lists under transport key `key`.
pub struct RemoteDevice {
    node: Weak<defra_node::Node>,
    desk: Arc<dyn Desk>,
    key: String,
    peer: String,
}

impl RemoteDevice {
    pub fn new(
        node: &Arc<defra_node::Node>,
        desk: Arc<dyn Desk>,
        key: String,
        peer: String,
    ) -> Self {
        Self {
            node: Arc::downgrade(node),
            desk,
            key,
            peer,
        }
    }

    /// Send `ask` and return the answer the device asked signed for this
    /// letter.
    pub async fn ask(&self, ask: Ask) -> Result<Answer, ChannelError> {
        let node = self.node.upgrade().ok_or(ChannelError::Stopped)?;
        let own = self.desk.own_key();
        let nonce = admission::nonce();
        let letter = Letter {
            home: self.desk.home().to_owned(),
            from: own.clone(),
            to: self.key.clone(),
            nonce: nonce.clone(),
            written: admission::now(),
            answers: None,
            body: ask,
        };
        let sealed = Sealed::seal(&letter, |bytes| self.desk.sign(bytes))
            .map_err(ChannelError::Malformed)?;
        if sealed.len() > MAX_LETTER {
            return Err(ChannelError::TooLarge);
        }
        let (mut send, mut recv) = node
            .open_p2p_stream(&self.peer, &PROTOCOL, sealed)
            .await
            .map_err(ChannelError::Transport)?;
        send.finish().await.map_err(ChannelError::Stream)?;
        let bytes = recv
            .read_to_end(MAX_LETTER)
            .await
            .map_err(ChannelError::Stream)?;
        let (answer, signed) = Sealed::parse(&bytes)
            .and_then(|sealed| sealed.open::<Answer>())
            .map_err(ChannelError::Malformed)?;
        if !takes_answer(
            signed && answer.from == self.key,
            answer.to == own && answer.home == self.desk.home(),
            answer.answers.as_deref() == Some(nonce.as_str()),
        ) {
            return Err(ChannelError::NotTheAnswer);
        }
        match answer.body {
            Answer::Refused { verdict } => Err(ChannelError::Refused(verdict)),
            Answer::Declined { reason } => Err(ChannelError::Declined(reason)),
            Answer::Unconfirmed { reason } => Err(ChannelError::Unconfirmed(reason)),
            body => Ok(body),
        }
    }

    async fn deliver_takeover(&self, ask: Ask) -> Result<(), TakeOverError> {
        let answer = nuclei::time::timeout(RPC_TIMEOUT, self.ask(ask))
            .await
            .map_err(|error| TakeOverError::Unconfirmed(Box::new(error)))?;
        match answer {
            Ok(Answer::TookOver) => Ok(()),
            Ok(_) => Err(TakeOverError::Unconfirmed(Box::new(
                ChannelError::Unexpected,
            ))),
            Err(ChannelError::Declined(reason)) => Err(TakeOverError::Refused(reason)),
            Err(ChannelError::TooLarge) => {
                Err(TakeOverError::Refused(ChannelError::TooLarge.to_string()))
            }
            Err(ChannelError::Unconfirmed(reason)) => {
                Err(TakeOverError::Unconfirmed(reason.into()))
            }
            Err(error) => Err(TakeOverError::Unconfirmed(Box::new(error))),
        }
    }
}

const RPC_TIMEOUT: Duration = Duration::from_secs(5);

fn approval_answer<T>(
    answer: Result<Answer, ChannelError>,
    expected: impl FnOnce(Answer) -> Option<T>,
) -> Result<T, ApprovalError> {
    match answer {
        Ok(Answer::ApprovedOther { change }) => Err(ApprovalError::ApprovedOther(Box::new(change))),
        Ok(answer) => expected(answer)
            .ok_or_else(|| ApprovalError::Unreached(Box::new(ChannelError::Unexpected))),
        Err(ChannelError::Declined(reason)) => Err(ApprovalError::Refused(reason)),
        Err(ChannelError::Refused(verdict)) => {
            Err(ApprovalError::AnsweredRefused(format!("{verdict:?}")))
        }
        Err(error) => Err(ApprovalError::Unreached(Box::new(error))),
    }
}

#[async_trait::async_trait]
impl TermApprover for RemoteDevice {
    async fn approve_term(&self, change: &TermChange) -> Result<DeviceApproval, ApprovalError> {
        let answer =
            nuclei::time::timeout(RPC_TIMEOUT, self.ask(Ask::ApproveTerm { change: *change }))
                .await
                .map_err(|error| ApprovalError::Unreached(Box::new(error)))?;
        approval_answer(answer, |answer| match answer {
            Answer::Approved { approval } => Some(approval),
            _ => None,
        })
    }

    async fn approve_hybrid_term(
        &self,
        change: &TermChange,
    ) -> Result<vera_embedded::HybridDeviceApproval, ApprovalError> {
        let answer = nuclei::time::timeout(
            RPC_TIMEOUT,
            self.ask(Ask::ApproveHybridTerm { change: *change }),
        )
        .await
        .map_err(|error| ApprovalError::Unreached(Box::new(error)))?;
        let approval = approval_answer(answer, |answer| match answer {
            Answer::HybridApproved { approval } => Some(*approval),
            _ => None,
        })?;
        if hex::encode(approval.device.as_slice()) != self.key {
            return Err(ApprovalError::Refused(
                "hybrid approval names another device".into(),
            ));
        }
        Ok(approval)
    }
}

#[async_trait::async_trait]
impl DevicePeer for RemoteDevice {
    fn key(&self) -> &str {
        &self.key
    }

    async fn standing(&self) -> Result<Standing, ApprovalError> {
        const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
        let answer = nuclei::time::timeout(PROBE_TIMEOUT, self.ask(Ask::Standing))
            .await
            .map_err(|error| ApprovalError::Unreached(Box::new(error)))?;
        match answer {
            Ok(Answer::Standing { standing }) => Ok(standing),
            Ok(_) => Err(ApprovalError::Unreached(Box::new(ChannelError::Unexpected))),
            Err(ChannelError::Refused(verdict)) => {
                Err(ApprovalError::AnsweredRefused(format!("{verdict:?}")))
            }
            Err(ChannelError::Declined(reason)) => Err(ApprovalError::AnsweredRefused(reason)),
            Err(error) => Err(ApprovalError::Unreached(Box::new(error))),
        }
    }

    async fn voter_enrollment(
        &self,
        expires_at: u64,
    ) -> Result<vera_embedded::AdministrativeRequest, ApprovalError> {
        let answer =
            nuclei::time::timeout(RPC_TIMEOUT, self.ask(Ask::VoterEnrollment { expires_at }))
                .await
                .map_err(|error| ApprovalError::Unreached(Box::new(error)))?;
        match answer {
            Ok(Answer::VoterEnrollment { request }) => Ok(*request),
            Ok(_) => Err(ApprovalError::Unreached(Box::new(ChannelError::Unexpected))),
            Err(ChannelError::Declined(reason)) => Err(ApprovalError::Refused(reason)),
            Err(ChannelError::Refused(verdict)) => {
                Err(ApprovalError::AnsweredRefused(format!("{verdict:?}")))
            }
            Err(error) => Err(ApprovalError::Unreached(Box::new(error))),
        }
    }

    async fn transport_enrollment(
        &self,
        context: vera_embedded::DeviceTransportEnrollmentContext,
        retained: Option<[u8; 32]>,
    ) -> Result<
        gents_store::local::document_acp::device_transport::StagedDeviceTransport,
        ApprovalError,
    > {
        let answer = nuclei::time::timeout(
            RPC_TIMEOUT,
            self.ask(Ask::TransportEnrollment { context, retained }),
        )
        .await
        .map_err(|error| ApprovalError::Unreached(Box::new(error)))?;
        match answer {
            Ok(Answer::TransportEnrollment { key_id, proof }) => {
                let bytes = hex::decode(proof)
                    .map_err(|error| ApprovalError::Unreached(Box::new(error)))?;
                let enrollment = vera_embedded::DeviceTransportEnrollment::decode(&bytes)
                    .map_err(|error| ApprovalError::Unreached(Box::new(error)))?;
                Ok(
                    gents_store::local::document_acp::device_transport::StagedDeviceTransport {
                        key_id,
                        enrollment,
                    },
                )
            }
            Ok(_) => Err(ApprovalError::Unreached(Box::new(ChannelError::Unexpected))),
            Err(ChannelError::Declined(reason)) => Err(ApprovalError::Refused(reason)),
            Err(ChannelError::Refused(verdict)) => {
                Err(ApprovalError::AnsweredRefused(format!("{verdict:?}")))
            }
            Err(error) => Err(ApprovalError::Unreached(Box::new(error))),
        }
    }

    async fn install_transport_binding(
        &self,
        context: vera_embedded::DeviceTransportEnrollmentContext,
        evidence: vera_embedded::DeviceTransportEvidence,
    ) -> Result<(), ApprovalError> {
        let evidence = Box::new(
            serde_json::to_value(evidence)
                .map_err(|error| ApprovalError::Unreached(Box::new(error)))?,
        );
        let answer = nuclei::time::timeout(
            RPC_TIMEOUT,
            self.ask(Ask::TransportBinding { context, evidence }),
        )
        .await
        .map_err(|error| ApprovalError::Unreached(Box::new(error)))?;
        match answer {
            Ok(Answer::TransportInstalled) => Ok(()),
            Ok(_) => Err(ApprovalError::Unreached(Box::new(ChannelError::Unexpected))),
            Err(ChannelError::Declined(reason)) => Err(ApprovalError::Refused(reason)),
            Err(ChannelError::Refused(verdict)) => {
                Err(ApprovalError::AnsweredRefused(format!("{verdict:?}")))
            }
            Err(error) => Err(ApprovalError::Unreached(Box::new(error))),
        }
    }

    async fn take_over(&self, certificate: &TermCertificate) -> Result<(), TakeOverError> {
        self.deliver_takeover(Ask::TakeOver {
            certificate: Box::new(certificate.clone()),
        })
        .await
    }

    async fn take_over_hybrid(
        &self,
        certificate: &vera_embedded::HybridTermCertificate,
    ) -> Result<(), TakeOverError> {
        self.deliver_takeover(Ask::TakeOverHybrid {
            certificate: Box::new(certificate.clone()),
        })
        .await
    }

    async fn hybrid_route(
        &self,
        challenge: [u8; 32],
    ) -> Result<vera_embedded::HybridRpcRoute, ApprovalError> {
        let answer = nuclei::time::timeout(RPC_TIMEOUT, self.ask(Ask::HybridRoute { challenge }))
            .await
            .map_err(|error| ApprovalError::Unreached(Box::new(error)))?;
        approval_answer(answer, |answer| match answer {
            Answer::HybridRoute { route } => Some(*route),
            _ => None,
        })
    }
}
