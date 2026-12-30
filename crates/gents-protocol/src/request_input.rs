//! Typed invocation inputs. Configuration remains on the agent/context/profile;
//! these values describe one request and never widen its configured capabilities.

use serde::{Deserialize, Serialize};

use crate::session::SessionTitle;

mod attachment;
pub use attachment::*;
mod captured_context;
pub use captured_context::*;
#[cfg(test)]
mod tests;

#[derive(Debug, thiserror::Error)]
pub enum RequestInputError {
    #[error(transparent)]
    Serialize(#[from] serde_json::Error),
    #[error("captured context metadata must be an object")]
    MetadataNotObject,
    #[error("captured context document contains unrelated provider parameters")]
    UnrelatedProviderParameters,
    #[error("captured context requires a text document")]
    RequiresTextDocument,
    #[error("captured context requires captured text, not a live source location")]
    RequiresCapturedText,
    #[error("captured context text must stay in its payload")]
    ContentInMetadata,
    #[error("captured context has an invalid buffer version or selection range")]
    InvalidCapturedContext,
}

type Result<T, E = RequestInputError> = std::result::Result<T, E>;

pub const REQUEST_INPUT_CONTRACT_VERSION: u32 = 4;
pub const STATUS_INPUT_CONTRACT_FIELD: &str = "request_input_contract_version";

/// A source-signed session creation intent. It does not itself grant authority;
/// the target also verifies the exact parent and creation evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionCreationIntent {
    AgentNew,
    PluginJob,
}

/// What a person wrote for one message. It names its files by default;
/// `AuthoredRequestInput<RequestAttachment>` carries their bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(
    feature = "typescript",
    derive(ts_rs::TS),
    ts(concrete(A = RequestAttachment))
)]
#[serde(deny_unknown_fields)]
pub struct AuthoredRequestInput<A = AttachmentReference> {
    pub selected_skill_ids: Vec<String>,
    pub captured_context: Vec<CapturedContext>,
    pub attachments: Vec<A>,
}

impl<A> Default for AuthoredRequestInput<A> {
    fn default() -> Self {
        Self {
            selected_skill_ids: Vec::new(),
            captured_context: Vec::new(),
            attachments: Vec::new(),
        }
    }
}

impl<A> AuthoredRequestInput<A> {
    pub fn has_authored_input(&self, prose: &str) -> bool {
        has_authored_input(
            prose,
            &self.selected_skill_ids,
            &self.captured_context,
            &self.attachments,
        )
    }
}

fn has_authored_input<A>(
    prose: &str,
    selected_skill_ids: &[String],
    captured_context: &[CapturedContext],
    attachments: &[A],
) -> bool {
    !prose.trim().is_empty()
        || !selected_skill_ids.is_empty()
        || !captured_context.is_empty()
        || !attachments.is_empty()
}

