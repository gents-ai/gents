/// The error the stream writer, session hook and request lifecycle
/// hand the loop. The loop erases seam errors to `Box<dyn Error>`, and an
/// `anyhow::Error` boxed directly can no longer be downcast or `is`-checked,
/// so the runtime boxes this wrapper and [`RuntimeSeamError::recover`] returns
/// the original application error with its whole typed chain. Returning the
/// inner application error's top error from [`std::error::Error::source`] also
/// keeps top-level typed errors visible to `error_chain::find_map_source` when
/// the seam error stays wrapped in a loop error.
#[derive(Debug)]
pub struct RuntimeSeamError(anyhow::Error);

impl From<anyhow::Error> for RuntimeSeamError {
    fn from(error: anyhow::Error) -> Self {
        Self(error)
    }
}

impl std::fmt::Display for RuntimeSeamError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, formatter)
    }
}

impl std::error::Error for RuntimeSeamError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}

impl RuntimeSeamError {
    pub fn into_inner(self) -> anyhow::Error {
        self.0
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
    }
}
