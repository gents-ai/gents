#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnrollmentAuthorizationFence {
    pub network_id: String,
    pub request_id: String,
    pub admin_did: String,
    pub member_did: String,
    pub member_peer: String,
    pub member_ticket: String,
    pub owner_node: String,
    pub profile: String,
    pub request_digest: String,
    pub authorization_sequence: u64,
    pub authorization_expires_at: String,
}