/// One request's input. A signed request, a stored row and a prompt name their
/// files; `RequestInput<RequestAttachment>` carries the bytes a person attached.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, bound(deserialize = "A: Deserialize<'de>"))]
pub struct RequestInput<A = AttachmentReference> {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_creation: Option<SessionCreationIntent>,
    /// Explicit activation within AgentContext.skill_ids, not an extra skill grant.
    #[serde(
        default,
        deserialize_with = "crate::row::deserialize_null_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub selected_skill_ids: Vec<String>,
    /// Optional invocation directory, validated by existing host/workspace policy.
    /// Absence uses the configured or workspace-bound directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Creation intent consumed only when the session is first materialized.
    /// Later title changes belong to the session title owner, not this input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_title: Option<SessionTitle>,
    /// Source session carried by a signed session message because its receiver
    /// may not hold the parent request. Consumed only when creating a session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_by: Option<crate::session::SessionReference>,
    /// Existing queue/steering/wake input, subject to request admission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<RequestQueue>,
    /// Original facts of an authenticated runtime-issued goal continuation.
    /// Goal/parent identities remain in the existing signed request lineage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_continuation: Option<GoalContinuationInput>,
    /// Signed assignment attribution; authorization remains with admission and ACP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_assignment: Option<GoalAssignmentInput>,
    /// The response this request carries to a question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_reply: Option<crate::question::QuestionReply>,
    /// Submitted snapshots, distinct from authored prose and configuration grants.
    #[serde(
        default,
        deserialize_with = "crate::row::deserialize_null_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub captured_context: Vec<CapturedContext>,
    #[serde(
        default,
        deserialize_with = "crate::row::deserialize_null_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub attachments: Vec<A>,
    /// Per-run approval and command-sandbox bypass (`gents --yolo`).
    /// Admitted only on a direct User-signed `Client` request targeting the
    /// node's default Agent (Lean `Enrollment.unrestrictedRunAdmitted`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unrestricted_run: bool,
    /// Turns this request may dispatch. Absence inherits the agent's ceiling and
    /// a lower value narrows it, so this is a hint the caller may tighten rather
    /// than a grant: Lean `CompletionBudget.resolve` clamps a higher value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
    /// Tool calls this run may make without a file write: it is reminded at
    /// this many and ended at twice as many (Lean
    /// `Runtime.TurnProgress.Streak.outOfReads`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_within: Option<u32>,
    /// Withhold the built-in `ask` tool from this request's turn so an
    /// automated caller (such as an optimization proposer) never stalls
    /// waiting on a person. Narrows only; never widens configured capabilities.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub withhold_ask: bool,
    /// Once this request completes, its background results wait for the next
    /// turn instead of starting one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ends_with_answer: bool,
}

impl<A> Default for RequestInput<A> {
    fn default() -> Self {
        Self {
            session_creation: None,
            selected_skill_ids: Vec::new(),
            cwd: None,
            initial_title: None,
            started_by: None,
            queue: None,
            goal_continuation: None,
            goal_assignment: None,
            question_reply: None,
            captured_context: Vec::new(),
            attachments: Vec::new(),
            unrestricted_run: false,
            max_turns: None,
            write_within: None,
            withhold_ask: false,
            ends_with_answer: false,
        }
    }
}

impl<A> RequestInput<A> {
    pub fn has_authored_input(&self, prose: &str) -> bool {
        has_authored_input(
            prose,
            &self.selected_skill_ids,
            &self.captured_context,
            &self.attachments,
        )
    }

    /// The serving runtime must advertise support before a client publishes
    /// typed captures. This observation grants no request or workspace authority.
    pub fn captured_input_compatible(&self, runtime_version: Option<u64>) -> bool {
        (self.attachments.is_empty() || runtime_version == Some(4))
            && (self.captured_context.is_empty() || matches!(runtime_version, Some(1..=4)))
            && (self
                .captured_context
                .iter()
                .all(|context| context.source != CapturedContextSource::Composer)
                || matches!(runtime_version, Some(3 | 4)))
    }
}

impl RequestInput {
    /// The destination validates an inherited directory using its existing policy.
    pub fn agent_new_cwd(&self, same_node: bool) -> Option<String> {
        same_node.then(|| self.cwd.clone()).flatten()
    }

    pub fn goal_assignment_compatible(&self, runtime_version: Option<u64>) -> bool {
        self.goal_assignment.is_none()
            || runtime_version == Some(u64::from(crate::goal_control::GOAL_STOP_CONTRACT_VERSION))
    }

    /// A retry or queue edit is a new physical request in the same session.
    /// Resolve an opening request's self reference and clear the per-run
    /// unrestricted flag and any question reply before signing the successor.
    pub fn reissued(&self, source_doc_id: &str) -> Self {
        Self {
            goal_assignment: self
                .goal_assignment
                .as_ref()
                .map(|reference| reference.continuation(source_doc_id)),
            question_reply: None,
            unrestricted_run: false,
            ..self.clone()
        }
    }

    pub fn edited(
        &self,
        authored: &AuthoredRequestInput,
        source_doc_id: &str,
        queue: RequestQueue,
    ) -> Self {
        Self {
            selected_skill_ids: authored.selected_skill_ids.clone(),
            captured_context: authored.captured_context.clone(),
            attachments: authored.attachments.clone(),
            initial_title: None,
            queue: Some(queue),
            ..self.reissued(source_doc_id)
        }
    }

