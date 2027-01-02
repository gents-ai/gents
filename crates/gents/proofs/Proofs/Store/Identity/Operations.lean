import Proofs.Store.Identity.Household

namespace Identity.Operations

inductive PermissionObservation where
  | visible | denied | notFound | unknown
  deriving DecidableEq, Repr

/-- A signed action requires positive evidence of its permission. External premise:
DefraDB may conceal a denial or an absent row as unknown. A failed store call
returns an error before there is an observation. -/
def permissionGranted : PermissionObservation → Bool
  | .visible => true
  | .denied | .notFound | .unknown => false

theorem hidden_and_missing_have_the_same_grant :
    permissionGranted .unknown = permissionGranted .notFound ∧
    permissionGranted .denied = permissionGranted .unknown := by decide


open Identity.Household

/-- The parent at registration belongs to the publishing device, not the
recipient or an identity claimed by the document body. The authority service
must authenticate the creator, verify the selected Node's registered device,
and check a scoped delegation when another actor publishes for that device.
The booleans are verified facts, not fields supplied by the creator. -/
def transportCreateAuthorized (creator publisher : DID)
    (parentRegistered parentNamesPublisher delegation : Bool) : Bool :=
  parentRegistered && parentNamesPublisher && (creator == publisher || delegation)

theorem transport_create_needs_a_registered_publisher_parent
    (creator publisher : DID) (names delegation : Bool) :
    transportCreateAuthorized creator publisher false names delegation = false := by
  simp [transportCreateAuthorized]

theorem transport_create_rejects_a_different_parent
    (creator publisher : DID) (registered delegation : Bool) :
    transportCreateAuthorized creator publisher registered false delegation = false := by
  simp [transportCreateAuthorized]

theorem transport_create_requires_delegation_for_another_actor
    (creator publisher : DID) (different : (creator == publisher) = false) :
    transportCreateAuthorized creator publisher true true false = false := by
  simp [transportCreateAuthorized, different]

theorem transport_create_allows_publisher_and_delegate (publisher creator : DID) :
    transportCreateAuthorized publisher publisher true true false = true ∧
    transportCreateAuthorized creator publisher true true true = true := by
  simp [transportCreateAuthorized]

/-- A runtime-authored operational document has a separate publication step:
ACP1 creates it for the authenticated runtime before the runtime attaches its
Node parent. A field containing a Node DID does not create this relationship.
The parent grant is a detached operation and may fail or be delayed. -/
def beforeParent (user runtime reader : DID) : State :=
  directCreate
    { objects := [⟨"nodes", "home", user⟩],
      relations := [⟨"nodes", "home", "runtime_reader", .actor reader⟩],
      enrolled := [] }
    runtime "operations" "readiness" true true

def afterParent (user runtime reader : DID) : State :=
  apply (beforeParent user runtime reader)
    (.grantAs runtime ⟨"operations", "readiness", "parent", .object "nodes" "home"⟩)

theorem operational_parent_grant_changes_user_visibility :
    (allowed 5 (beforeParent "user" "runtime" "reader") "user" "operations" "readiness" "read",
     allowed 5 (afterParent "user" "runtime" "reader") "user" "operations" "readiness" "read") = (false, true) := by
  native_decide

theorem parent_node_runtime_reader_inherits_operational_read :
    allowed 5 (afterParent "user" "runtime" "reader") "reader" "operations" "readiness" "read" = true := by
  native_decide

theorem runtime_owns_operation_user_reads_but_cannot_update :
    (allowed 5 (afterParent "user" "runtime" "reader") "runtime" "operations" "readiness" "update",
     allowed 5 (afterParent "user" "runtime" "reader") "user" "operations" "readiness" "read",
     allowed 5 (afterParent "user" "runtime" "reader") "user" "operations" "readiness" "update",
     allowed 5 (afterParent "user" "runtime" "reader") "agent" "operations" "readiness" "read") =
      (true, true, false, false) := by
  native_decide

/-- A runtime operation is published together with its Node relation. A
failed relationship or transaction commit leaves neither change visible.
Existing documents are not silently reparented: an owner may have revoked the
relationship after an earlier publication. -/
def publishOperation (state : State) (runtime : DID) (id node : String)
    (createSucceeded relationshipSucceeded commitSucceeded : Bool) : State :=
  if createSucceeded && relationshipSucceeded && commitSucceeded then
    apply (directCreate state runtime "operations" id true true)
      (.grantAs runtime ⟨"operations", id, "parent", .object "nodes" node⟩)
  else state

theorem failed_operation_publication_has_no_effect (state : State) (runtime : DID)
    (id node : String) (created committed : Bool) :
    publishOperation state runtime id node created false committed = state := by
  simp [publishOperation]

/-- A thin client authors enrollment requests using its own held peer key and
need not have a Node configuration document. An absent visible Node leaves its
request owned by that client, with only the verified server's explicit reader
grant. A runtime with a visible Node links that exact registered parent in the
same transaction. Neither path invents a Node or restores a revoked grant. -/
def publishEnrollmentRequest (state : State) (candidate admin id : String)
    (parent : Option String) (created parentGranted readerGranted committed : Bool) : State :=
  if created && readerGranted && committed && (parent.isNone || parentGranted) then
    let created := directCreate state candidate "enrollment_records" id true true
    let parented := match parent with
      | none => created
      | some node => apply created (.grantAs candidate
          ⟨"enrollment_records", id, "parent", .object "nodes" node⟩)
    apply parented (.grantAs candidate ⟨"enrollment_records", id, "reader", .actor admin⟩)
  else state

