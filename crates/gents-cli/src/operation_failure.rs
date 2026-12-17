use std::error::Error;

use gents_protocol::error_chain::ErrorChain;
use gents_protocol::operations::request::RequestOperationError;
use gents_protocol::operations::session::SessionOperationError;
use gents_protocol::operations::NextCall;

/// A refused request or session operation, shown with its cause chain and the
/// CLI command that continues from it. The chain is part of the message, so no
/// source is reported again.
#[derive(Debug)]
pub(crate) struct OperationFailure {
    error: Box<dyn Error + Send + Sync>,
    next: NextCall,
    target: Option<String>,
}

impl From<RequestOperationError> for OperationFailure {
    fn from(error: RequestOperationError) -> Self {
        let next = error.next_call();
        let target = error.target().map(str::to_owned);
        Self {
            error: Box::new(error),
            next,
            target,
        }
    }
}

impl From<SessionOperationError> for OperationFailure {
    fn from(error: SessionOperationError) -> Self {
        let next = error.next_call();
        Self {
            error: Box::new(error),
            next,
            target: None,
        }
    }
}

impl std::fmt::Display for OperationFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{}\nNext: {}",
            ErrorChain(self.error.as_ref()),
            crate::next_call::command(self.next, self.target.as_deref())
        )
    }
}

impl Error for OperationFailure {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_a_question_refuses_names_that_question() {
        let refused = RequestOperationError::QuestionCause {
            question_id: "q-1".into(),
            reason: "the question is already answered or withdrawn".into(),
        };
        assert_eq!(
            OperationFailure::from(refused).to_string(),
            "question q-1 cannot take this reply: the question is already answered or withdrawn\nNext: gents automation question show q-1"
        );
    }
}
