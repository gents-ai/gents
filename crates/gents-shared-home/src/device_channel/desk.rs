//! The device a channel serves: what a letter asks of it.

use std::net::SocketAddr;

use crate::{ApprovalError, DocumentAcpError, HomeDesk, RelayedAddress, Standing, TakeOverError};
use defra_node::defra_pinc::parse_public_peer_addr;
use gents_store::local::document_acp::device_transport::StagedDeviceTransport;
use vera_embedded::{
    DeviceApproval, DeviceTransportEnrollmentContext, TermCertificate, TermChange,
};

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
    async fn is_incumbent(&self, key: &str) -> bool;
    /// Where accepted nonces are persisted across restarts, if backed by a home.
    fn nonces_path(&self) -> Option<std::path::PathBuf> {
        None
    }
    async fn refresh_peer_address(
        &self,
        key: String,
        peer: String,
        address: String,
        vera_address: Option<SocketAddr>,
        written: u64,
    ) -> Result<(), DocumentAcpError>;
    /// The addresses this device holds of the home's other devices but
    /// `asker`, which an answer to `asker`'s refresh relays.
    async fn relayable_addresses(&self, asker: &str) -> Vec<RelayedAddress>;
    async fn standing(&self) -> Result<Standing, ApprovalError>;
    async fn voter_enrollment(
        &self,
        expires_at: u64,
    ) -> Result<vera_embedded::AdministrativeRequest, ApprovalError>;
    async fn transport_enrollment(
        &self,
        _context: DeviceTransportEnrollmentContext,
        _retained: Option<[u8; 32]>,
    ) -> Result<StagedDeviceTransport, ApprovalError> {
        Err(ApprovalError::Refused(
            "hybrid transport enrollment is unavailable".into(),
        ))
    }
    async fn install_transport_binding(
        &self,
        _context: DeviceTransportEnrollmentContext,
        _evidence: vera_embedded::DeviceTransportEvidence,
    ) -> Result<(), ApprovalError> {
        Err(ApprovalError::Refused(
            "hybrid transport installation is unavailable".into(),
        ))
    }
    async fn approve_term(
        &self,
        sender: &str,
        change: &TermChange,
    ) -> Result<DeviceApproval, ApprovalError>;
    async fn approve_hybrid_term(
        &self,
        sender: &str,
        change: &TermChange,
    ) -> Result<vera_embedded::HybridDeviceApproval, ApprovalError>;
    async fn take_over(&self, certificate: TermCertificate) -> Result<(), TakeOverError>;
    async fn take_over_hybrid(
        &self,
        certificate: vera_embedded::HybridTermCertificate,
    ) -> Result<(), TakeOverError>;
    async fn hybrid_route(
        &self,
        challenge: [u8; 32],
    ) -> Result<vera_embedded::HybridRpcRoute, ApprovalError>;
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
        HomeDesk::listed(self, key).await.unwrap_or_else(|error| {
            tracing::warn!(%error, "could not verify device channel membership");
            false
        })
    }

    async fn is_incumbent(&self, key: &str) -> bool {
        HomeDesk::is_incumbent(self, key).await
    }

    fn nonces_path(&self) -> Option<std::path::PathBuf> {
        Some(HomeDesk::nonces_path(self))
    }

    async fn refresh_peer_address(
        &self,
        key: String,
        peer: String,
        address: String,
        vera_address: Option<SocketAddr>,
        written: u64,
    ) -> Result<(), DocumentAcpError> {
        if !ticket_for_peer(&address, &peer) {
            return Err(DocumentAcpError::DeviceAddressRefused);
        }
        HomeDesk::refresh_peer_address(self, key, address, vera_address, written, move |enrolled| {
            ticket_for_peer(enrolled, &peer)
        })
        .await
    }

    async fn relayable_addresses(&self, asker: &str) -> Vec<RelayedAddress> {
        HomeDesk::relayable_addresses(self, asker)
            .await
            .unwrap_or_else(|error| {
                tracing::debug!(%error, "no addresses to relay to another device of the home");
                Vec::new()
            })
    }

    async fn standing(&self) -> Result<Standing, ApprovalError> {
        HomeDesk::standing(self)
            .await
            .map_err(|error| ApprovalError::Unreached(Box::new(error)))
    }

    async fn voter_enrollment(
        &self,
        expires_at: u64,
    ) -> Result<vera_embedded::AdministrativeRequest, ApprovalError> {
        HomeDesk::voter_enrollment(self, expires_at)
            .await
            .map_err(|error| ApprovalError::Refused(error.to_string()))
    }

    async fn transport_enrollment(
        &self,
        context: DeviceTransportEnrollmentContext,
        retained: Option<[u8; 32]>,
    ) -> Result<StagedDeviceTransport, ApprovalError> {
        HomeDesk::stage_validator_transport(self, context, retained)
            .await
            .map_err(|error| ApprovalError::Refused(error.to_string()))
    }

    async fn install_transport_binding(
        &self,
        context: DeviceTransportEnrollmentContext,
        evidence: vera_embedded::DeviceTransportEvidence,
    ) -> Result<(), ApprovalError> {
        HomeDesk::install_validator_transport(self, context, evidence)
            .await
            .map_err(|error| ApprovalError::Refused(error.to_string()))
    }

    async fn approve_term(
        &self,
        sender: &str,
        change: &TermChange,
    ) -> Result<DeviceApproval, ApprovalError> {
        HomeDesk::approve_term_from_peer(self, sender, change).await
    }

    async fn approve_hybrid_term(
        &self,
        sender: &str,
        change: &TermChange,
    ) -> Result<vera_embedded::HybridDeviceApproval, ApprovalError> {
        HomeDesk::approve_hybrid_term_from_peer(self, sender, change).await
    }

    async fn take_over(&self, certificate: TermCertificate) -> Result<(), TakeOverError> {
        HomeDesk::take_over(self, certificate).await
    }

    async fn take_over_hybrid(
        &self,
        certificate: vera_embedded::HybridTermCertificate,
    ) -> Result<(), TakeOverError> {
        HomeDesk::take_over_hybrid(self, certificate).await
    }

    async fn hybrid_route(
        &self,
        challenge: [u8; 32],
    ) -> Result<vera_embedded::HybridRpcRoute, ApprovalError> {
        HomeDesk::hybrid_route(self, challenge).await
    }
}

/// Whether the relayed peer address `relayed` reaches the transport peer the
/// address `held` names, at addresses another device can dial.
pub(super) fn same_peer(held: &str, relayed: &str) -> bool {
    parse_public_peer_addr(held).is_ok_and(|(peer, _)| ticket_for_peer(relayed, peer.as_str()))
}

fn ticket_for_peer(ticket: &str, peer: &str) -> bool {
    parse_public_peer_addr(ticket).is_ok_and(|(ticket_peer, addresses)| {
        ticket_peer.as_str() == peer
            && !addresses.is_empty()
            && addresses.iter().all(|address| {
                address
                    .as_str()
                    .parse::<SocketAddr>()
                    .is_ok_and(|socket| socket.port() != 0 && !socket.ip().is_unspecified())
            })
    })
}
