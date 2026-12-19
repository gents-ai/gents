mod catalog;
pub mod client;
pub mod health;
pub mod identity_headers;
pub mod pool;
pub mod probe;
pub mod protocol;
pub mod registry;

pub fn flat_tool_name(service: &str, tool: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update((service.len() as u64).to_be_bytes());
    hash.update(service.as_bytes());
    hash.update(tool.as_bytes());
    format!("mcp_{}", gents_protocol::digest::lower_hex(hash.finalize()))[..64].to_string()
}
