import Proofs.Store.StoreMigration
import Proofs.Store.StoreMigration.Attachments
import Proofs.Store.StoreMigration.UpgradeContract

/-!
Lineage-specific row transforms, stopped-runtime / lock admission, in-flight
request lease clearing, and additive nullable field defaults for staged 1.0
store migrations (`gents_store::local::store_migration`).

Covers every concrete data transform across lineages `3 | 4 | 5 | 6 → 7`:
- `retireMailbox`: drops retired `MailboxItem` rows while preserving every
  target of a durable foreign-key edge.
- `migrateExternalImportCursor`: moves `ExternalImportCursor` from `sessions`
  to `agent_children`, remapping `_agentID` while preserving `(cursorKey, agentId)`
  uniqueness.
- `admitMigrationStart` & `normalizeInFlightRequest` / `normalizeRequestFields`:
  requires stopped runtime + exclusive store lock, preserves terminal requests
  untouched, and clears active execution leases on every non-terminal request.
- `applyAdditiveDefaults`: populates absent nullable fields deterministically
  and idempotently without disturbing present values.
- `DataTransform` & `planDataTransforms`: derives the exact set of row
  transforms required by a canonical `UpgradePlan`.
-/

namespace StoreMigration

inductive DataTransform where
  | extractInlineAttachments
  | externalImportCursorResourceMove
  | retireMailboxItem
  | policyBundleRebuild
  deriving BEq, DecidableEq, Repr, Lean.ToJson

/-- Derive the concrete data transforms required by a canonical `UpgradePlan`. -/
def planDataTransforms (plan : UpgradePlan) : List DataTransform :=
  (if plan.rewritesInlineBlobsToRefs then [.extractInlineAttachments] else []) ++
  (if plan.movesExternalImportCursor then [.externalImportCursorResourceMove] else []) ++
  (if plan.dropsRetiredCollections then [.retireMailboxItem] else []) ++
  (if plan.policyPlan.rebuildStagedStore then [.policyBundleRebuild] else [])

theorem rc9_plan_transforms_complete (provider : AcpProvider) :
    (∀ plan, rc9UpgradePlan 3 1 7 3 provider = some plan →
      .extractInlineAttachments ∈ planDataTransforms plan ∧
      .externalImportCursorResourceMove ∈ planDataTransforms plan ∧
      .retireMailboxItem ∈ planDataTransforms plan ∧
      .policyBundleRebuild ∈ planDataTransforms plan) ∧
    (∀ plan, rc9UpgradePlan 4 1 7 3 provider = some plan →
      .extractInlineAttachments ∉ planDataTransforms plan ∧
      .externalImportCursorResourceMove ∈ planDataTransforms plan ∧
      .retireMailboxItem ∈ planDataTransforms plan ∧
      .policyBundleRebuild ∈ planDataTransforms plan) ∧
    (∀ plan, rc9UpgradePlan 5 2 7 3 provider = some plan →
      .externalImportCursorResourceMove ∈ planDataTransforms plan ∧
      .retireMailboxItem ∈ planDataTransforms plan ∧
      .policyBundleRebuild ∈ planDataTransforms plan) ∧
    (∀ plan, rc9UpgradePlan 6 3 7 3 provider = some plan →
      .externalImportCursorResourceMove ∉ planDataTransforms plan ∧
      .retireMailboxItem ∈ planDataTransforms plan ∧
      .policyBundleRebuild ∈ planDataTransforms plan) := by
  refine ⟨?_, ?_, ?_, ?_⟩
  · intro plan h
    obtain ⟨p, hp, _, _, _, _, _, _, hPol, hBlobs, hCur, hDrops⟩ := rc9_lineage_3_reaches_7 provider
    rw [hp] at h; cases h
    simp [planDataTransforms, hPol, hBlobs, hCur, hDrops]
  · intro plan h
    obtain ⟨p, hp, _, _, _, _, _, _, hPol, hBlobs, hCur, hDrops⟩ := rc9_lineage_4_reaches_7 provider
    rw [hp] at h; cases h
    simp [planDataTransforms, hPol, hBlobs, hCur, hDrops]
  · intro plan h
    obtain ⟨p, hp, _, _, _, _, _, _, hPol, hCur, hDrops⟩ := rc9_lineage_5_reaches_7 provider
    rw [hp] at h; cases h
    simp [planDataTransforms, hPol, hCur, hDrops]
  · intro plan h
    obtain ⟨_, ⟨p, hp, _, _, hCur, hDrops⟩⟩ := rc9_lineage_6_v2_and_v3_reach_7 provider
    have hPol : p.policyPlan.rebuildStagedStore = true := by
      cases provider <;> rw [← Option.some.inj hp] <;> rfl
    rw [hp] at h; cases h
    simp [planDataTransforms, hPol, hCur, hDrops]