theorem thin_client_request_remains_creator_owned_and_private :
    let initial : State := { objects := [], relations := [], enrolled := [] }
    let published := publishEnrollmentRequest initial "client" "admin" "request" none
      true false true true
    (allowed 5 published "client" "enrollment_records" "request" "update",
     allowed 5 published "admin" "enrollment_records" "request" "read",
     allowed 5 published "admin" "enrollment_records" "request" "update",
     allowed 5 published "user" "enrollment_records" "request" "read",
     allowed 5 published "agent" "enrollment_records" "request" "read",
     allowed 5 published "outsider" "enrollment_records" "request" "read") =
      (true, true, false, false, false, false) := by native_decide

theorem parent_failure_aborts_runtime_request (state : State) (candidate admin id node : String)
    (created reader committed : Bool) :
    publishEnrollmentRequest state candidate admin id (some node) created false reader committed = state := by
  simp [publishEnrollmentRequest]

theorem reader_failure_aborts_client_request (state : State) (candidate admin id : String)
    (created parent committed : Bool) :
    publishEnrollmentRequest state candidate admin id none created parent false committed = state := by
  simp [publishEnrollmentRequest]

/-- Enrollment requests contain the signed offer token and client nonce. The
candidate runtime is their native owner; the exact admin runtime is an explicit
reader. A parent is a native relationship to a physical Node, not a DID field
or a consequence of enrollment. Foreign relationships are not assumed to
replicate. Terminal decisions, revisions and receipts reverse the creator and
reader roles. A candidate User is a separate identity and must be authenticated
independently before it is granted access to a decision. -/
def enrollmentRequestFixture : State :=
  { objects := [⟨"nodes", "candidate-node", "user"⟩,
      ⟨"enrollment_records", "request", "candidate"⟩],
    relations := [⟨"enrollment_records", "request", "reader", .actor "admin"⟩],
    enrolled := [] }

def enrollmentRequestWithParent : State :=
  apply enrollmentRequestFixture (.grantAs "candidate"
    ⟨"enrollment_records", "request", "parent", .object "nodes" "candidate-node"⟩)

theorem request_reader_is_exact_and_read_only :
    (allowed 5 enrollmentRequestFixture "candidate" "enrollment_records" "request" "update",
     allowed 5 enrollmentRequestFixture "admin" "enrollment_records" "request" "read",
     allowed 5 enrollmentRequestFixture "admin" "enrollment_records" "request" "update",
     allowed 5 enrollmentRequestFixture "user" "enrollment_records" "request" "read",
     allowed 5 enrollmentRequestFixture "sibling" "enrollment_records" "request" "read",
     allowed 5 enrollmentRequestFixture "outsider" "enrollment_records" "request" "read") =
      (true, true, false, false, false, false) := by native_decide

theorem user_reaches_request_only_after_exact_node_parent :
    (allowed 5 enrollmentRequestFixture "user" "enrollment_records" "request" "read",
     allowed 5 enrollmentRequestWithParent "user" "enrollment_records" "request" "read") =
      (false, true) := by native_decide

theorem enrollment_does_not_reconstruct_revoked_request_reader :
    let revoked := apply enrollmentRequestWithParent (.revokeAs "candidate"
      ⟨"enrollment_records", "request", "reader", .actor "admin"⟩)
    allowed 5 revoked "admin" "enrollment_records" "request" "read" = false := by native_decide

def enrollmentTerminalFixture : State :=
  { objects := [⟨"nodes", "admin-node", "user"⟩,
      ⟨"enrollment_records", "terminal", "admin"⟩],
    relations := [⟨"enrollment_records", "terminal", "reader", .actor "candidate"⟩,
      ⟨"enrollment_records", "terminal", "parent", .object "nodes" "admin-node"⟩],
    enrolled := [] }

theorem terminal_reads_are_scoped_to_candidate_and_node_owner :
    (allowed 5 enrollmentTerminalFixture "admin" "enrollment_records" "terminal" "update",
     allowed 5 enrollmentTerminalFixture "candidate" "enrollment_records" "terminal" "read",
     allowed 5 enrollmentTerminalFixture "candidate" "enrollment_records" "terminal" "update",
     allowed 5 enrollmentTerminalFixture "user" "enrollment_records" "terminal" "read",
     allowed 5 enrollmentTerminalFixture "sibling" "enrollment_records" "terminal" "read",
     allowed 5 enrollmentTerminalFixture "outsider" "enrollment_records" "terminal" "read") =
      (true, true, false, true, false, false) := by native_decide

