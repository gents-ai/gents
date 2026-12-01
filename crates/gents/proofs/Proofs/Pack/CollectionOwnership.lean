import Mathlib.Data.List.Basic
import Mathlib.Data.List.Dedup

/-!
# Ownership and lifecycle for pack-declared collections

A pack may declare application collections in its schema SDL. Unlike pack
configuration documents (which belong to one full `namespace/name` coordinate),
a collection schema is node-wide and may be declared by multiple independently
installed packs or already exist on the node.

Rules owned here:
1. Built-in/runtime collections belong exclusively to the runtime. A pack
   declaring one is refused before any schema is published, and pack removal
   never removes a runtime collection.
2. Pre-publish validation checks every declaration in an install graph
   (dependencies and root) against the runtime catalog, the live node schemas,
   and earlier declarations in the same install graph before publishing any
   collection. Any runtime collision or incompatible schema refuses the entire
   graph with zero publications.
3. Matching schemas are shared:
   - A missing collection is published once and recorded with `packOwned = true`.
   - A live collection whose schema matches and that is currently pack-owned
     (by another installed pack, by an earlier pack in the same install graph,
     or by this pack on upgrade) is co-owned with `packOwned = true`.
   - A live collection whose schema matches and that has no current pack owner
     (pre-existing operator/external collection, or one left behind after a
     prior pack was removed without collection cleanup) is shared with
     `packOwned = false`, preserving its data across pack removal.
4. When a document installation transaction is confirmed rejected after new
   schemas were published, only the collections newly published by that install
   are rolled back; pre-existing and shared collections stay untouched.
5. Removal preserves collections and data by default (`withCollections = false`).
   With `withCollections = true`, a collection is eligible for cleanup only
   when it is not a runtime collection, exists on the node, is `packOwned`, and
   has no remaining installed pack owner or non-pack node user (datastore
   surface, page data grant, event source, P2P pairing, or staying relation).
6. Document ownership alone does not establish collection ownership: a pack
   with no declared collections owns no collection.

Rust owner: `crates/gents-pack/src/pack/collection_ownership.rs`.
-/

namespace Pack.CollectionOwnership

/-- What the node and earlier stages of the same install graph hold for a
declared collection before this declaration is admitted. -/
inductive LiveState
  | missing
  | matchingOwned
  | matchingExternal
  | incompatible
  deriving DecidableEq, Repr

/-- Decision for one pack declaring one collection during installation. -/
inductive InstallOutcome
  | publish
  | shareOwned
  | shareExternal
  | refuseRuntime
  | refuseIncompatible
  deriving DecidableEq, Repr

def InstallOutcome.admitted : InstallOutcome → Bool
  | .publish | .shareOwned | .shareExternal => true
  | .refuseRuntime | .refuseIncompatible => false

def InstallOutcome.requiresPublish : InstallOutcome → Bool
  | .publish => true
  | _ => false

def InstallOutcome.recordsPackOwned : InstallOutcome → Bool
  | .publish | .shareOwned => true
  | .shareExternal | .refuseRuntime | .refuseIncompatible => false

/-- Admission decision for a single pack-declared collection. -/
def admitCollection (isRuntime : Bool) (live : LiveState) : InstallOutcome :=
  if isRuntime then .refuseRuntime
  else match live with
    | .missing => .publish
    | .matchingOwned => .shareOwned
    | .matchingExternal => .shareExternal
    | .incompatible => .refuseIncompatible

theorem runtime_collection_always_refused (live : LiveState) :
    admitCollection true live = .refuseRuntime := rfl

theorem incompatible_schema_always_refused (isRuntime : Bool) :
    (admitCollection isRuntime .incompatible).admitted = false := by
  cases isRuntime <;> rfl

theorem only_missing_publishes (isRuntime : Bool) (live : LiveState) :
    (admitCollection isRuntime live).requiresPublish = true ↔
      isRuntime = false ∧ live = .missing := by
  cases isRuntime <;> cases live <;> simp [admitCollection, InstallOutcome.requiresPublish]

theorem external_collection_never_becomes_pack_owned (isRuntime : Bool) :
    (admitCollection isRuntime .matchingExternal).recordsPackOwned = false := by
  cases isRuntime <;> rfl

theorem matching_owned_transfers_pack_ownership :
    admitCollection false .matchingOwned = .shareOwned ∧
      (admitCollection false .matchingOwned).recordsPackOwned = true ∧
      (admitCollection false .matchingOwned).requiresPublish = false := by
  decide

