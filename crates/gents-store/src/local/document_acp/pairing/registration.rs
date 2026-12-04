use gents_protocol::schemas::BuiltInPolicy;

use super::{DocumentAcpError, Result, SharedTransportHome};

/// The Account-signed candidate registration and the transport scope verified
/// on the active home that will put them in a sealed pairing.
pub struct PairingRegistration {
    pub(super) evidence: serde_json::Value,
    pub(super) transport: SharedTransportHome,
}

impl PairingRegistration {
    pub fn device_node(&self) -> &str {
        &self.transport.device_node
    }
}

/// Verify the Account's registration and live grants for the candidate of an
/// authenticated pending pairing. Use the running home's certified scope.
pub async fn verify_pairing_registration(
    node: &defra_node::Node,
    candidate: &identity::Did,
    evidence: serde_json::Value,
) -> Result<PairingRegistration> {
    let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
    if !hosted.is_active().await {
        return Err(DocumentAcpError::NotActive);
    }
    if candidate.is_wildcard() || node.node_identity_did() == Some(candidate.as_str()) {
        return Err(DocumentAcpError::PairingMismatch);
    }
    let scope = crate::node_extension::attached::<SharedTransportHome>(node)
        .ok_or(DocumentAcpError::TransportGrantsAwaitProvider)?;
    let mut transport = (*scope).clone();
    let device_node =
        crate::config_client::verified_publisher_node(evidence.clone(), candidate, &scope.account)
            .map_err(|source| DocumentAcpError::NotPaired(Box::new(source)))?;
    let policy = super::super::node_policy_ids(node).id(BuiltInPolicy::Household);
    let provider = node.document_acp();
    let evidence_error = |source| DocumentAcpError::NotPaired(Box::new(source));
    let owner = provider
        .get_doc_owner(policy, "nodes", &device_node)
        .await
        .map_err(evidence_error)?;
    if owner.as_ref() != Some(&scope.account) {
        return Err(DocumentAcpError::PairingNotRegistered);
    }
    transport.device_node = device_node;
    crate::schema::catalog::verify_pairing_publisher(node, &transport, candidate)
        .await
        .map_err(|source| DocumentAcpError::NotPaired(Box::new(source)))?;
    Ok(PairingRegistration {
        evidence,
        transport,
    })
}