/-- Enrollment records are private.
A native reader grant is per physical document and does not imply permission on
any application document. This classification does not publish a binding: each
writer and receiver still needs the authenticated publication path. -/
def networkProtocolResource : String → Option String
  | "Network" => some "enrollment_records"
  | "NetworkEnrollmentRequest" => some "enrollment_records"
  | "NetworkEnrollmentDecision" => some "enrollment_records"
  | "NetworkEnrollmentRouteReceipt" => some "enrollment_records"
  | "NetworkAuthorizationRevision" => some "enrollment_records"
  | "EnrollmentRenewalIntent" => some "enrollment_records"
  | "EnrollmentRenewalOffer" => some "enrollment_records"
  | "SessionAccessGrant" => some "session_access_grants"
  | "Node" => some "nodes"
  | "Tenant" => some "tenants"
  | "TenantRegistration" => some "tenant_registrations"
  | "PackSecret" => some "tenant_secret_configuration"
  | "AccountDeviceGroup" => some "device_groups"
  | "DefaultAgentSelection" => some "default_agent_selections"
  | "NodeReadiness" => some "operations"
  | "NodeRuntime" => some "operations"
  | "OwedDelivery" => some "owed_deliveries"
  | "EnrollmentOperatorNonce" => some "operations"
  | "NetworkEnrollmentGrant" => some "operations"
  | "ClientRuntimeAccessRequest" => some "operations"
  | "NetworkAdminPin" => some "operations"
  | "EnrollmentRenewalPolicy" => some "operations"
  | "OAuthCredential" => some "secret_configuration"
  | "BackendCredential" => some "secret_configuration"
  | "InferenceBackend" => some "secret_configuration"
  | "InferenceBackendMetadata" => some "shared_inference_backends"
  | "InferenceBackendObservation" => some "configuration"
  | "InferenceProfile" => some "configuration"
  | "InferenceSampling" => some "configuration"
  | "InferenceExecution" => some "configuration"
  | "InferenceRetryPolicy" => some "configuration"
  | "ToolServiceHealthState" => some "operations"
  | "ToolServiceRegistry" => some "configuration"
  | "AgentContext" => some "configuration"
  | "CompactionConfig" => some "configuration"
  | "Skill" => some "configuration"
  | "RepositoryPlacement" => some "configuration"
  | "WorkspaceRoot" => some "workspace_roots"
  | "IsolatedWorkspace" => some "workspaces"
  | "WorkspaceBinding" => some "workspace_children"
  | "WorkspacePlacement" => some "workspace_children"
  | "WorkspaceReceipt" => some "workspace_children"
  | "ProjectionAcpBinding" => some "configuration"
  | "AgentTarget" => some "configuration"
  | "Task" => some "configuration"
  | "Tools" => some "configuration"
  | "DatastoreToolSurface" => some "configuration"
  | "Page" => some "configuration"
  | "VoiceProfile" => some "configuration"
  | "VoiceDictionary" => some "configuration"
  | "PackInstallation" => some "configuration"
  | "Schedule" => some "configuration"
  | "FileInventoryRequest" => some "configuration"
  | "EvalDefinition" => some "configuration"
  | "EvalRun" => some "operations"
  | "EvalTrial" => some "operations"
  | "EvalVerdict" => some "operations"
  | "OptimizationJob" => some "operations"
  | "Callback" => some "configuration"
  | "CallbackBinding" => some "configuration"
  | "CallbackModule" => some "configuration"
  | "Trigger" => some "configuration"
  | "EventSource" => some "configuration"
  | "EventSourceCursor" => some "configuration"
  | "ExternalImportCursor" => some "agent_children"
  | "CertifiedAssignmentState" => some "configuration"
  | "Agent" => some "agents"
  | "AgentRequest" => some "delivered_requests"
  | "AgentRequestRetryBudget" => some "request_retry_budgets"
  | "AgentSession" => some "sessions"
  | "AgentSessionInterrupt" => some "session_interrupts"
  | "GoalStopPolicy" => some "goal_policies"
  | "AgentSessionGoalControl" => some "goal_controls"
  | "AgentSessionInputEdit" => some "goal_controls"
  | "AgentSessionGoalReceipt" => some "goal_receipts"
  | "AgentMessage" => some "children"
  | "Attachment" => some "children"
  | "AgentOutputSegment" => some "children"
  | "SessionSearchChunk" => some "children"
  | "AgentToolCall" => some "children"
  | "AgentToolControl" => some "children"
  | "AgentToolControlClaim" => some "children"
  | "AgentRequestBackendWait" => some "children"
  | "Goal" => some "children"
  | "GoalCreationClaim" => some "children"
  | "RenderedRequest" => some "children"
  | "RenderedRequestBlock" => some "children"
  | "ProviderContextReduction" => some "children"
  | "CompactionEntry" => some "children"
  | "PruneEntry" => some "children"
  | "InferenceCall" => some "children"
  | "GoalObservation" => some "children"
  | "CallbackInvocation" => some "agent_children"
  | "CallbackResult" => some "agent_children"
  | "EventGroupState" => some "agent_children"
  | "AgentMemory" => some "agent_memory_facts"
  | "AgentMemoryProblem" => some "agent_memory"
  | "AgentMemoryAttempt" => some "agent_memory"
  | "AgentMemoryOutcome" => some "agent_memory"
  | "AgentMemoryAlias" => some "agent_memory"
  | "AgentMemoryAliasGuard" => some "agent_memory"
  | "TriggerFire" => some "children"
  | "FireOutcome" => some "children"
  | "CommandTaskRun" => some "command_task_runs"
  | "SourceWorkspace" => some "source_workspaces"
  | "SourceFile" => some "source_files"
  | "SourceReceipt" => some "source_receipts"
  | "Question" => some "questions"
  | "QuestionAnswer" => some "question_answers"
  | _ => none

/-- Publication requires native node authority and document authority for the
actor that caused the projection. Registration or peer admission grants neither. -/
def replicaGrant (state : State) (actor resource id runtime node user : String)
    (authorized registered committed nodeExists : Bool) : State :=
  let marker := (resource, id, runtime)
  let reader : Relation := ⟨resource, id, "reader", .actor runtime⟩
  let parent : Relation := ⟨resource, id, "parent", .object "nodes" node⟩
  let manager : Relation := ⟨resource, id, "reader_manager", .actor user⟩
  let managesAll := (state.objects.any fun o => o.resource == resource && o.id == id && o.owner == actor) &&
    mayManage state actor reader &&
    (if nodeExists then mayManage state actor parent && mayManage state actor manager
     else true)
  if !(authorized && registered && committed && managesAll) ||
      state.published.contains marker then state
  else
    let marked := { state with published := marker :: state.published }
    let reader := apply marked (.grant ⟨resource, id, "reader", .actor runtime⟩)
    if nodeExists then
      let linked := apply reader (.grant ⟨resource, id, "parent", .object "nodes" node⟩)
      apply linked (.grant ⟨resource, id, "reader_manager", .actor user⟩)
    else { reader with pendingParents := marker :: reader.pendingParents }