def retireMailbox (docs : List SourceDoc) :=
  docs.filter fun d => decide (d.collection ≠ .mailboxItem)

theorem retireMailbox_preserves_durable_targets {docs : List SourceDoc} {e : FkEdge}
    (edge : CatalogEdge e) (hd : disposition e.source = .durable)
    {t : SourceDoc} (ht : t ∈ docs) (typed : t.collection = e.target) :
    t ∈ retireMailbox docs ∧ t.collection ≠ .mailboxItem := by
  have ne := mailbox_item_retired_with_zero_dependents.2 e edge hd
  exact ⟨List.mem_filter.mpr ⟨ht, decide_eq_true (typed ▸ ne)⟩, typed ▸ ne⟩

structure Cursor where
  resource : String
  cursorKey : String
  agentId : DocId

def migrateExternalImportCursor (table : RemapTable) (old : Cursor) : Option Cursor :=
  if old.resource = "sessions" then
    match table.lookup old.agentId with
    | some (.agent, n) => some ⟨"agent_children", old.cursorKey, n⟩
    | _ => none
  else none

theorem migrateExternalImportCursor_total {table : RemapTable} {old : Cursor} {n : DocId}
    (resource : old.resource = "sessions") (agent : table.lookup old.agentId = some (.agent, n)) :
    migrateExternalImportCursor table old = some ⟨"agent_children", old.cursorKey, n⟩ := by
  simp [migrateExternalImportCursor, resource, agent]

theorem cursor_resource_and_fk {table : RemapTable} {old new : Cursor}
    (h : migrateExternalImportCursor table old = some new) :
    old.resource = "sessions" ∧ (binding .externalImportCursor).resource = some new.resource ∧
    new.resource = "agent_children" ∧ new.cursorKey = old.cursorKey ∧
    table.lookup old.agentId = some (.agent, new.agentId) := by
  unfold migrateExternalImportCursor at h
  split at h
  · split at h
    · cases h
      exact ⟨by assumption, rfl, rfl, rfl, by assumption⟩
    · contradiction
  · contradiction

theorem cursor_unique_index_preserved {table : RemapTable} (inj : InjectiveRemap table)
    {a b x y : Cursor} (ha : migrateExternalImportCursor table a = some x)
    (hb : migrateExternalImportCursor table b = some y)
    (ne : (a.cursorKey, a.agentId) ≠ (b.cursorKey, b.agentId)) :
    (x.cursorKey, x.agentId) ≠ (y.cursorKey, y.agentId) := by
  obtain ⟨_, _, _, ka, la⟩ := cursor_resource_and_fk ha
  obtain ⟨_, _, _, kb, lb⟩ := cursor_resource_and_fk hb
  intro eq
  obtain ⟨k, i⟩ := Prod.mk.inj eq
  exact ne (Prod.ext (ka.symm.trans (k.trans kb))
    (congrArg Prod.fst (inj _ (lookup_member la) _ (lookup_member lb) i)))

inductive RequestLifecycle where
  | workspaceBindingPending | pending | claimed | processing | waitingForBackend | resumingBackend
  | completed | failed | superseded | dead | interrupted
  deriving BEq, DecidableEq, Repr, Lean.ToJson

def terminalRequest : RequestLifecycle → Bool
  | .completed | .failed | .superseded | .dead | .interrupted => true
  | _ => false

structure NormalizedRequest where
  lifecycle : RequestLifecycle
  mutated : Bool
  clearedLease : Bool
  deriving BEq, DecidableEq, Repr, Lean.ToJson

