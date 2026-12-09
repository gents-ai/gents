//! Typed authorization refusals from MCP Streamable HTTP handshakes.

pub use gents_protocol::mcp::McpAuthRefusal;

/// The handshake error when the server refused for authorization; its source is
/// the typed refusal so later owners can ask for it instead of parsing text.
#[derive(Debug, thiserror::Error)]
#[error("MCP handshake failed for '{service_id}': {refusal}")]
pub struct McpHandshakeRefused {
    pub service_id: String,
    pub endpoint: String,
    #[source]
    pub refusal: McpAuthRefusal,
}

/// The authorization refusal behind a pool failure, found on the erased
/// error's source chain where the handshake recorded it.
pub fn auth_refusal_of(error: &anyhow::Error) -> Option<McpAuthRefusal> {
    McpAuthRefusal::in_chain(error.as_ref()).cloned()
}
