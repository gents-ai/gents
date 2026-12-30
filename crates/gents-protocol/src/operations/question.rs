//! Operations on core questions a client reads and answers.

use serde::{Deserialize, Serialize};

use super::NextCall;
use crate::question::{Question, QuestionError, QuestionReply, QuestionResponse};

/// Which questions a list serves.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionListScope {
    #[default]
    Open,
    All,
}

/// The questions put to the caller on one node, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionListInput {
    pub node_did: String,
    #[serde(default)]
    pub scope: QuestionListScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub limit: u64,
}

/// A question as a client reads it: the filed row with its question parsed,
/// and its answer once the answer document has arrived.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionView {
    #[serde(rename = "_docID")]
    pub doc_id: String,
    pub node_did: String,
    pub asker_did: String,
    pub addressee_did: String,
    pub status: String,
    pub title: String,
    pub question: Question,
    pub question_hash: String,
    pub session_id: Option<String>,
    pub request_id: Option<String>,
    pub reply_agent_did: Option<String>,
    pub created_at: String,
    pub updated_at: Option<String>,
    pub answer: Option<QuestionAnswerView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionAnswerView {
    #[serde(rename = "_docID")]
    pub doc_id: String,
    pub answerer_did: String,
    pub response: QuestionResponse,
    pub question_hash: String,
    pub reply_request_doc_id: Option<String>,
    pub created_at: String,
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
    pub question_reply: QuestionReply,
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
    #[error("the reply did not answer: {0}")]
    Refused(String),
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
            Self::Unrouted | Self::Refused(_) => NextCall::Inspect {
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
