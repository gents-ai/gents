use serde::{Deserialize, Serialize};

use super::Collection;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayPhase {
    Phase1Immutable,
    Phase2Mutable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FkEdge {
    pub source: Collection,
    pub field: &'static str,
    pub target: Collection,
    pub phase: ReplayPhase,
    pub acp_parent: bool,
}

const fn acp(source: Collection, field: &'static str, target: Collection) -> FkEdge {
    FkEdge {
        source,
        field,
        target,
        phase: ReplayPhase::Phase1Immutable,
        acp_parent: true,
    }
}

const fn p1(source: Collection, field: &'static str, target: Collection) -> FkEdge {
    FkEdge {
        source,
        field,
        target,
        phase: ReplayPhase::Phase1Immutable,
        acp_parent: false,
    }
}

const fn p2(source: Collection, field: &'static str, target: Collection) -> FkEdge {
    FkEdge {
        source,
        field,
        target,
        phase: ReplayPhase::Phase2Mutable,
        acp_parent: false,
    }
}

use Collection as C;

pub const FK_EDGES: &[FkEdge] = &[
    acp(C::BackendCredential, "_nodeID", C::Node),
    p2(C::EnrollmentRenewalPolicy, "node_doc_id", C::Node),
    acp(C::InferenceBackend, "_nodeID", C::Node),
    acp(C::InferenceBackendMetadata, "_nodeID", C::Node),
    p2(C::NetworkAdminPin, "node_doc_id", C::Node),
    p2(C::NetworkEnrollmentGrant, "node_doc_id", C::Node),
    acp(C::OauthCredential, "_nodeID", C::Node),
    p2(C::PeerPairingApplied, "node_doc_id", C::Node),
    p2(C::PeerPairingDesired, "node_doc_id", C::Node),
    acp(C::Tenant, "_nodeID", C::Node),
    p1(C::WorkspaceRoot, "node_doc_id", C::Node),
    acp(C::AgentMemoryAlias, "_agentID", C::Agent),
    acp(C::AgentMemoryAliasGuard, "_agentID", C::Agent),
    acp(C::AgentMemoryAttempt, "_agentID", C::Agent),
    acp(C::AgentMemoryOutcome, "_agentID", C::Agent),
    acp(C::AgentMemoryProblem, "_agentID", C::Agent),
    acp(C::AgentSession, "_agentID", C::Agent),
    acp(C::CallbackInvocation, "_agentID", C::Agent),
    acp(C::CallbackResult, "_agentID", C::Agent),
    acp(C::EventGroupState, "_agentID", C::Agent),
    acp(C::ExternalImportCursor, "_agentID", C::Agent),
    acp(C::PackSecret, "_owning_tenantID", C::Tenant),
    acp(C::SourceFile, "_workspaceID", C::SourceWorkspace),
    acp(C::TenantRegistration, "_nodeID", C::Node),
    p1(C::TenantRegistration, "tenant_doc_id", C::Tenant),
    acp(
        C::AgentSessionGoalControl,
        "_filed_underID",
        C::AgentSession,
    ),
    p1(
        C::AgentSessionGoalControl,
        "session_doc_id",
        C::AgentSession,
    ),
    acp(C::AgentSessionInputEdit, "_filed_underID", C::AgentSession),
    acp(C::AgentSessionInterrupt, "_filed_underID", C::AgentSession),
    p1(C::AgentSessionInterrupt, "session_doc_id", C::AgentSession),
    acp(C::Attachment, "_filed_underID", C::AgentSession),
    p1(C::Attachment, "session_doc_id", C::AgentSession),
    acp(C::RenderedRequestBlock, "_filed_underID", C::AgentSession),
    p1(C::RenderedRequestBlock, "session_doc_id", C::AgentSession),
    acp(C::SessionAccessGrant, "_filed_underID", C::AgentSession),
    p1(C::SessionAccessGrant, "session_doc_id", C::AgentSession),
    acp(C::AgentRequest, "_filed_underID", C::AgentSession),
    p1(C::AgentRequest, "session_doc_id", C::AgentSession),
    p1(C::AgentRequest, "agent_doc_id", C::Agent),
    p1(
        C::AgentRequest,
        "retry_parent_request_doc_id",
        C::AgentRequest,
    ),
    p2(
        C::AgentRequest,
        "superseded_by_request_doc_id",
        C::AgentRequest,
    ),
    p1(C::AgentRequest, "caused_by_trigger_doc_id", C::Trigger),
    p1(
        C::AgentRequest,
        "caused_by_parent_request_doc_id",
        C::AgentRequest,
    ),
    p1(
        C::AgentRequest,
        "caused_by_parent_tool_call_doc_id",
        C::AgentToolCall,
    ),
    acp(C::AgentToolCall, "_filed_underID", C::AgentSession),
    p1(C::AgentToolCall, "request_doc_id", C::AgentRequest),
    p1(C::AgentToolCall, "session_doc_id", C::AgentSession),
    p1(
        C::AgentToolCall,
        "spawned_by_tool_call_doc_id",
        C::AgentToolCall,
    ),
    p1(
        C::AgentToolCall,
        "plugin_parent_tool_call_doc_id",
        C::AgentToolCall,
    ),
    acp(C::AgentMemory, "_agentID", C::Agent),
    p1(C::AgentMemory, "session_doc_id", C::AgentSession),
    acp(C::AgentMessage, "_filed_underID", C::AgentSession),
    p1(C::AgentMessage, "session_doc_id", C::AgentSession),
    p1(C::AgentMessage, "request_doc_id", C::AgentRequest),
    acp(C::AgentOutputSegment, "_filed_underID", C::AgentSession),
    p1(C::AgentOutputSegment, "session_doc_id", C::AgentSession),
    p1(C::AgentOutputSegment, "request_doc_id", C::AgentRequest),
    acp(C::AgentRequestRetryBudget, "_requestID", C::AgentRequest),
    p1(
        C::AgentRequestRetryBudget,
        "request_doc_id",
        C::AgentRequest,
    ),
    acp(
        C::AgentSessionGoalReceipt,
        "_controlID",
        C::AgentSessionGoalControl,
    ),
    p1(
        C::AgentSessionGoalReceipt,
        "command_doc_id",
        C::AgentSessionGoalControl,
    ),
    acp(C::AgentToolControl, "_filed_underID", C::AgentSession),
    p1(C::AgentToolControl, "session_doc_id", C::AgentSession),
    p1(C::AgentToolControl, "request_doc_id", C::AgentRequest),
    p1(C::AgentToolControl, "tool_call_doc_id", C::AgentToolCall),
    acp(C::CommandTaskRun, "_nodeID", C::Node),
    p1(C::CommandTaskRun, "task_doc_id", C::Task),
    acp(C::CompactionEntry, "_filed_underID", C::AgentSession),
    p1(C::CompactionEntry, "request_doc_id", C::AgentRequest),
    acp(C::FireOutcome, "_filed_underID", C::AgentSession),
    acp(C::Goal, "_filed_underID", C::AgentSession),
    p1(C::Goal, "session_doc_id", C::AgentSession),
    p2(C::Goal, "assignment_root_request_doc_id", C::AgentRequest),
    acp(C::GoalObservation, "_filed_underID", C::AgentSession),
    p1(C::GoalObservation, "session_doc_id", C::AgentSession),
    acp(C::InferenceCall, "_filed_underID", C::AgentSession),
    p1(C::InferenceCall, "request_doc_id", C::AgentRequest),
    acp(
        C::ProviderContextReduction,
        "_filed_underID",
        C::AgentSession,
    ),
    p1(
        C::ProviderContextReduction,
        "session_doc_id",
        C::AgentSession,
    ),
    p1(
        C::ProviderContextReduction,
        "request_doc_id",
        C::AgentRequest,
    ),
    acp(C::PruneEntry, "_filed_underID", C::AgentSession),
    p1(C::PruneEntry, "request_doc_id", C::AgentRequest),
    acp(C::RenderedRequest, "_filed_underID", C::AgentSession),
    p1(C::RenderedRequest, "request_doc_id", C::AgentRequest),
    p1(C::RenderedRequest, "session_doc_id", C::AgentSession),
    acp(C::SourceReceipt, "_nodeID", C::Node),
    p1(C::SourceReceipt, "_workspaceID", C::SourceWorkspace),
    p1(C::ToolFileChange, "tool_call_doc_id", C::AgentToolCall),
    p1(C::ToolFileChange, "request_doc_id", C::AgentRequest),
    p1(C::ToolFileContent, "tool_call_doc_id", C::AgentToolCall),
    acp(C::TriggerFire, "_filed_underID", C::AgentSession),
    p1(
        C::WorkspaceBinding,
        "workspace_doc_id",
        C::IsolatedWorkspace,
    ),
    p1(C::WorkspaceBinding, "request_doc_id", C::AgentRequest),
    p1(
        C::WorkspaceReceipt,
        "produced_by_request_doc_id",
        C::AgentRequest,
    ),
    p1(C::GoalStopPolicy, "goal_doc_id", C::Goal),
    acp(C::GoalStopPolicy, "_agentID", C::Agent),
    p1(C::GoalStopPolicy, "session_doc_id", C::AgentSession),
    acp(C::OwedDelivery, "_nodeID", C::Node),
    acp(C::QuestionAnswer, "_questionID", C::Question),
    p1(C::QuestionAnswer, "question_doc_id", C::Question),
    p1(C::QuestionAnswer, "reply_request_doc_id", C::AgentRequest),
];

pub fn edges_for_collection(collection: Collection) -> impl Iterator<Item = &'static FkEdge> {
    FK_EDGES
        .iter()
        .filter(move |edge| edge.source == collection)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldReferenceKind {
    StrictDocId(Collection),
    RequestOrImportCoord,
    SegmentRequestOrForkOrImport,
    ProvenanceDocId(Collection),
    LogicalId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldReferenceResolution {
    Remap,
    PreserveVerbatim,
    RefuseUnresolved,
    RefuseWrongCollection,
}

pub fn is_import_coord(value: &str) -> bool {
    value.starts_with("import:")
}

pub fn field_reference_kind(collection: Collection, field: &str) -> FieldReferenceKind {
    match (collection, field) {
        (Collection::SourceReceipt, "_workspaceID" | "workspace") => {
            FieldReferenceKind::ProvenanceDocId(Collection::SourceWorkspace)
        }
        (Collection::InferenceCall, "request_doc_id") => FieldReferenceKind::RequestOrImportCoord,
        (Collection::AgentOutputSegment, "request_doc_id") => {
            FieldReferenceKind::SegmentRequestOrForkOrImport
        }
        _ => match FK_EDGES
            .iter()
            .find(|edge| edge.source == collection && edge.field == field)
        {
            Some(edge) => FieldReferenceKind::StrictDocId(edge.target),
            None => FieldReferenceKind::LogicalId,
        },
    }
}

pub fn resolve_field_reference(
    collection: Collection,
    field: &str,
    value: &str,
    mapped_collection: Option<Collection>,
) -> FieldReferenceResolution {
    match field_reference_kind(collection, field) {
        FieldReferenceKind::LogicalId => FieldReferenceResolution::PreserveVerbatim,
        FieldReferenceKind::StrictDocId(expected) => match mapped_collection {
            Some(actual) if actual == expected => FieldReferenceResolution::Remap,
            Some(_) => FieldReferenceResolution::RefuseWrongCollection,
            None => FieldReferenceResolution::RefuseUnresolved,
        },
        FieldReferenceKind::RequestOrImportCoord => {
            if is_import_coord(value) {
                FieldReferenceResolution::PreserveVerbatim
            } else {
                match mapped_collection {
                    Some(Collection::AgentRequest) => FieldReferenceResolution::Remap,
                    Some(_) => FieldReferenceResolution::RefuseWrongCollection,
                    None => FieldReferenceResolution::RefuseUnresolved,
                }
            }
        }
        FieldReferenceKind::SegmentRequestOrForkOrImport => {
            if is_import_coord(value) {
                FieldReferenceResolution::PreserveVerbatim
            } else {
                match mapped_collection {
                    Some(Collection::AgentRequest | Collection::AgentOutputSegment) => {
                        FieldReferenceResolution::Remap
                    }
                    Some(_) => FieldReferenceResolution::RefuseWrongCollection,
                    None => FieldReferenceResolution::RefuseUnresolved,
                }
            }
        }
        FieldReferenceKind::ProvenanceDocId(expected) => match mapped_collection {
            Some(actual) if actual == expected => FieldReferenceResolution::Remap,
            Some(_) => FieldReferenceResolution::RefuseWrongCollection,
            None => FieldReferenceResolution::PreserveVerbatim,
        },
    }
}