/-- The pending marker is consumed with the Node parent and reader manager in
the same native transaction. Once consumed, reconciliation cannot restore a
relation that was later revoked. The attachment names the physical Node document;
a replacement Node requires an explicit administrator reattachment. -/
def replicaLinkPending (state : State) (actor resource id runtime node user : String)
    (authorized nodeExists committed : Bool) : State :=
  let marker := (resource, id, runtime)
  if authorized && nodeExists && committed && state.published.contains marker &&
      state.pendingParents.contains marker &&
      mayManage state actor ⟨resource, id, "parent", .object "nodes" node⟩ &&
      mayManage state actor ⟨resource, id, "reader_manager", .actor user⟩ then
    let linked := apply state (.grant ⟨resource, id, "parent", .object "nodes" node⟩)
    let managed := apply linked (.grant ⟨resource, id, "reader_manager", .actor user⟩)
    { managed with pendingParents := managed.pendingParents.erase marker }
  else state

def privateReplicaFixture : State :=
  { objects := [⟨"nodes", "local-node", "user"⟩,
      ⟨"enrollment_records", "remote", "foreign"⟩,
      ⟨"children", "application", "foreign"⟩], relations := [], enrolled := [] }

def localReplicaFixture : State :=
  { objects := [⟨"nodes", "local-node", "user"⟩,
      ⟨"enrollment_records", "remote", "runtime"⟩], relations := [], enrolled := [] }

/-- The receiving runtime does not own a foreign record and cannot grant itself
its reader relation through document ACP without an explicit manager grant. -/
theorem foreign_replica_requires_document_authority :
    mayManage privateReplicaFixture "runtime"
      ⟨"enrollment_records", "remote", "reader", .actor "runtime"⟩ = false := by
  native_decide

/-- An owner can delegate reader management without delegating the separate
authority to attach a Node parent. The grant must come from that owner. -/
theorem foreign_owner_delegates_only_reader_management :
    let delegated := apply privateReplicaFixture (.grantAs "foreign"
      ⟨"enrollment_records", "remote", "reader_manager", .actor "runtime"⟩)
    (mayManage delegated "runtime"
        ⟨"enrollment_records", "remote", "reader", .actor "user"⟩,
     mayManage delegated "runtime"
        ⟨"enrollment_records", "remote", "parent", .object "nodes" "local-node"⟩) =
      (true, false) := by native_decide

theorem reader_manager_cannot_publish_foreign_replica :
    let delegated := apply privateReplicaFixture (.grantAs "foreign"
      ⟨"enrollment_records", "remote", "reader_manager", .actor "runtime"⟩)
    let result := replicaGrant delegated "runtime" "enrollment_records" "remote" "runtime"
      "local-node" "user" true true true true
    result.published.contains ("enrollment_records", "remote", "runtime") = false := by
  native_decide

theorem foreign_owner_can_publish_to_the_receiving_runtime :
    let result := replicaGrant privateReplicaFixture "foreign" "enrollment_records" "remote"
      "runtime" "local-node" "user" true true true true
    (allowed 5 result "runtime" "enrollment_records" "remote" "read",
     allowed 5 result "user" "enrollment_records" "remote" "read") = (true, true) := by
  native_decide

theorem local_network_owner_can_publish_without_bypass :
    let state : State := { objects := [⟨"nodes", "local-node", "user"⟩,
      ⟨"enrollment_records", "network", "runtime"⟩], relations := [], enrolled := [] }
    let reader : Relation := ⟨"enrollment_records", "network", "reader", .actor "runtime"⟩
    let parent : Relation := ⟨"enrollment_records", "network", "parent", .object "nodes" "local-node"⟩
    (mayManage state "runtime" reader, mayManage state "runtime" parent,
     mayManage state "foreign" reader, mayManage state "foreign" parent) =
      (true, true, false, false) := by native_decide

theorem foreign_replica_is_not_published_without_owner_authority :
    let state := replicaGrant privateReplicaFixture "runtime" "enrollment_records" "remote" "runtime"
      "local-node" "user" true true true true
    (allowed 5 state "runtime" "enrollment_records" "remote" "read",
     allowed 5 state "user" "enrollment_records" "remote" "read",
     allowed 5 state "user" "enrollment_records" "remote" "update",
     allowed 5 state "agent" "enrollment_records" "remote" "read",
     allowed 5 state "runtime" "children" "application" "read") =
      (false, false, false, false, false) := by native_decide

theorem replica_parent_repair_does_not_restore_revocation :
    let pending := replicaGrant localReplicaFixture "runtime" "enrollment_records" "remote" "runtime"
      "local-node" "user" true true true false
    let linked := replicaLinkPending pending "runtime" "enrollment_records" "remote" "runtime"
      "local-node" "user" true true true
    let revoked := apply linked (.revoke ⟨"enrollment_records", "remote", "parent",
      .object "nodes" "local-node"⟩)
    allowed 5 (replicaLinkPending revoked "runtime" "enrollment_records" "remote" "runtime"
      "local-node" "user" true true true) "user" "enrollment_records" "remote" "read" = false := by
  native_decide

