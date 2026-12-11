import Proofs.Automation.EventDelivery.ReadAccess

/-!
# Per-Trigger/Per-Actor EventSource Probe Decision, Auth-Revision Suppression & Contiguous Journal Cursor Safety

Fixes three multi-tenant EventSource defects uncovered in `gents-automation`:

1. **Per-`(collection, triggerId, triggerActor)` isolation:**
   `TriggerSourceKey = (collection, triggerId, triggerActor)` isolates both
   cross-tenant actors AND distinct triggers sharing one agent DID with
   different filters (`distinct_triggers_same_actor_isolated`).
2. **Bounded `notVisibleToActor` suppression vs `legacyDeferUnreadable` spin:**
   - Under `ProbeMode.boundedAtAuthRev`, `notVisibleToActor` is terminal at
     `currentAuthRev`: repeated rescans at the same `authRev` perform 0 extra
     probes and 0 deferrals (`not_visible_is_terminal_at_current_auth_rev`),
     while `ProbeMode.legacyDeferUnreadable` provably spins (`deferCount = n + 1`,
     `legacy_defer_mode_spins_unboundedly`).
   - Bumping `authRev` (`rev' ≠ rev`) on an explicit ACP relationship write
     clears suppression and cleanly re-enables observation and delivery
     (`grant_revision_bump_reenables_observation`).
   - **External premise (revision-snapshot ordering):** the EventSource reads
     `observedAuthRev` at or before opening the DefraDB read snapshot used for
     the probe (`observedAuthRev ≤ snapshotAuthRev`), so a suppression recorded
     at `observedAuthRev` never masks a grant committing at `observedAuthRev + 1`.
