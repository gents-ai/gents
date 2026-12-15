use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LastRequestContextSnapshot {
    pub request_id: String,
    pub call_id: String,
    pub call_sequence: i64,
    pub queued_at: Option<String>,
    pub accounting: gents_protocol::rendered_request::ContextAccounting,
}
