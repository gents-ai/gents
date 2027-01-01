pub mod broadcast_gating;
pub mod observability;
#[cfg(test)]
mod replicated_documents_tests;

/// Threshold above which a P2P peer dial emits a slow-connect warning.
pub const SLOW_DIAL_WARN_THRESHOLD: std::time::Duration = std::time::Duration::from_secs(1);

/// Per-request HTTP timeout for active P2P dial requests (`/p2p/connect`),
/// which perform a network handshake and can exceed the 5-second status probe
/// or 10-second default admin RPC limit under high peer fan-out.
pub const P2P_CONNECT_HTTP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Extracts the canonical PINC peer ID from a public peer address or multiaddr,
/// trimming surrounding whitespace. Returns `None` for blank or unparseable
/// inputs.
pub fn peer_id_from_addr(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    defra_node::defra_pinc::parse_public_peer_addr(trimmed)
        .ok()
        .map(|(peer_id, _)| peer_id.to_string())
}

#[cfg(test)]
mod peer_match_tests {
    use super::peer_id_from_addr;

    #[test]
    fn peer_id_from_addr_extracts_canonical_pinc_peer_id() {
        let peer_a = defra_node::defra_pinc::peer_id_from_seeds(
            &defra_node::defra_pinc::PeerSeeds::from_arrays([1; 32], [1; 32]),
        )
        .expect("peer id from seed")
        .to_string();
        let addr_a = format!("{peer_a}@127.0.0.1:19201");

        assert_eq!(peer_id_from_addr(&addr_a).as_deref(), Some(peer_a.as_str()));
        assert_eq!(
            peer_id_from_addr(&format!("  {addr_a}  ")).as_deref(),
            Some(peer_a.as_str())
        );
        assert_eq!(peer_id_from_addr("   "), None);
        assert_eq!(peer_id_from_addr("not-a-valid-pinc-address"), None);
    }
}
