import Proofs.Automation.EventDelivery.ReadAccess

/-!
# Per-Trigger/Per-Actor EventSource Probe Decision, Dual-Tenant Suspension, Delayed Invalidation & Contiguous Cursor Safety

Fixes multi-tenant EventSource defects in `gents-automation`:

1. **Per-`(collection, triggerId, triggerActor)` isolation:**
   `TriggerSourceKey = (collection, triggerId, triggerActor)` isolates both
   cross-tenant actors AND distinct triggers sharing one agent DID with
   different filters (`distinct_triggers_same_actor_isolated`).
2. **Actor-Tenant AND Source-Tenant Suspension (`actorTenantActive && sourceTenantActive`):**
   `decideActorProbe` checks BOTH `actorTenantActive` (the trigger's tenant)
   AND `sourceTenantActive` (the source document's owning tenant): if EITHER is
   suspended, returns `.skipTenantSuspended` without delivering, settling, or
   spinning (`suspended_actor_or_source_tenant_skips`).
3. **Bounded `notVisibleToActor` Suppression, Delayed Invalidation & Stale-Snapshot Ordering:**
   - Under `ProbeMode.boundedAtAuthRev`, `notVisibleToActor` is terminal at
     `observedAuthRev`: repeated rescans at the same revision perform 0 extra
     probes and 0 deferrals (`not_visible_is_terminal_at_current_auth_rev`),
     while `ProbeMode.legacyDeferUnreadable` provably spins.
   - `ProbeSnapshot` explicitly models separate ACP commit (`currentAuthRev`),
     snapshot opening (`snapshotAuthRev`), and delayed invalidation delivery:
     - When `observedAuthRev ≤ snapshotAuthRev` (pre-snapshot revision read),
       a stale snapshot missing a concurrent grant committing at `grantRev >
       snapshotAuthRev` records suppression at `observedAuthRev < grantRev`, so
       delayed invalidation at `grantRev` ALWAYS clears suppression and delivers
       without requiring another tenant's activity
       (`pre_snapshot_rev_ordering_never_masks_concurrent_grant`).
     - Conversely, reading `currentAuthRev` AFTER opening a stale snapshot
       (`observedAuthRev = currentAuthRev > snapshotAuthRev`) provably masks
       the grant (`post_snapshot_rev_read_masks_concurrent_grant`), proving why
       the pre-snapshot revision-read ordering is essential!
   - Denied observations remain strictly private (`denied_observation_stays_private`).
4. **Contiguous-Journal Prefix Cursor Safety & Separate Admission:**
   - `stepDoc` settles a `.visible true` match ONLY when `admitted = true`.
   - `advanceCursorPrefix` requires `isContiguousFrom 1 journal = true`,
     preventing partial slices from skipping suppressed slots.
-/

namespace EventDelivery.TenantProbe

structure TriggerSourceKey where
  collection : String
  triggerId : String
  triggerActor : String
  deriving DecidableEq, Repr

inductive ProbeOutcome where
  | visible (matchesFilter : Bool)
  | notVisibleToActor
  | transientError
  deriving DecidableEq, Repr

inductive ProbeMode where
  | boundedAtAuthRev
  | legacyDeferUnreadable
  deriving DecidableEq, Repr

inductive ActorProbeAction where
  | deliver
  | settleFilterMiss
  | suppressAtCurrentAuthRev
  | deferUnreadableSpin
  | retryTransient
  | skipTenantSuspended
  | skipAlreadySeen
  | skipSuppressedAtCurrentAuthRev
  deriving DecidableEq, Repr

/-- Pure finite-domain decision for one `(key, doc)` probe.
Requires BOTH `actorTenantActive` AND `sourceTenantActive`: if EITHER the
trigger's tenant OR the source document's owning tenant is suspended on the
hosting node, returns `.skipTenantSuspended` without delivering, settling, or
spinning! Ready to annotate `@[conformance_function]` when wired to Rust. -/
def decideActorProbe (mode : ProbeMode) (actorTenantActive sourceTenantActive : Bool)
    (alreadySeen : Bool) (suppressedAtCurrentRev : Bool)
    (outcome : ProbeOutcome) : ActorProbeAction :=
  if !actorTenantActive || !sourceTenantActive then .skipTenantSuspended
  else if alreadySeen then .skipAlreadySeen
  else if suppressedAtCurrentRev then .skipSuppressedAtCurrentAuthRev
  else match outcome with
    | .visible true => .deliver
    | .visible false => .settleFilterMiss
    | .notVisibleToActor =>
        match mode with
        | .boundedAtAuthRev => .suppressAtCurrentAuthRev
        | .legacyDeferUnreadable => .deferUnreadableSpin
    | .transientError => .retryTransient

theorem suspended_actor_or_source_tenant_skips (mode : ProbeMode)
    (actorActive sourceActive seen suppressed : Bool) (outcome : ProbeOutcome)
    (hSusp : actorActive = false ∨ sourceActive = false) :
    decideActorProbe mode actorActive sourceActive seen suppressed outcome =
      .skipTenantSuspended := by
  rcases hSusp with h | h <;> simp [decideActorProbe, h]

theorem bounded_mode_never_emits_defer_spin
    (actorActive sourceActive seen suppressed : Bool) (outcome : ProbeOutcome) :
    decideActorProbe .boundedAtAuthRev actorActive sourceActive seen suppressed outcome ≠
      .deferUnreadableSpin := by
  cases actorActive <;> cases sourceActive <;> cases seen <;> cases suppressed <;>
    cases outcome with
    | visible m => cases m <;> decide
    | notVisibleToActor => decide
    | transientError => decide

theorem legacy_mode_emits_defer_spin_on_not_visible :
    decideActorProbe .legacyDeferUnreadable true true false false .notVisibleToActor =
      .deferUnreadableSpin := rfl

structure DocObservation where
  seen : Bool := false
  admitted : Bool := false
  suppressedAtRev : Option Nat := none
  probeCount : Nat := 0
  deferCount : Nat := 0
  deriving DecidableEq, Repr

def DocObservation.isSuppressedAt (obs : DocObservation) (authRev : Nat) : Bool :=
  obs.suppressedAtRev == some authRev

/-- Apply one scan step for a single `(key, doc)` under `mode` at `authRev`,
enforcing BOTH `actorTenantActive` and `sourceTenantActive`. -/
def stepDoc (mode : ProbeMode) (actorTenantActive sourceTenantActive : Bool)
    (obs : DocObservation) (authRev : Nat)
    (outcome : ProbeOutcome) (admitted : Bool) : DocObservation :=
  match decideActorProbe mode actorTenantActive sourceTenantActive obs.seen
      (obs.isSuppressedAt authRev) outcome with
  | .skipTenantSuspended => obs
  | .skipAlreadySeen => obs
  | .skipSuppressedAtCurrentAuthRev => obs
  | .deliver =>
      if admitted then
        { obs with
          seen := true
          admitted := true
          suppressedAtRev := none
          probeCount := obs.probeCount + 1 }
      else
        { obs with
          probeCount := obs.probeCount + 1 }
  | .settleFilterMiss =>
      { obs with
        seen := true
        suppressedAtRev := none
        probeCount := obs.probeCount + 1 }
  | .suppressAtCurrentAuthRev =>
      { obs with
        suppressedAtRev := some authRev
        probeCount := obs.probeCount + 1 }
  | .deferUnreadableSpin =>
      { obs with
        probeCount := obs.probeCount + 1
        deferCount := obs.deferCount + 1 }
  | .retryTransient =>
      { obs with
        probeCount := obs.probeCount + 1 }

theorem suspended_tenant_step_is_noop (mode : ProbeMode)
    (actorActive sourceActive : Bool) (obs : DocObservation)
    (authRev : Nat) (outcome : ProbeOutcome) (admitted : Bool)
    (hSusp : actorActive = false ∨ sourceActive = false) :
    stepDoc mode actorActive sourceActive obs authRev outcome admitted = obs := by
  simp [stepDoc, suspended_actor_or_source_tenant_skips mode actorActive sourceActive _ _ _ hSusp]

/-- Denied observations remain strictly private: `.notVisibleToActor` NEVER sets
`seen = true` or `admitted = true`! -/
theorem denied_observation_stays_private (mode : ProbeMode)
    (actorActive sourceActive : Bool) (obs : DocObservation) (authRev : Nat) (admitted : Bool)
    (hUnseen : obs.seen = false) (hUnadmitted : obs.admitted = false) :
    let next := stepDoc mode actorActive sourceActive obs authRev .notVisibleToActor admitted
    next.seen = false ∧ next.admitted = false := by
  unfold stepDoc decideActorProbe
  cases actorActive <;> cases sourceActive <;> simp [hUnseen, hUnadmitted]
  cases obs.isSuppressedAt authRev <;> cases mode <;> simp [hUnseen, hUnadmitted]

def repeatScans (mode : ProbeMode) (actorTenantActive sourceTenantActive : Bool) :
    Nat → DocObservation → Nat → ProbeOutcome → Bool → DocObservation
  | 0, obs, _, _, _ => obs
  | n + 1, obs, authRev, outcome, admitted =>
      repeatScans mode actorTenantActive sourceTenantActive n
        (stepDoc mode actorTenantActive sourceTenantActive obs authRev outcome admitted)
        authRev outcome admitted

theorem not_visible_is_terminal_at_current_auth_rev (rev n : Nat) :
    let afterFirst := stepDoc .boundedAtAuthRev true true {} rev .notVisibleToActor false
    let afterMany := repeatScans .boundedAtAuthRev true true n afterFirst rev .notVisibleToActor false
    afterMany = afterFirst ∧
    afterMany.seen = false ∧
    afterMany.admitted = false ∧
    afterMany.suppressedAtRev = some rev ∧
    afterMany.probeCount = 1 ∧
    afterMany.deferCount = 0 := by
  have hFix : ∀ k, repeatScans .boundedAtAuthRev true true k
      (stepDoc .boundedAtAuthRev true true {} rev .notVisibleToActor false) rev .notVisibleToActor false =
      stepDoc .boundedAtAuthRev true true {} rev .notVisibleToActor false := by
    intro k
    induction k with
    | zero => rfl
    | succ k ih =>
      have hStep : stepDoc .boundedAtAuthRev true true
          (stepDoc .boundedAtAuthRev true true {} rev .notVisibleToActor false) rev .notVisibleToActor false =
          stepDoc .boundedAtAuthRev true true {} rev .notVisibleToActor false := by
        simp [stepDoc, decideActorProbe, DocObservation.isSuppressedAt]
      simp only [repeatScans, hStep]
      exact ih
  have hEq := hFix n
  refine ⟨hEq, ?_, ?_, ?_, ?_, ?_⟩ <;>
    (rw [hEq]; simp [stepDoc, decideActorProbe, DocObservation.isSuppressedAt])

theorem legacy_defer_mode_spins_unboundedly (rev n : Nat) :
    let afterFirst := stepDoc .legacyDeferUnreadable true true {} rev .notVisibleToActor false
    let afterMany := repeatScans .legacyDeferUnreadable true true n afterFirst rev .notVisibleToActor false
    afterMany.deferCount = n + 1 ∧ afterMany.probeCount = n + 1 := by
  have hGen : ∀ (k p d : Nat),
      let st : DocObservation :=
        { seen := false, admitted := false, suppressedAtRev := none,
          probeCount := p, deferCount := d }
      let res := repeatScans .legacyDeferUnreadable true true k st rev .notVisibleToActor false
      res.deferCount = d + k ∧ res.probeCount = p + k := by
    intro k
    induction k with
    | zero => intro p d; simp [repeatScans]
    | succ k ih =>
      intro p d
      have hStep : stepDoc .legacyDeferUnreadable true true
          { seen := false, admitted := false, suppressedAtRev := none,
            probeCount := p, deferCount := d } rev .notVisibleToActor false =
          { seen := false, admitted := false, suppressedAtRev := none,
            probeCount := p + 1, deferCount := d + 1 } := by
        simp [stepDoc, decideActorProbe, DocObservation.isSuppressedAt]
      simp only [repeatScans, hStep]
      have hNext := ih (p + 1) (d + 1)
      omega
  have hInit : stepDoc .legacyDeferUnreadable true true {} rev .notVisibleToActor false =
      { seen := false, admitted := false, suppressedAtRev := none,
        probeCount := 1, deferCount := 1 } := by
    simp [stepDoc, decideActorProbe, DocObservation.isSuppressedAt]
  rw [hInit]
  have hRes := hGen n 1 1
  omega

theorem grant_revision_bump_reenables_observation (rev rev' : Nat) (hBumped : rev' ≠ rev) :
    let denied := stepDoc .boundedAtAuthRev true true {} rev .notVisibleToActor false
    let delivered := stepDoc .boundedAtAuthRev true true denied rev' (.visible true) true
    let missed := stepDoc .boundedAtAuthRev true true denied rev' (.visible false) false
    denied.isSuppressedAt rev' = false ∧
    delivered.admitted = true ∧ delivered.seen = true ∧ delivered.suppressedAtRev = none ∧
    missed.admitted = false ∧ missed.seen = true ∧ missed.suppressedAtRev = none := by
  have hNe : (some rev == some rev') = false := by
    rw [beq_eq_false_iff_ne]
    intro hEq
    exact hBumped (Option.some.inj hEq).symm
  simp [stepDoc, decideActorProbe, DocObservation.isSuppressedAt, hNe]

/-! ## Delayed Invalidation & Stale-Snapshot Ordering Model -/

/-- Explicit snapshot/revision ordering observation for a single probe:
- `observedAuthRev`: revision tag recorded by the trigger for this probe
- `snapshotAuthRev`: ACP revision visible inside the DefraDB read snapshot
- `grantCommitRev`: ACP revision at which a concurrent read grant commits
- `invalidationDelivered`: whether the delayed ACP wake carrying `grantCommitRev`
  has arrived at the trigger. -/
structure ProbeSnapshot where
  observedAuthRev : Nat
  snapshotAuthRev : Nat
  grantCommitRev : Nat
  deriving DecidableEq, Repr

/-- **Pre-Snapshot Revision Read Never Masks A Concurrent Grant
(`pre_snapshot_rev_ordering_never_masks_concurrent_grant`):**
Even when an ACP invalidation is delayed so the trigger opens a stale snapshot
(`snapshotAuthRev < grantCommitRev`) and sees `.notVisibleToActor`, if the
trigger read `observedAuthRev ≤ snapshotAuthRev` BEFORE opening the snapshot,
recording suppression at `observedAuthRev` NEVER suppresses observation once
the delayed invalidation arrives at `grantCommitRev`! -/
theorem pre_snapshot_rev_ordering_never_masks_concurrent_grant (snap : ProbeSnapshot)
    (hPreRead : snap.observedAuthRev ≤ snap.snapshotAuthRev)
    (hStale : snap.snapshotAuthRev < snap.grantCommitRev) :
    let afterStaleMiss := stepDoc .boundedAtAuthRev true true {} snap.observedAuthRev .notVisibleToActor false
    let afterDelayedWake := stepDoc .boundedAtAuthRev true true afterStaleMiss snap.grantCommitRev (.visible true) true
    afterStaleMiss.isSuppressedAt snap.grantCommitRev = false ∧
    afterDelayedWake.admitted = true ∧
    afterDelayedWake.seen = true := by
  have hNe : snap.grantCommitRev ≠ snap.observedAuthRev := by omega
  have h := grant_revision_bump_reenables_observation snap.observedAuthRev snap.grantCommitRev hNe
  exact ⟨h.1, h.2.1, h.2.2.1⟩

/-- **Necessity of Pre-Snapshot Ordering (`post_snapshot_rev_read_masks_concurrent_grant`):**
Conversely, if a buggy runtime reads `currentAuthRev` (`= grantCommitRev`)
AFTER opening a stale snapshot (`snapshotAuthRev < grantCommitRev`), recording
suppression at `grantCommitRev` PERMANENTLY masks the concurrent grant! -/
theorem post_snapshot_rev_read_masks_concurrent_grant (grantCommitRev : Nat) :
    let afterBuggyStaleMiss := stepDoc .boundedAtAuthRev true true {} grantCommitRev .notVisibleToActor false
    let afterWake := stepDoc .boundedAtAuthRev true true afterBuggyStaleMiss grantCommitRev (.visible true) true
    afterBuggyStaleMiss.isSuppressedAt grantCommitRev = true ∧
    afterWake.admitted = false ∧
    afterWake.seen = false := by
  simp [stepDoc, decideActorProbe, DocObservation.isSuppressedAt]

theorem transient_error_never_settles_or_suppresses (rev : Nat) :
    let afterErr := stepDoc .boundedAtAuthRev true true {} rev .transientError false
    let afterRetry := stepDoc .boundedAtAuthRev true true afterErr rev (.visible true) true
    afterErr.seen = false ∧
    afterErr.suppressedAtRev = none ∧
    afterRetry.admitted = true ∧
    afterRetry.seen = true := by
  simp [stepDoc, decideActorProbe, DocObservation.isSuppressedAt]

theorem unadmitted_match_never_settles (rev : Nat) :
    let afterUnadmitted := stepDoc .boundedAtAuthRev true true {} rev (.visible true) false
    afterUnadmitted.seen = false ∧ afterUnadmitted.admitted = false := by
  simp [stepDoc, decideActorProbe, DocObservation.isSuppressedAt]

/-! ## Contiguous Journal Prefix Cursor Safety & Per-Trigger Isolation -/

structure ArrivalSlot where
  pos : Nat
  docId : String
  deriving DecidableEq, Repr

def isContiguousFrom : Nat → List ArrivalSlot → Bool
  | _, [] => true
  | expected, slot :: rest => (slot.pos == expected) && isContiguousFrom (expected + 1) rest

def advanceCursorContiguous (docs : String → DocObservation) (cursor : Nat) :
    List ArrivalSlot → Nat
  | [] => cursor
  | slot :: rest =>
      if slot.pos ≤ cursor then
        advanceCursorContiguous docs cursor rest
      else if (docs slot.docId).seen then
        advanceCursorContiguous docs slot.pos rest
      else
        cursor

def advanceCursorPrefix (docs : String → DocObservation) (cursor : Nat)
    (journal : List ArrivalSlot) : Nat :=
  if isContiguousFrom 1 journal then
    advanceCursorContiguous docs cursor journal
  else
    cursor

private theorem advanceCursorContiguous_lt_of_unseen
    (docs : String → DocObservation) (cursor start : Nat)
    (journal : List ArrivalSlot) (slotK : ArrivalSlot)
    (hContig : isContiguousFrom start journal = true)
    (hMem : slotK ∈ journal)
    (hStart : cursor < slotK.pos)
    (hUnseen : (docs slotK.docId).seen = false) :
    advanceCursorContiguous docs cursor journal < slotK.pos := by
  induction journal generalizing cursor start with
  | nil => cases hMem
  | cons hd tl ih =>
    simp only [isContiguousFrom, Bool.and_eq_true, beq_iff_eq] at hContig
    rcases hContig with ⟨hHdPos, hTlContig⟩
    simp only [advanceCursorContiguous]
    simp only [List.mem_cons] at hMem
    rcases hMem with rfl | hInTl
    · have hNotLe : ¬ slotK.pos ≤ cursor := by omega
      simp [hNotLe, hUnseen, hStart]
    · have hPosGt : ∀ s ∈ tl, start < s.pos := by
        have hGen : ∀ (n : Nat) (xs : List ArrivalSlot),
            isContiguousFrom n xs = true → ∀ s ∈ xs, n ≤ s.pos := by
          intro n xs
          induction xs generalizing n with
          | nil => intro _ s hs; cases hs
          | cons y ys ihy =>
            intro hc s hs
            simp only [isContiguousFrom, Bool.and_eq_true, beq_iff_eq] at hc
            simp only [List.mem_cons] at hs
            rcases hs with rfl | hs'
            · omega
            · have := ihy (n + 1) hc.2 s hs'
              omega
        intro s hs
        have := hGen (start + 1) tl hTlContig s hs
        omega
      have hHdLt : hd.pos < slotK.pos := by
        have := hPosGt slotK hInTl
        omega
      split
      · exact ih cursor (start + 1) hTlContig hInTl hStart
      · split
        · exact ih hd.pos (start + 1) hTlContig hInTl hHdLt
        · exact hStart

theorem cursor_never_advances_past_suppressed_slot
    (docs : String → DocObservation) (cursor : Nat)
    (journal : List ArrivalSlot) (slotK : ArrivalSlot)
    (hMem : slotK ∈ journal)
    (hStart : cursor < slotK.pos)
    (hUnseen : (docs slotK.docId).seen = false) :
    advanceCursorPrefix docs cursor journal < slotK.pos := by
  unfold advanceCursorPrefix
  cases hC : isContiguousFrom 1 journal with
  | false => simp [hStart]
  | true =>
    simp only [↓reduceIte]
    exact advanceCursorContiguous_lt_of_unseen docs cursor 1 journal slotK hC hMem hStart hUnseen

theorem partial_slice_cannot_advance_cursor :
    let d2Delivered := stepDoc .boundedAtAuthRev true true {} 0 (.visible true) true
    let docs : String → DocObservation := fun d => if d == "d2" then d2Delivered else {}
    advanceCursorPrefix docs 0 [⟨2, "d2"⟩] = 0 ∧
    advanceCursorPrefix docs 0 [⟨1, "d1"⟩, ⟨2, "d2"⟩] = 0 := by
  decide

structure TriggerSourceState where
  docs : String → DocObservation
  cursor : Nat := 0

abbrev MultiTriggerEventStore := TriggerSourceKey → TriggerSourceState

def observeForTrigger (store : MultiTriggerEventStore) (key : TriggerSourceKey)
    (actorTenantActive sourceTenantActive : Bool) (journal : List ArrivalSlot)
    (docId : String) (authRev : Nat) (outcome : ProbeOutcome) (admitted : Bool) :
    MultiTriggerEventStore :=
  if !actorTenantActive || !sourceTenantActive then
    store
  else
    fun k =>
      if k == key then
        let st := store k
        let nextObs := stepDoc .boundedAtAuthRev actorTenantActive sourceTenantActive
          (st.docs docId) authRev outcome admitted
        let nextDocs := fun d => if d == docId then nextObs else st.docs d
        { docs := nextDocs
        , cursor := advanceCursorPrefix nextDocs st.cursor journal }
      else
        store k

/-- **Suspended Scan Freezes Both Observations AND Cursor (`suspended_observeForTrigger_is_complete_noop`):**
When EITHER `actorTenantActive = false` OR `sourceTenantActive = false`,
`observeForTrigger` returns `store` completely unchanged (zero probe state
mutation AND zero cursor advancement!). -/
theorem suspended_observeForTrigger_is_complete_noop
    (store : MultiTriggerEventStore) (key : TriggerSourceKey)
    (actorTenantActive sourceTenantActive : Bool) (journal : List ArrivalSlot)
    (docId : String) (authRev : Nat) (outcome : ProbeOutcome) (admitted : Bool)
    (hSusp : actorTenantActive = false ∨ sourceTenantActive = false) :
    observeForTrigger store key actorTenantActive sourceTenantActive journal docId
      authRev outcome admitted = store := by
  rcases hSusp with h | h <;> simp [observeForTrigger, h]

theorem per_trigger_and_actor_isolation
    (store : MultiTriggerEventStore) (keyA keyB : TriggerSourceKey)
    (hDistinct : keyA ≠ keyB)
    (actorTenantActive sourceTenantActive : Bool) (journal : List ArrivalSlot)
    (docId : String) (authRev : Nat) (outcome : ProbeOutcome) (admitted : Bool) :
    observeForTrigger store keyB actorTenantActive sourceTenantActive journal docId
      authRev outcome admitted keyA = store keyA := by
  unfold observeForTrigger
  split
  · rfl
  · have hNe : (keyA == keyB) = false := beq_false_of_ne hDistinct
    simp [hNe]

theorem distinct_triggers_same_actor_isolated
    (store : MultiTriggerEventStore) (col actor trig1 trig2 docId : String)
    (hDistinctTrig : trig1 ≠ trig2)
    (journal : List ArrivalSlot) (authRev : Nat) :
    let key1 : TriggerSourceKey := ⟨col, trig1, actor⟩
    let key2 : TriggerSourceKey := ⟨col, trig2, actor⟩
    observeForTrigger store key2 true true journal docId authRev (.visible false) false key1 = store key1 := by
  apply per_trigger_and_actor_isolation
  intro hEq
  exact hDistinctTrig (congrArg TriggerSourceKey.triggerId hEq)

end EventDelivery.TenantProbe
