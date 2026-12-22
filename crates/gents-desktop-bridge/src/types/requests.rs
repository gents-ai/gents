use serde::{Deserialize, Serialize};

/// Filesystem paths come from `BridgeConfig` at plugin init, never from the
/// webview.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DesktopInitRequest {
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub label: Option<String>,
    pub dangerously_overwrite: bool,
    pub reset: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ManagedServerStartRequest {
    pub node_name: String,
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub tool_ceiling: Option<ManagedServerToolCeiling>,
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub tool_root: Option<String>,
}

pub use gents_desktop_core::preference::ManagedServerToolCeiling;

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ManagedServerRootValidationRequest {
    pub path: String,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct AgentWorkspaceRootSelectRequest {
    pub node_did: String,
    pub agent_did: String,
    pub path: String,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ManagedServerRestartRequest {
    pub node_name: String,
    pub tool_ceiling: ManagedServerToolCeiling,
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub tool_root: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ManagedServerResetRequest {
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional))]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub full_reset: Option<bool>,
    /// Omit to preview what would be retired and the required confirmation.
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub confirmation: Option<String>,
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub disposition: Option<crate::types::HomeResetDisposition>,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RuntimeAccessConnectRequest {
    pub server_address: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ChatSendRequest {
    /// The request identity the client picked when the person sent; a retry
    /// sends the same identity (Lean `ClientOptimisticSend`).
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// The local client DID the message was authored under; a send under
    /// another client identity is refused.
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_did: Option<String>,
    pub node_did: String,
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_did: Option<String>,
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub content: String,
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub captured_context: Option<Vec<gents_protocol::request_input::CapturedContext>>,
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<gents_protocol::request_input::RequestAttachment>>,
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<gents_protocol::request_input::QueueDelivery>,
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caused_by_source_doc_id: Option<String>,
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<gents_protocol::mailbox_question::MailboxQuestionAnswer>,
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct MailboxItemRequest {
    pub item_id: String,
    /// The node whose store lists the item; a window's own node when absent.
    #[cfg_attr(feature = "typegen", ts(optional))]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub node_did: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MailboxItemObservationRequest {
    pub client_did: String,
    pub node_did: String,
    pub item_id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QuestionObservationRequest {
    pub client_did: String,
    pub node_did: String,
    pub question_id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionForkBeforeRequest {
    pub node_did: String,
    pub session_id: String,
    pub message_key: String,
    pub client_did: String,
    pub child_session_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionForkResult {
    pub node_did: String,
    pub session_id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionRenameRequest {
    pub node_did: String,
    pub session_id: String,
    pub title: String,
}

/// Archive revisions are decimal strings so browser callers retain all native bits.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionArchiveRequest {
    pub node_did: String,
    pub session_id: String,
    pub expected_revision: String,
    pub archived: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct NodeConfigSaveRequest {
    pub document: gents_documents::Node,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct DefaultAgentSetRequest {
    pub node_did: String,
    pub agent_did: String,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct AgentSaveRequest {
    pub document: gents_documents::Agent,
    #[serde(default)]
    #[cfg_attr(
        feature = "typegen",
        ts(
            optional,
            type = "{ contextId: string; changes: Partial<Omit<import(\"./AgentContext.js\").AgentContext, \"node_did\" | \"context_id\">> }"
        )
    )]
    pub context_patch: Option<gents_protocol::operations::agent::AgentContextPatch>,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SkillDeleteRequest {
    pub skill_id: String,
    pub node_did: String,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct TaskDeleteRequest {
    pub task_id: String,
    pub node_did: String,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ScheduleDeleteRequest {
    pub schedule_id: String,
    pub node_did: String,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct TriggerDeleteRequest {
    pub trigger_id: String,
    pub node_did: String,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct BackendDeleteRequest {
    pub backend_id: String,
    pub node_did: String,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct InferenceProfileDeleteRequest {
    pub profile_id: String,
    pub node_did: String,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ToolsDeleteRequest {
    pub tools_id: String,
    pub node_did: String,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ToolServiceDeleteRequest {
    pub service_id: String,
    pub node_did: String,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct AgentDeleteRequest {
    pub agent_did: String,
    pub node_did: String,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ContextDeleteRequest {
    pub context_id: String,
    pub node_did: String,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct BackendSaveRequest {
    pub document: gents_documents::InferenceBackend,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct BackendRotationSetRequest {
    pub node_did: String,
    pub backend_id: String,
    pub rotation: gents_inference::backends::rotation::BackendRotation,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct InferenceProfileSaveRequest {
    pub document: gents_documents::InferenceProfile,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct ToolsSaveRequest {
    pub document: gents_documents::Tools,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct ToolServiceSaveRequest {
    pub document: gents_documents::ToolServiceRegistry,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ToolServiceTestRequest {
    pub service_id: String,
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub hostname: Option<String>,
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub tailscale_ip: Option<String>,
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub lan_ip: Option<String>,
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub mcp_port: Option<i64>,
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub mcp_path: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct TaskSaveRequest {
    pub document: gents_documents::Task,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct SkillSaveRequest {
    pub document: gents_documents::SkillDocument,
}

/// A skill file's text, read on the client for the runtime's own reader.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct SkillFileReadRequest {
    pub contents: String,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct TaskRunRequest {
    pub task_id: String,
    #[cfg_attr(feature = "typegen", ts(optional))]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub node_did: Option<String>,
    #[cfg_attr(feature = "typegen", ts(type = "unknown", optional))]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub args: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct ScheduleSaveRequest {
    pub document: gents_documents::Schedule,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ScheduleRunRequest {
    pub schedule_id: String,
    #[cfg_attr(feature = "typegen", ts(optional))]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub node_did: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct TriggerSaveRequest {
    pub document: gents_documents::Trigger,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DesktopOperationsSnapshotRequest {
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub node_did: Option<String>,
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub root_request_id: Option<String>,
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub include_terminal: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DesktopSessionProvenanceRequest {
    pub session_id: String,
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub node_did: Option<String>,
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub requester_did: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DesktopInterruptRequest {
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub request_doc_id: Option<String>,
    pub request_id: String,
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub node_did: Option<String>,
    /// Only `"userCancelled"` is operator-authentic; the runtime derives every
    /// other cause.
    pub cause: String,
}

/// Stops or pauses the physical job row displayed by the client.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DesktopJobControlRequest {
    pub node_did: String,
    pub tool_call_doc_id: String,
    pub action: gents_protocol::job::JobControlKind,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DesktopProbeMcpServiceRequest {
    pub node_did: String,
    pub service_id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct EventSourceSaveRequest {
    pub document: gents_documents::EventSource,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct EventSourceDeleteRequest {
    pub event_source_id: String,
    pub node_did: String,
}

/// Atomic edits for an existing node, not pack installation; node settings
/// use NodeConfigSaveRequest. Omitted documents stay untouched.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct ConfigComponentsApplyRequest {
    pub document: gents_documents::NodeExportConfig,
}

/// Existing-document edits only; omitted values (including redacted
/// credentials) stay unchanged and all edits commit together.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct ConfigComponentsPatchRequest {
    pub node_did: String,
    pub patches: Vec<ConfigComponentPatch>,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(tag = "collection")]
#[serde(deny_unknown_fields)]
pub enum ConfigComponentPatch {
    Agent {
        id: String,
        #[cfg_attr(
            feature = "typegen",
            ts(
                type = "Partial<Omit<import(\"./Agent.js\").Agent, \"node_did\" | \"agent_did\" | \"creation_nonce\">>"
            )
        )]
        changes: serde_json::Map<String, serde_json::Value>,
    },
    AgentContext {
        id: String,
        #[cfg_attr(
            feature = "typegen",
            ts(
                type = "Partial<Omit<import(\"./AgentContext.js\").AgentContext, \"node_did\" | \"context_id\">>"
            )
        )]
        changes: serde_json::Map<String, serde_json::Value>,
    },
    Compaction {
        id: String,
        #[cfg_attr(
            feature = "typegen",
            ts(
                type = "Partial<Omit<import(\"./CompactionConfig.js\").CompactionConfig, \"node_did\" | \"compaction_id\">>"
            )
        )]
        changes: serde_json::Map<String, serde_json::Value>,
    },
    Tools {
        id: String,
        #[cfg_attr(
            feature = "typegen",
            ts(type = "Partial<Omit<import(\"./Tools.js\").Tools, \"node_did\" | \"tools_id\">>")
        )]
        changes: serde_json::Map<String, serde_json::Value>,
    },
    InferenceProfile {
        id: String,
        #[cfg_attr(
            feature = "typegen",
            ts(
                type = "Partial<Omit<import(\"./InferenceProfile.js\").InferenceProfile, \"node_did\" | \"profile_id\">>"
            )
        )]
        changes: serde_json::Map<String, serde_json::Value>,
    },
    InferenceSampling {
        id: String,
        #[cfg_attr(
            feature = "typegen",
            ts(
                type = "Partial<Omit<import(\"./InferenceSampling.js\").InferenceSampling, \"node_did\" | \"sampling_id\">>"
            )
        )]
        changes: serde_json::Map<String, serde_json::Value>,
    },
    InferenceExecution {
        id: String,
        #[cfg_attr(
            feature = "typegen",
            ts(
                type = "Partial<Omit<import(\"./InferenceExecution.js\").InferenceExecution, \"node_did\" | \"execution_id\">>"
            )
        )]
        changes: serde_json::Map<String, serde_json::Value>,
    },
    InferenceRetryPolicy {
        id: String,
        #[cfg_attr(
            feature = "typegen",
            ts(
                type = "Partial<Omit<import(\"./InferenceRetryPolicy.js\").InferenceRetryPolicy, \"node_did\" | \"retry_policy_id\">>"
            )
        )]
        changes: serde_json::Map<String, serde_json::Value>,
    },
    InferenceBackend {
        id: String,
        #[cfg_attr(
            feature = "typegen",
            ts(
                type = "Partial<Omit<import(\"./InferenceBackend.js\").InferenceBackend, \"node_did\" | \"backend_id\">>"
            )
        )]
        changes: serde_json::Map<String, serde_json::Value>,
    },
    ToolServiceRegistry {
        id: String,
        #[cfg_attr(
            feature = "typegen",
            ts(
                type = "Partial<Omit<import(\"./ToolServiceRegistry.js\").ToolServiceRegistry, \"node_did\" | \"service_id\">>"
            )
        )]
        changes: serde_json::Map<String, serde_json::Value>,
    },
    Task {
        id: String,
        #[cfg_attr(
            feature = "typegen",
            ts(type = "Partial<Omit<import(\"./Task.js\").Task, \"node_did\" | \"task_id\">>")
        )]
        changes: serde_json::Map<String, serde_json::Value>,
    },
    Schedule {
        id: String,
        #[cfg_attr(
            feature = "typegen",
            ts(
                type = "Partial<Omit<import(\"./Schedule.js\").Schedule, \"node_did\" | \"schedule_id\">>"
            )
        )]
        changes: serde_json::Map<String, serde_json::Value>,
    },
    Trigger {
        id: String,
        #[cfg_attr(
            feature = "typegen",
            ts(
                type = "Partial<Omit<import(\"./Trigger.js\").Trigger, \"node_did\" | \"trigger_id\">>"
            )
        )]
        changes: serde_json::Map<String, serde_json::Value>,
    },
    EventSource {
        id: String,
        #[cfg_attr(
            feature = "typegen",
            ts(
                type = "Partial<Omit<import(\"./EventSource.js\").EventSource, \"node_did\" | \"event_source_id\">>"
            )
        )]
        changes: serde_json::Map<String, serde_json::Value>,
    },
}

impl ConfigComponentPatch {
    pub(crate) fn into_patch(
        self,
    ) -> (
        gents_documents::patch::SelfConfigTarget,
        String,
        gents_documents::patch::SelfConfigPatch,
    ) {
        use gents_documents::patch::SelfConfigTarget;
        let (target, id, changes) = match self {
            Self::Agent { id, changes } => (SelfConfigTarget::Agent, id, changes),
            Self::AgentContext { id, changes } => (SelfConfigTarget::AgentContext, id, changes),
            Self::Compaction { id, changes } => (SelfConfigTarget::Compaction, id, changes),
            Self::Tools { id, changes } => (SelfConfigTarget::Tools, id, changes),
            Self::InferenceProfile { id, changes } => {
                (SelfConfigTarget::InferenceProfile, id, changes)
            }
            Self::InferenceSampling { id, changes } => {
                (SelfConfigTarget::InferenceSampling, id, changes)
            }
            Self::InferenceExecution { id, changes } => {
                (SelfConfigTarget::InferenceExecution, id, changes)
            }
            Self::InferenceRetryPolicy { id, changes } => {
                (SelfConfigTarget::InferenceRetryPolicy, id, changes)
            }
            Self::InferenceBackend { id, changes } => {
                (SelfConfigTarget::InferenceBackend, id, changes)
            }
            Self::ToolServiceRegistry { id, changes } => {
                (SelfConfigTarget::ToolServiceRegistry, id, changes)
            }
            Self::Task { id, changes } => (SelfConfigTarget::Task, id, changes),
            Self::Schedule { id, changes } => (SelfConfigTarget::Schedule, id, changes),
            Self::Trigger { id, changes } => (SelfConfigTarget::Trigger, id, changes),
            Self::EventSource { id, changes } => (SelfConfigTarget::EventSource, id, changes),
        };
        (
            target,
            id,
            changes
                .into_iter()
                .map(|(field, value)| (field, Some(value)))
                .collect(),
        )
    }
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct PendingMessageEditRequest {
    pub request_doc_id: String,
    pub content: String,
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub authored_input: Option<
        gents_protocol::request_input::AuthoredRequestInput<
            gents_protocol::request_input::RequestAttachment,
        >,
    >,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct PendingQueueEditRequest {
    pub node_did: String,
    pub session_id: String,
    pub expected_request_doc_ids: Vec<String>,
    pub selected_request_doc_ids: Vec<String>,
    pub messages: Vec<PendingMessageEditRequest>,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PendingMessageSteerRequest {
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub expected_turn_doc_id: Option<String>,
    /// Caller-selected promoted-input identity, known before the native write.
    /// This does not identify or replay the queue-edit command.
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub request_id: Option<String>,
    pub node_did: String,
    pub session_id: String,
    pub expected_request_doc_ids: Vec<String>,
    pub request_doc_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct PendingQueueEditResult {
    pub request_doc_ids: Vec<String>,
    pub request_ids: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentModelSelectionRequest {
    pub node_did: String,
    pub agent_did: String,
    pub backend_id: String,
    pub model_name: String,
    pub reasoning_effort: Option<gents_documents::inference_defaults::ReasoningEffort>,
    pub service_tier: Option<gents_inference::resolved::ServiceTier>,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DesktopBackgroundToolRequest {
    pub node_did: String,
    pub session_id: String,
    pub request_id: String,
    pub tool_call_id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionHistoryRequest {
    pub node_did: String,
    #[serde(default)]
    pub visibility: gents_protocol::session::SessionArchiveVisibility,
    pub query: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionHistoryPage {
    pub sessions: Vec<super::SessionSummary>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionLiveDeltaRequest {
    pub session_id: String,
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub node_did: Option<String>,
    pub request_id: String,
    pub base_live_cursor: String,
    pub base_content_byte_len: usize,
    pub base_content_hash: String,
    pub base_reasoning_byte_len: usize,
    pub base_reasoning_hash: String,
}

impl SessionLiveDeltaRequest {
    pub fn base(&self) -> crate::snapshot::LiveDeltaBase<'_> {
        crate::snapshot::LiveDeltaBase {
            cursor: &self.base_live_cursor,
            content_byte_len: self.base_content_byte_len,
            content_hash: &self.base_content_hash,
            reasoning_byte_len: self.base_reasoning_byte_len,
            reasoning_hash: &self.base_reasoning_hash,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionContextDetailsRequest {
    pub node_did: String,
    pub session_id: String,
    pub request_id: String,
    pub call_id: String,
}

/// Recover the shared home of the runtime `node_did` on this device.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HomeRecoveryRequest {
    pub node_did: String,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RuntimeAccessDecisionRequest {
    pub node_did: String,
    pub request_id: String,
    pub decision: gents_protocol::client_access::ClientAccessDecision,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ManagedServerReachRequest {
    /// One of this computer's offered addresses, or `None` for this computer only.
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub address: Option<String>,
}