/-- A received foreign record does not grant the receiving client access. -/
def clientTransportFixture : State :=
  { objects := [⟨"enrollment_records", "decision", "server"⟩,
      ⟨"children", "application", "server"⟩], relations := [], enrolled := [] }

def clientTransportPublished : State :=
  replicaGrant clientTransportFixture "client" "enrollment_records" "decision" "client"
    "client-node" "user" true true true false

theorem client_cannot_publish_foreign_transport_without_authority :
    (allowed 5 clientTransportPublished "server" "enrollment_records" "decision" "update",
     allowed 5 clientTransportPublished "client" "enrollment_records" "decision" "read",
     allowed 5 clientTransportPublished "client" "enrollment_records" "decision" "update",
     allowed 5 clientTransportPublished "user" "enrollment_records" "decision" "read",
     allowed 5 clientTransportPublished "agent" "enrollment_records" "decision" "read",
     allowed 5 clientTransportPublished "outsider" "enrollment_records" "decision" "read",
     allowed 5 clientTransportPublished "client" "children" "application" "read") =
      (true, false, false, false, false, false, false) := by native_decide

theorem client_without_native_authority_cannot_publish :
    replicaGrant clientTransportFixture "client" "enrollment_records" "decision" "client"
      "client-node" "user" false true true false = clientTransportFixture := by
  simp [replicaGrant]

theorem native_replica_requires_authority_and_registration :
    (replicaGrant privateReplicaFixture "runtime" "enrollment_records" "remote" "runtime"
      "local-node" "user" false true true true,
     replicaGrant privateReplicaFixture "runtime" "enrollment_records" "remote" "runtime"
      "local-node" "user" true false true true) =
      (privateReplicaFixture, privateReplicaFixture) := by simp [replicaGrant]

/-- Access state after DefraDB accepts a foreign transport replica on a
home that permits receiver registration. The receiver owns the local
registration and grants the authenticated creator maintenance of that row. -/
private def acceptedForeignReplica : State :=
  { objects := [⟨"enrollment_records", "replica", "receiver"⟩,
      ⟨"enrollment_records", "other-replica", "receiver"⟩]
    relations := [⟨"enrollment_records", "replica", "writer", .actor "creator"⟩]
    enrolled := [] }

theorem accepted_foreign_replica_is_receiver_owned :
    (allowed 5 acceptedForeignReplica "receiver" "enrollment_records" "replica" "owner" &&
      !(allowed 5 acceptedForeignReplica "creator" "enrollment_records" "replica" "owner")) =
      true := by
  native_decide

theorem authenticated_creator_only_maintains_its_own_replica :
    (allowed 5 acceptedForeignReplica "creator" "enrollment_records" "replica" "read" &&
      allowed 5 acceptedForeignReplica "creator" "enrollment_records" "replica" "update" &&
      allowed 5 acceptedForeignReplica "creator" "enrollment_records" "replica" "delete" &&
      !(mayManage acceptedForeignReplica "creator"
        ⟨"enrollment_records", "replica", "reader", .actor "other"⟩) &&
      !(allowed 5 acceptedForeignReplica "creator" "enrollment_records" "other-replica" "update") &&
      !(allowed 5 acceptedForeignReplica "creator" "enrollment_records" "other-replica" "delete")) =
      true := by
  native_decide

/-- Document creation and all requested native grants commit together. The
recipient DID must come from the authenticated protocol; naming an enrolled
peer alone neither creates nor restores a reader grant. -/
def publishNetworkRecord (state : State) (creator recipient : DID) (id node : String)
    (created parentGranted readerGranted committed : Bool) : State :=
  if created && parentGranted && readerGranted && committed then
    let created := directCreate state creator "enrollment_records" id true true
    let parent := apply created
      (.grantAs creator ⟨"enrollment_records", id, "parent", .object "nodes" node⟩)
    apply parent (.grantAs creator ⟨"enrollment_records", id, "reader", .actor recipient⟩)
  else state

theorem failed_network_reader_grant_aborts_publication (state : State)
    (creator recipient : DID) (id node : String) (created parent committed : Bool) :
    publishNetworkRecord state creator recipient id node created parent false committed = state := by
  simp [publishNetworkRecord]

theorem enrollment_grant_does_not_authorize_application_documents :
    let state : State := { objects := [⟨"nodes", "home", "user"⟩,
      ⟨"children", "application", "runtime"⟩], relations := [], enrolled := ["candidate"] }
    let published := publishNetworkRecord state "runtime" "candidate" "decision" "home"
      true true true true
    (allowed 5 published "candidate" "enrollment_records" "decision" "read",
     allowed 5 published "candidate" "children" "application" "read") = (true, false) := by
  native_decide

/-- A transport row whose publication the runtime completed, with the Node's
User granted as its writer. -/
def publishedTransportWriterFixture : State :=
  { objects := [⟨"nodes", "local-node", "user"⟩, ⟨"enrollment_records", "self", "runtime"⟩],
    published := [("enrollment_records", "self", "runtime")],
    relations := [⟨"enrollment_records", "self", "parent", .object "nodes" "local-node"⟩,
      ⟨"enrollment_records", "self", "writer", .actor "user"⟩], enrolled := [] }

