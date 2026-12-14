/-! Keyed tool-permission projection scope and equivalence to full reconciliation.

A single document mutation `(collection, docId)` can change the projected node
grants of only the Agents reachable from the written document's prior or
post-write identity; every other Agent's desired grants are unchanged. Full
reconciliation (`reconcile`, `source_changed`, schema operations without a
document ID, or an uninitialized projection index) remains full.

External premises:
- `Agent.agent_did` carries `@index(unique: true) @immutable` on local writes
  (`crates/gents-schemas/schemas/agent/agent.graphql`), so distinct live `Agent`
  documents on a node do not share an `agent_did`; projected baseline,
  tool-operation, and plugin-delete source tuples are therefore disjoint across
  `Agent` documents. Likewise, `AgentContext`, `Tools`, and
  `DatastoreToolSurface` carry local unique indexes on `(node_did, *_id)`.
- `ToolPermissionProjection` is the sole writer under its node-scoped
  `gents-tool-v1:<sha256(node)>:` and `gents-plugin-member-v1:<sha256(node)>:`
  source prefixes; out-of-band or legacy orphan sources are swept by full
  reconciliation (`reconcile` / `source_changed`), not by keyed writes.
- `PackInstallation` maps to `MutationCollection.other` because `ToolCeiling` is
  static host configuration and plugin delete roots are reconciled at startup
  (`reconcile_installed`) and via `source_changed` (`stage_plugin_delete_roots`),
  never by reading `PackInstallation` documents.
- Pinned DefraDB hook dispatch (`defradb.rs` rev `b16f9c5`): every write path —
  local CRUD, autocommit, batch, truncate, purge, and P2P merges
  (`crates/database/db/src/merge/merge_handler/composite_persist.rs` upsert and
  deletion, and `parked.rs` replay) — calls `NamespaceView::project_document`,
  which executes `BoundProjection::project` calling `projector.project(...)`
  before `projector.project_related(...)`.
- Deterministic tie-breaking defense-in-depth: if P2P merges or an unindexed
  store ever introduce duplicate logical IDs, both full reconciliation and keyed
  lookups iterate candidate documents in ascending `docId` order and take the
  last matching row (`List.getLast?`), matching `docs` below.

Rust owner: `crates/gents-store/src/local/tool_permission_projection.rs`.
-/

namespace Identity.KeyedProjection

/-- The collection mutated in a document projection callback. -/
inductive MutationCollection where
  | agent
  | agentContext
  | tools
  | datastoreToolSurface
  | other
  deriving BEq, DecidableEq, Repr

/-- How `ToolPermissionProjection::project` handles a document mutation. -/
inductive ProjectionMode where
  | skip
  | fullReconcile
  | keyedAgent
  | keyedAgentContext
  | keyedTools
  | keyedDatastoreToolSurface
  deriving BEq, DecidableEq, Repr

/-- The dispatch decision for one `project(collection, doc_id)` callback.
Unrelated collections (including `PackInstallation`) are skipped.
Collection-level mutations without a document ID, or mutations before the
transactional projection index is ready, fall back to full reconciliation;
otherwise only the Agents reachable from the mutated document are reprojected. -/
def projectionMode (collection : MutationCollection) (hasDocId indexReady : Bool) :
    ProjectionMode :=
  match collection with
  | .other => .skip
  | .agent => if hasDocId && indexReady then .keyedAgent else .fullReconcile
  | .agentContext => if hasDocId && indexReady then .keyedAgentContext else .fullReconcile
  | .tools => if hasDocId && indexReady then .keyedTools else .fullReconcile
  | .datastoreToolSurface =>
      if hasDocId && indexReady then .keyedDatastoreToolSurface else .fullReconcile

theorem other_collection_skips (hasDocId indexReady : Bool) :
    projectionMode .other hasDocId indexReady = .skip := rfl

theorem missing_doc_id_reconciles_full (c : MutationCollection) (indexReady : Bool)
    (relevant : c ≠ .other) :
    projectionMode c false indexReady = .fullReconcile := by
  cases c <;> simp_all [projectionMode]

