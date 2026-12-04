//! The account's other devices as a switch asks them, reached in process:
//! a running home's own desk, or a device that answers nothing.

use vera_embedded::{DeviceApproval, TermCertificate, TermChange};

use crate::local::document_acp::{
    ApprovalError, DevicePeer, HomeDesk, Standing, TakeOverError, TermApprover,
};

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
    async fn approve_term(&self, change: &TermChange) -> Result<DeviceApproval, ApprovalError> {
        self.desk.approve_term(change).await
    }
}

#[async_trait::async_trait]
impl DevicePeer for HomePeer {
    fn key(&self) -> &str {
        &self.key
    }

    async fn standing(&self) -> Result<Standing, ApprovalError> {
        self.desk
            .standing()
            .await
            .map_err(|error| ApprovalError::Unreached(Box::new(error)))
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

    async fn take_over(&self, _: &TermCertificate) -> Result<(), TakeOverError> {
        Err(TakeOverError::Unconfirmed(Box::new(Gone)))
    }
}
