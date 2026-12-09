//! What a hosted Vera node's error says about the node, read through the
//! host's own error that DefraDB's embedded Vera boundary wraps.

use vera_embedded::{HostError, TermRefusal};

/// The host's answers carried by a [`vera_embedded::Error`].
///
/// External premise: every `HostedNode` call fails with
/// `vera_embedded::Error::Host` for an answer of the hosted node; any other
/// variant is a failure of the in-process channel or of a policy identifier,
/// after which the node is not known to run.
pub(crate) trait HostAnswer {
    /// The host's error, when the node answered.
    fn host(&self) -> Option<&HostError>;

    /// [`HostError::node_runs`]; false when the node did not answer.
    fn node_runs(&self) -> bool {
        self.host().is_some_and(HostError::node_runs)
    }

    /// [`HostError::term_refusal`]; none when the node did not answer.
    fn term_refusal(&self) -> Option<&TermRefusal> {
        self.host().and_then(HostError::term_refusal)
    }
}

impl HostAnswer for vera_embedded::Error {
    fn host(&self) -> Option<&HostError> {
        match self {
            vera_embedded::Error::Host(host) => Some(host),
            _ => None,
        }
    }
}
