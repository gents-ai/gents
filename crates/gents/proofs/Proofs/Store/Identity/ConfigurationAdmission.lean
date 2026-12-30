/-!
# Which configuration rows a Node's runtime uses

The runtime loads every configuration row that names its Node. Naming a Node
is a field anyone who may create documents can write, so a row counts only by
the document owner DefraDB records for it. The decision comes before the row is
decoded: a refused row is never read further, so its contents cannot stop the
runtime.

External premise (defradb.rs `query::owners`): the observed document owner is
the authenticated creator, never an authored field.

External premise (remote HTTP client read path): `retain_served_configuration`
only runs on the embedded serving runtime; remote HTTP GraphQL clients receive
documents already filtered by the serving host's ACP and never act as the
Node's configuration admission boundary.
-/

namespace Identity.ConfigurationAdmission

/-- What the row configures. `agentCatalog` is an Agent or the default Agent
selection; `hostCommand` is a Task that runs a command or hooks on the host;
`nodeRecord` is what the Node itself observed, accepted or was entrusted with:
an accepted placement position, a registered tenant, a signed-in account, or
the observation of a backend somebody else wrote. -/
inductive Subject where
  | nodeRecord
  | agentCatalog
  | configuration
  | hostCommand
  deriving DecidableEq, Repr

/-- Where the row is filed. A tenant is `registeredTenant` only through a
registration owned by the Node or one of its administrators. -/
inductive Tier where
  | node
  | registeredTenant
  | unknownTenant
  deriving DecidableEq, Repr

/-- The standing of the row's document owner. An `agent` is one whose own Agent
row is admitted in the same tier; a `tenantManager` holds `update` on the row's
Tenant document. -/
inductive Author where
  | unknown
  | node
  | nodeAdministrator
  | tenantManager
  | agent
  | unrelated
  deriving DecidableEq, Repr

/-- Whether the Node document is resolved and registered, pending its owner
registration, or unresolved (absent, ambiguous, unowned, or anonymous). Only a
`resolved` Node can verify administrators, tenant managers or Agents; while
`pending` or `unresolved`, admission fails closed to Node-owned rows at the
`.node` tier, never unfiltered. -/
inductive NodeState where
  | resolved
  | pending
  | unresolved
  deriving DecidableEq, Repr

/-- `contained` rows are used, but one that cannot be decoded is left out
alone. An undecodable `trusted` row fails the load, so the administrator's own
mistake is reported instead of being half applied. -/
inductive Admission where
  | refused
  | contained
  | trusted
  deriving DecidableEq, Repr

def admit (nodeState : NodeState) (subject : Subject) (tier : Tier) (author : Author) :
    Admission :=
  match nodeState, tier, author with
  | _, .unknownTenant, _ => .refused
  | .resolved, _, .node => .trusted
  | .resolved, _, .nodeAdministrator => .trusted
  | .resolved, .registeredTenant, .tenantManager => .contained
  | .resolved, _, .agent => if subject = .configuration then .contained else .refused
  | .pending, .node, .node => .trusted
  | .unresolved, .node, .node => .trusted
  | _, _, _ => .refused

/-- What decides the subject of a row. `command` and `hooks` tell whether a
Task names one. `filedWithBackend` tells whether an observation names an
admitted backend its own author wrote. -/
structure Row where
  collection : String
  command : Bool
  hooks : Bool
  filedWithBackend : Bool
  deriving DecidableEq, Repr

/-- Decision: a backend and its empty observation are filed together by the
backend's author, and the Node only updates that observation, so an Agent that
may write a backend may also own the backend's observation. An observation of
any other backend is the Node's record: otherwise an Agent could report the
health and the models of a backend it did not configure. -/
def subjectOf (row : Row) : Subject :=
  if row.collection = "Agent" ∨ row.collection = "DefaultAgentSelection" then .agentCatalog
  else if row.collection = "CertifiedAssignmentState" ∨ row.collection = "TenantRegistration"
      ∨ row.collection = "OAuthCredential" then .nodeRecord
  else if row.collection = "InferenceBackendObservation" then
    if row.filedWithBackend then .configuration else .nodeRecord
  else if row.collection = "Task" ∧ (row.command ∨ row.hooks) then .hostCommand
  else .configuration

theorem an_agent_reports_only_on_its_own_backend (nodeState : NodeState)
    (command hooks : Bool) (tier : Tier) :
    admit nodeState (subjectOf ⟨"InferenceBackendObservation", command, hooks, false⟩) tier .agent =
      .refused := by
  cases nodeState <;> cases tier <;> simp [subjectOf, admit]

/-- An account is used only when the Node or its administrator stored it, so
nobody else's row can become the account a backend resolves to. -/
theorem only_the_node_side_stores_an_account (nodeState : NodeState)
    (command hooks filed : Bool) (author : Author)
    (h : admit nodeState (subjectOf ⟨"OAuthCredential", command, hooks, filed⟩) .node author ≠
      .refused) :
    author = .node ∨ author = .nodeAdministrator := by
  cases nodeState <;> cases author <;> simp_all [subjectOf, admit]