/-! ## Removal eligibility -/

/-- What removing a pack does to one collection it declared. -/
inductive RemovalOutcome
  | skipRuntime
  | skipAbsent
  | preserveByDefault
  | keepPreExisting
  | keepCoOwned
  | keepInUse
  | eligibleForCleanup
  deriving DecidableEq, Repr

def removalDecision
    (withCollections isRuntime existsOnNode packOwned otherPackUsers otherNodeUsers : Bool) :
    RemovalOutcome :=
  if isRuntime then .skipRuntime
  else if !existsOnNode then .skipAbsent
  else if !withCollections then .preserveByDefault
  else if !packOwned then .keepPreExisting
  else if otherPackUsers then .keepCoOwned
  else if otherNodeUsers then .keepInUse
  else .eligibleForCleanup

theorem removal_default_preserves_collections
    (isRuntime existsOnNode packOwned otherPackUsers otherNodeUsers : Bool) :
    removalDecision false isRuntime existsOnNode packOwned otherPackUsers otherNodeUsers ≠
      .eligibleForCleanup := by
  cases isRuntime <;> cases existsOnNode <;> simp [removalDecision]

theorem removal_never_drops_runtime
    (withCollections existsOnNode packOwned otherPackUsers otherNodeUsers : Bool) :
    removalDecision withCollections true existsOnNode packOwned otherPackUsers otherNodeUsers ≠
      .eligibleForCleanup := by
  simp [removalDecision]

theorem removal_never_drops_pre_existing
    (withCollections isRuntime existsOnNode otherPackUsers otherNodeUsers : Bool) :
    removalDecision withCollections isRuntime existsOnNode false otherPackUsers otherNodeUsers ≠
      .eligibleForCleanup := by
  cases isRuntime <;> cases existsOnNode <;> cases withCollections <;> simp [removalDecision]

theorem removal_preserves_co_owned
    (withCollections isRuntime existsOnNode packOwned otherNodeUsers : Bool) :
    removalDecision withCollections isRuntime existsOnNode packOwned true otherNodeUsers ≠
      .eligibleForCleanup := by
  cases isRuntime <;> cases existsOnNode <;> cases withCollections <;> cases packOwned <;>
    simp [removalDecision]

theorem removal_preserves_externally_used
    (withCollections isRuntime existsOnNode packOwned otherPackUsers : Bool) :
    removalDecision withCollections isRuntime existsOnNode packOwned otherPackUsers true ≠
      .eligibleForCleanup := by
  cases isRuntime <;> cases existsOnNode <;> cases withCollections <;> cases packOwned <;>
    cases otherPackUsers <;> simp [removalDecision]

theorem last_pack_owner_cleans_up_unused_owned_collection :
    removalDecision true false true true false false = .eligibleForCleanup := rfl

/-! ## Multi-pack graph planning and lifecycle state machine -/

structure LiveCollection where
  name : String
  schemaDigest : String
  deriving DecidableEq, Repr

structure RecordedCollection where
  name : String
  schemaDigest : String
  packOwned : Bool
  deriving DecidableEq, Repr

structure PackRecord where
  coordinate : String
  collections : List RecordedCollection
  deriving DecidableEq, Repr

structure CollectionDecl where
  name : String
  schemaDigest : String
  deriving DecidableEq, Repr

structure PackDecl where
  coordinate : String
  collections : List CollectionDecl
  deriving DecidableEq, Repr

structure State where
  runtimeCollections : List String
  live : List LiveCollection
  installations : List PackRecord
  deriving DecidableEq, Repr

def isPackOwned (installations : List PackRecord) (collection : String) : Bool :=
  installations.any fun pack =>
    pack.collections.any fun entry => entry.name == collection && entry.packOwned

def isDeclaredByAny (installations : List PackRecord) (collection : String) : Bool :=
  installations.any fun pack =>
    pack.collections.any fun entry => entry.name == collection

structure PlannedEntry where
  name : String
  schemaDigest : String
  packOwned : Bool
  deriving DecidableEq, Repr

inductive GraphPlanRefusal
  | runtimeCollision (pack collection : String)
  | schemaConflict (pack collection : String)
  deriving DecidableEq, Repr

structure GraphPlan where
  toPublish : List LiveCollection
  packRecords : List PackRecord
  deriving DecidableEq, Repr

