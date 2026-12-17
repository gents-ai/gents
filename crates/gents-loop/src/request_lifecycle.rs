#[async_trait::async_trait]
pub trait RequestLifecycleControl: Send + Sync {
    type Error: Into<Box<dyn std::error::Error + Send + Sync>> + Send + Sync + 'static;

    /// Revalidate between provider turns so a superseded execution stops
    /// before it writes further state.
    async fn validate_owned_execution(&self) -> Result<(), Self::Error>;

    /// Committed progress evidence: finished work, not the renewal timer, is
    /// what lets the lease owner extend the deadline
    /// (Lean `RequestExecutionLease.Action.progress`).
    fn record_progress(&self) {}
}
