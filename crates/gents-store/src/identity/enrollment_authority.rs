use async_trait::async_trait;
use gents_protocol::enrollment::EnrollmentAuthorizationFence;

#[derive(Debug, thiserror::Error)]
pub enum EnrollmentAuthorityLookupError {
    #[error("{0}")]
    Unavailable(String),
}

#[async_trait]
pub trait EnrollmentAuthorizationLookup: Send + Sync {
    async fn fresh_member_authorization(
        &self,
        member_did: &str,
    ) -> Result<Option<EnrollmentAuthorizationFence>, EnrollmentAuthorityLookupError>;
}