theorem transport_writer_revocation_is_not_republished :
    let revoked := apply publishedTransportWriterFixture (.revokeAs "runtime"
      ⟨"enrollment_records", "self", "writer", .actor "user"⟩)
    let after := replicaGrant revoked "runtime" "enrollment_records" "self" "runtime"
      "local-node" "user" true true true true
    (allowed 5 publishedTransportWriterFixture "user" "enrollment_records" "self" "update",
     allowed 5 after "user" "enrollment_records" "self" "update") = (true, false) := by
  native_decide

/-- A user-created secret configuration and both native relationships share
the transaction. Failure to resolve its Node or stage either grant aborts the
creation; a later update does not reinstall relationships. -/
def publishSecret (state : State) (user runtime : DID) (id node : String)
    (created parentGranted writerGranted committed : Bool) : State :=
  if created && parentGranted && writerGranted && committed then
    let created := directCreate state user "secret_configuration" id true true
    let parent := apply created
      (.grantAs user ⟨"secret_configuration", id, "parent", .object "nodes" node⟩)
    apply parent (.grantAs user ⟨"secret_configuration", id, "runtime_writer", .actor runtime⟩)
  else state

theorem failed_secret_parent_aborts_creation (state : State) (user runtime : DID)
    (id node : String) (created writer committed : Bool) :
    publishSecret state user runtime id node created false writer committed = state := by
  simp [publishSecret]

theorem operation_publication_is_visible_to_node_owner :
    let initial : State := { objects := [⟨"nodes", "home", "user"⟩], relations := [], enrolled := [] }
    let published := publishOperation initial "runtime" "status" "home" true true true
    (allowed 5 published "runtime" "operations" "status" "update",
     allowed 5 published "user" "operations" "status" "read",
     allowed 5 published "user" "operations" "status" "update",
     allowed 5 published "agent" "operations" "status" "read",
     allowed 5 published "other" "operations" "status" "read") =
      (true, true, false, false, false) := by native_decide

/-- Revoking a secret's `runtime_writer` stops BOTH read and update even when
the Node still holds `runtime_reader`: `secret_configuration` never inherits
`read` from `parent`. -/
theorem secret_read_requires_runtime_writer :
    let state : State :=
      { objects := [⟨"nodes", "node", "user"⟩, ⟨"secret_configuration", "secret", "user"⟩],
        relations := [⟨"nodes", "node", "runtime_reader", .actor "runtime"⟩,
          ⟨"secret_configuration", "secret", "parent", .object "nodes" "node"⟩], enrolled := [] }
    (allowed 5 state "runtime" "secret_configuration" "secret" "read",
     allowed 5 state "runtime" "secret_configuration" "secret" "update") = (false, false) := by
  native_decide

/-- Some node-local enrollment records precede the Node document. They are
runtime-owned and private until a later transaction attaches the live Node
and records completion. Relationship creation and the marker share a native
transaction; a completed marker is not a claim that a grant was not revoked. -/
structure DeferredOperation where
  parent : Option String
  parentGranted : Bool
  parentLinked : Bool
  deriving Repr, DecidableEq

def beginDeferredOperation : DeferredOperation := ⟨none, false, false⟩

def attachDeferredOperation (state : DeferredOperation)
    (runtime embeddedRuntime : DID) (nativeOwner : Option DID)
    (node : Option String) (nodeRegistered committed : Bool) : DeferredOperation :=
  if !state.parentLinked && !runtime.isEmpty && runtime == embeddedRuntime &&
      nativeOwner == some runtime && node.any (fun id => !id.isEmpty) && nodeRegistered && committed then
    ⟨node, true, true⟩
  else state

theorem deferred_operation_stays_private_before_node :
    attachDeferredOperation beginDeferredOperation "runtime" "runtime" (some "runtime")
      none false true = beginDeferredOperation := by decide

theorem deferred_operation_failed_commit_is_unchanged :
    attachDeferredOperation beginDeferredOperation "runtime" "runtime" (some "runtime")
      (some "node") true false = beginDeferredOperation := by decide

theorem deferred_operation_foreign_owner_cannot_attach :
    attachDeferredOperation beginDeferredOperation "runtime" "runtime" (some "other")
      (some "node") true true = beginDeferredOperation := by decide

theorem completed_deferred_operation_cannot_restore_revocation :
    let published := attachDeferredOperation beginDeferredOperation "runtime" "runtime"
      (some "runtime") (some "node") true true
    let revoked := { published with parentGranted := false }
    attachDeferredOperation revoked "runtime" "runtime" (some "runtime") (some "node") true true = revoked := by
  decide

/-- A native relationship on one Local ACP store does not itself establish
the same relationship on another store. Exact document delivery supplies no
such premise; the receiver's native relation must be separately established by
an authenticated owner-authorized mechanism. -/
def receiverHasGrant (senderGranted relationshipDelivered : Bool) : Bool :=
  senderGranted && relationshipDelivered

theorem sender_grant_without_relationship_delivery_is_not_receiver_grant :
    receiverHasGrant true false = false := by decide

/-- What the receiver reads of a delivered document. A receiver that hosts the
receiving node is its node key and reads past document ACP
(`Household.readObserved`), so it reads the document whether or not the
relationship was delivered; the relationship still decides every other reader
on that node. Transport publication names the hosting node key as the reader,
so in production the relationship no longer gates that reader's read: it
remains the record of the grant and what a non-hosting reader would need. -/
def receiverReads (hostsNode senderGranted relationshipDelivered : Bool) : Bool :=
  Household.readObserved hostsNode (receiverHasGrant senderGranted relationshipDelivered)