    pub fn for_fresh_session(&self) -> Self {
        Self {
            session_creation: None,
            started_by: None,
            question_reply: None,
            queue: None,
            goal_continuation: None,
            goal_assignment: None,
            unrestricted_run: false,
            ..self.clone()
        }
    }

    pub fn authored_message(&self, prose: &str) -> Result<crate::message::Message> {
        use crate::message::{Message, UserContent};
        let mut content = Vec::with_capacity(self.captured_context.len() + 1);
        if !prose.is_empty() || (self.captured_context.is_empty() && self.attachments.is_empty()) {
            content.push(UserContent::text(prose));
        }
        for context in &self.captured_context {
            content.push(UserContent::Document(context.to_document()?));
        }
        content.extend(self.attachments.iter().map(AttachmentReference::to_content));
        Ok(Message::User { content })
    }

    /// Runtime continuations retain the invocation directory; the host still
    /// validates it against the current workspace and configured tool ceiling.
    pub fn continuation(
        &self,
        queue: RequestQueue,
        goal_continuation: Option<GoalContinuationInput>,
        parent_doc_id: &str,
    ) -> Self {
        Self {
            cwd: self.cwd.clone(),
            queue: Some(queue),
            goal_continuation,
            goal_assignment: self
                .goal_assignment
                .as_ref()
                .map(|reference| reference.continuation(parent_doc_id)),
            withhold_ask: self.withhold_ask,
            ..Self::default()
        }
    }
}

/// The opening invocation uses no root to denote itself without a recursive
/// document hash. Later invocations name the authenticated opening document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalAssignmentInput {
    pub goal_id: String,
    #[serde(default)]
    pub root_request_doc_id: Option<String>,
}

impl GoalAssignmentInput {
    pub fn continuation(&self, parent_doc_id: &str) -> Self {
        Self {
            goal_id: self.goal_id.clone(),
            root_request_doc_id: Some(
                self.root_request_doc_id
                    .as_deref()
                    .unwrap_or(parent_doc_id)
                    .to_owned(),
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestQueue {
    pub source: QueueSource,
    pub policy: QueuePolicy,
    #[serde(default, skip_serializing_if = "QueueDelivery::is_queue")]
    pub delivery: QueueDelivery,
    /// A replacement retains an existing queue slot. Admission checks the
    /// predecessor's terminal replacement link before accepting this claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<QueuePosition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_after_request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupted_request_id: Option<String>,
    /// Existing durable wake format marker; not a configuration version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_completion_wake_version: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum QueueDelivery {
    #[default]
    Queue,
    Steer,
}

impl QueueDelivery {
    pub fn is_queue(&self) -> bool {
        matches!(self, Self::Queue)
    }
}

/// Native first-arrival identity, independent of replacement issuance time.
/// The slot is immutable across edits; the predecessor is the physical request
/// atomically superseded when this replacement was signed and published.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueuePosition {
    pub slot_request_doc_id: String,
    pub replaces_request_doc_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueSource {
    User,
    BackgroundCompletion,
    Steering,
    Goal,
}

impl QueueSource {
    /// The key that coalesces this source's queued requests in one session.
    pub fn queue_key(self, session_id: &str) -> String {
        let source = match self {
            Self::User => "user",
            Self::BackgroundCompletion => "background_completion",
            Self::Steering => "steering",
            Self::Goal => "goal",
        };
        format!("{source}:{session_id}")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueuePolicy {
    Append,
    Coalesce,
}

/// Immutable issuance facts; mutable Goal state cannot reconstruct old requests.
/// Presence grants no goal authority: admission verifies the existing local-control
/// receipt, goal/parent lineage, and deterministic continuation identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalContinuationInput {
    /// Positive original continuation sequence, validated by the goal owner.
    pub sequence: i64,
    pub wrapup: bool,
}
