import Lean
import Proofs.Store.StoreMigration
import Proofs.Store.StoreMigration.Ownership
import Proofs.Store.Identity.Household

/-!
RC9 create-gate compliance, topological migration staging,
injective document-ID remapping, and deterministic ACP relationship
re-registration.

Every governed collection in `Identity.Household.policy` binds an `@immutable`
parent-ID field (`_nodeID`, `_owning_tenantID`, `_agentID`, `_filed_underID`,
`_controlID`, `_workspaceID`, plus signed `_requestID` on
`request_retry_budgets`) and enforces a create gate (`gatedCreateAllowed` and
`parentLinkAllowed`) at document creation time.

Therefore a staged migration that rebuilds a store under a new policy ID MUST:
1. Migrate documents in strict topological parent-before-child strata
   (`stage0Roots` → `stage1NodeChildren` → `stage2ScopedChildren` →
    `stage3SessionChildren` → `stage4LeafChildren`).
2. Re-register parent ACP relationships (such as `attestor`/`tenant_creator` on
   `Node`, `executor`/`administrator` on `Agent`, and
   `working_agent`/`replier`/`reader_manager` on `AgentSession`) BEFORE creating
   children in the next stratum.
3. Resolve every parent reference through an injective `DocIdMap` from source
   `_docID` (or legacy logical key) to target `_docID`, refusing any orphan or
   parent-kind mismatch.
4. Admit every gated child create ONLY when `Identity.Household.gatedCreateAllowed`
   and `Identity.Household.parentLinkAllowed` hold on the target `Household.State`
   for the document's exact original owner.
-/

namespace StoreMigration.CreateGates

open Identity.Household

/-- Every `@immutable` parent-ID foreign-key field enforced across RC9. -/
inductive ParentField where
  | nodeId
  | owningTenantId
  | agentId
  | filedUnderId
  | requestId
  | controlId
  | workspaceId
  | questionId
  deriving BEq, DecidableEq, Repr, Lean.ToJson

def ParentField.wireName : ParentField → String
  | .nodeId => "_nodeID"
  | .owningTenantId => "_owning_tenantID"
  | .agentId => "_agentID"
  | .filedUnderId => "_filed_underID"
  | .requestId => "_requestID"
  | .controlId => "_controlID"
  | .workspaceId => "_workspaceID"
  | .questionId => "_questionID"

/-- The exact Household parent resource each parent-ID field must reference. -/
def ParentField.expectedParentResource : ParentField → String
  | .nodeId => "nodes"
  | .owningTenantId => "tenants"
  | .agentId => "agents"
  | .filedUnderId => "sessions"
  | .requestId => "delivered_requests"
  | .controlId => "goal_controls"
  | .workspaceId => "source_workspaces"
  | .questionId => "questions"

/-- Topological strata of a staged migration: every parent resource occupies a
strictly lower stratum than every child resource gated on it. -/
inductive MigrationStage where
  | stage0Roots
  | stage1NodeChildren
  | stage2ScopedChildren
  | stage3SessionChildren
  | stage4LeafChildren
  deriving BEq, DecidableEq, Repr, Lean.ToJson

def MigrationStage.rank : MigrationStage → Nat
  | .stage0Roots => 0
  | .stage1NodeChildren => 1
  | .stage2ScopedChildren => 2
  | .stage3SessionChildren => 3
  | .stage4LeafChildren => 4

/-- The stratum of the parent resource referenced by each `ParentField`. -/
def ParentField.parentStage : ParentField → MigrationStage
  | .nodeId => .stage0Roots
  | .questionId => .stage0Roots
  | .owningTenantId => .stage1NodeChildren
  | .agentId => .stage1NodeChildren
  | .workspaceId => .stage1NodeChildren
  | .filedUnderId => .stage2ScopedChildren
  | .requestId => .stage3SessionChildren
  | .controlId => .stage3SessionChildren

/-- Whether a `ParentField` may legally feed a child created in `childStage`. -/
def parentFieldPrecedesStage (field : ParentField) (childStage : MigrationStage) : Bool :=
  decide (field.parentStage.rank < childStage.rank)

/-- Specification of one create-gated Household resource, binding its GraphQL
parent-ID field, policy relation, parent resource, required permission, and
topological migration stratum. -/
structure GatedResourceSpec where
  resource : String
  parentField : ParentField
  policyRelation : String
  parentResource : String
  requiredPermission : String
  stage : MigrationStage
  deriving BEq, DecidableEq, Repr, Lean.ToJson