theorem hosting_receiver_reads_without_delivered_grant (senderGranted delivered : Bool) :
    receiverReads true senderGranted delivered = true := by
  simp [receiverReads, Household.readObserved]

theorem other_receiver_reads_only_a_delivered_grant (senderGranted delivered : Bool) :
    receiverReads false senderGranted delivered = receiverHasGrant senderGranted delivered := by
  simp [receiverReads, Household.readObserved]

/-- A document owner can attach a Node parent without proving that it is the
Node named by the document. Native ownership and a parent tuple alone therefore
do not authenticate a readiness publisher or its target. -/
def forgedParent : State :=
  apply (directCreate
    { objects := [⟨"nodes", "home", "user"⟩], relations := [], enrolled := [] }
    "other" "operations" "forged" true true)
    (.grantAs "other" ⟨"operations", "forged", "parent", .object "nodes" "home"⟩)

theorem forged_operation_can_inherit_parent_read :
    allowed 5 forgedParent "user" "operations" "forged" "read" = true := by
  native_decide

/-- A `NetworkAdminPin` is an `operations` document. Any actor past the create
gate owns the pin it creates and may parent it to any Node, so the Node's
runtime reader reads a pin it does not own. -/
def foreignPin (creator : DID) : State :=
  apply (directCreate
    { objects := [⟨"nodes", "home", "user"⟩],
      relations := [⟨"nodes", "home", "runtime_reader", .actor "runtime"⟩], enrolled := [] }
    creator "operations" "pin" true true)
    (.grantAs creator ⟨"operations", "pin", "parent", .object "nodes" "home"⟩)

theorem foreign_pin_is_runtime_readable_not_owned :
    ["user", "agent"].map (fun creator =>
      (allowed 5 (foreignPin creator) "runtime" "operations" "pin" "read",
       allowed 5 (foreignPin creator) "runtime" "operations" "pin" "owner")) =
      [(true, false), (true, false)] := by native_decide

/-- Installing a policy on an existing unbound collection can leave legacy
objects readable without registered ownership. Only an absent collection or
one already bound to the expected policy is eligible for this fresh path. A
matching schema does not itself verify registration of its existing objects. -/
inductive CollectionBinding where
  | absent | expected | unbound | different
  deriving BEq, Repr

def readinessPreflight : CollectionBinding → Bool
  | .absent | .expected => true
  | .unbound | .different => false

theorem unbound_readiness_rejected : readinessPreflight .unbound = false := by rfl

/-- Recovery authenticates the runtime against native ownership and compares
the stored physical parent with the uniquely observed current Node. These are
fresh observations, not a native transaction fence on the later grant. -/
def readinessRecoveryEligible (pending : Bool) (runtime embeddedRuntime : DID) (parentRegistered : Bool)
    (nativeOwner recordedParent currentParent : Option String) : Bool :=
  pending && !runtime.isEmpty && runtime == embeddedRuntime && parentRegistered && nativeOwner == some runtime &&
    recordedParent.isSome && recordedParent == currentParent

/-- Every repair attempt issues the parent grant again and marks the row only
after that grant succeeds; a grant that fails on a retry stops the attempt
before the mark, even when an earlier attempt's grant succeeded. -/
def repairReadiness (state : ParentPublication) (runtime embeddedRuntime : DID) (parentRegistered : Bool)
    (nativeOwner recordedParent currentParent : Option String)
    (grantSucceeded markSucceeded : Bool) : ParentPublication :=
  if readinessRecoveryEligible (!state.parentLinked) runtime embeddedRuntime parentRegistered nativeOwner recordedParent currentParent then
    if grantSucceeded then repairParent state true markSucceeded else state
  else state

theorem readiness_unknown_owner_cannot_repair (state : ParentPublication) (runtime embeddedRuntime : DID)
    (parentRegistered : Bool)
    (recordedParent currentParent : Option String) (grantSucceeded markSucceeded : Bool) :
    repairReadiness state runtime embeddedRuntime parentRegistered none recordedParent currentParent grantSucceeded markSucceeded = state := by
  simp [repairReadiness, readinessRecoveryEligible]

theorem readiness_wrong_parent_cannot_repair (state : ParentPublication) (runtime embeddedRuntime owner : DID)
    (parentRegistered : Bool)
    (recordedParent currentParent : Option String) (different : recordedParent ≠ currentParent)
    (grantSucceeded markSucceeded : Bool) :
    repairReadiness state runtime embeddedRuntime parentRegistered (some owner) recordedParent currentParent grantSucceeded markSucceeded = state := by
  simp [repairReadiness, readinessRecoveryEligible, different]

theorem readiness_foreign_runtime_cannot_repair (state : ParentPublication) (runtime embeddedRuntime : DID)
    (different : runtime ≠ embeddedRuntime) (parentRegistered : Bool)
    (nativeOwner recordedParent currentParent : Option String) (grantSucceeded markSucceeded : Bool) :
    repairReadiness state runtime embeddedRuntime parentRegistered nativeOwner recordedParent currentParent
      grantSucceeded markSucceeded = state := by
  simp [repairReadiness, readinessRecoveryEligible, different]

theorem readiness_unregistered_parent_cannot_repair (state : ParentPublication) (runtime embeddedRuntime : DID)
    (nativeOwner recordedParent currentParent : Option String) (grantSucceeded markSucceeded : Bool) :
    repairReadiness state runtime embeddedRuntime false nativeOwner recordedParent currentParent
      grantSucceeded markSucceeded = state := by
  simp [repairReadiness, readinessRecoveryEligible]

