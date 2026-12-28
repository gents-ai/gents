//! The account's other devices as a switch asks them, reached in process:
//! a running home's own desk, or a device that answers nothing.

use gents_store::local::document_acp::device_transport::StagedDeviceTransport;
use vera_embedded::{AdministrativeRequest, DeviceApproval, TermCertificate, TermChange};

use crate::{ApprovalError, DevicePeer, HomeDesk, Standing, TakeOverError, TermApprover};

/// A running home of the account, asked through its own desk.
pub struct HomePeer {
    key: String,
    desk: HomeDesk,
}

impl HomePeer {
    pub fn new(desk: HomeDesk) -> Self {
        Self {
            key: desk.own_key(),
            desk,
        }
    }
}

#[async_trait::async_trait]
impl TermApprover for HomePeer {
    async fn approve_hybrid_term(
        &self,
        change: &TermChange,
    ) -> Result<vera_embedded::HybridDeviceApproval, ApprovalError> {
        self.desk.approve_hybrid_term(change).await
    }

    async fn approve_term(&self, change: &TermChange) -> Result<DeviceApproval, ApprovalError> {
        self.desk.approve_term(change).await
    }
}

#[async_trait::async_trait]
impl DevicePeer for HomePeer {
    async fn take_over_hybrid(
        &self,
        certificate: &vera_embedded::HybridTermCertificate,
    ) -> Result<(), TakeOverError> {
        self.desk.take_over_hybrid(certificate.clone()).await
    }

    async fn hybrid_route(
        &self,
        challenge: [u8; 32],
    ) -> Result<vera_embedded::HybridRpcRoute, ApprovalError> {
        self.desk.hybrid_route(challenge).await
    }

    fn key(&self) -> &str {
        &self.key
    }

    async fn standing(&self) -> Result<Standing, ApprovalError> {
        self.desk
            .standing()
            .await
            .map_err(|error| ApprovalError::Unreached(Box::new(error)))
    }

    async fn voter_enrollment(
        &self,
        expires_at: u64,
    ) -> Result<AdministrativeRequest, ApprovalError> {
        self.desk
            .voter_enrollment(expires_at)
            .await
            .map_err(|error| ApprovalError::Unreached(Box::new(error)))
    }

    async fn transport_enrollment(
        &self,
        context: vera_embedded::DeviceTransportEnrollmentContext,
        retained: Option<[u8; 32]>,
    ) -> Result<StagedDeviceTransport, ApprovalError> {
        self.desk
            .stage_validator_transport(context, retained)
            .await
            .map_err(|error| ApprovalError::Unreached(error.into()))
    }

    async fn install_transport_binding(
        &self,
        context: vera_embedded::DeviceTransportEnrollmentContext,
        evidence: vera_embedded::DeviceTransportEvidence,
    ) -> Result<(), ApprovalError> {
        self.desk
            .install_validator_transport(context, evidence)
            .await
            .map_err(|error| ApprovalError::Unreached(error.into()))
    }

    async fn take_over(&self, certificate: &TermCertificate) -> Result<(), TakeOverError> {
        self.desk.take_over(certificate.clone()).await
    }
}

/// A device of the account that answers nothing.
pub struct GonePeer(pub String);

#[derive(Debug, thiserror::Error)]
#[error("the device is gone")]
pub struct Gone;

#[async_trait::async_trait]
impl TermApprover for GonePeer {
    async fn approve_term(&self, _: &TermChange) -> Result<DeviceApproval, ApprovalError> {
        Err(ApprovalError::Unreached(Box::new(Gone)))
    }
}

#[async_trait::async_trait]
impl DevicePeer for GonePeer {
    fn key(&self) -> &str {
        &self.0
    }

    async fn standing(&self) -> Result<Standing, ApprovalError> {
        Err(ApprovalError::Unreached(Box::new(Gone)))
    }

    async fn voter_enrollment(&self, _: u64) -> Result<AdministrativeRequest, ApprovalError> {
        Err(ApprovalError::Unreached(Box::new(Gone)))
    }

    async fn take_over(&self, _: &TermCertificate) -> Result<(), TakeOverError> {
        Err(TakeOverError::Unconfirmed(Box::new(Gone)))
    }
}

/// Wraps a real [`HomePeer`] so `standing()` and `approve_term()` work as
/// usual while `take_over()` reports [`TakeOverError::Unconfirmed`] (modeling
/// a dropped reply or post-switch local persistence failure).
pub struct UnconfirmedTakeoverPeer {
    inner: HomePeer,
}

impl UnconfirmedTakeoverPeer {
    pub fn new(desk: HomeDesk) -> Self {
        Self {
            inner: HomePeer::new(desk),
        }
    }
}

#[async_trait::async_trait]
impl TermApprover for UnconfirmedTakeoverPeer {
    async fn approve_hybrid_term(
        &self,
        change: &TermChange,
    ) -> Result<vera_embedded::HybridDeviceApproval, ApprovalError> {
        self.inner.approve_hybrid_term(change).await
    }

    async fn approve_term(&self, change: &TermChange) -> Result<DeviceApproval, ApprovalError> {
        self.inner.approve_term(change).await
    }
}

#[async_trait::async_trait]
impl DevicePeer for UnconfirmedTakeoverPeer {
    async fn take_over_hybrid(
        &self,
        _: &vera_embedded::HybridTermCertificate,
    ) -> Result<(), TakeOverError> {
        Err(TakeOverError::Unconfirmed(Box::new(Gone)))
    }

    fn key(&self) -> &str {
        self.inner.key()
    }

    async fn standing(&self) -> Result<Standing, ApprovalError> {
        self.inner.standing().await
    }

    async fn voter_enrollment(
        &self,
        expires_at: u64,
    ) -> Result<AdministrativeRequest, ApprovalError> {
        self.inner.voter_enrollment(expires_at).await
    }

    async fn take_over(&self, _: &TermCertificate) -> Result<(), TakeOverError> {
        Err(TakeOverError::Unconfirmed(Box::new(Gone)))
    }
}

/// A device of the account that answers with an authenticated signed refusal
/// (for instance clock-skew `Verdict::Stale`), proving it is still alive.
pub struct SignedRefusalPeer(pub String);

#[async_trait::async_trait]
impl TermApprover for SignedRefusalPeer {
    async fn approve_term(&self, _: &TermChange) -> Result<DeviceApproval, ApprovalError> {
        Err(ApprovalError::AnsweredRefused("Stale".to_owned()))
    }
}

#[async_trait::async_trait]
impl DevicePeer for SignedRefusalPeer {
    fn key(&self) -> &str {
        &self.0
    }

    async fn standing(&self) -> Result<Standing, ApprovalError> {
        Err(ApprovalError::AnsweredRefused("Stale".to_owned()))
    }

    async fn voter_enrollment(&self, _: u64) -> Result<AdministrativeRequest, ApprovalError> {
        Err(ApprovalError::AnsweredRefused("Stale".to_owned()))
    }

    async fn take_over(&self, _: &TermCertificate) -> Result<(), TakeOverError> {
        Err(TakeOverError::Refused("Stale".to_owned()))
    }
}