theorem uninitialized_index_reconciles_full (c : MutationCollection) (hasDocId : Bool)
    (relevant : c ≠ .other) :
    projectionMode c hasDocId false = .fullReconcile := by
  cases c <;> simp_all [projectionMode]

theorem ready_document_mutation_is_keyed (c : MutationCollection) (relevant : c ≠ .other) :
    projectionMode c true true ≠ .skip ∧ projectionMode c true true ≠ .fullReconcile := by
  cases c <;> simp_all [projectionMode]

/-- The NAC source-projection authority of the transaction running
`ToolPermissionProjection`.

External premise (`defradb.rs` `db/src/document_projection.rs`,
`DocumentMutationContext::change_source_permission`):
- Actorless transactions (`projection_actor() == None`, including startup
  `reconcile()` during `open_database` and P2P merges) CANNOT mint or revoke
  NAC source edges; DefraDB refuses any changing edge with
  `storage::corekv::Error::ProjectionPermissionDenied`
  (`"source projection requires an authorized actor; use an explicit owner-authorized repair"`).
- Authenticated actors without NAC relation administration (such as a
  `TenantUser`, `TenantEngineer`, or unprivileged user) are likewise refused on
  any changing source edge.
- Only an authenticated actor holding NAC relation administration (the hosting
  runtime node key, node owner/admin, or an actor holding both
  `add-nac-relation` and `delete-nac-relation`) can stage NAC source edges
  inline. -/
inductive ProjectionActorAuthority where
  | actorless
  | unauthorizedActor
  | nacAuthorizedActor
  deriving BEq, DecidableEq, Repr

def ProjectionActorAuthority.canProjectNac : ProjectionActorAuthority → Bool
  | .actorless => false
  | .unauthorizedActor => false
  | .nacAuthorizedActor => true

/-- Whether `ToolPermissionProjection` stages NAC source-edge mutations inline
inside the mutating actor's transaction (`applyInline`) or defers projection of
an explicitly tenant-scoped agent (`tenant_id != ""` and not
`provisioned_as_node_admin`) to hosting runtime-node reconciliation
(`deferToRuntimeNode`).

Decision:
- Un-tenanted / node-tier agents (`tenantScoped = false`, including any
  un-tenanted agent created by an unprivileged user) ALWAYS project inline
  under the transaction's NAC authority, preserving `GrantSets.admits`,
  `household_managed_tool_identity`, `household_own_tool_edit`, and refusing
  actorless restoration of missing node-tier sources.
- Explicitly tenant-scoped agents (`tenantScoped = true`) project inline only
  when the transaction runs under an authenticated NAC-authorized actor
  (`nacAuthorizedActor`, such as the hosting runtime node key or a node admin).
  Both unprivileged tenant actors (`unauthorizedActor`, holding zero
  `add-nac-relation` / `delete-nac-relation` per
  `Identity.Tenant.tenantMemberNacPermissions` and
  `Identity.Tenant.tenantEngineerNacPermissions`) and identity-less transactions
  (`actorless`, such as startup `reconcile()` during `open_database` or P2P
  merges) defer to durable runtime-node reconciliation so `open_database` never
  attempts an unauthorized NAC source-edge mutation. -/
inductive AgentProjectionDispatch where
  | applyInline
  | deferToRuntimeNode
  deriving BEq, DecidableEq, Repr

def agentProjectionDispatch (tenantScoped : Bool) (actor : ProjectionActorAuthority) :
    AgentProjectionDispatch :=
  if tenantScoped && !actor.canProjectNac then .deferToRuntimeNode else .applyInline

theorem node_tier_always_projects_inline (actor : ProjectionActorAuthority) :
    agentProjectionDispatch false actor = .applyInline := by
  simp [agentProjectionDispatch]

theorem nac_authorized_actor_always_projects_inline (tenantScoped : Bool) :
    agentProjectionDispatch tenantScoped .nacAuthorizedActor = .applyInline := by
  simp [agentProjectionDispatch, ProjectionActorAuthority.canProjectNac]

