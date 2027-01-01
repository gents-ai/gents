import Lean
import Proofs.Store.Identity.Household
import Proofs.Store.Identity.ConfigurationCreateGates
import Proofs.Store.Identity.SourceWorkspaceAccess
import Proofs.Store.Identity.Tenant
import Proofs.Store.StoreMigration.CreateGates

/-!
ACP relationship filtering and RC8 → RC9 parent-node key relation backfill for
staged store migrations (`gents_store::local::store_migration`).

Two pure decisions govern how source ACP relationships transition into RC9's
Household policy (`Identity.Household.policy`):

1. **Source relation disposition (`migrateHouseholdRelation`):**
   - Native `"owner"` is skipped (assigned automatically by DefraDB at create).
   - Explicitly audited retired and resource-moved relations are dropped:
     * `tenants#mailbox_recipient` (retired when Mailbox was removed).
     * `agent_children#{working_agent, reader, replier, archive, reader_manager}`
       and `agent_children#parent -> sessions` (retired when
       `ExternalImportCursor` moved from `sessions` to `agent_children`).
     * `session_access_grants#{parent, reader_manager, local_publication, pending_parent}`
       (retired when `SessionAccessGrant` moved from `enrollment_records` to
       `session_access_grants`).
   - Every relation declared on the target resource in
     `Identity.Household.policy` with an admitted subject type is kept.
   - Any other undeclared relation or subject-type mismatch is refused
     (`refuseUndeclared`); migration never silently drops unknown relations.

2. **Node create-gate key relation backfill (`backfillNodeKeyRelations`):**
   RC8 homes (`lineage: 3` and `lineage: 4`) granted a Node's own runtime key
   (`node.node_did`) only `["runtime_reader", "attestor"]` (or pre-attestor
   `["runtime_reader"]`), omitting `"tenant_creator"` later added to
   `Identity.ConfigurationCreateGates.nodeKeyRelations` when `tenants` gained
   `collection: create: parent->create_tenant`. During migration from older
   lineages (`fromLineage < 7`), migration backfills only the zero-node-admin
   create-gate relations from `Identity.ConfigurationCreateGates.nodeKeyRelations`
   (`["attestor", "tenant_creator"]`) onto `Node` for `node.node_did`. It never
   re-grants a revoked `runtime_reader` and never grants `administrator`,
   `read`, `update`, `delete`, or `manage_agents`
   (`Identity.Tenant.tenant_creator_grants_no_node_admin`,
   `Identity.SourceWorkspaceAccess.an_attestor_grants_only_attest`).
-/

namespace StoreMigration.AcpRelationMigration

open Identity.Household

/-- How staged migration handles one exported ACP relationship on a Household
document when replaying it into RC9. -/
inductive AcpRelationDisposition where
  | keep
  | skipNativeOwner
  | dropRetired
  | refuseUndeclared
  deriving BEq, DecidableEq, Repr, Lean.ToJson

/-- Explicitly audited RC8 → RC9 retired or resource-moved Household relations.
Proved below to be strictly disjoint from `Identity.Household.policy`. -/
def isRetiredHouseholdRelation (targetResource relation subjectType : String) : Bool :=
  match targetResource, relation, subjectType with
  | "tenants", "mailbox_recipient", _ => true
  | "agent_children", "working_agent", _ => true
  | "agent_children", "reader", _ => true
  | "agent_children", "replier", _ => true
  | "agent_children", "archive", _ => true
  | "agent_children", "reader_manager", _ => true
  | "agent_children", "parent", "sessions" => true
  | "session_access_grants", "parent", _ => true
  | "session_access_grants", "reader_manager", _ => true
  | "session_access_grants", "local_publication", _ => true
  | "session_access_grants", "pending_parent", _ => true
  | _, _, _ => false

