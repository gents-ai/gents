//! The device a channel serves: what a letter asks of it.

use gents_store::local::document_acp::{ApprovalError, HomeDesk, Standing, TakeOverError};
use vera_embedded::{DeviceApproval, TermCertificate, TermChange};

/// This device, as the channel between the account's devices reaches it.
#[async_trait::async_trait]
pub trait Desk: Send + Sync {
    /// The home the letters name.
    fn home(&self) -> &str;
    /// This device's transport key, in hexadecimal.
    fn own_key(&self) -> String;
    /// This device's signature of `letter`, in hexadecimal.
    fn sign(&self, letter: &[u8]) -> String;
    /// Whether the home's state lists the device with transport key `key`.
    async fn listed(&self, key: &str) -> bool;
    async fn standing(&self) -> Result<Standing, ApprovalError>;
    async fn approve_term(&self, change: &TermChange) -> Result<DeviceApproval, ApprovalError>;
    async fn take_over(&self, certificate: TermCertificate) -> Result<(), TakeOverError>;
}

#[async_trait::async_trait]
impl Desk for HomeDesk {
    fn home(&self) -> &str {
        HomeDesk::home(self)
    }

    fn own_key(&self) -> String {
        HomeDesk::own_key(self)
    }

    fn sign(&self, letter: &[u8]) -> String {
        HomeDesk::sign(self, letter)
    }

    async fn listed(&self, key: &str) -> bool {
        HomeDesk::listed(self, key).await
    }

    async fn standing(&self) -> Result<Standing, ApprovalError> {
        HomeDesk::standing(self)
            .await
            .map_err(|error| ApprovalError::Unreached(Box::new(error)))
    }

    async fn approve_term(&self, change: &TermChange) -> Result<DeviceApproval, ApprovalError> {
        HomeDesk::approve_term(self, change).await
    }

    async fn take_over(&self, certificate: TermCertificate) -> Result<(), TakeOverError> {
        HomeDesk::take_over(self, certificate).await
    }
}