theorem tenant_actor_defers_tenant_agent_projection :
    agentProjectionDispatch true .unauthorizedActor = .deferToRuntimeNode := rfl

theorem actorless_reconcile_defers_tenant_agent_projection :
    agentProjectionDispatch true .actorless = .deferToRuntimeNode := rfl

/-- Whether full reconciliation (`ToolPermissionProjection::update`) must defer
sweeping unwanted NAC sources and rebuilding the projection index, recording
`deferred/full` for post-open hosting runtime-node reconciliation instead.

When `actor.canProjectNac = false` (including actorless startup `reconcile()`
during `open_database`), any live tenant-scoped agent OR any pre-existing
deferred marker (such as a deleted tenant agent whose revocation did not run
before a crash) means Acpstore may not match the desired tenant state yet;
sweeping unwanted sources would attempt an unauthorized NAC deletion and fail
`open_database`, and rebuilding the index would erase pending deferred markers.
Un-tenanted homes with no prior deferred markers do not defer, preserving
strict actorless verification of node-tier sources. -/
def fullReconcileDefers (actor : ProjectionActorAuthority)
    (hasTenantAgent hasPriorDeferred : Bool) : Bool :=
  !actor.canProjectNac && (hasTenantAgent || hasPriorDeferred)

theorem nac_authorized_full_reconcile_never_defers
    (hasTenantAgent hasPriorDeferred : Bool) :
    fullReconcileDefers .nacAuthorizedActor hasTenantAgent hasPriorDeferred = false := by
  simp [fullReconcileDefers, ProjectionActorAuthority.canProjectNac]

theorem actorless_reconcile_defers_with_tenant_agent (hasPriorDeferred : Bool) :
    fullReconcileDefers .actorless true hasPriorDeferred = true := by
  simp [fullReconcileDefers, ProjectionActorAuthority.canProjectNac]

theorem actorless_reconcile_defers_with_prior_deferred (hasTenantAgent : Bool) :
    fullReconcileDefers .actorless hasTenantAgent true = true := by
  simp [fullReconcileDefers, ProjectionActorAuthority.canProjectNac]

theorem actorless_node_tier_only_reconcile_does_not_defer :
    fullReconcileDefers .actorless false false = false := rfl

/-! ### Keyed vs. full projection equivalence -/

structure AgentRow where
  onNode : Bool
  enabled : Bool
  managed : Bool
  agentDid : String
  contextId : Option String
  deriving BEq, DecidableEq, Repr

def AgentRow.liveManaged (a : AgentRow) : Bool :=
  a.onNode && a.enabled && a.managed

structure ContextRow where
  onNode : Bool
  contextId : String
  toolsId : Option String
  deriving BEq, DecidableEq, Repr

structure ToolsRow where
  onNode : Bool
  toolsId : String
  /-- `none` means the policy did not narrow surfaces (depends on all surfaces). -/
  surfaceIds : Option (List String)
  payload : Nat
  deriving BEq, DecidableEq, Repr

structure SurfaceRow where
  onNode : Bool
  surfaceId : String
  payload : Nat
  deriving BEq, DecidableEq, Repr

/-- A node's four projection collections over a canonically ordered document
universe `docs`. -/
structure NodeConfig where
  docs : List String
  agents : String → Option AgentRow
  contexts : String → Option ContextRow
  tools : String → Option ToolsRow
  surfaces : String → Option SurfaceRow

def lookupContext (contexts : String → Option ContextRow) (docs : List String) (cid : String) :
    Option (String × ContextRow) :=
  (docs.filterMap fun d =>
    (contexts d).bind fun r =>
      if r.onNode && r.contextId == cid then some (d, r) else none).getLast?

def lookupTools (tools : String → Option ToolsRow) (docs : List String) (tid : String) :
    Option (String × ToolsRow) :=
  (docs.filterMap fun d =>
    (tools d).bind fun r =>
      if r.onNode && r.toolsId == tid then some (d, r) else none).getLast?