/-- Complete catalog of every create-gated resource in `Identity.Household.policy`.
Machine-verified below against `Identity.Household.policy` for exact 1:1
bijection and strict DAG ordering. -/
def rc9GatedResources : List GatedResourceSpec :=
  [ -- Stage 1: Node-parented (`_nodeID`)
    { resource := "tenants", parentField := .nodeId, policyRelation := "parent",
      parentResource := "nodes", requiredPermission := "create_tenant",
      stage := .stage1NodeChildren }
  , { resource := "tenant_registrations", parentField := .nodeId, policyRelation := "parent",
      parentResource := "nodes", requiredPermission := "update",
      stage := .stage1NodeChildren }
  , { resource := "shared_inference_backends", parentField := .nodeId, policyRelation := "parent",
      parentResource := "nodes", requiredPermission := "update",
      stage := .stage1NodeChildren }
  , { resource := "secret_configuration", parentField := .nodeId, policyRelation := "parent",
      parentResource := "nodes", requiredPermission := "update",
      stage := .stage1NodeChildren }
  , { resource := "command_task_runs", parentField := .nodeId, policyRelation := "parent",
      parentResource := "nodes", requiredPermission := "update",
      stage := .stage1NodeChildren }
  , { resource := "owed_deliveries", parentField := .nodeId, policyRelation := "parent",
      parentResource := "nodes", requiredPermission := "attest",
      stage := .stage1NodeChildren }
  , { resource := "source_receipts", parentField := .nodeId, policyRelation := "parent",
      parentResource := "nodes", requiredPermission := "attest",
      stage := .stage1NodeChildren }
  , { resource := "question_answers", parentField := .questionId, policyRelation := "parent",
      parentResource := "questions", requiredPermission := "update",
      stage := .stage1NodeChildren }
    -- Stage 2: Tenant-, Workspace-, and Agent-parented (`_owning_tenantID`, `_workspaceID`, `_agentID`)
  , { resource := "tenant_secret_configuration", parentField := .owningTenantId,
      policyRelation := "parent", parentResource := "tenants", requiredPermission := "delete",
      stage := .stage2ScopedChildren }
  , { resource := "source_files", parentField := .workspaceId, policyRelation := "parent",
      parentResource := "source_workspaces", requiredPermission := "update",
      stage := .stage2ScopedChildren }
  , { resource := "sessions", parentField := .agentId, policyRelation := "parent",
      parentResource := "agents", requiredPermission := "invoke",
      stage := .stage2ScopedChildren }
  , { resource := "goal_policies", parentField := .agentId, policyRelation := "parent",
      parentResource := "agents", requiredPermission := "session_admin",
      stage := .stage2ScopedChildren }
  , { resource := "agent_children", parentField := .agentId, policyRelation := "parent",
      parentResource := "agents", requiredPermission := "memory_write",
      stage := .stage2ScopedChildren }
  , { resource := "agent_memory", parentField := .agentId, policyRelation := "parent",
      parentResource := "agents", requiredPermission := "memory_write",
      stage := .stage2ScopedChildren }
  , { resource := "agent_memory_facts", parentField := .agentId, policyRelation := "parent",
      parentResource := "agents", requiredPermission := "memory_write",
      stage := .stage2ScopedChildren }
    -- Stage 3: Session-parented (`_filed_underID`, including `session_access_grants`)
  , { resource := "session_access_grants", parentField := .filedUnderId,
      policyRelation := "session", parentResource := "sessions",
      requiredPermission := "manage_access", stage := .stage3SessionChildren }
  , { resource := "delivered_requests", parentField := .filedUnderId,
      policyRelation := "session", parentResource := "sessions",
      requiredPermission := "deliver", stage := .stage3SessionChildren }
  , { resource := "session_interrupts", parentField := .filedUnderId,
      policyRelation := "parent", parentResource := "sessions",
      requiredPermission := "interrupt", stage := .stage3SessionChildren }
  , { resource := "goal_controls", parentField := .filedUnderId,
      policyRelation := "parent", parentResource := "sessions",
      requiredPermission := "update", stage := .stage3SessionChildren }
  , { resource := "children", parentField := .filedUnderId,
      policyRelation := "parent", parentResource := "sessions",
      requiredPermission := "update", stage := .stage3SessionChildren }
    -- Stage 4: Control-parented (`_controlID`)
  , { resource := "goal_receipts", parentField := .controlId,
      policyRelation := "parent", parentResource := "goal_controls",
      requiredPermission := "update", stage := .stage4LeafChildren } ]

/-- Stratum of every Household resource, including root/ungated resources and
signed `request_retry_budgets` (`_requestID` → `delivered_requests`). -/
def resourceStage (resource : String) : Option MigrationStage :=
  match rc9GatedResources.find? (·.resource == resource) with
  | some spec => some spec.stage
  | none =>
    match resource with
    | "nodes" | "device_groups" | "questions" => some .stage0Roots
    | "agents" | "source_workspaces" | "configuration" | "default_agent_selections"
      | "workspace_roots" | "operations" | "application_pairings" | "pairing_observations"
      | "discovery" | "scoped_discovery" | "enrollment_records" => some .stage1NodeChildren
    | "workspaces" | "tenant_default_agent_selections" | "tenant_configuration"
      | "tenant_pack_approvals" | "tenant_workspace_roots" | "tenant_source_workspaces"
      | "tenant_agents" => some .stage2ScopedChildren
    | "workspace_children" => some .stage3SessionChildren
    | "request_retry_budgets" => some .stage4LeafChildren
    | _ => none

/-- Entry in the migration's document-ID remapping table: maps a source
`(resource, oldDocId)` to its freshly created `(resource, newDocId)`. -/
structure DocIdEntry where
  resource : String
  oldDocId : String
  newDocId : String
  deriving BEq, DecidableEq, Repr, Lean.ToJson