/-- Whether `(targetResource, relation, subjectType)` is declared by the target
Household policy (`Identity.Household.policy`). -/
def isAdmittedHouseholdRelation (targetResource relation subjectType : String) : Bool :=
  match policy.find? (·.name == targetResource) with
  | none => false
  | some res =>
    match res.relations.find? (·.name == relation) with
    | none => false
    | some relDef => relDef.types.contains subjectType

/-- Pure disposition decision for one source ACP relationship targeting a
Household resource in RC9. -/
def migrateHouseholdRelation
    (targetResource relation subjectType : String) : AcpRelationDisposition :=
  if relation == "owner" then
    .skipNativeOwner
  else if isRetiredHouseholdRelation targetResource relation subjectType then
    .dropRetired
  else if isAdmittedHouseholdRelation targetResource relation subjectType then
    .keep
  else
    .refuseUndeclared

/-- True iff `relation` is declared on `nodes` in `Identity.Household.policy`
and appears ONLY in `nodes`'s create-gate permissions (`create_tenant` or
`attest`), granting zero `read`, `update`, `delete`, or `manage_agents`. -/
private def nodeRelationGrantsOnlyCreateGates (relation : String) : Bool :=
  match policy.find? (·.name == "nodes") with
  | none => false
  | some nodeRes =>
    nodeRes.relations.any (·.name == relation) &&
    nodeRes.permissions.all fun perm =>
      !perm.relations.contains relation ||
        (perm.name == "create_tenant" || perm.name == "attest")

/-- The subset of `Identity.ConfigurationCreateGates.nodeKeyRelations` that
grants only Node create-gate permissions (`attest` and `create_tenant`) with
zero node read or administration authority. -/
def nodeCreateGateKeyRelations : List String :=
  Identity.ConfigurationCreateGates.nodeKeyRelations.filter nodeRelationGrantsOnlyCreateGates

/-- Missing zero-node-admin create-gate key relations to backfill onto a `Node`
for its own `node.node_did` during migration from `fromLineage`. -/
def backfillNodeKeyRelations (fromLineage : Nat) (existingNodeKeyRels : List String) :
    List String :=
  if fromLineage < 7 then
    nodeCreateGateKeyRelations.filter fun rel => !existingNodeKeyRels.contains rel
  else
    []

private theorem every_policy_triple_is_kept_and_not_retired :
    policy.all (fun r =>
      r.relations.all (fun rel =>
        rel.types.all (fun t =>
          !isRetiredHouseholdRelation r.name rel.name t &&
          migrateHouseholdRelation r.name rel.name t == .keep))) = true := by
  native_decide

/-- No relation declared in `Identity.Household.policy` is ever classified as
retired; every valid RC9 Household relationship is kept. -/
theorem admitted_household_relation_is_kept (res rel subj : String)
    (hAdmit : isAdmittedHouseholdRelation res rel subj = true) :
    isRetiredHouseholdRelation res rel subj = false ∧
      migrateHouseholdRelation res rel subj = .keep := by
  unfold isAdmittedHouseholdRelation at hAdmit
  cases hRes : policy.find? (·.name == res) with
  | none => simp [hRes] at hAdmit
  | some r =>
    simp only [hRes] at hAdmit
    cases hRel : r.relations.find? (·.name == rel) with
    | none => simp [hRel] at hAdmit
    | some rd =>
      simp only [hRel] at hAdmit
      have hrMem : r ∈ policy := List.mem_of_find?_eq_some hRes
      have hrName : r.name = res := by
        have h := List.find?_some hRes
        simpa using h
      have hrdMem : rd ∈ r.relations := List.mem_of_find?_eq_some hRel
      have hrdName : rd.name = rel := by
        have h := List.find?_some hRel
        simpa using h
      have hSubjMem : subj ∈ rd.types := by
        simpa [List.contains_iff_mem] using hAdmit
      have hAll := List.all_eq_true.mp every_policy_triple_is_kept_and_not_retired r hrMem
      have hRelAll := List.all_eq_true.mp hAll rd hrdMem
      have hSubjAll := List.all_eq_true.mp hRelAll subj hSubjMem
      have hPair := (Bool.and_eq_true _ _).mp hSubjAll
      rw [hrName, hrdName] at hPair
      have hKeep : migrateHouseholdRelation res rel subj = .keep := by
        have hEq := hPair.2
        cases hDisp : migrateHouseholdRelation res rel subj <;>
          rw [hDisp] at hEq <;>
          first | rfl | exact absurd hEq (by decide)
      exact ⟨by simpa using hPair.1, hKeep⟩

