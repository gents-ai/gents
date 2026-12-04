//! Asking another device of the home over the channel.

use std::sync::{Arc, Weak};
use std::time::Duration;

use defra_node::defra_pinc::StreamProtocol;
use serde::{de::DeserializeOwned, Serialize};

use gents_store::local::document_acp::{
    ApprovalError, DevicePeer, Standing, TakeOverError, TermApprover,
};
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
    Stream(#[source] p2p::error::Error),
    #[error("the other device's answer is not a letter")]
    Malformed(#[source] serde_json::Error),
    #[error("the answer is not the other device's to this letter")]
    NotTheAnswer,
    #[error("the other device did not act on the letter: {0:?}")]
    Refused(Verdict),
    #[error("the other device did not do what was asked: {0}")]
    Declined(String),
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
        match self.ask_signed(&PROTOCOL, MAX_LETTER, ask).await? {
            Answer::Refused { verdict } => Err(ChannelError::Refused(verdict)),
            Answer::Declined { reason } => Err(ChannelError::Declined(reason)),
            body => Ok(body),
        }
    }

    pub(super) async fn ask_signed<T: Serialize, R: DeserializeOwned>(
        &self,
        protocol: &StreamProtocol,
        max_reply: usize,
        ask: T,
    ) -> Result<R, ChannelError> {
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
        let (mut send, mut recv) = node
            .open_p2p_stream(&self.peer, protocol, sealed)
            .await
            .map_err(ChannelError::Transport)?;
        send.finish().await.map_err(ChannelError::Stream)?;
        let bytes = recv
            .read_to_end(max_reply)
            .await
            .map_err(ChannelError::Stream)?;
        let (answer, signed) = Sealed::parse(&bytes)
            .and_then(|sealed| sealed.open::<R>())
            .map_err(ChannelError::Malformed)?;
        if !takes_answer(
            signed && answer.from == self.key,
            answer.to == own && answer.home == self.desk.home(),
            answer.answers.as_deref() == Some(nonce.as_str()),
        ) {
            return Err(ChannelError::NotTheAnswer);
        }
        Ok(answer.body)
    }
}

#[async_trait::async_trait]
impl TermApprover for RemoteDevice {
    async fn approve_term(&self, change: &TermChange) -> Result<DeviceApproval, ApprovalError> {
        match self.ask(Ask::ApproveTerm { change: *change }).await {
            Ok(Answer::Approved { approval }) => Ok(approval),
            Ok(Answer::ApprovedOther { change }) => {
                Err(ApprovalError::ApprovedOther(Box::new(change)))
            }
            Ok(_) => Err(ApprovalError::Unreached(Box::new(ChannelError::Unexpected))),
            Err(ChannelError::Declined(reason)) => Err(ApprovalError::Refused(reason)),
            Err(error) => Err(ApprovalError::Unreached(Box::new(error))),
        }
    }
}

#[async_trait::async_trait]
impl DevicePeer for RemoteDevice {
    fn key(&self) -> &str {
        &self.key
    }

    async fn standing(&self) -> Result<Standing, ApprovalError> {
        const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
        let answer = tokio::time::timeout(PROBE_TIMEOUT, self.ask(Ask::Standing))
            .await
            .map_err(|error| ApprovalError::Unreached(Box::new(error)))?;
        match answer {
            Ok(Answer::Standing { standing }) => Ok(standing),
            Ok(_) => Err(ApprovalError::Unreached(Box::new(ChannelError::Unexpected))),
            Err(error) => Err(ApprovalError::Unreached(Box::new(error))),
        }
    }

    async fn take_over(&self, certificate: &TermCertificate) -> Result<(), TakeOverError> {
        match self
            .ask(Ask::TakeOver {
                certificate: Box::new(certificate.clone()),
            })
            .await
        {
            Ok(Answer::TookOver) => Ok(()),
            Ok(_) => Err(TakeOverError::Unconfirmed(Box::new(
                ChannelError::Unexpected,
            ))),
            Err(ChannelError::Declined(reason)) => Err(TakeOverError::Refused(reason)),
            Err(error) => Err(TakeOverError::Unconfirmed(Box::new(error))),
        }
    }
}