def DocIdMap := List DocIdEntry

def lookupTargetId (m : DocIdMap) (resource oldId : String) : Option String :=
  (m.find? (fun e => e.resource == resource && e.oldDocId == oldId)).map (·.newDocId)

/-- A `DocIdMap` is injective when every `(resource, oldDocId)` appears at most
once and no two entries in the same resource collide on `newDocId`. -/
def docIdMapInjective (m : DocIdMap) : Bool :=
  (m.map (fun e => (e.resource, e.oldDocId))).Nodup &&
    (m.map (fun e => (e.resource, e.newDocId))).Nodup

/-- Result of checking a single migrated document's RC9 create-gate and parent
resolution against the target `Identity.Household.State`. -/
inductive CreateGateVerdict where
  | admitRoot
  | admitGated
  | admitSignedParented
  | refuseUnknownResource
  | refuseMissingParentLink
  | refuseParentFieldMismatch
  | refuseOrphanParent
  | refuseStageOrderViolation
  | refuseCreateGateDenied
  deriving BEq, DecidableEq, Repr, Lean.ToJson

def CreateGateVerdict.admitted : CreateGateVerdict → Bool
  | .admitRoot | .admitGated | .admitSignedParented => true
  | _ => false

/-- Check whether migrating a document of `resource` as `actor` with optional
`(parentField, sourceParentId)` into `targetState` (indexed by `docMap`) obeys
RC9's create-gate, parent-existence, and topological-stratum invariants.
Calls `Identity.Household.gatedCreateAllowed` and
`Identity.Household.parentLinkAllowed` directly against `Identity.Household.policy`. -/
def checkMigratedCreate
    (targetState : State)
    (docMap : DocIdMap)
    (actor resource targetDocId : String)
    (parentLink : Option (ParentField × String)) : CreateGateVerdict :=
  match resourceStage resource with
  | none => .refuseUnknownResource
  | some childStage =>
    match rc9GatedResources.find? (·.resource == resource) with
    | some spec =>
      match parentLink with
      | none => .refuseMissingParentLink
      | some (field, oldParentId) =>
        if field != spec.parentField then
          .refuseParentFieldMismatch
        else if !parentFieldPrecedesStage field childStage then
          .refuseStageOrderViolation
        else
          match lookupTargetId docMap spec.parentResource oldParentId with
          | none => .refuseOrphanParent
          | some targetParentId =>
            let parentExists := targetState.objects.any (fun obj =>
              obj.resource == spec.parentResource && obj.id == targetParentId)
            if !parentExists then
              .refuseOrphanParent
            else
              let rel : Relation :=
                ⟨resource, targetDocId, spec.policyRelation,
                  .object spec.parentResource targetParentId⟩
              if gatedCreateAllowed policy targetState actor resource
                  spec.parentResource targetParentId &&
                 parentLinkAllowed policy targetState actor rel then
                .admitGated
              else
                .refuseCreateGateDenied
    | none =>
      if resource == "request_retry_budgets" then
        match parentLink with
        | none => .refuseMissingParentLink
        | some (field, oldParentId) =>
          if field != .requestId then
            .refuseParentFieldMismatch
          else if !parentFieldPrecedesStage field childStage then
            .refuseStageOrderViolation
          else
            match lookupTargetId docMap "delivered_requests" oldParentId with
            | none => .refuseOrphanParent
            | some targetParentId =>
              if targetState.objects.any (fun obj =>
                  obj.resource == "delivered_requests" && obj.id == targetParentId) then
                .admitSignedParented
              else
                .refuseOrphanParent
      else
        .admitRoot

/-- Decidable equality for `Identity.Household.Subject` and `Relation` so
idempotent relationship deduplication uses exact structural equality. -/
private def subjectDecEq : (a b : Subject) → Decidable (a = b)
  | .wildcard, .wildcard => isTrue rfl
  | .actor x, .actor y =>
    if h : x = y then isTrue (by rw [h]) else isFalse (by intro e; cases e; exact h rfl)
  | .object r1 i1, .object r2 i2 =>
    if hr : r1 = r2 then
      if hi : i1 = i2 then isTrue (by rw [hr, hi])
      else isFalse (by intro e; cases e; exact hi rfl)
    else isFalse (by intro e; cases e; exact hr rfl)
  | .entitySet r1 i1 rel1, .entitySet r2 i2 rel2 =>
    if hr : r1 = r2 then
      if hi : i1 = i2 then
        if hrel : rel1 = rel2 then isTrue (by rw [hr, hi, hrel])
        else isFalse (by intro e; cases e; exact hrel rfl)
      else isFalse (by intro e; cases e; exact hi rfl)
    else isFalse (by intro e; cases e; exact hr rfl)
  | .wildcard, .actor _ | .wildcard, .object _ _ | .wildcard, .entitySet _ _ _
  | .actor _, .wildcard | .actor _, .object _ _ | .actor _, .entitySet _ _ _
  | .object _ _, .wildcard | .object _ _, .actor _ | .object _ _, .entitySet _ _ _
  | .entitySet _ _ _, .wildcard | .entitySet _ _ _, .actor _ | .entitySet _ _ _, .object _ _ =>
    isFalse (by intro e; cases e)