inductive GraphPlanResult
  | admitted (plan : GraphPlan)
  | refused (reason : GraphPlanRefusal)
  deriving DecidableEq, Repr

private def lookupPlanned (entries : List PlannedEntry) (name : String) : Option PlannedEntry :=
  entries.find? (·.name == name)

private def initialPlanned (state : State) : List PlannedEntry :=
  state.live.map fun col =>
    { name := col.name
      schemaDigest := col.schemaDigest
      packOwned := isPackOwned state.installations col.name }

private def planDeclarations
    (runtimeCollections : List String)
    (coordinate : String)
    (decls : List CollectionDecl)
    (planned : List PlannedEntry)
    (toPublish : List LiveCollection)
    (recorded : List RecordedCollection) :
    Except GraphPlanRefusal (List PlannedEntry × List LiveCollection × List RecordedCollection) :=
  match decls with
  | [] => .ok (planned, toPublish, recorded)
  | decl :: rest =>
    let liveState :=
      match lookupPlanned planned decl.name with
      | none => LiveState.missing
      | some existing =>
        if existing.schemaDigest == decl.schemaDigest then
          if existing.packOwned then LiveState.matchingOwned else LiveState.matchingExternal
        else LiveState.incompatible
    match admitCollection (decl.name ∈ runtimeCollections) liveState with
    | .refuseRuntime => .error (.runtimeCollision coordinate decl.name)
    | .refuseIncompatible => .error (.schemaConflict coordinate decl.name)
    | .publish =>
      let nextPlanned := planned ++ [{ name := decl.name, schemaDigest := decl.schemaDigest, packOwned := true }]
      let nextPublish := toPublish ++ [{ name := decl.name, schemaDigest := decl.schemaDigest }]
      let nextRecorded := recorded ++ [{ name := decl.name, schemaDigest := decl.schemaDigest, packOwned := true }]
      planDeclarations runtimeCollections coordinate rest nextPlanned nextPublish nextRecorded
    | .shareOwned =>
      let nextRecorded :=
        if recorded.any (·.name == decl.name) then recorded
        else recorded ++ [{ name := decl.name, schemaDigest := decl.schemaDigest, packOwned := true }]
      planDeclarations runtimeCollections coordinate rest planned toPublish nextRecorded
    | .shareExternal =>
      let nextRecorded :=
        if recorded.any (·.name == decl.name) then recorded
        else recorded ++ [{ name := decl.name, schemaDigest := decl.schemaDigest, packOwned := false }]
      planDeclarations runtimeCollections coordinate rest planned toPublish nextRecorded

private def planPacks
    (runtimeCollections : List String)
    (packs : List PackDecl)
    (planned : List PlannedEntry)
    (toPublish : List LiveCollection)
    (records : List PackRecord) :
    GraphPlanResult :=
  match packs with
  | [] => .admitted { toPublish, packRecords := records }
  | pack :: rest =>
    match planDeclarations runtimeCollections pack.coordinate pack.collections planned toPublish [] with
    | .error reason => .refused reason
    | .ok (nextPlanned, nextPublish, packCollections) =>
      let nextRecords := records ++ [{ coordinate := pack.coordinate, collections := packCollections }]
      planPacks runtimeCollections rest nextPlanned nextPublish nextRecords

/-- Pre-publish validation across an entire install graph (dependencies + root).
Refuses before publishing anything if any pack has a runtime collision or
incompatible schema against the live node or an earlier pack in the graph. -/
def planGraph (state : State) (packs : List PackDecl) : GraphPlanResult :=
  planPacks state.runtimeCollections packs (initialPlanned state) [] []

private def upsertPackRecord (records : List PackRecord) (entry : PackRecord) : List PackRecord :=
  if records.any (·.coordinate == entry.coordinate) then
    records.map fun existing => if existing.coordinate == entry.coordinate then entry else existing
  else
    records ++ [entry]

inductive InstallGraphOutcome
  | installed (published : List String)
  | refusedBeforePublish (reason : GraphPlanRefusal)
  | rolledBackAfterRejectedCommit (rolledBack : List String)
  deriving DecidableEq, Repr