def surfaceSelected (wanted : Option (List String)) (sid : String) : Bool :=
  match wanted with
  | none => true
  | some ids => ids.contains sid

def lookupSurfaces (surfaces : String → Option SurfaceRow) (docs : List String)
    (wanted : Option (List String)) : List (String × SurfaceRow) :=
  docs.filterMap fun d =>
    (surfaces d).bind fun r =>
      if r.onNode && surfaceSelected wanted r.surfaceId then some (d, r) else none

/-- The exact inputs from `g` that determine one Agent document's projected
sources (baseline, tool operations, and plugin delete memberships). -/
structure AgentProjectionInput where
  agentDoc : String
  agent : AgentRow
  context : Option (String × ContextRow)
  tools : Option (String × ToolsRow)
  surfaces : List (String × SurfaceRow)
  deriving DecidableEq, Repr

def agentProjectionInput (g : NodeConfig) (agentDoc : String) : Option AgentProjectionInput :=
  match g.agents agentDoc with
  | none => none
  | some a =>
      if !a.liveManaged then none
      else
        let ctx := a.contextId.bind (lookupContext g.contexts g.docs)
        let tls := ctx.bind fun (_, c) => c.toolsId.bind (lookupTools g.tools g.docs)
        let surfs := match tls with
          | none => []
          | some (_, t) => lookupSurfaces g.surfaces g.docs t.surfaceIds
        some ⟨agentDoc, a, ctx, tls, surfs⟩

def rowMatchesId {α : Type} (onNode : α → Bool) (logicalId : α → String)
    (before after : Option α) (id : String) : Bool :=
  (match before with | some r => onNode r && logicalId r == id | none => false) ||
  (match after with | some r => onNode r && logicalId r == id | none => false)

def rowMatchesSurfaceSelection (before after : Option SurfaceRow) (wanted : Option (List String)) :
    Bool :=
  (match before with
   | some r => r.onNode && surfaceSelected wanted r.surfaceId
   | none => false) ||
  (match after with
   | some r => r.onNode && surfaceSelected wanted r.surfaceId
   | none => false)

/-- Whether `agentDoc` is in the keyed-update set for a single mutation at
`(collection, docId)`. Mirrors the transactional reverse-index traversal
(`ctx_agent`, `tools_ctx`, `surface_tools` / `surface_tools_all`): disabled and
unmanaged Agents are not indexed in `ctx_agent` and are untouched by
`AgentContext`, `Tools`, and `DatastoreToolSurface` writes. -/
def isAffected (before after : NodeConfig) (collection : MutationCollection)
    (docId agentDoc : String) : Bool :=
  match collection with
  | .other => false
  | .agent => agentDoc == docId
  | .agentContext =>
      match before.agents agentDoc with
      | some a =>
          match a.contextId with
          | some cid =>
              a.liveManaged &&
                rowMatchesId ContextRow.onNode ContextRow.contextId
                  (before.contexts docId) (after.contexts docId) cid
          | none => false
      | none => false
  | .tools =>
      match before.agents agentDoc with
      | some a =>
          match a.contextId with
          | some cid =>
              a.liveManaged &&
                before.docs.any fun cd =>
                  match before.contexts cd with
                  | some c =>
                      c.onNode && c.contextId == cid &&
                        match c.toolsId with
                        | some tid =>
                            rowMatchesId ToolsRow.onNode ToolsRow.toolsId
                              (before.tools docId) (after.tools docId) tid
                        | none => false
                  | none => false
          | none => false
      | none => false
  | .datastoreToolSurface =>
      match before.agents agentDoc with
      | some a =>
          match a.contextId with
          | some cid =>
              a.liveManaged &&
                before.docs.any fun cd =>
                  match before.contexts cd with
                  | some c =>
                      c.onNode && c.contextId == cid &&
                        match c.toolsId with
                        | some tid =>
                            before.docs.any fun td =>
                              match before.tools td with
                              | some t =>
                                  t.onNode && t.toolsId == tid &&
                                    rowMatchesSurfaceSelection
                                      (before.surfaces docId) (after.surfaces docId) t.surfaceIds
                              | none => false
                        | none => false
                  | none => false
          | none => false
      | none => false