local instance : DecidableEq Subject := subjectDecEq

private def relationDecEq : (a b : Relation) → Decidable (a = b)
  | ⟨r1, i1, rel1, s1⟩, ⟨r2, i2, rel2, s2⟩ =>
    if hr : r1 = r2 then
      if hi : i1 = i2 then
        if hrel : rel1 = rel2 then
          if hs : s1 = s2 then isTrue (by rw [hr, hi, hrel, hs])
          else isFalse (by intro e; cases e; exact hs rfl)
        else isFalse (by intro e; cases e; exact hrel rfl)
      else isFalse (by intro e; cases e; exact hi rfl)
    else isFalse (by intro e; cases e; exact hr rfl)

private def relEqBool (a b : Relation) : Bool :=
  match relationDecEq a b with
  | isTrue _ => true
  | isFalse _ => false

private theorem relEqBool_eq_true (a b : Relation) : relEqBool a b = true ↔ a = b := by
  unfold relEqBool
  cases relationDecEq a b with
  | isTrue h => simp [h]
  | isFalse h => simp [h]

private def relMem (r : Relation) (rels : List Relation) : Bool :=
  rels.any (relEqBool r)

private theorem relMem_iff (r : Relation) (rels : List Relation) :
    relMem r rels = true ↔ r ∈ rels := by
  unfold relMem
  rw [List.any_eq_true]
  constructor
  · rintro ⟨y, hy, heq⟩
    have hEq := (relEqBool_eq_true r y).mp heq
    exact hEq ▸ hy
  · intro hr
    exact ⟨r, hr, (relEqBool_eq_true r r).mpr rfl⟩

/-- Idempotent single-relation insertion into a target `Household.State`'s
relation list (no duplicate tuples on retry/resume). -/
def addRelationIdempotent (rels : List Relation) (r : Relation) : List Relation :=
  if relMem r rels then rels else rels ++ [r]

/-- Deterministically re-register a list of target ACP relationships onto
`state` under the new policy ID. Idempotent under replay and preserves
membership invariance under any permutation of `rels`. -/
def reRegisterRelations (state : State) (rels : List Relation) : State :=
  { state with relations := rels.foldl addRelationIdempotent state.relations }

/-- Every gated resource in `Identity.Household.policy` appears in
`rc9GatedResources`, and every entry in `rc9GatedResources` matches
`Identity.Household.policy`'s exact `(relation, parentResource, required)`
create-gate and `ParentField.expectedParentResource`. -/
theorem rc9_catalog_matches_household_policy_exactly :
    let policyGated := policy.filter (·.create.isSome)
    policyGated.all (fun r => rc9GatedResources.any (·.resource == r.name)) = true ∧
    rc9GatedResources.all (fun spec =>
      spec.parentField.expectedParentResource == spec.parentResource &&
      match policy.find? (·.name == spec.resource) with
      | none => false
      | some r =>
        r.create == some (spec.policyRelation, spec.requiredPermission) &&
        match (r.relations.find? (·.name == spec.policyRelation)).map (·.types) with
        | some [parent] => parent == spec.parentResource
        | _ => false) = true := by
  native_decide

/-- Every Household resource has an assigned migration stratum in `resourceStage`. -/
theorem every_household_resource_has_migration_stage :
    policy.all (fun r => (resourceStage r.name).isSome) = true := by
  native_decide

/-- Strict topological DAG invariant: for every create-gated resource in RC9
(and `request_retry_budgets`), its parent's stratum is strictly lower than the
child's stratum. No cycle or parent-after-child creation is possible. -/
theorem rc9_migration_stages_strictly_topological :
    rc9GatedResources.all (fun spec =>
      parentFieldPrecedesStage spec.parentField spec.stage &&
      match resourceStage spec.parentResource with
      | some pStage => decide (pStage.rank < spec.stage.rank)
      | none => false) = true ∧
    parentFieldPrecedesStage .requestId .stage4LeafChildren = true := by
  native_decide

theorem rc9_catalog_names_are_distinct :
    (rc9GatedResources.map (·.resource)).Nodup := by
  native_decide

private theorem addRelationIdempotent_mem (rels : List Relation) (r x : Relation) :
    x ∈ addRelationIdempotent rels r ↔ x ∈ rels ∨ x = r := by
  unfold addRelationIdempotent
  split
  · rename_i hMemBool
    have hMem : r ∈ rels := (relMem_iff r rels).mp hMemBool
    constructor
    · intro hx; exact Or.inl hx
    · intro hx; rcases hx with hx | rfl
      · exact hx
      · exact hMem
  · simp [List.mem_append]

private theorem foldl_addRelationIdempotent_mem (init rs : List Relation) (x : Relation) :
    x ∈ rs.foldl addRelationIdempotent init ↔ x ∈ init ∨ x ∈ rs := by
  induction rs generalizing init with
  | nil => simp
  | cons r tl ih =>
    simp only [List.foldl_cons]
    rw [ih, addRelationIdempotent_mem]
    simp only [List.mem_cons]
    tauto