/-- Every explicitly retired RC8 → RC9 relation is genuinely absent from
`Identity.Household.policy`. -/
theorem retired_relations_are_not_admitted (res rel subj : String)
    (hRet : isRetiredHouseholdRelation res rel subj = true) :
    isAdmittedHouseholdRelation res rel subj = false := by
  cases hAdmit : isAdmittedHouseholdRelation res rel subj with
  | false => rfl
  | true =>
    have hNotRet := (admitted_household_relation_is_kept res rel subj hAdmit).1
    rw [hRet] at hNotRet
    contradiction

/-- `nodeCreateGateKeyRelations` resolves to `["attestor", "tenant_creator"]`
and is a strict subset of `Identity.ConfigurationCreateGates.nodeKeyRelations`. -/
theorem node_create_gate_key_relations_exact :
    nodeCreateGateKeyRelations = ["attestor", "tenant_creator"] ∧
    nodeCreateGateKeyRelations.all
      (fun r => Identity.ConfigurationCreateGates.nodeKeyRelations.contains r) = true := by
  decide

/-- Zero privilege escalation: granting all `nodeCreateGateKeyRelations` to a
Node's own key grants ONLY `create_tenant` and `attest` on `nodes`, never
`read`, `update`, `delete`, or `manage_agents`, and never admits Node-admin
create gates (`tenant_registrations`, `shared_inference_backends`,
`secret_configuration`, `command_task_runs`). Grounded in
`Identity.Tenant.tenant_creator_grants_no_node_admin` and
`Identity.SourceWorkspaceAccess.an_attestor_grants_only_attest`. -/
theorem node_create_gate_key_relations_grant_no_node_admin_or_read :
    let base : State :=
      { objects := [⟨"nodes", "new-node", "user"⟩]
        relations := nodeCreateGateKeyRelations.map fun rel =>
          ⟨"nodes", "new-node", rel, .actor "runtime"⟩
        enrolled := [] }
    allowedIn policy 8 base "runtime" "nodes" "new-node" "create_tenant" = true ∧
    allowedIn policy 8 base "runtime" "nodes" "new-node" "attest" = true ∧
    allowedIn policy 8 base "runtime" "nodes" "new-node" "read" = false ∧
    allowedIn policy 8 base "runtime" "nodes" "new-node" "update" = false ∧
    allowedIn policy 8 base "runtime" "nodes" "new-node" "delete" = false ∧
    allowedIn policy 8 base "runtime" "nodes" "new-node" "manage_agents" = false ∧
    gatedCreateAllowed policy base "runtime" "tenants" "nodes" "new-node" = true ∧
    gatedCreateAllowed policy base "runtime" "owed_deliveries" "nodes" "new-node" = true ∧
    gatedCreateAllowed policy base "runtime" "source_receipts" "nodes" "new-node" = true ∧
    gatedCreateAllowed policy base "runtime" "tenant_registrations" "nodes" "new-node" = false ∧
    gatedCreateAllowed policy base "runtime" "shared_inference_backends" "nodes" "new-node" = false ∧
    gatedCreateAllowed policy base "runtime" "secret_configuration" "nodes" "new-node" = false ∧
    gatedCreateAllowed policy base "runtime" "command_task_runs" "nodes" "new-node" = false := by
  have _ := Identity.Tenant.tenant_creator_grants_no_node_admin
  have _ := Identity.SourceWorkspaceAccess.an_attestor_grants_only_attest
  native_decide

