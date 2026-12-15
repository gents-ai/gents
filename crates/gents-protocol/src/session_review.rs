use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::file_inventory::FileChangeMetadata;

/// What the agents of one session, and of the sessions it started on the same
/// runtime, recorded changing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionReview {
    pub node_did: String,
    pub session_id: String,
    /// A turn of one of these sessions has not ended.
    pub working: bool,
    /// Sessions it started on other runtimes, whose files are not listed.
    pub sessions_elsewhere: u32,
    /// Finished file edits whose recorded versions this reader cannot read.
    pub unreadable_edits: u32,
    pub files: Vec<ReviewedFile>,
    /// Commands run, whose own file changes are not recorded.
    pub commands: Vec<ReviewedCommand>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ReviewedFile {
    /// The absolute path on the runtime's computer.
    pub path: String,
    /// Oldest first.
    pub edits: Vec<ReviewedEdit>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ReviewedEdit {
    pub tool_call_doc_id: String,
    pub session_id: String,
    pub request_id: String,
    pub agent_did: String,
    #[cfg_attr(feature = "typescript", ts(type = "string"))]
    pub edited_at: DateTime<Utc>,
    pub change: FileChangeMetadata,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ReviewedCommand {
    pub tool_call_doc_id: String,
    pub session_id: String,
    pub request_id: String,
    pub agent_did: String,
    #[cfg_attr(feature = "typescript", ts(type = "string"))]
    pub ran_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewUndoRequest {
    pub node_did: String,
    pub session_id: String,
    pub path: String,
    /// The tool calls of the first and last edit the person was shown.
    pub from: String,
    pub through: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum ReviewUndone {
    Restored,
    Removed,
    Unchanged,
}