/-- `before` and `after` differ in at most the single document `(collection, docId)`. -/
def singleMutationAt (before after : NodeConfig) (collection : MutationCollection)
    (docId : String) : Prop :=
  before.docs = after.docs ∧
  match collection with
  | .other =>
      before.agents = after.agents ∧ before.contexts = after.contexts ∧
      before.tools = after.tools ∧ before.surfaces = after.surfaces
  | .agent =>
      (∀ d, d ≠ docId → before.agents d = after.agents d) ∧
      before.contexts = after.contexts ∧ before.tools = after.tools ∧
      before.surfaces = after.surfaces
  | .agentContext =>
      before.agents = after.agents ∧
      (∀ d, d ≠ docId → before.contexts d = after.contexts d) ∧
      before.tools = after.tools ∧ before.surfaces = after.surfaces
  | .tools =>
      before.agents = after.agents ∧ before.contexts = after.contexts ∧
      (∀ d, d ≠ docId → before.tools d = after.tools d) ∧
      before.surfaces = after.surfaces
  | .datastoreToolSurface =>
      before.agents = after.agents ∧ before.contexts = after.contexts ∧
      before.tools = after.tools ∧
      (∀ d, d ≠ docId → before.surfaces d = after.surfaces d)

private theorem filterMap_eq_of_unchanged {α β : Type} (docs : List String)
    (f g : String → Option α) (p : String → α → Option β) (docId : String)
    (hOther : ∀ d, d ≠ docId → f d = g d)
    (hDoc : (f docId).bind (p docId) = (g docId).bind (p docId)) :
    docs.filterMap (fun d => (f d).bind (p d)) = docs.filterMap (fun d => (g d).bind (p d)) := by
  induction docs with
  | nil => rfl
  | cons d rest ih =>
      simp only [List.filterMap_cons]
      have hHead : (f d).bind (p d) = (g d).bind (p d) := by
        by_cases hd : d = docId
        · subst hd; exact hDoc
        · rw [hOther d hd]
      rw [hHead, ih]

private theorem lookupContext_eq_of_unmatched (docs : List String)
    (f g : String → Option ContextRow) (docId cid : String)
    (hOther : ∀ d, d ≠ docId → f d = g d)
    (hUnmatched : rowMatchesId ContextRow.onNode ContextRow.contextId (f docId) (g docId) cid = false) :
    lookupContext f docs cid = lookupContext g docs cid := by
  unfold lookupContext
  rw [filterMap_eq_of_unchanged docs f g
    (fun d r => if r.onNode && r.contextId == cid then some (d, r) else none) docId hOther ?_]
  unfold rowMatchesId at hUnmatched
  cases hf : f docId <;> cases hg : g docId <;> simp_all <;> split <;> simp_all <;> split <;> simp_all

private theorem lookupTools_eq_of_unmatched (docs : List String)
    (f g : String → Option ToolsRow) (docId tid : String)
    (hOther : ∀ d, d ≠ docId → f d = g d)
    (hUnmatched : rowMatchesId ToolsRow.onNode ToolsRow.toolsId (f docId) (g docId) tid = false) :
    lookupTools f docs tid = lookupTools g docs tid := by
  unfold lookupTools
  rw [filterMap_eq_of_unchanged docs f g
    (fun d r => if r.onNode && r.toolsId == tid then some (d, r) else none) docId hOther ?_]
  unfold rowMatchesId at hUnmatched
  cases hf : f docId <;> cases hg : g docId <;> simp_all <;> split <;> simp_all <;> split <;> simp_all