theorem reRegisterRelations_mem_iff (state : State) (rs : List Relation) (x : Relation) :
    x ∈ (reRegisterRelations state rs).relations ↔ x ∈ state.relations ∨ x ∈ rs :=
  foldl_addRelationIdempotent_mem state.relations rs x

/-- Re-registering the same ACP relationship list twice produces the exact
same list (idempotent crash-resume replay). -/
theorem reRegisterRelations_idempotent (state : State) (rs : List Relation) :
    reRegisterRelations (reRegisterRelations state rs) rs =
      reRegisterRelations state rs := by
  unfold reRegisterRelations
  simp only [State.mk.injEq, and_true, true_and]
  have hFix : ∀ (cur rest : List Relation),
      (∀ r ∈ rest, r ∈ cur) →
      rest.foldl addRelationIdempotent cur = cur := by
    intro cur rest hAll
    induction rest with
    | nil => rfl
    | cons r tl ih =>
      simp only [List.foldl_cons]
      have hr : r ∈ cur := hAll r (List.mem_cons_self _ _)
      have hStep : addRelationIdempotent cur r = cur := by
        unfold addRelationIdempotent
        have hm : relMem r cur = true := (relMem_iff r cur).mpr hr
        simp [hm]
      rw [hStep]
      exact ih (fun y hy => hAll y (List.mem_cons_of_mem _ hy))
  exact hFix (rs.foldl addRelationIdempotent state.relations) rs (fun r hr =>
    (foldl_addRelationIdempotent_mem state.relations rs r).mpr (Or.inr hr))

/-- Deterministic membership invariance: re-registering any two lists containing
the same ACP relationships yields the exact same relation membership. -/
theorem reRegisterRelations_order_independent
    (state : State) (rs1 rs2 : List Relation)
    (hSame : ∀ r, r ∈ rs1 ↔ r ∈ rs2) (x : Relation) :
    x ∈ (reRegisterRelations state rs1).relations ↔
      x ∈ (reRegisterRelations state rs2).relations := by
  rw [reRegisterRelations_mem_iff, reRegisterRelations_mem_iff, hSame]

theorem reRegisterRelations_preserves_objects (state : State) (rs : List Relation) :
    (reRegisterRelations state rs).objects = state.objects := rfl

/-- Zero-orphan guarantee: any admitted create of a gated resource resolves to
a parent document that already exists in both `docMap` and `targetState.objects`,
and satisfies `Identity.Household.gatedCreateAllowed` on `targetState`. -/
theorem admitted_gated_create_has_live_parent_and_passes_policy
    (targetState : State) (docMap : DocIdMap) (actor resource targetDocId : String)
    (parentLink : Option (ParentField × String))
    (spec : GatedResourceSpec)
    (hSpec : rc9GatedResources.find? (·.resource == resource) = some spec)
    (hAdmit : checkMigratedCreate targetState docMap actor resource targetDocId parentLink =
      .admitGated) :
    ∃ (oldParentId targetParentId : String),
      parentLink = some (spec.parentField, oldParentId) ∧
      lookupTargetId docMap spec.parentResource oldParentId = some targetParentId ∧
      targetState.objects.any (fun obj =>
        obj.resource == spec.parentResource && obj.id == targetParentId) = true ∧
      gatedCreateAllowed policy targetState actor resource
        spec.parentResource targetParentId = true := by
  unfold checkMigratedCreate at hAdmit
  cases hStage : resourceStage resource with
  | none => simp [hStage] at hAdmit
  | some childStage =>
    simp only [hStage, hSpec] at hAdmit
    cases parentLink with
    | none => simp at hAdmit
    | some pair =>
      rcases pair with ⟨field, oldParentId⟩
      simp only at hAdmit
      split at hAdmit
      · simp at hAdmit
      · rename_i hFieldEq
        split at hAdmit
        · simp at hAdmit
        · cases hLookup : lookupTargetId docMap spec.parentResource oldParentId with
          | none => simp [hLookup] at hAdmit
          | some targetParentId =>
            simp only [hLookup] at hAdmit
            split at hAdmit
            · simp at hAdmit
            · rename_i hParentExists
              split at hAdmit
              · rename_i hGate
                have hField : field = spec.parentField := by
                  revert hFieldEq
                  cases field <;> cases spec.parentField <;> decide
                have hExists : targetState.objects.any (fun obj =>
                    obj.resource == spec.parentResource && obj.id == targetParentId) = true := by
                  simpa using hParentExists
                have hAllowed := (Bool.and_eq_true _ _).mp hGate
                exact ⟨oldParentId, targetParentId, by rw [hField], hLookup, hExists, hAllowed.1⟩
              · simp at hAdmit