def NormalizedRequest.holdsActiveLease (r : NormalizedRequest) : Bool :=
  match r.lifecycle with
  | .claimed | .processing | .waitingForBackend | .resumingBackend => !r.clearedLease
  | _ => false

def admitMigrationStart (runtimeStopped exclusiveLockHeld : Bool) : Bool :=
  runtimeStopped && exclusiveLockHeld

theorem migration_requires_stopped_runtime_and_lock (s l : Bool) :
    admitMigrationStart s l = true ↔ s = true ∧ l = true := by simp [admitMigrationStart]

/-- Pending work has not crossed the execution fence. Interrupt all execution
owners, including backend waiters, so a restart cannot resume uncertain effects. -/
def normalizeInFlightRequest (state : RequestLifecycle) : NormalizedRequest :=
  match state with
  | .workspaceBindingPending | .pending => ⟨.pending, true, true⟩
  | .claimed | .processing | .waitingForBackend | .resumingBackend => ⟨.interrupted, true, true⟩
  | _ => ⟨state, false, false⟩

structure RequestFields where
  lifecycle : RequestLifecycle
  executionGeneration : Option String
  executionLeaseExpiresAt : Option String
  executionLeaseSecs : Option Nat
  workspaceBindingRevision : Option String

def normalizeRequestFields (r : RequestFields) : RequestFields :=
  let n := normalizeInFlightRequest r.lifecycle
  if n.clearedLease then ⟨n.lifecycle, none, none, none, none⟩ else r

theorem terminal_requests_preserved_untouched (s : RequestLifecycle) (h : terminalRequest s = true) :
    (normalizeInFlightRequest s).lifecycle = s ∧ (normalizeInFlightRequest s).mutated = false ∧
    (normalizeInFlightRequest s).clearedLease = false ∧
    ∀ r : RequestFields, r.lifecycle = s → normalizeRequestFields r = r := by
  cases s <;> simp_all [terminalRequest, normalizeInFlightRequest, normalizeRequestFields]

theorem post_migration_no_active_lease (s : RequestLifecycle) :
    let n := normalizeInFlightRequest s
    n.holdsActiveLease = false ∧ n.lifecycle ≠ .claimed ∧ n.lifecycle ≠ .processing ∧
    n.lifecycle ≠ .waitingForBackend ∧ n.lifecycle ≠ .resumingBackend := by
  cases s <;> decide

theorem nonterminal_lease_fields_cleared (r : RequestFields) (h : terminalRequest r.lifecycle = false) :
    normalizeRequestFields r = ⟨(normalizeInFlightRequest r.lifecycle).lifecycle, none, none, none, none⟩ := by
  cases he : r.lifecycle <;> simp_all [normalizeRequestFields, terminalRequest, normalizeInFlightRequest]

/-- Outer absence denotes a field missing from the source schema, inner absence
denotes explicit null. The proposed enrollment requested field is absent in v7 SDL. -/
structure AdditiveFields where
  workspaceBindingRevision : Option (Option String)
  requested : Option (Option Bool)

def applyAdditiveDefaults (r : AdditiveFields) : AdditiveFields :=
  ⟨some (r.workspaceBindingRevision.getD none), some (r.requested.getD none)⟩

theorem additive_defaults_independent (r : AdditiveFields) :
    let out := applyAdditiveDefaults r
    out.workspaceBindingRevision = some r.workspaceBindingRevision.join ∧
    out.requested = some r.requested.join := by
  cases r with
  | mk revision requested => cases revision <;> cases requested <;> exact ⟨rfl, rfl⟩

theorem additive_defaults_absent :
    applyAdditiveDefaults ⟨none, none⟩ = ⟨some none, some none⟩ := rfl

theorem additive_defaults_preserve (revision : Option String) (requested : Option Bool) :
    applyAdditiveDefaults ⟨some revision, some requested⟩ =
      ⟨some revision, some requested⟩ := rfl

theorem applyAdditiveDefaults_idempotent (r : AdditiveFields) :
    applyAdditiveDefaults (applyAdditiveDefaults r) = applyAdditiveDefaults r := rfl

end StoreMigration