private theorem lookupSurfaces_eq_of_unmatched (docs : List String)
    (f g : String → Option SurfaceRow) (docId : String) (wanted : Option (List String))
    (hOther : ∀ d, d ≠ docId → f d = g d)
    (hUnmatched : rowMatchesSurfaceSelection (f docId) (g docId) wanted = false) :
    lookupSurfaces f docs wanted = lookupSurfaces g docs wanted := by
  unfold lookupSurfaces
  refine filterMap_eq_of_unchanged docs f g
    (fun d r => if r.onNode && surfaceSelected wanted r.surfaceId then some (d, r) else none)
    docId hOther ?_
  unfold rowMatchesSurfaceSelection at hUnmatched
  cases hf : f docId <;> cases hg : g docId <;> simp_all <;> split <;> simp_all <;> split <;> simp_all

private theorem mem_of_getLast?_eq_some {α : Type} {xs : List α} {x : α}
    (h : xs.getLast? = some x) : x ∈ xs := by
  rcases List.getLast?_eq_some_iff.mp h with ⟨init, hEq⟩
  rw [hEq]
  simp

private theorem lookupContext_mem (contexts : String → Option ContextRow) (docs : List String)
    (cid cd : String) (c : ContextRow)
    (h : lookupContext contexts docs cid = some (cd, c)) :
    cd ∈ docs ∧ contexts cd = some c ∧ c.onNode = true ∧ c.contextId = cid := by
  have hMem := mem_of_getLast?_eq_some h
  rw [List.mem_filterMap] at hMem
  rcases hMem with ⟨d, hd, hMatch⟩
  cases hc : contexts d with
  | none => simp [hc] at hMatch
  | some r =>
      simp only [hc, Option.bind] at hMatch
      split at hMatch
      · rename_i hCond
        injection hMatch with hPair
        injection hPair with hD hR
        subst hD; subst hR
        simp only [Bool.and_eq_true, beq_iff_eq] at hCond
        exact ⟨hd, hc, hCond.1, hCond.2⟩
      · contradiction

private theorem lookupTools_mem (tools : String → Option ToolsRow) (docs : List String)
    (tid td : String) (t : ToolsRow)
    (h : lookupTools tools docs tid = some (td, t)) :
    td ∈ docs ∧ tools td = some t ∧ t.onNode = true ∧ t.toolsId = tid := by
  have hMem := mem_of_getLast?_eq_some h
  rw [List.mem_filterMap] at hMem
  rcases hMem with ⟨d, hd, hMatch⟩
  cases ht : tools d with
  | none => simp [ht] at hMatch
  | some r =>
      simp only [ht, Option.bind] at hMatch
      split at hMatch
      · rename_i hCond
        injection hMatch with hPair
        injection hPair with hD hR
        subst hD; subst hR
        simp only [Bool.and_eq_true, beq_iff_eq] at hCond
        exact ⟨hd, ht, hCond.1, hCond.2⟩
      · contradiction

