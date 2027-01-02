use crate::document_query::{fields::agent_message as message_fields, Filter};
use crate::tool_call::ToolCallState;

pub const BACKGROUND_COMPLETION_WAKE_PROMPT: &str =
    "Review the new background completion results and continue the task if needed.";
const BACKGROUND_COMPLETION_NOTIFICATION_MESSAGE_PREFIX: &str =
    "background-completion-notification:";
pub const BACKGROUND_COMPLETION_NOTIFICATION_KEY_GE: &str =
    BACKGROUND_COMPLETION_NOTIFICATION_MESSAGE_PREFIX;
pub const BACKGROUND_COMPLETION_NOTIFICATION_KEY_LT: &str = "background-completion-notification;";

pub fn background_completion_notification_message_key(stable_id: &str, kind: &str) -> String {
    format!("{BACKGROUND_COMPLETION_NOTIFICATION_MESSAGE_PREFIX}{stable_id}:{kind}")
}

pub fn is_background_completion_notification_message_key(message_key: &str) -> bool {
    message_key.starts_with(BACKGROUND_COMPLETION_NOTIFICATION_MESSAGE_PREFIX)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionNotice {
    pub key: String,
    pub tool_call_doc_id: String,
    pub metadata: crate::rendering::CompletionMetadata,
    pub truncated: bool,
    pub published_at: String,
}

impl crate::output::TranscriptMessage {
    pub fn completion_notice(&self) -> Option<CompletionNotice> {
        use crate::output::{
            MessageBlock, MessagePublication, MessageRole, PayloadPresentation, PresentationPart,
        };
        let MessagePublication::ToolDelivery { tool_call_doc_id } = &self.publication else {
            return None;
        };
        if self.role != MessageRole::User
            || self.message_key
                != background_completion_notification_message_key(tool_call_doc_id, "tool")
        {
            return None;
        }
        let [MessageBlock::Text { text }] = self.blocks.as_slice() else {
            return None;
        };
        let PayloadPresentation::Composed { parts } = &text.presentation else {
            return None;
        };
        let metadata = crate::rendering::completion_metadata(parts)?;
        let truncated = matches!(parts.iter().rev().nth(1), Some(PresentationPart::Literal { text }) if matches!(text.as_str(), "." | ".." | "..."));
        Some(CompletionNotice {
            key: self.message_key.clone(),
            tool_call_doc_id: tool_call_doc_id.clone(),
            metadata,
            truncated,
            published_at: self.created_at.clone(),
        })
    }
}

pub fn notification_message_key_filter() -> Filter<message_fields::Doc> {
    Filter::ge(
        message_fields::MESSAGE_KEY,
        BACKGROUND_COMPLETION_NOTIFICATION_KEY_GE,
    )
    .and(Filter::lt(
        message_fields::MESSAGE_KEY,
        BACKGROUND_COMPLETION_NOTIFICATION_KEY_LT,
    ))
}

const DELIVERED: &str = "completed";
const PENDING: &str = "completionPending";
const PENDING_REASON_PREFIX: &str = "completionPending:";
const SETTLED_WITHOUT_WAKE_PREFIX: &str = "settledWithoutWake:";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompletionDelivery<'a> {
    Delivered,
    SettledWithoutWake { reason: &'a str },
    Pending { reason: Option<&'a str> },
}

impl<'a> CompletionDelivery<'a> {
    pub fn parse(status: &'a str) -> Option<Self> {
        match status {
            DELIVERED => Some(Self::Delivered),
            PENDING => Some(Self::Pending { reason: None }),
            _ => status
                .strip_prefix(PENDING_REASON_PREFIX)
                .map(|reason| Self::Pending {
                    reason: Some(reason),
                })
                .or_else(|| {
                    status
                        .strip_prefix(SETTLED_WITHOUT_WAKE_PREFIX)
                        .map(|reason| Self::SettledWithoutWake { reason })
                }),
        }
    }

    pub fn render(self) -> String {
        match self {
            Self::Delivered => DELIVERED.to_owned(),
            Self::SettledWithoutWake { reason } => {
                format!("{SETTLED_WITHOUT_WAKE_PREFIX}{reason}")
            }
            Self::Pending { reason: None } => PENDING.to_owned(),
            Self::Pending {
                reason: Some(reason),
            } => format!("{PENDING_REASON_PREFIX}{reason}"),
        }
    }
}

pub fn owes_completion_delivery(state: ToolCallState, status: Option<&str>) -> bool {
    state.is_terminal()
        && matches!(
            status.and_then(CompletionDelivery::parse),
            Some(CompletionDelivery::Pending { .. })
        )
}

#[cfg(test)]
mod tests {
    use super::CompletionDelivery;

    #[test]
    fn completion_delivery_status_round_trips_and_rejects_other_words() {
        for delivery in [
            CompletionDelivery::Delivered,
            CompletionDelivery::SettledWithoutWake {
                reason: "not resumed: the parent request failed",
            },
            CompletionDelivery::Pending { reason: None },
            CompletionDelivery::Pending { reason: Some("") },
            CompletionDelivery::Pending {
                reason: Some("assignment_active"),
            },
        ] {
            assert_eq!(
                CompletionDelivery::parse(&delivery.render()),
                Some(delivery)
            );
        }
        for status in ["", "completionPendingX", "Completed", "completionpending"] {
            assert_eq!(CompletionDelivery::parse(status), None, "{status}");
        }
    }
}