/-- Exact reproduction of the RC8 (`lineage: 3` & `lineage: 4`) real-world
failure and backfill fix:
- Without backfill, a Node with RC8's `["runtime_reader", "attestor"]` refuses
  custodian `runtime` creating `tenants` with `.refuseCreateGateDenied`.
- After applying `backfillNodeKeyRelations`, `runtime` passes create-gate
  preflight for `tenants`, `owed_deliveries`, and `source_receipts`, while
  `outsider` and `agent` are still refused on `tenants` and `runtime` is still
  refused on Node-admin create gates (`secret_configuration`, `command_task_runs`). -/
theorem backfilled_rc8_node_admits_custodian_tenant_and_refuses_outsider :
    let rc8NodeRels := ["runtime_reader", "attestor"]
    let docMap : CreateGates.DocIdMap := [⟨"nodes", "old-node", "new-node"⟩]
    let preBackfill : State :=
      { objects := [⟨"nodes", "new-node", "user"⟩]
        relations := rc8NodeRels.map fun r => ⟨"nodes", "new-node", r, .actor "runtime"⟩
        enrolled := [] }
    let added := backfillNodeKeyRelations 4 rc8NodeRels
    let postBackfill :=
      CreateGates.reRegisterRelations preBackfill
        (added.map fun r => ⟨"nodes", "new-node", r, .actor "runtime"⟩)
    CreateGates.checkMigratedCreate preBackfill docMap "runtime" "tenants" "new-tenant"
        (some (.nodeId, "old-node")) = .refuseCreateGateDenied ∧
    added = ["tenant_creator"] ∧
    backfillNodeKeyRelations 3 rc8NodeRels = ["tenant_creator"] ∧
    CreateGates.checkMigratedCreate postBackfill docMap "runtime" "tenants" "new-tenant"
        (some (.nodeId, "old-node")) = .admitGated ∧
    CreateGates.checkMigratedCreate postBackfill docMap "runtime" "owed_deliveries" "new-owed"
        (some (.nodeId, "old-node")) = .admitGated ∧
    CreateGates.checkMigratedCreate postBackfill docMap "runtime" "source_receipts" "new-rcpt"
        (some (.nodeId, "old-node")) = .admitGated ∧
    CreateGates.checkMigratedCreate postBackfill docMap "outsider" "tenants" "bad-tenant"
        (some (.nodeId, "old-node")) = .refuseCreateGateDenied ∧
    CreateGates.checkMigratedCreate postBackfill docMap "agent" "tenants" "bad-tenant-2"
        (some (.nodeId, "old-node")) = .refuseCreateGateDenied ∧
    CreateGates.checkMigratedCreate postBackfill docMap "runtime" "secret_configuration" "bad-sec"
        (some (.nodeId, "old-node")) = .refuseCreateGateDenied ∧
    CreateGates.checkMigratedCreate postBackfill docMap "runtime" "command_task_runs" "bad-cmd"
        (some (.nodeId, "old-node")) = .refuseCreateGateDenied := by
  native_decide

/-- Applying `backfillNodeKeyRelations` is idempotent: once backfilled
relations are present, a second pass adds nothing. -/
theorem backfill_node_key_relations_idempotent (fromLineage : Nat) (existing : List String) :
    backfillNodeKeyRelations fromLineage
      (existing ++ backfillNodeKeyRelations fromLineage existing) = [] := by
  unfold backfillNodeKeyRelations
  split
  · rw [List.filter_eq_nil_iff]
    intro r hr hNot
    simp [List.contains_iff_mem] at hNot
    tauto
  · rfl

/-- Current and future lineages (`≥ 7`) never backfill legacy RC8 node key
relations. -/
theorem backfill_node_key_relations_current_lineage_empty
    (fromLineage : Nat) (existing : List String) (h : 7 ≤ fromLineage) :
    backfillNodeKeyRelations fromLineage existing = [] := by
  unfold backfillNodeKeyRelations
  have hNotLt : ¬ fromLineage < 7 := Nat.not_lt.mpr h
  simp [hNotLt]