/-- Any Agent outside `isAffected` observes the exact same projection inputs
before and after the mutation, so skipping it cannot change its projected grants. -/
theorem untouched_agent_input_unchanged (before after : NodeConfig)
    (collection : MutationCollection) (docId agentDoc : String)
    (hMut : singleMutationAt before after collection docId)
    (hUntouched : isAffected before after collection docId agentDoc = false) :
    agentProjectionInput after agentDoc = agentProjectionInput before agentDoc := by
  rcases hMut with ⟨hDocs, hRest⟩
  cases collection with
  | other =>
      rcases hRest with ⟨hA, hC, hT, hS⟩
      unfold agentProjectionInput
      rw [← hDocs, ← hA, ← hC, ← hT, ← hS]
  | agent =>
      rcases hRest with ⟨hA, hC, hT, hS⟩
      have hNe : agentDoc ≠ docId := by
        simp [isAffected] at hUntouched
        exact hUntouched
      unfold agentProjectionInput
      rw [← hDocs, ← hA agentDoc hNe, ← hC, ← hT, ← hS]
  | agentContext =>
      rcases hRest with ⟨hA, hC, hT, hS⟩
      unfold agentProjectionInput
      rw [← hDocs, ← hA, ← hT, ← hS]
      cases hAg : before.agents agentDoc with
      | none => rfl
      | some a =>
          simp only
          cases hLive : a.liveManaged
          · simp
          · simp only [Bool.not_true, Bool.false_eq_true, ↓reduceIte]
            cases hCid : a.contextId with
            | none => rfl
            | some cid =>
                have hUnm : rowMatchesId ContextRow.onNode ContextRow.contextId
                    (before.contexts docId) (after.contexts docId) cid = false := by
                  simp [isAffected, hAg, hCid, hLive] at hUntouched
                  exact hUntouched
                have hCtxEq := lookupContext_eq_of_unmatched before.docs before.contexts
                  after.contexts docId cid hC hUnm
                simp [Option.bind, hCtxEq]
  | tools =>
      rcases hRest with ⟨hA, hC, hT, hS⟩
      unfold agentProjectionInput
      rw [← hDocs, ← hA, ← hC, ← hS]
      cases hAg : before.agents agentDoc with
      | none => rfl
      | some a =>
          simp only
          cases hLive : a.liveManaged
          · simp
          · simp only [Bool.not_true, Bool.false_eq_true, ↓reduceIte]
            cases hCid : a.contextId with
            | none => rfl
            | some cid =>
                simp only [Option.bind]
                cases hCtx : lookupContext before.contexts before.docs cid with
                | none => rfl
                | some pair =>
                    rcases pair with ⟨cd, c⟩
                    simp only
                    cases hTid : c.toolsId with
                    | none => rfl
                    | some tid =>
                        have ⟨hCdMem, hCdRow, hCdOn, hCdId⟩ :=
                          lookupContext_mem before.contexts before.docs cid cd c hCtx
                        have hUnm : rowMatchesId ToolsRow.onNode ToolsRow.toolsId
                            (before.tools docId) (after.tools docId) tid = false := by
                          simp only [isAffected, hAg, hCid, hLive, Bool.true_and,
                            List.any_eq_false] at hUntouched
                          have hForCd := hUntouched cd hCdMem
                          simp [hCdRow, hCdOn, hCdId, hTid] at hForCd
                          exact hForCd
                        have hToolsEq := lookupTools_eq_of_unmatched before.docs before.tools
                          after.tools docId tid hT hUnm
                        simp [hToolsEq]
  | datastoreToolSurface =>
      rcases hRest with ⟨hA, hC, hT, hS⟩
      unfold agentProjectionInput
      rw [← hDocs, ← hA, ← hC, ← hT]
      cases hAg : before.agents agentDoc with
      | none => rfl
      | some a =>
          simp only
          cases hLive : a.liveManaged
          · simp
          · simp only [Bool.not_true, Bool.false_eq_true, ↓reduceIte]
            cases hCid : a.contextId with
            | none => rfl
            | some cid =>
                simp only [Option.bind]
                cases hCtx : lookupContext before.contexts before.docs cid with
                | none => rfl
                | some pair =>
                    rcases pair with ⟨cd, c⟩
                    simp only
                    cases hTid : c.toolsId with
                    | none => rfl
                    | some tid =>
                        simp only [Option.bind]
                        cases hTls : lookupTools before.tools before.docs tid with
                        | none => rfl
                        | some tpair =>
                            rcases tpair with ⟨td, t⟩
                            simp only
                            have ⟨hCdMem, hCdRow, hCdOn, hCdId⟩ :=
                              lookupContext_mem before.contexts before.docs cid cd c hCtx
                            have ⟨hTdMem, hTdRow, hTdOn, hTdId⟩ :=
                              lookupTools_mem before.tools before.docs tid td t hTls
                            have hUnm : rowMatchesSurfaceSelection
                                (before.surfaces docId) (after.surfaces docId) t.surfaceIds = false := by
                              simp only [isAffected, hAg, hCid, hLive, Bool.true_and,
                                List.any_eq_false] at hUntouched
                              have hForCd := hUntouched cd hCdMem
                              simp only [hCdRow, hCdOn, hCdId, beq_self_eq_true, Bool.and_self,
                                hTid, Bool.true_and, Bool.not_eq_true, List.any_eq_false] at hForCd
                              have hForTd := hForCd td hTdMem
                              simp [hTdRow, hTdOn, hTdId] at hForTd
                              exact hForTd
                            have hSurfEq := lookupSurfaces_eq_of_unmatched before.docs
                              before.surfaces after.surfaces docId t.surfaceIds hS hUnm
                            simp [hSurfEq]