/-- A native owner is a DID the store authenticated, so no readiness row is
natively owned by an empty runtime DID; repair refuses one regardless. -/
theorem readiness_empty_runtime_cannot_repair (state : ParentPublication) (embeddedRuntime : DID)
    (parentRegistered : Bool) (nativeOwner recordedParent currentParent : Option String)
    (grantSucceeded markSucceeded : Bool) :
    repairReadiness state "" embeddedRuntime parentRegistered nativeOwner recordedParent currentParent
      grantSucceeded markSucceeded = state := by
  have empty : ("" : String).isEmpty = true := rfl
  simp [repairReadiness, readinessRecoveryEligible, empty]

theorem failed_readiness_grant_cannot_mark_complete :
    (repairReadiness beginParentPublication "runtime" "runtime" true (some "runtime")
      (some "node") (some "node") false true).parentLinked = false := by decide

theorem readiness_grant_survives_failed_marker :
    let first := repairReadiness beginParentPublication "runtime" "runtime" true (some "runtime")
      (some "node") (some "node") true false
    let second := repairReadiness first "runtime" "runtime" true (some "runtime")
      (some "node") (some "node") true true
    first.parentGranted = true ∧ first.parentLinked = false ∧ second.parentLinked = true := by decide

theorem failed_retry_grant_cannot_mark_complete :
    let first := repairReadiness beginParentPublication "runtime" "runtime" true (some "runtime")
      (some "node") (some "node") true false
    let second := repairReadiness first "runtime" "runtime" true (some "runtime")
      (some "node") (some "node") false true
    second.parentGranted = true ∧ second.parentLinked = false := by decide

/-- A stale worker may have observed an incomplete marker before another
worker completed publication and an owner revoked the grant. A detached ACP1
grant can then restore the relationship; a pending marker is not a fence. -/
theorem stale_readiness_repair_can_restore_revocation :
    let linked := repairReadiness beginParentPublication "runtime" "runtime" true (some "runtime")
      (some "node") (some "node") true true
    let revoked := ownerRevokesLinkedParent linked
    (finishStaleParentGrant revoked true true).parentGranted = true := by decide

/-- A reader authenticates a readiness row using its native owner and the
physical live Node, not the row's writable node DID alone. Counts and owners
are observations from the same read transaction. They do not fence later
deletion, replacement, permission revocation, or a downstream write. -/
structure ReadinessObservation where
  requestedRuntime : DID
  embeddedRuntime : DID
  nodeCount : Nat
  readinessCount : Nat
  nodeId : Option String
  nodeOwner : Option DID
  readinessOwner : Option DID
  recordedParent : Option String
  parentLinked : Bool
  parentPresent : Bool
  deriving Repr

def readinessObservationUsable (o : ReadinessObservation) : Bool :=
  !o.requestedRuntime.isEmpty && o.requestedRuntime == o.embeddedRuntime &&
    o.nodeCount == 1 && o.readinessCount == 1 &&
    o.nodeId.any (fun id => !id.isEmpty) && o.nodeOwner.any (fun owner => !owner.isEmpty) &&
    o.readinessOwner == some o.requestedRuntime && o.recordedParent == o.nodeId && o.parentLinked

/-- The completion marker records publication progress; it cannot establish
that an owner has not subsequently revoked the native relationship. -/
theorem readiness_marker_does_not_prove_current_relation :
    let o : ReadinessObservation := ⟨"runtime", "runtime", 1, 1, some "node", some "user",
      some "runtime", some "node", true, false⟩
    readinessObservationUsable o = true ∧ o.parentPresent = false := by decide

theorem readiness_unregistered_owner_is_unusable (o : ReadinessObservation)
    (missing : o.readinessOwner = none) : readinessObservationUsable o = false := by
  simp [readinessObservationUsable, missing]

/-- External premise: `node_did` carries a unique index on both `Node` and
`NodeReadiness`, and a readiness row's `node_doc_id` is immutable, so one store
holds no second Node or readiness row for a runtime and no readiness row whose
recorded parent was cleared; such an observation is unusable regardless. -/
theorem readiness_duplicate_or_unparented_is_unusable (o : ReadinessObservation)
    (excluded : o.nodeCount = 2 ∨ o.readinessCount = 2 ∨ (o.recordedParent = none ∧ o.nodeId.isSome)) :
    readinessObservationUsable o = false := by
  rcases excluded with h | h | ⟨h, hs⟩
  · simp [readinessObservationUsable, h]
  · simp [readinessObservationUsable, h]
  · cases hn : o.nodeId <;> simp_all [readinessObservationUsable]

theorem readiness_pending_is_unusable (o : ReadinessObservation)
    (pending : o.parentLinked = false) : readinessObservationUsable o = false := by
  simp [readinessObservationUsable, pending]

/-- Goal reconciliation uses the live runtime status owner. Persisted
NodeRuntime is observable data and cannot establish that the runtime settled. -/
structure LiveReconcileStatus where
  idle : Bool
  lastResultKnown : Bool
  lastResultError : Bool
  deriving Repr

def goalRuntimeSettled (status : Option LiveReconcileStatus) (_persistedSettled : Bool) : Bool :=
  match status with
  | none => false
  | some live => live.idle && live.lastResultKnown && !live.lastResultError

theorem missing_live_runtime_is_not_settled (persisted : Bool) :
    goalRuntimeSettled none persisted = false := by rfl

theorem persisted_runtime_cannot_change_settled (status : Option LiveReconcileStatus) :
    goalRuntimeSettled status false = goalRuntimeSettled status true := by
  cases status <;> rfl

end Identity.Operations
