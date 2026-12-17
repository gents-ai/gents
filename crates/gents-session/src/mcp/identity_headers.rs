use std::sync::Arc;

use anyhow::{ensure, Context, Result};
use async_trait::async_trait;
use rapidhash::RapidHashMap;

use gents_store::identity::NodeIdentity;

pub const MCP_REQUEST_ID_HEADER: &str = "x-gents-request-id";
pub const MCP_AGENT_DID_HEADER: &str = "x-gents-agent-did";
pub const MCP_NODE_DID_HEADER: &str = "x-gents-node-did";
pub const MCP_IDENTITY_SIGNATURE_VERSION_HEADER: &str = "x-gents-identity-signature-version";
pub const MCP_IDENTITY_SIGNATURE_HEADER: &str = "x-gents-identity-signature";
pub const MCP_IDENTITY_SIGNATURE_VERSION: &str = "mcp-call-v1";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpCallIdentity {
    pub request_id: String,
    pub agent_did: String,
}

#[async_trait]
pub trait McpIdentityHeaders: Send + Sync {
    async fn headers(&self, identity: &McpCallIdentity) -> Result<RapidHashMap<String, String>>;
}

pub struct SignedMcpIdentityHeaders {
    identity: Arc<dyn NodeIdentity>,
}

impl SignedMcpIdentityHeaders {
    pub fn new(identity: Arc<dyn NodeIdentity>) -> Self {
        Self { identity }
    }
}

#[async_trait]
impl McpIdentityHeaders for SignedMcpIdentityHeaders {
    async fn headers(&self, identity: &McpCallIdentity) -> Result<RapidHashMap<String, String>> {
        let payload = call_signing_payload(
            self.identity.did(),
            &identity.request_id,
            &identity.agent_did,
        )?;
        let signature = self
            .identity
            .sign(&payload)
            .await
            .context("signing the MCP call identity")?;
        let mut headers = RapidHashMap::default();
        headers.insert(
            MCP_REQUEST_ID_HEADER.to_string(),
            identity.request_id.trim().to_string(),
        );
        headers.insert(
            MCP_AGENT_DID_HEADER.to_string(),
            identity.agent_did.trim().to_string(),
        );
        headers.insert(
            MCP_NODE_DID_HEADER.to_string(),
            self.identity.did().to_string(),
        );
        headers.insert(
            MCP_IDENTITY_SIGNATURE_VERSION_HEADER.to_string(),
            MCP_IDENTITY_SIGNATURE_VERSION.to_string(),
        );
        headers.insert(
            MCP_IDENTITY_SIGNATURE_HEADER.to_string(),
            encode_hex(&signature),
        );
        Ok(headers)
    }
}

/// The `mcp-call-v1` payload is newline-separated fields: version, node DID,
/// request ID, agent DID. The signature header carries its hex-encoded bytes.
pub fn call_signing_payload(node_did: &str, request_id: &str, agent_did: &str) -> Result<Vec<u8>> {
    let node_did = node_did.trim();
    let request_id = request_id.trim();
    let agent_did = agent_did.trim();
    for (name, value) in [
        ("node DID", node_did),
        ("request ID", request_id),
        ("agent DID", agent_did),
    ] {
        ensure!(!value.is_empty(), "MCP call identity requires a {name}");
        ensure!(
            !value.contains('\n'),
            "MCP call identity {name} must not contain a newline"
        );
    }
    let mut payload = Vec::with_capacity(
        MCP_IDENTITY_SIGNATURE_VERSION.len()
            + node_did.len()
            + request_id.len()
            + agent_did.len()
            + 3,
    );
    payload.extend_from_slice(MCP_IDENTITY_SIGNATURE_VERSION.as_bytes());
    payload.push(b'\n');
    payload.extend_from_slice(node_did.as_bytes());
    payload.push(b'\n');
    payload.extend_from_slice(request_id.as_bytes());
    payload.push(b'\n');
    payload.extend_from_slice(agent_did.as_bytes());
    Ok(payload)
}

pub fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0x0f) as usize] as char);
    }
    encoded
}