/-- Install a pack graph. When `commitSucceeds` is false (confirmed document
transaction rejection), only newly published collections are rolled back so the
live collection set and installation records remain identical to `state`. -/
def installGraph (state : State) (packs : List PackDecl) (commitSucceeds : Bool) :
    InstallGraphOutcome × State :=
  match planGraph state packs with
  | .refused reason => (.refusedBeforePublish reason, state)
  | .admitted plan =>
    let publishedNames := plan.toPublish.map (·.name)
    if commitSucceeds then
      let nextLive := state.live ++ plan.toPublish
      let nextInstallations := plan.packRecords.foldl upsertPackRecord state.installations
      (.installed publishedNames, { state with live := nextLive, installations := nextInstallations })
    else
      (.rolledBackAfterRejectedCommit publishedNames, state)

structure RemoveCollectionStatus where
  collection : String
  outcome : RemovalOutcome
  deriving DecidableEq, Repr

inductive RemovePackOutcome
  | notInstalled
  | removed (collections : List RemoveCollectionStatus)
  deriving DecidableEq, Repr

/-- Remove an installed pack. Collections stay by default (`withCollections = false`).
When `withCollections = true`, only collections whose `removalDecision` is
`eligibleForCleanup` are removed from `state.live`. -/
def removePack
    (state : State)
    (coordinate : String)
    (withCollections : Bool)
    (externalUsers : List String) :
    RemovePackOutcome × State :=
  match state.installations.find? (·.coordinate == coordinate) with
  | none => (.notInstalled, state)
  | some record =>
    let remainingInstallations := state.installations.filter (·.coordinate != coordinate)
    let statuses := record.collections.map fun col =>
      let isRuntime := col.name ∈ state.runtimeCollections
      let existsOnNode := state.live.any (·.name == col.name)
      let otherPackUsers := isDeclaredByAny remainingInstallations col.name
      let otherNodeUsers := col.name ∈ externalUsers
      let outcome := removalDecision
        withCollections isRuntime existsOnNode col.packOwned otherPackUsers otherNodeUsers
      { collection := col.name, outcome }
    let removedNames :=
      (statuses.filter (·.outcome == .eligibleForCleanup)).map (·.collection)
    let nextLive := state.live.filter fun col => col.name ∉ removedNames
    (.removed statuses, { state with live := nextLive, installations := remainingInstallations })

/-! ## Lifecycle theorems -/

/-- A pre-publish refusal leaves the node state completely unchanged. -/
theorem graph_refusal_leaves_state_unchanged
    (state : State) (packs : List PackDecl) (commitSucceeds : Bool)
    (reason : GraphPlanRefusal) (h : planGraph state packs = .refused reason) :
    installGraph state packs commitSucceeds = (.refusedBeforePublish reason, state) := by
  simp [installGraph, h]

/-- A confirmed document-transaction failure rolls back only newly published
collections and leaves `state.live` and `state.installations` unchanged. -/
theorem failed_commit_preserves_state
    (state : State) (packs : List PackDecl) :
    (installGraph state packs false).2 = state := by
  unfold installGraph
  cases planGraph state packs with
  | refused _ => rfl
  | admitted _ => rfl

/-- Default removal (`withCollections = false`) never removes any live collection. -/
theorem default_removal_preserves_live_collections
    (state : State) (coordinate : String) (externalUsers : List String) :
    (removePack state coordinate false externalUsers).2.live = state.live := by
  unfold removePack
  cases h : state.installations.find? (·.coordinate == coordinate) with
  | none => rfl
  | some record =>
    simp only
    have hfilter :
        List.filter (fun (s : RemoveCollectionStatus) => s.outcome == RemovalOutcome.eligibleForCleanup)
          (record.collections.map fun col =>
            ({ collection := col.name
               outcome := removalDecision false (col.name ∈ state.runtimeCollections)
                 (state.live.any (·.name == col.name)) col.packOwned
                 (isDeclaredByAny (state.installations.filter (·.coordinate != coordinate)) col.name)
                 (col.name ∈ externalUsers) } : RemoveCollectionStatus)) = [] := by
      rw [List.filter_eq_nil_iff]
      intro s hs
      rw [List.mem_map] at hs
      obtain ⟨col, _, rfl⟩ := hs
      simp [removal_default_preserves_collections]
    simp [hfilter]

/-- A pack declaring no collections (document ownership alone) removes no
collection on removal. -/
theorem document_only_pack_removes_no_collection
    (state : State) (coordinate : String) (withCollections : Bool) (externalUsers : List String)
    (record : PackRecord)
    (hfound : state.installations.find? (·.coordinate == coordinate) = some record)
    (hempty : record.collections = []) :
    (removePack state coordinate withCollections externalUsers).2.live = state.live := by
  simp [removePack, hfound, hempty]

