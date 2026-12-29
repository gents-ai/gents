/// The error the stream writer, session hook and request lifecycle
/// hand the loop. Wraps [`gents_protocol::error_chain::PassedThrough`] so the
/// underlying application error's full typed chain stays visible to
/// `error_chain::find_map_source` both when wrapped inside a loop error and
/// after [`RuntimeSeamError::recover`] or [`RuntimeSeamError::into_inner`].
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct RuntimeSeamError(#[from] gents_protocol::error_chain::PassedThrough);

impl From<anyhow::Error> for RuntimeSeamError {
    fn from(error: anyhow::Error) -> Self {
        Self(gents_protocol::error_chain::PassedThrough::new(error))
    }
}

impl RuntimeSeamError {
    pub fn into_inner(self) -> anyhow::Error {
        anyhow::Error::new(self.0)
    }

    pub fn recover(error: Box<dyn std::error::Error + Send + Sync>) -> anyhow::Error {
        match error.downcast::<Self>() {
            Ok(seam) => seam.into_inner(),
            Err(other) => anyhow::Error::from_boxed(other),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::RuntimeSeamError;

    #[test]
    fn source_chain_exposes_top_level_transient_store_error() {
        let store_error = gents_store::config_client::ConfigClientError::PhaseTimeout {
            phase: "commit",
            timeout: std::time::Duration::from_secs(60),
        };
        let seam = RuntimeSeamError::from(anyhow::Error::new(store_error));
        assert!(gents_store::config_client::is_transient_store_failure_in(
            &seam
        ));
        let recovered = RuntimeSeamError::recover(Box::new(seam));
        assert!(gents_store::config_client::is_transient_store_failure_in(
            recovered.as_ref()
        ));
    }

    #[test]
    fn owner_classifiers_resolve_through_runtime_seam_error() {
        let ownership = RuntimeSeamError::from(anyhow::Error::new(
            crate::request::lifecycle::ExecutionOwnershipLost,
        ));
        assert!(gents_protocol::error_chain::find_source::<
            crate::request::lifecycle::ExecutionOwnershipLost,
        >(&ownership)
        .is_some());
        assert!(
            crate::request::lifecycle::ExecutionOwnershipLost::occurs_in(&ownership.into_inner())
        );

        let pending = RuntimeSeamError::from(anyhow::Error::new(
            crate::request::lifecycle::queue::PendingInputChanged,
        ));
        assert!(
            crate::request::lifecycle::queue::PendingInputChanged::occurs_in(
                &RuntimeSeamError::recover(Box::new(pending))
            )
        );
    }
}