/-- Conformance input for `migrateHouseholdRelation`. -/
structure AcpRelationMigrationCase where
  targetResource : String
  relation : String
  subjectType : String
  deriving BEq, DecidableEq, Repr, Lean.ToJson

/-- Conformance input for `backfillNodeKeyRelations`. -/
structure NodeKeyBackfillCase where
  fromLineage : Nat
  existingNodeKeyRels : List String
  deriving BEq, DecidableEq, Repr, Lean.ToJson

def acpRelationMigrationCases : List AcpRelationMigrationCase :=
  [ -- Native owner skipped
    ⟨"nodes", "owner", "actor"⟩
  , ⟨"tenants", "owner", "actor"⟩
    -- Audited retired / moved relations dropped
  , ⟨"tenants", "mailbox_recipient", "actor"⟩
  , ⟨"agent_children", "working_agent", "actor"⟩
  , ⟨"agent_children", "reader", "actor"⟩
  , ⟨"agent_children", "replier", "actor"⟩
  , ⟨"agent_children", "archive", "agents->archive_worker"⟩
  , ⟨"agent_children", "reader_manager", "agents->administrator"⟩
  , ⟨"agent_children", "parent", "sessions"⟩
  , ⟨"session_access_grants", "parent", "nodes"⟩
  , ⟨"session_access_grants", "reader_manager", "device_groups->member"⟩
  , ⟨"session_access_grants", "local_publication", "actor"⟩
  , ⟨"session_access_grants", "pending_parent", "actor"⟩
    -- Valid target Household relations kept
  , ⟨"nodes", "runtime_reader", "actor"⟩
  , ⟨"nodes", "attestor", "actor"⟩
  , ⟨"nodes", "tenant_creator", "actor"⟩
  , ⟨"nodes", "administrator", "actor"⟩
  , ⟨"tenants", "parent", "nodes"⟩
  , ⟨"tenants", "tenant_owner", "actor"⟩
  , ⟨"tenants", "administrator", "actor"⟩
  , ⟨"tenants", "member", "actor"⟩
  , ⟨"tenants", "agent_manager", "tenants->tenant_owner"⟩
  , ⟨"agent_children", "parent", "agents"⟩
  , ⟨"session_access_grants", "session", "sessions"⟩
  , ⟨"session_access_grants", "reader", "actor"⟩
  , ⟨"session_access_grants", "writer", "actor"⟩
  , ⟨"sessions", "parent", "agents"⟩
  , ⟨"sessions", "working_agent", "actor"⟩
  , ⟨"sessions", "replier", "actor"⟩
  , ⟨"sessions", "reader_manager", "agents->administrator"⟩
  , ⟨"agents", "administrator", "nodes->owner"⟩
    -- Undeclared relations & subject mismatches refused (fail closed)
  , ⟨"tenants", "bogus_relation", "actor"⟩
  , ⟨"nodes", "mailbox_recipient", "actor"⟩
  , ⟨"tenants", "parent", "agents"⟩
  , ⟨"session_access_grants", "session", "nodes"⟩
  , ⟨"unknown_resource", "parent", "nodes"⟩ ]

def nodeKeyBackfillCases : List NodeKeyBackfillCase :=
  [ ⟨3, ["runtime_reader", "attestor"]⟩
  , ⟨4, ["runtime_reader", "attestor"]⟩
  , ⟨3, ["runtime_reader"]⟩
  , ⟨4, []⟩
  , ⟨4, ["attestor"]⟩
  , ⟨4, ["runtime_reader", "attestor", "tenant_creator"]⟩
  , ⟨5, ["runtime_reader", "attestor"]⟩
  , ⟨6, ["runtime_reader", "attestor", "tenant_creator"]⟩
  , ⟨7, ["runtime_reader", "attestor"]⟩
  , ⟨8, []⟩ ]

end StoreMigration.AcpRelationMigration
