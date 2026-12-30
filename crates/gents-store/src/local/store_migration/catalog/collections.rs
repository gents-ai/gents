use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollectionDisposition {
    Durable,
    EphemeralDrop,
    ReindexableDrop,
    RetiredDrop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollectionBinding {
    pub disposition: CollectionDisposition,
    pub tier: u64,
    pub resource: Option<&'static str>,
}

macro_rules! define_collections {
    ($($variant:ident => $sdl:literal $(| $alias:literal)*, $disp:ident, $tier:literal, $res:expr;)*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum Collection {
            $($variant,)*
        }

        pub fn collection_binding(collection: Collection) -> CollectionBinding {
            match collection {
                $(
                    Collection::$variant => CollectionBinding {
                        disposition: CollectionDisposition::$disp,
                        tier: $tier,
                        resource: $res,
                    },
                )*
            }
        }

        impl Collection {
            pub fn from_sdl_name(name: &str) -> Option<Self> {
                match name {
                    $($sdl $(| $alias)* => Some(Self::$variant),)*
                    _ => None,
                }
            }

            pub fn sdl_name(self) -> &'static str {
                match self {
                    $(Self::$variant => $sdl,)*
                }
            }
        }
    };
}

define_collections! {
    AccountDeviceGroup => "AccountDeviceGroup", Durable, 0, Some("device_groups");
    IsolatedWorkspace => "IsolatedWorkspace", Durable, 2, Some("workspaces");
    Network => "Network", Durable, 1, Some("enrollment_records");
    Node => "Node", Durable, 0, Some("nodes");
    SourceWorkspace => "SourceWorkspace", Durable, 0, Some("source_workspaces");
    Agent => "Agent", Durable, 1, Some("agents");
    AgentContext => "AgentContext", Durable, 1, Some("configuration");
    AgentTarget => "AgentTarget", Durable, 1, Some("configuration");
    BackendCredential => "BackendCredential", Durable, 1, Some("secret_configuration");
    Callback => "Callback", Durable, 1, Some("configuration");
    CallbackBinding => "CallbackBinding", Durable, 1, Some("configuration");
    CallbackModule => "CallbackModule", Durable, 1, Some("configuration");
    CertifiedAssignmentState => "CertifiedAssignmentState", Durable, 1, Some("configuration");
    ClientAuthoredSubmission => "ClientAuthoredSubmission", EphemeralDrop, 1, Some("journals");
    ClientOutboxSequence => "ClientOutboxSequence", EphemeralDrop, 1, Some("journals");
    ClientRuntimeAccessRequest => "ClientRuntimeAccessRequest", EphemeralDrop, 1, Some("operations");
    CompactionConfig => "CompactionConfig", Durable, 1, Some("configuration");
    DataPlanePairingDesired => "DataPlanePairingDesired", Durable, 1, Some("application_pairings");
    DatastoreToolSurface => "DatastoreToolSurface", Durable, 1, Some("configuration");
    DefaultAgentSelection => "DefaultAgentSelection", Durable, 1, Some("default_agent_selections");
    EnrollmentOperatorNonce => "EnrollmentOperatorNonce", EphemeralDrop, 1, Some("operations");
    EnrollmentRenewalIntent => "EnrollmentRenewalIntent", Durable, 1, Some("enrollment_records");
    EnrollmentRenewalOffer => "EnrollmentRenewalOffer", Durable, 1, Some("enrollment_records");
    EnrollmentRenewalPolicy => "EnrollmentRenewalPolicy", Durable, 1, Some("operations");
    EvalDefinition => "EvalDefinition", Durable, 1, Some("configuration");
    EvalRun => "EvalRun", Durable, 1, Some("operations");
    EvalTrial => "EvalTrial", Durable, 1, Some("operations");
    EvalVerdict => "EvalVerdict", Durable, 1, Some("operations");
    EventSource => "EventSource", Durable, 1, Some("configuration");
    EventSourceCursor => "EventSourceCursor", Durable, 1, Some("configuration");
    FileInventoryProgress => "FileInventoryProgress", EphemeralDrop, 1, Some("file_images");
    FileInventoryReply => "FileInventoryReply", EphemeralDrop, 1, Some("file_images");
    FileInventoryRequest => "FileInventoryRequest", Durable, 1, Some("configuration");
    InferenceBackend => "InferenceBackend", Durable, 1, Some("secret_configuration");
    InferenceBackendMetadata => "InferenceBackendMetadata", Durable, 1, Some("shared_inference_backends");
    InferenceExecution => "InferenceExecution", Durable, 1, Some("configuration");
    InferenceProfile => "InferenceProfile", Durable, 1, Some("configuration");
    InferenceRetryPolicy => "InferenceRetryPolicy", Durable, 1, Some("configuration");
    InferenceSampling => "InferenceSampling", Durable, 1, Some("configuration");
    NetworkAdminPin => "NetworkAdminPin", Durable, 1, Some("operations");
    NetworkAuthorizationRevision => "NetworkAuthorizationRevision", Durable, 1, Some("enrollment_records");
    NetworkEnrollmentDecision => "NetworkEnrollmentDecision", Durable, 1, Some("enrollment_records");
    NetworkEnrollmentGrant => "NetworkEnrollmentGrant", Durable, 1, Some("operations");
    NetworkEnrollmentRequest => "NetworkEnrollmentRequest", Durable, 1, Some("enrollment_records");
    NetworkEnrollmentRouteReceipt => "NetworkEnrollmentRouteReceipt", Durable, 1, Some("enrollment_records");
    NodeDirectoryEntry => "NodeDirectoryEntry", Durable, 1, Some("scoped_discovery");
    NodeReadiness => "NodeReadiness", EphemeralDrop, 1, Some("operations");
    NodeRuntime => "NodeRuntime", EphemeralDrop, 1, Some("operations");
    OauthCredential => "OAuthCredential" | "OauthCredential", Durable, 1, Some("secret_configuration");
    OptimizationJob => "OptimizationJob", Durable, 1, Some("operations");
    PackInstallation => "PackInstallation", Durable, 1, Some("configuration");
    Page => "Page", Durable, 1, Some("configuration");
    PeerPairingApplied => "PeerPairingApplied", Durable, 1, Some("pairing_observations");
    PeerPairingDesired => "PeerPairingDesired", Durable, 1, Some("pairing_observations");
    PeerRegistry => "PeerRegistry", Durable, 1, Some("discovery");
    PendingChatSubmission => "PendingChatSubmission", EphemeralDrop, 1, Some("journals");
    ProjectionAcpBinding => "ProjectionAcpBinding", Durable, 1, Some("configuration");
    RepositoryPlacement => "RepositoryPlacement", Durable, 1, Some("configuration");
    Schedule => "Schedule", Durable, 1, Some("configuration");
    Skill => "Skill", Durable, 1, Some("configuration");
    Task => "Task", Durable, 1, Some("configuration");
    Tenant => "Tenant", Durable, 1, Some("tenants");
    ToolServiceHealthState => "ToolServiceHealthState", EphemeralDrop, 1, Some("operations");
    ToolServiceRegistry => "ToolServiceRegistry", Durable, 1, Some("configuration");
    Tools => "Tools", Durable, 1, Some("configuration");
    Trigger => "Trigger", Durable, 1, Some("configuration");
    VoiceDictionary => "VoiceDictionary", Durable, 1, Some("configuration");
    VoiceProfile => "VoiceProfile", Durable, 1, Some("configuration");
    WorkspacePlacement => "WorkspacePlacement", Durable, 1, Some("workspace_children");
    WorkspaceRoot => "WorkspaceRoot", Durable, 1, Some("workspace_roots");
    AgentMemoryAlias => "AgentMemoryAlias", Durable, 2, Some("agent_memory");
    AgentMemoryAliasGuard => "AgentMemoryAliasGuard", Durable, 2, Some("agent_memory");
    AgentMemoryAttempt => "AgentMemoryAttempt", Durable, 2, Some("agent_memory");
    AgentMemoryOutcome => "AgentMemoryOutcome", Durable, 2, Some("agent_memory");
    AgentMemoryProblem => "AgentMemoryProblem", Durable, 2, Some("agent_memory");
    AgentSession => "AgentSession", Durable, 2, Some("sessions");
    CallbackInvocation => "CallbackInvocation", Durable, 2, Some("agent_children");
    CallbackResult => "CallbackResult", Durable, 2, Some("agent_children");
    EventGroupState => "EventGroupState", Durable, 2, Some("agent_children");
    ExternalImportCursor => "ExternalImportCursor", Durable, 2, Some("agent_children");
    InferenceBackendObservation => "InferenceBackendObservation", ReindexableDrop, 2, Some("configuration");
    PackSecret => "PackSecret", Durable, 2, Some("tenant_secret_configuration");
    SourceFile => "SourceFile", Durable, 2, Some("source_files");
    TenantRegistration => "TenantRegistration", Durable, 2, Some("tenant_registrations");
    AgentSessionGoalControl => "AgentSessionGoalControl", Durable, 3, Some("goal_controls");
    AgentSessionInputEdit => "AgentSessionInputEdit", Durable, 3, Some("goal_controls");
    AgentSessionInterrupt => "AgentSessionInterrupt", Durable, 3, Some("session_interrupts");
    Attachment => "Attachment", Durable, 3, Some("children");
    GoalCreationClaim => "GoalCreationClaim", EphemeralDrop, 3, Some("children");
    RenderedRequestBlock => "RenderedRequestBlock", Durable, 3, Some("children");
    SessionAccessGrant => "SessionAccessGrant", Durable, 3, Some("session_access_grants");
    SessionSearchChunk => "SessionSearchChunk", ReindexableDrop, 3, Some("children");
    AgentRequest => "AgentRequest", Durable, 4, Some("delivered_requests");
    AgentToolCall => "AgentToolCall", Durable, 4, Some("children");
    AgentMemory => "AgentMemory", Durable, 5, Some("agent_memory_facts");
    AgentMessage => "AgentMessage", Durable, 5, Some("children");
    AgentOutputSegment => "AgentOutputSegment", Durable, 5, Some("children");
    AgentRequestBackendWait => "AgentRequestBackendWait", EphemeralDrop, 5, Some("children");
    AgentRequestRetryBudget => "AgentRequestRetryBudget", Durable, 5, Some("request_retry_budgets");
    AgentSessionGoalReceipt => "AgentSessionGoalReceipt", Durable, 5, Some("goal_receipts");
    AgentToolControl => "AgentToolControl", Durable, 5, Some("children");
    CommandTaskRun => "CommandTaskRun", Durable, 5, Some("command_task_runs");
    CompactionEntry => "CompactionEntry", Durable, 5, Some("children");
    FireOutcome => "FireOutcome", Durable, 5, Some("children");
    Goal => "Goal", Durable, 5, Some("children");
    GoalObservation => "GoalObservation", Durable, 5, Some("children");
    InferenceCall => "InferenceCall", Durable, 5, Some("children");
    ProviderContextReduction => "ProviderContextReduction", Durable, 5, Some("children");
    PruneEntry => "PruneEntry", Durable, 5, Some("children");
    RenderedRequest => "RenderedRequest", Durable, 5, Some("children");
    SourceReceipt => "SourceReceipt", Durable, 5, Some("source_receipts");
    ToolFileChange => "ToolFileChange", Durable, 5, Some("file_images");
    ToolFileContent => "ToolFileContent", Durable, 5, Some("file_images");
    TriggerFire => "TriggerFire", Durable, 5, Some("children");
    WorkspaceBinding => "WorkspaceBinding", Durable, 5, Some("workspace_children");
    WorkspaceReceipt => "WorkspaceReceipt", Durable, 5, Some("workspace_children");
    AgentToolControlClaim => "AgentToolControlClaim", EphemeralDrop, 6, Some("children");
    GoalStopPolicy => "GoalStopPolicy", Durable, 6, Some("goal_policies");
    OwedDelivery => "OwedDelivery", Durable, 6, Some("owed_deliveries");
    ToolFileInventory => "ToolFileInventory", ReindexableDrop, 6, Some("file_images");
    Question => "Question", Durable, 0, Some("questions");
    QuestionAnswer => "QuestionAnswer", Durable, 5, Some("question_answers");
    MailboxItem => "MailboxItem", RetiredDrop, 0, None;
}

pub fn collection_disposition(collection: Collection) -> CollectionDisposition {
    collection_binding(collection).disposition
}

pub fn collection_tier(collection: Collection) -> u64 {
    collection_binding(collection).tier
}