/-- End-to-end concrete RC9 5-stage household migration fixture: exercises all 7
parent-ID bindings (`_nodeID`, `_owning_tenantID`, `_agentID`, `_filed_underID`,
`_controlID`, `_requestID`, `_workspaceID`), User / Node / derived-Agent
ownership, pre-child ACP relationship registration, and post-migration access
control. -/
def rc9MigratedDocMap : DocIdMap :=
  [ ⟨"nodes", "old-node", "new-node"⟩
  , ⟨"questions", "old-question", "new-question"⟩
  , ⟨"tenants", "old-tenant", "new-tenant"⟩
  , ⟨"agents", "old-agent", "new-agent"⟩
  , ⟨"source_workspaces", "old-ws", "new-ws"⟩
  , ⟨"sessions", "old-user-sess", "new-user-sess"⟩
  , ⟨"sessions", "old-agent-sess", "new-agent-sess"⟩
  , ⟨"delivered_requests", "old-req", "new-req"⟩
  , ⟨"goal_controls", "old-ctrl", "new-ctrl"⟩ ]

def rc9Stage0State : State :=
  let s0 : State :=
    { objects := [⟨"nodes", "new-node", "user"⟩, ⟨"questions", "new-question", "agent"⟩],
      relations := [], enrolled := [] }
  reRegisterRelations s0
    [ ⟨"nodes", "new-node", "administrator", .actor "admin"⟩
    , ⟨"nodes", "new-node", "runtime_reader", .actor "runtime"⟩
    , ⟨"nodes", "new-node", "attestor", .actor "runtime"⟩
    , ⟨"nodes", "new-node", "tenant_creator", .actor "runtime"⟩
    , ⟨"questions", "new-question", "recipient", .actor "user"⟩ ]

def rc9Stage1State : State :=
  let s1 : State :=
    { rc9Stage0State with
      objects :=
        ⟨"tenants", "new-tenant", "runtime"⟩ ::
        ⟨"tenant_registrations", "new-treg", "user"⟩ ::
        ⟨"shared_inference_backends", "new-backend-meta", "user"⟩ ::
        ⟨"secret_configuration", "new-backend", "user"⟩ ::
        ⟨"command_task_runs", "new-cmd-run", "user"⟩ ::
        ⟨"owed_deliveries", "new-owed", "runtime"⟩ ::
        ⟨"source_receipts", "new-receipt", "runtime"⟩ ::
        ⟨"question_answers", "new-answer", "agent"⟩ ::
        ⟨"source_workspaces", "new-ws", "user"⟩ ::
        ⟨"agents", "new-agent", "user"⟩ ::
        rc9Stage0State.objects }
  reRegisterRelations s1
    [ ⟨"tenants", "new-tenant", "parent", .object "nodes" "new-node"⟩
    , ⟨"tenants", "new-tenant", "tenant_owner", .actor "tenant-owner"⟩
    , ⟨"question_answers", "new-answer", "parent", .object "questions" "new-question"⟩
    , ⟨"question_answers", "new-answer", "recipient", .actor "user"⟩
    , ⟨"source_workspaces", "new-ws", "parent", .object "nodes" "new-node"⟩
    , ⟨"agents", "new-agent", "parent", .object "nodes" "new-node"⟩
    , ⟨"agents", "new-agent", "executor", .actor "agent"⟩
    , ⟨"agents", "new-agent", "administrator", .entitySet "nodes" "new-node" "owner"⟩
    , ⟨"agents", "new-agent", "administrator", .entitySet "nodes" "new-node" "administrator"⟩
    , ⟨"agents", "new-agent", "host", .actor "runtime"⟩ ]

def rc9Stage2State : State :=
  let s2 : State :=
    { rc9Stage1State with
      objects :=
        ⟨"tenant_secret_configuration", "new-pack-secret", "tenant-owner"⟩ ::
        ⟨"source_files", "new-src-file", "user"⟩ ::
        ⟨"sessions", "new-user-sess", "user"⟩ ::
        ⟨"sessions", "new-agent-sess", "agent"⟩ ::
        ⟨"goal_policies", "new-goal-pol", "user"⟩ ::
        ⟨"agent_children", "new-cb", "agent"⟩ ::
        ⟨"agent_memory", "new-mem", "agent"⟩ ::
        ⟨"agent_memory_facts", "new-fact", "agent"⟩ ::
        rc9Stage1State.objects }
  reRegisterRelations s2
    [ ⟨"sessions", "new-user-sess", "parent", .object "agents" "new-agent"⟩
    , ⟨"sessions", "new-user-sess", "working_agent", .actor "agent"⟩
    , ⟨"sessions", "new-user-sess", "replier", .actor "replier"⟩
    , ⟨"sessions", "new-user-sess", "reader_manager", .entitySet "agents" "new-agent" "administrator"⟩
    , ⟨"sessions", "new-agent-sess", "parent", .object "agents" "new-agent"⟩
    , ⟨"sessions", "new-agent-sess", "working_agent", .actor "agent"⟩
    , ⟨"sessions", "new-agent-sess", "reader_manager", .entitySet "agents" "new-agent" "administrator"⟩ ]