3. **Contiguous-Journal Prefix Cursor Safety & Separate Admission:**
   - `stepDoc` separates observation from admission (`admitted : Bool`): a
     `.visible true` match settles ONLY when `admitted = true` (matching
     `EventDelivery.ReadAccess.cursorMayAdvance` and TLA+'s `Observe → Fire →
     Checkpoint` split!).
   - `observeForTrigger` requires a **contiguous journal** (`ContiguousJournal
     journal`, positions `1, 2, ..., journal.length` with no omitted slots),
     preventing a partial arrival slice from skipping a suppressed slot!
   - **Operational note (PR 4):** on a collection shared across tenants, a
     permanently foreign document at slot `k` pins a single scalar cursor below
     `k` across restarts unless per-trigger durable suppression watermarks or
     tenant-scoped arrival journals are used (safety is preserved; watermark
     compaction is a PR 4 throughput optimization).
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
When `tenantActive = false` (tenant registration deleted on the hosting node),
returns `.skipTenantSuspended` without delivering, settling, or spinning.
Ready to annotate `@[conformance_function]` in PR 4. -/
def decideActorProbe (mode : ProbeMode) (tenantActive : Bool) (alreadySeen : Bool)
    (suppressedAtCurrentRev : Bool) (outcome : ProbeOutcome) : ActorProbeAction :=
  if !tenantActive then .skipTenantSuspended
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

theorem suspended_tenant_probe_skips (mode : ProbeMode) (seen suppressed : Bool)
    (outcome : ProbeOutcome) :
    decideActorProbe mode false seen suppressed outcome = .skipTenantSuspended := rfl

theorem bounded_mode_never_emits_defer_spin
    (tenantActive seen suppressed : Bool) (outcome : ProbeOutcome) :
    decideActorProbe .boundedAtAuthRev tenantActive seen suppressed outcome ≠ .deferUnreadableSpin := by
  cases tenantActive <;> cases seen <;> cases suppressed <;> cases outcome with
  | visible m => cases m <;> decide
  | notVisibleToActor => decide
  | transientError => decide

theorem legacy_mode_emits_defer_spin_on_not_visible :
    decideActorProbe .legacyDeferUnreadable true false false .notVisibleToActor =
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

/-- Apply one scan step for a single `(key, doc)` under `mode` at `authRev`.
`tenantActive` reflects `Identity.Tenant.tenantActive` on the hosting node; when
`false`, the trigger does not probe, deliver, or advance `seen`.
`admitted` represents whether the downstream trigger dispatch actually committed
the durable receipt for a `.deliver` action (if `admitted = false`, e.g., due
to a revocation race or crash before receipt commit, the doc is NOT marked
`seen`!). -/
def stepDoc (mode : ProbeMode) (tenantActive : Bool) (obs : DocObservation) (authRev : Nat)
    (outcome : ProbeOutcome) (admitted : Bool) : DocObservation :=
  match decideActorProbe mode tenantActive obs.seen (obs.isSuppressedAt authRev) outcome with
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

theorem suspended_tenant_step_is_noop (mode : ProbeMode) (obs : DocObservation)
    (authRev : Nat) (outcome : ProbeOutcome) (admitted : Bool) :
    stepDoc mode false obs authRev outcome admitted = obs := rfl

def repeatScans (mode : ProbeMode) (tenantActive : Bool) :
    Nat → DocObservation → Nat → ProbeOutcome → Bool → DocObservation
  | 0, obs, _, _, _ => obs
  | n + 1, obs, authRev, outcome, admitted =>
      repeatScans mode tenantActive n
        (stepDoc mode tenantActive obs authRev outcome admitted) authRev outcome admitted

theorem not_visible_is_terminal_at_current_auth_rev (rev n : Nat) :
    let afterFirst := stepDoc .boundedAtAuthRev true {} rev .notVisibleToActor false
    let afterMany := repeatScans .boundedAtAuthRev true n afterFirst rev .notVisibleToActor false
    afterMany = afterFirst ∧
    afterMany.seen = false ∧
    afterMany.admitted = false ∧
    afterMany.suppressedAtRev = some rev ∧
    afterMany.probeCount = 1 ∧
    afterMany.deferCount = 0 := by
  have hFix : ∀ k, repeatScans .boundedAtAuthRev true k
      (stepDoc .boundedAtAuthRev true {} rev .notVisibleToActor false) rev .notVisibleToActor false =
      stepDoc .boundedAtAuthRev true {} rev .notVisibleToActor false := by
    intro k
    induction k with
    | zero => rfl
    | succ k ih =>
      have hStep : stepDoc .boundedAtAuthRev true
          (stepDoc .boundedAtAuthRev true {} rev .notVisibleToActor false) rev .notVisibleToActor false =
          stepDoc .boundedAtAuthRev true {} rev .notVisibleToActor false := by
        simp [stepDoc, decideActorProbe, DocObservation.isSuppressedAt]
      simp only [repeatScans, hStep]
      exact ih
  have hEq := hFix n
  refine ⟨hEq, ?_, ?_, ?_, ?_, ?_⟩ <;>
    (rw [hEq]; simp [stepDoc, decideActorProbe, DocObservation.isSuppressedAt])

theorem legacy_defer_mode_spins_unboundedly (rev n : Nat) :
    let afterFirst := stepDoc .legacyDeferUnreadable true {} rev .notVisibleToActor false
    let afterMany := repeatScans .legacyDeferUnreadable true n afterFirst rev .notVisibleToActor false
    afterMany.deferCount = n + 1 ∧ afterMany.probeCount = n + 1 := by
  have hGen : ∀ (k p d : Nat),
      let st : DocObservation :=
        { seen := false, admitted := false, suppressedAtRev := none,
          probeCount := p, deferCount := d }
      let res := repeatScans .legacyDeferUnreadable true k st rev .notVisibleToActor false
      res.deferCount = d + k ∧ res.probeCount = p + k := by
    intro k
    induction k with
    | zero =>
      intro p d; simp [repeatScans]
    | succ k ih =>
      intro p d
      have hStep : stepDoc .legacyDeferUnreadable true
          { seen := false, admitted := false, suppressedAtRev := none,
            probeCount := p, deferCount := d } rev .notVisibleToActor false =
          { seen := false, admitted := false, suppressedAtRev := none,
            probeCount := p + 1, deferCount := d + 1 } := by
        simp [stepDoc, decideActorProbe, DocObservation.isSuppressedAt]
      simp only [repeatScans, hStep]
      have hNext := ih (p + 1) (d + 1)
      omega
  have hInit : stepDoc .legacyDeferUnreadable true {} rev .notVisibleToActor false =
      { seen := false, admitted := false, suppressedAtRev := none,
        probeCount := 1, deferCount := 1 } := by
    simp [stepDoc, decideActorProbe, DocObservation.isSuppressedAt]
  rw [hInit]
  have hRes := hGen n 1 1
  omega

theorem grant_revision_bump_reenables_observation (rev rev' : Nat) (hBumped : rev' ≠ rev) :
    let denied := stepDoc .boundedAtAuthRev true {} rev .notVisibleToActor false
    let delivered := stepDoc .boundedAtAuthRev true denied rev' (.visible true) true
    let missed := stepDoc .boundedAtAuthRev true denied rev' (.visible false) false
    denied.isSuppressedAt rev' = false ∧
    delivered.admitted = true ∧ delivered.seen = true ∧ delivered.suppressedAtRev = none ∧
    missed.admitted = false ∧ missed.seen = true ∧ missed.suppressedAtRev = none := by
  have hNe : (some rev == some rev') = false := by
    rw [beq_eq_false_iff_ne]
    intro hEq
    exact hBumped (Option.some.inj hEq).symm
  simp [stepDoc, decideActorProbe, DocObservation.isSuppressedAt, hNe]

theorem transient_error_never_settles_or_suppresses (rev : Nat) :
    let afterErr := stepDoc .boundedAtAuthRev true {} rev .transientError false
    let afterRetry := stepDoc .boundedAtAuthRev true afterErr rev (.visible true) true
    afterErr.seen = false ∧
    afterErr.suppressedAtRev = none ∧
    afterRetry.admitted = true ∧
    afterRetry.seen = true := by
  simp [stepDoc, decideActorProbe, DocObservation.isSuppressedAt]

theorem unadmitted_match_never_settles (rev : Nat) :
    let afterUnadmitted := stepDoc .boundedAtAuthRev true {} rev (.visible true) false
    afterUnadmitted.seen = false ∧ afterUnadmitted.admitted = false := by
  simp [stepDoc, decideActorProbe, DocObservation.isSuppressedAt]

/-! ## Contiguous Journal Prefix Cursor Safety & Per-Trigger Isolation -/

structure ArrivalSlot where
  pos : Nat
  docId : String
  deriving DecidableEq, Repr

/-- Checks that `slots` is a contiguous, gap-free arrival journal starting at
`start` (`start, start + 1, ...`). Rejecting partial slices guarantees no
suppressed slot in `(cursor, through]` can be omitted to jump the cursor! -/
def isContiguousFrom : Nat → List ArrivalSlot → Bool
  | _, [] => true
  | expected, slot :: rest => (slot.pos == expected) && isContiguousFrom (expected + 1) rest

/-- Maximal contiguous settled prefix cursor over `slots`:
- If `slots` is NOT a contiguous journal starting at `1` (e.g., a partial slice
  missing slot 1!), refuses to advance (`cursor` stays unchanged!).
- Otherwise advances strictly through settled slots starting from `cursor` and
  stops immediately at the first unseen/suppressed slot ahead of `cursor`. -/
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

/-- **Theorem (`cursor_never_advances_past_suppressed_slot`):**
For ANY journal `journal` (even an adversarial partial slice!), if `journal`
contains an unseen/suppressed slot `slotK` ahead of `cursor` (`cursor <
slotK.pos`), `advanceCursorPrefix` NEVER advances past `slotK.pos` — and if
`journal` is a non-contiguous partial slice missing slot 1, `advanceCursorPrefix`
returns `cursor` unchanged! -/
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

/-- Partial-slice defense: a slice omitting slot 1 (`[⟨2, "d2"⟩]`) can NEVER
advance `cursor` from `0` to `2`! -/
theorem partial_slice_cannot_advance_cursor :
    let d2Delivered := stepDoc .boundedAtAuthRev true {} 0 (.visible true) true
    let docs : String → DocObservation := fun d => if d == "d2" then d2Delivered else {}
    advanceCursorPrefix docs 0 [⟨2, "d2"⟩] = 0 ∧
    advanceCursorPrefix docs 0 [⟨1, "d1"⟩, ⟨2, "d2"⟩] = 0 := by
  decide

structure TriggerSourceState where
  docs : String → DocObservation
  cursor : Nat := 0

abbrev MultiTriggerEventStore := TriggerSourceKey → TriggerSourceState

def observeForTrigger (store : MultiTriggerEventStore) (key : TriggerSourceKey)
    (tenantActive : Bool) (journal : List ArrivalSlot) (docId : String) (authRev : Nat)
    (outcome : ProbeOutcome) (admitted : Bool) : MultiTriggerEventStore :=
  fun k =>
    if k == key then
      let st := store k
      let nextObs := stepDoc .boundedAtAuthRev tenantActive (st.docs docId) authRev outcome admitted
      let nextDocs := fun d => if d == docId then nextObs else st.docs d
      { docs := nextDocs
      , cursor := advanceCursorPrefix nextDocs st.cursor journal }
    else
      store k

theorem per_trigger_and_actor_isolation
    (store : MultiTriggerEventStore) (keyA keyB : TriggerSourceKey)
    (hDistinct : keyA ≠ keyB)
    (tenantActive : Bool) (journal : List ArrivalSlot) (docId : String) (authRev : Nat)
    (outcome : ProbeOutcome) (admitted : Bool) :
    observeForTrigger store keyB tenantActive journal docId authRev outcome admitted keyA = store keyA := by
  have hNe : (keyA == keyB) = false := beq_false_of_ne hDistinct
  simp [observeForTrigger, hNe]

theorem distinct_triggers_same_actor_isolated
    (store : MultiTriggerEventStore) (col actor trig1 trig2 docId : String)
    (hDistinctTrig : trig1 ≠ trig2)
    (journal : List ArrivalSlot) (authRev : Nat) :
    let key1 : TriggerSourceKey := ⟨col, trig1, actor⟩
    let key2 : TriggerSourceKey := ⟨col, trig2, actor⟩
    observeForTrigger store key2 true journal docId authRev (.visible false) false key1 = store key1 := by
  apply per_trigger_and_actor_isolation
  intro hEq
  exact hDistinctTrig (congrArg TriggerSourceKey.triggerId hEq)

end EventDelivery.TenantProbe