/-- What an observation that does not bind its backend, or cannot be decoded,
costs the load. -/
inductive ObservationFault where
  | failLoad
  | leaveObservation
  | leaveBackend
  deriving DecidableEq, Repr

/-- A `contained` observation is left out alone and its backend is kept; one of
the Node beside a `contained` backend costs that backend; between two `trusted`
rows it fails the load. -/
def observationFault (observationContained backendContained : Bool) : ObservationFault :=
  if observationContained then .leaveObservation
  else if backendContained then .leaveBackend
  else .failLoad

theorem only_two_trusted_rows_fail_the_load (observationContained backendContained : Bool)
    (h : observationFault observationContained backendContained = .failLoad) :
    observationContained = false ∧ backendContained = false := by
  cases observationContained <;> cases backendContained <;> simp_all [observationFault]

theorem an_unknown_tenant_is_refused (nodeState : NodeState) (subject : Subject) (author : Author) :
    admit nodeState subject .unknownTenant author = .refused := by
  cases nodeState <;> cases author <;> rfl

theorem an_unrelated_author_is_refused (nodeState : NodeState) (subject : Subject) (tier : Tier) :
    admit nodeState subject tier .unrelated = .refused := by
  cases nodeState <;> cases tier <;> rfl

theorem an_unowned_row_is_refused (nodeState : NodeState) (subject : Subject) (tier : Tier) :
    admit nodeState subject tier .unknown = .refused := by
  cases nodeState <;> cases tier <;> rfl

theorem a_tenant_manager_configures_only_its_tenant (nodeState : NodeState) (subject : Subject) :
    admit nodeState subject .node .tenantManager = .refused := by
  cases nodeState <;> rfl

theorem an_agent_writes_only_configuration (nodeState : NodeState) (subject : Subject) (tier : Tier)
    (h : admit nodeState subject tier .agent ≠ .refused) : subject = .configuration := by
  cases nodeState <;> cases subject <;> cases tier <;> simp_all [admit]

/-- Only a row of the Node or its administrator can fail the load. -/
theorem only_the_node_side_is_trusted (nodeState : NodeState) (subject : Subject) (tier : Tier)
    (author : Author) (h : admit nodeState subject tier author = .trusted) :
    author = .node ∨ author = .nodeAdministrator := by
  cases nodeState <;> cases subject <;> cases tier <;> cases author <;> simp_all [admit]

/-- While the Node is pending registration or unresolved, admission fails
closed: only rows owned by the Node itself at the Node tier are admitted. -/
theorem unresolved_or_pending_node_admits_only_node_owned (nodeState : NodeState)
    (subject : Subject) (tier : Tier) (author : Author)
    (hState : nodeState = .unresolved ∨ nodeState = .pending)
    (h : admit nodeState subject tier author ≠ .refused) :
    tier = .node ∧ author = .node := by
  rcases hState with rfl | rfl <;>
    cases subject <;> cases tier <;> cases author <;> simp_all [admit]

/-- What an `EventSourceCursor` row's `consumer` field decodes to. -/
inductive CursorConsumerScope where
  | invalid
  | node
  | tenant
  deriving DecidableEq, Repr

/-- Key-binding evidence checked on an `EventSourceCursor` row before
configuration admission classifies its author. -/
structure CursorScopeInput where
  ownerMatchesNode : Bool
  sourceCollectionNonEmpty : Bool
  consumer : CursorConsumerScope
  cursorKeyMatches : Bool
  deriving DecidableEq, Repr

/-- Scope decision for an `EventSourceCursor` row before `admit`: invalid or
inconsistent scope metadata is refused outright rather than falling back to the
Node tier. -/
inductive CursorScope where
  | refused
  | node
  | tenant
  deriving DecidableEq, Repr

def classifyCursorScope (input : CursorScopeInput) : CursorScope :=
  if input.ownerMatchesNode ∧ input.sourceCollectionNonEmpty ∧ input.cursorKeyMatches then
    match input.consumer with
    | .invalid => .refused
    | .node => .node
    | .tenant => .tenant
  else
    .refused

theorem invalid_or_mismatched_cursor_scope_is_refused (input : CursorScopeInput)
    (h : ¬ input.ownerMatchesNode ∨ ¬ input.sourceCollectionNonEmpty ∨
      input.consumer = .invalid ∨ ¬ input.cursorKeyMatches) :
    classifyCursorScope input = .refused := by
  rcases input with ⟨owner, source, consumer, key⟩
  cases owner <;> cases source <;> cases consumer <;> cases key <;> simp_all [classifyCursorScope]

theorem admitted_cursor_scope_binds_key_and_owner (input : CursorScopeInput)
    (h : classifyCursorScope input ≠ .refused) :
    input.ownerMatchesNode = true ∧ input.sourceCollectionNonEmpty = true ∧
      input.cursorKeyMatches = true ∧ input.consumer ≠ .invalid := by
  rcases input with ⟨owner, source, consumer, key⟩
  cases owner <;> cases source <;> cases consumer <;> cases key <;> simp_all [classifyCursorScope]

end Identity.ConfigurationAdmission
