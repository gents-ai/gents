#[cfg(feature = "embedded-node")]
pub(crate) mod addressee;
#[cfg(feature = "embedded-node")]
mod filing;
pub(crate) mod reply;
#[cfg(all(test, feature = "embedded-node"))]
mod reply_tests;
#[cfg(all(test, feature = "embedded-node"))]
mod tests;
#[cfg(feature = "embedded-node")]
mod tool;
mod waiting;

#[cfg(feature = "embedded-node")]
pub(crate) use addressee::addressee;
#[cfg(feature = "embedded-node")]
pub use addressee::addressee_for_request_doc;
#[cfg(feature = "embedded-node")]
pub use filing::{file, withdraw, withdraw_open, FileQuestion, Filing, Occasion, Withdrawal};
pub(crate) use reply::authentic_question_doc_ids;
pub use reply::question_hash;
#[cfg(feature = "embedded-node")]
pub use tool::{AskParams, AskTool, AskToolError};
pub use waiting::{awaiting_question_ids, required_question_in_txn};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionStatus {
    Open,
    Answered,
    Withdrawn,
}

impl QuestionStatus {
    pub const ALL: [Self; 3] = [Self::Open, Self::Answered, Self::Withdrawn];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Answered => "answered",
            Self::Withdrawn => "withdrawn",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == value)
    }

    pub const fn is_terminal(self) -> bool {
        !matches!(self, Self::Open)
    }
}

#[cfg(test)]
mod conformance {
    use super::*;

    #[test]
    fn question_statuses_are_the_lean_question_statuses() {
        gents_lean_vocab::families::question_status_vocabulary::replay(&QuestionStatus::ALL);
    }

    #[test]
    fn a_stored_status_reads_back_as_itself() {
        for status in QuestionStatus::ALL {
            assert_eq!(
                serde_json::to_value(status).unwrap(),
                serde_json::Value::from(status.as_str())
            );
            assert_eq!(QuestionStatus::parse(status.as_str()), Some(status));
        }
        assert_eq!(QuestionStatus::parse("acted"), None);
    }
}
