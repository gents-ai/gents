//! Operations on core questions a client reads and answers.

use serde::{Deserialize, Serialize};

use super::NextCall;
use crate::mailbox_question::MailboxQuestionReply;
use crate::question::QuestionError;

/// Which questions a list serves. ACP bounds the rows to those the caller
/// may read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionListScope {
    #[default]
    Open,
    All,
}

/// A reply ready to send: the request content, the evidence naming the
/// question as filed, and the route the question was asked from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedQuestionReply {
    pub question_doc_id: String,
    pub node_did: String,
    pub agent_did: String,
    pub session_id: String,
    pub content: String,
    pub question_reply: MailboxQuestionReply,
}

#[derive(Debug, thiserror::Error)]
pub enum QuestionOperationError {
    #[error("Question not found")]
    Missing,
    #[error("Question _docID lookup returned more than one row")]
    Ambiguous,
    #[error("the question names no session and Agent to answer")]
    Unrouted,
    #[error(transparent)]
    Response(#[from] QuestionError),
    /// The store's failure, unchanged.
    #[error(transparent)]
    Passthrough(crate::error_chain::PassedThrough),
}

impl QuestionOperationError {
    /// The call that lets the caller correct this failure (Lean
    /// `OperationRecovery.questionRecovery`).
    pub fn recovery(&self) -> NextCall {
        match self {
            Self::Missing | Self::Ambiguous => NextCall::List {
                resource: "question",
            },
            Self::Unrouted => NextCall::Inspect {
                resource: "question",
            },
            Self::Response(_) => NextCall::VerbHelp {
                resource: "question",
                verb: "answer",
            },
            Self::Passthrough(_) => NextCall::ResourceHelp {
                resource: "question",
            },
        }
    }

    pub fn passthrough(&self) -> Option<&(dyn std::error::Error + Send + Sync + 'static)> {
        match self {
            Self::Passthrough(error) => Some(error.get()),
            _ => None,
        }
    }
}
