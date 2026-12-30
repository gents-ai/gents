import Proofs.Store.Identity.ConfigurationAdmission
import Proofs.Conformance.Family

namespace Identity.ConfigurationAdmission

deriving instance Lean.ToJson for NodeState, Subject, Tier, Author, Admission, Row,
  ObservationFault, CursorConsumerScope, CursorScopeInput, CursorScope

attribute [conformance_function] admit observationFault

/-- Every collection the runtime admits rows of. -/
private def collections : List String :=
  ["DefaultAgentSelection", "Agent", "AgentContext", "CompactionConfig", "Tools", "AgentTarget",
   "Skill", "DatastoreToolSurface", "InferenceProfile", "InferenceSampling",
   "InferenceExecution", "InferenceRetryPolicy", "InferenceBackendMetadata", "Task", "Schedule",
   "Trigger", "EventSource", "EventSourceCursor", "ToolServiceRegistry",
   "InferenceBackendObservation", "CertifiedAssignmentState", "TenantRegistration",
   "OAuthCredential"]

@[conformance_family]
def classification : Conformance.Family Row Subject where
  inputs := collections.flatMap fun collection =>
    [false, true].flatMap fun command => [false, true].flatMap fun hooks =>
      [false, true].map fun filed => ⟨collection, command, hooks, filed⟩
  model := subjectOf

@[conformance_family]
def cursorScope : Conformance.Family CursorScopeInput CursorScope where
  inputs :=
    [false, true].flatMap fun ownerMatchesNode =>
      [false, true].flatMap fun sourceCollectionNonEmpty =>
        [.invalid, .node, .tenant].flatMap fun consumer =>
          [false, true].map fun cursorKeyMatches =>
            ⟨ownerMatchesNode, sourceCollectionNonEmpty, consumer, cursorKeyMatches⟩
  model := classifyCursorScope

end Identity.ConfigurationAdmission