/-- Removing one pack never drops a collection still declared by another
remaining installed pack. -/
theorem removal_preserves_remaining_pack_collections
    (state : State) (coordinate : String) (withCollections : Bool) (externalUsers : List String)
    (col : LiveCollection) (hlive : col ∈ state.live)
    (hother : isDeclaredByAny (state.installations.filter (·.coordinate != coordinate)) col.name = true) :
    col ∈ (removePack state coordinate withCollections externalUsers).2.live := by
  unfold removePack
  cases h : state.installations.find? (·.coordinate == coordinate) with
  | none => exact hlive
  | some record =>
    simp only [List.mem_filter, decide_eq_true_eq]
    refine ⟨hlive, ?_⟩
    intro hmem
    rw [List.mem_map] at hmem
    obtain ⟨status, hstatus, hname⟩ := hmem
    rw [List.mem_filter] at hstatus
    obtain ⟨hmap, helig⟩ := hstatus
    rw [List.mem_map] at hmap
    obtain ⟨entry, _, rfl⟩ := hmap
    simp only [beq_iff_eq] at hname helig
    rw [hname, hother] at helig
    exact removal_preserves_co_owned withCollections
      (col.name ∈ state.runtimeCollections)
      (state.live.any (·.name == col.name))
      entry.packOwned
      (col.name ∈ externalUsers) helig

/-- Removing a pack never drops a runtime collection. -/
theorem removal_never_drops_runtime_from_live
    (state : State) (coordinate : String) (withCollections : Bool) (externalUsers : List String)
    (col : LiveCollection) (hlive : col ∈ state.live)
    (hruntime : col.name ∈ state.runtimeCollections) :
    col ∈ (removePack state coordinate withCollections externalUsers).2.live := by
  unfold removePack
  cases h : state.installations.find? (·.coordinate == coordinate) with
  | none => exact hlive
  | some record =>
    simp only [List.mem_filter, decide_eq_true_eq]
    refine ⟨hlive, ?_⟩
    intro hmem
    rw [List.mem_map] at hmem
    obtain ⟨status, hstatus, hname⟩ := hmem
    rw [List.mem_filter] at hstatus
    obtain ⟨hmap, helig⟩ := hstatus
    rw [List.mem_map] at hmap
    obtain ⟨entry, _, rfl⟩ := hmap
    simp only [beq_iff_eq] at hname helig
    have hrt : decide (col.name ∈ state.runtimeCollections) = true := decide_eq_true hruntime
    rw [hname, hrt] at helig
    exact removal_never_drops_runtime withCollections
      (state.live.any (·.name == col.name))
      entry.packOwned
      (isDeclaredByAny (state.installations.filter (·.coordinate != coordinate)) col.name)
      (col.name ∈ externalUsers) helig

/-- Co-owner removal symmetry: when pack A creates a collection and pack B
shares it with a matching schema, removing either pack first preserves the
collection, and removing the remaining pack with `withCollections = true`
removes it cleanly. -/
theorem co_owner_removal_symmetry :
    let start : State := { runtimeCollections := ["Agent"], live := [], installations := [] }
    let packA : PackDecl := { coordinate := "acme/alpha", collections := [{ name := "Shared", schemaDigest := "v1" }] }
    let packB : PackDecl := { coordinate := "beta/bravo", collections := [{ name := "Shared", schemaDigest := "v1" }] }
    let afterA := (installGraph start [packA] true).2
    let afterAB := (installGraph afterA [packB] true).2
    -- Order 1: remove A, then remove B
    let afterRemA := (removePack afterAB "acme/alpha" true []).2
    let afterRemAB := (removePack afterRemA "beta/bravo" true []).2
    -- Order 2: remove B, then remove A
    let afterRemB := (removePack afterAB "beta/bravo" true []).2
    let afterRemBA := (removePack afterRemB "acme/alpha" true []).2
    afterRemA.live = [{ name := "Shared", schemaDigest := "v1" }] ∧
      afterRemAB.live = [] ∧
      afterRemB.live = [{ name := "Shared", schemaDigest := "v1" }] ∧
      afterRemBA.live = [] := by
  decide

end Pack.CollectionOwnership