def rc9Stage3State : State :=
  let s3 : State :=
    { rc9Stage2State with
      objects :=
        ⟨"session_access_grants", "new-grant", "user"⟩ ::
        ⟨"delivered_requests", "new-req", "replier"⟩ ::
        ⟨"session_interrupts", "new-int", "agent"⟩ ::
        ⟨"goal_controls", "new-ctrl", "user"⟩ ::
        ⟨"children", "new-msg", "agent"⟩ ::
        rc9Stage2State.objects }
  reRegisterRelations s3
    [ ⟨"session_access_grants", "new-grant", "session", .object "sessions" "new-user-sess"⟩
    , ⟨"delivered_requests", "new-req", "parent", .object "agents" "new-agent"⟩
    , ⟨"delivered_requests", "new-req", "session", .object "sessions" "new-user-sess"⟩
    , ⟨"delivered_requests", "new-req", "working_agent", .actor "agent"⟩
    , ⟨"session_interrupts", "new-int", "parent", .object "sessions" "new-user-sess"⟩
    , ⟨"goal_controls", "new-ctrl", "parent", .object "sessions" "new-user-sess"⟩
    , ⟨"goal_controls", "new-ctrl", "working_agent", .actor "agent"⟩
    , ⟨"children", "new-msg", "parent", .object "sessions" "new-user-sess"⟩
    , ⟨"children", "new-msg", "working_agent", .actor "agent"⟩ ]

/-- Input for the RC9 create-gate conformance family evaluated directly against
`Identity.Household.policy` and the staged RC9 target snapshots. -/
structure Rc9CreateGateCase where
  stage : MigrationStage
  actor : String
  resource : String
  targetDocId : String
  parentField : Option ParentField
  oldParentId : Option String
  deriving BEq, DecidableEq, Repr, Lean.ToJson

def evaluateRc9CreateGateCase (c : Rc9CreateGateCase) : CreateGateVerdict :=
  let state :=
    match c.stage with
    | .stage0Roots => { objects := [], relations := [], enrolled := [] }
    | .stage1NodeChildren => rc9Stage0State
    | .stage2ScopedChildren => rc9Stage1State
    | .stage3SessionChildren => rc9Stage2State
    | .stage4LeafChildren => rc9Stage3State
  let link :=
    match c.parentField, c.oldParentId with
    | some f, some pid => some (f, pid)
    | _, _ => none
  checkMigratedCreate state rc9MigratedDocMap c.actor c.resource c.targetDocId link

def rc9AuthorizedMigrationCases : List Rc9CreateGateCase :=
  [ -- Stage 1 (`_nodeID`)
    ⟨.stage1NodeChildren, "runtime", "tenants", "new-tenant", some .nodeId, some "old-node"⟩
  , ⟨.stage1NodeChildren, "user", "tenant_registrations", "new-treg", some .nodeId, some "old-node"⟩
  , ⟨.stage1NodeChildren, "user", "shared_inference_backends", "new-backend-meta", some .nodeId, some "old-node"⟩
  , ⟨.stage1NodeChildren, "user", "secret_configuration", "new-backend", some .nodeId, some "old-node"⟩
  , ⟨.stage1NodeChildren, "user", "command_task_runs", "new-cmd-run", some .nodeId, some "old-node"⟩
  , ⟨.stage1NodeChildren, "runtime", "owed_deliveries", "new-owed", some .nodeId, some "old-node"⟩
  , ⟨.stage1NodeChildren, "runtime", "source_receipts", "new-receipt", some .nodeId, some "old-node"⟩
  , ⟨.stage1NodeChildren, "agent", "question_answers", "new-answer", some .questionId, some "old-question"⟩
    -- Stage 2 (`_owning_tenantID`, `_workspaceID`, `_agentID`)
  , ⟨.stage2ScopedChildren, "tenant-owner", "tenant_secret_configuration", "new-pack-secret", some .owningTenantId, some "old-tenant"⟩
  , ⟨.stage2ScopedChildren, "user", "source_files", "new-src-file", some .workspaceId, some "old-ws"⟩
  , ⟨.stage2ScopedChildren, "user", "sessions", "new-user-sess", some .agentId, some "old-agent"⟩
  , ⟨.stage2ScopedChildren, "agent", "sessions", "new-agent-sess", some .agentId, some "old-agent"⟩
  , ⟨.stage2ScopedChildren, "user", "goal_policies", "new-goal-pol", some .agentId, some "old-agent"⟩
  , ⟨.stage2ScopedChildren, "agent", "agent_children", "new-cb", some .agentId, some "old-agent"⟩
  , ⟨.stage2ScopedChildren, "agent", "agent_memory", "new-mem", some .agentId, some "old-agent"⟩
  , ⟨.stage2ScopedChildren, "agent", "agent_memory_facts", "new-fact", some .agentId, some "old-agent"⟩
    -- Stage 3 (`_filed_underID`, including `session_access_grants`)
  , ⟨.stage3SessionChildren, "user", "session_access_grants", "new-grant", some .filedUnderId, some "old-user-sess"⟩
  , ⟨.stage3SessionChildren, "replier", "delivered_requests", "new-req", some .filedUnderId, some "old-user-sess"⟩
  , ⟨.stage3SessionChildren, "agent", "session_interrupts", "new-int", some .filedUnderId, some "old-user-sess"⟩
  , ⟨.stage3SessionChildren, "user", "goal_controls", "new-ctrl", some .filedUnderId, some "old-user-sess"⟩
  , ⟨.stage3SessionChildren, "agent", "children", "new-msg", some .filedUnderId, some "old-user-sess"⟩
    -- Stage 4 (`_controlID`, `_requestID`)
  , ⟨.stage4LeafChildren, "agent", "goal_receipts", "new-rcpt", some .controlId, some "old-ctrl"⟩
  , ⟨.stage4LeafChildren, "agent", "request_retry_budgets", "new-budget", some .requestId, some "old-req"⟩ ]