/-- Keyed projection recomputes `evaluate` only for affected Agents and retains
the installed projection for every untouched Agent. -/
def keyedProjection {α : Type} (evaluate : Option AgentProjectionInput → α)
    (before after : NodeConfig) (collection : MutationCollection) (docId : String)
    (installed : String → α) (agentDoc : String) : α :=
  if isAffected before after collection docId agentDoc then
    evaluate (agentProjectionInput after agentDoc)
  else
    installed agentDoc

/-- Keyed projection produces the exact same per-Agent grant set as full
reconciliation for every Agent on the node, whatever `evaluate` projects. -/
theorem keyed_projection_equals_full_projection {α : Type}
    (evaluate : Option AgentProjectionInput → α)
    (before after : NodeConfig) (collection : MutationCollection) (docId : String)
    (installed : String → α)
    (hSynced : ∀ a, installed a = evaluate (agentProjectionInput before a))
    (hMut : singleMutationAt before after collection docId) :
    ∀ a, keyedProjection evaluate before after collection docId installed a =
      evaluate (agentProjectionInput after a) := by
  intro a
  unfold keyedProjection
  cases hAff : isAffected before after collection docId a
  · simp only [Bool.false_eq_true, ↓reduceIte]
    rw [hSynced a, untouched_agent_input_unchanged before after collection docId a hMut hAff]
  · simp

theorem untouched_agent_is_not_recomputed {α : Type}
    (evaluate : Option AgentProjectionInput → α)
    (before after : NodeConfig) (collection : MutationCollection) (docId agentDoc : String)
    (installed : String → α)
    (hUntouched : isAffected before after collection docId agentDoc = false) :
    keyedProjection evaluate before after collection docId installed agentDoc =
      installed agentDoc := by
  simp [keyedProjection, hUntouched]

/-- Disabled or unmanaged Agents are never affected by `AgentContext`, `Tools`,
or `DatastoreToolSurface` writes. -/
theorem inactive_agent_untouched_by_dependency_writes (before after : NodeConfig)
    (collection : MutationCollection) (docId agentDoc : String) (a : AgentRow)
    (hRow : before.agents agentDoc = some a) (hInactive : a.liveManaged = false)
    (hNotAgent : collection ≠ .agent) :
    isAffected before after collection docId agentDoc = false := by
  cases collection with
  | agent => exact False.elim (hNotAgent rfl)
  | other => rfl
  | agentContext =>
      cases hCid : a.contextId <;> simp [isAffected, hRow, hCid, hInactive]
  | tools =>
      cases hCid : a.contextId <;> simp [isAffected, hRow, hCid, hInactive]
  | datastoreToolSurface =>
      cases hCid : a.contextId <;> simp [isAffected, hRow, hCid, hInactive]

/-- Mutating any on-node `AgentContext` document with `contextId = cid` marks
every live managed `Agent` referencing `cid` affected, without assuming
`contextId` is unique across documents. -/
theorem duplicate_context_id_marks_agents_affected (before after : NodeConfig)
    (docId agentDoc cid : String) (a : AgentRow) (c : ContextRow)
    (hAgent : before.agents agentDoc = some a)
    (hLive : a.liveManaged = true)
    (hCid : a.contextId = some cid)
    (hCtx : before.contexts docId = some c)
    (hOnNode : c.onNode = true)
    (hMatch : c.contextId = cid) :
    isAffected before after .agentContext docId agentDoc = true := by
  simp [isAffected, hAgent, hLive, hCid, rowMatchesId, hCtx, hOnNode, hMatch]

end Identity.KeyedProjection