def rc9RefusedMigrationCases : List Rc9CreateGateCase :=
  [ -- Forged creates (unauthorized actor for RC9 create gates)
    ⟨.stage1NodeChildren, "agent", "command_task_runs", "bad-cmd", some .nodeId, some "old-node"⟩
  , ⟨.stage1NodeChildren, "outsider", "secret_configuration", "bad-sec", some .nodeId, some "old-node"⟩
  , ⟨.stage1NodeChildren, "user", "question_answers", "bad-recipient-answer", some .questionId, some "old-question"⟩
  , ⟨.stage1NodeChildren, "outsider", "question_answers", "bad-outsider-answer", some .questionId, some "old-question"⟩
  , ⟨.stage2ScopedChildren, "outsider", "agent_memory", "bad-mem", some .agentId, some "old-agent"⟩
  , ⟨.stage3SessionChildren, "agent", "session_access_grants", "bad-grant", some .filedUnderId, some "old-user-sess"⟩
  , ⟨.stage3SessionChildren, "outsider", "delivered_requests", "bad-req", some .filedUnderId, some "old-user-sess"⟩
  , ⟨.stage3SessionChildren, "replier", "delivered_requests", "bad-unattended-req", some .filedUnderId, some "old-agent-sess"⟩
    -- Orphan / missing / mismatched parent links
  , ⟨.stage3SessionChildren, "agent", "children", "orphan-msg", some .filedUnderId, some "nonexistent-sess"⟩
  , ⟨.stage3SessionChildren, "agent", "children", "unlinked-msg", none, none⟩
  , ⟨.stage3SessionChildren, "agent", "children", "wrong-field-msg", some .agentId, some "old-agent"⟩
  , ⟨.stage4LeafChildren, "agent", "request_retry_budgets", "orphan-budget", some .requestId, some "nonexistent-req"⟩ ]

theorem rc9_doc_map_is_injective : docIdMapInjective rc9MigratedDocMap = true := by
  native_decide

/-- Every authorized document across all 5 RC9 migration stages passes its
exact `Identity.Household.policy` create gate and parent-link check. -/
theorem rc9_full_staged_migration_admits_all_valid_documents :
    rc9AuthorizedMigrationCases.all (fun c => (evaluateRc9CreateGateCase c).admitted) = true := by
  native_decide

/-- Every forged, unauthorized, orphan, unlinked, or parent-mismatched create
is refused by `checkMigratedCreate`. -/
theorem rc9_forged_and_orphan_creates_are_refused :
    rc9RefusedMigrationCases.all (fun c => !(evaluateRc9CreateGateCase c).admitted) = true := by
  native_decide

/-- Post-migration ACP soundness on the rebuilt RC9 household: authorized
actors retain access (`admin` reads `Agent`, `agent` reads/updates its session
and children, `replier` reads and delivers into the granted session), while an
outsider has zero access and `replier` gains no access to the ungranted
unattended session. -/
theorem rc9_migrated_state_preserves_acl_without_escalation :
    allowedIn policy 8 rc9Stage3State "admin" "agents" "new-agent" "read" = true ∧
    allowedIn policy 8 rc9Stage3State "agent" "sessions" "new-user-sess" "update" = true ∧
    allowedIn policy 8 rc9Stage3State "agent" "children" "new-msg" "read" = true ∧
    allowedIn policy 8 rc9Stage3State "replier" "sessions" "new-user-sess" "deliver" = true ∧
    allowedIn policy 8 rc9Stage3State "replier" "sessions" "new-agent-sess" "deliver" = false ∧
    allowedIn policy 8 rc9Stage3State "outsider" "agents" "new-agent" "read" = false ∧
    allowedIn policy 8 rc9Stage3State "outsider" "sessions" "new-user-sess" "read" = false ∧
    allowedIn policy 8 rc9Stage3State "outsider" "children" "new-msg" "read" = false ∧
    allowedIn policy 8 rc9Stage3State "agent" "sessions" "new-user-sess" "manage_access" = false ∧
    allowedIn policy 8 rc9Stage3State "user" "questions" "new-question" "answer" = true ∧
    allowedIn policy 8 rc9Stage3State "user" "question_answers" "new-answer" "read" = true ∧
    allowedIn policy 8 rc9Stage3State "outsider" "questions" "new-question" "read" = false ∧
    allowedIn policy 8 rc9Stage3State "outsider" "question_answers" "new-answer" "read" = false := by
  native_decide

end StoreMigration.CreateGates
