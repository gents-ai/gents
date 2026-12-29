import Proofs.Automation.EventDelivery.Durable
import Proofs.Documents.ScheduleCadence
import Proofs.Store.TransactionFence

/-! Rolling fire budget. Admission counts the admitting actor's own receipts
in the window, so budget accounting commits atomically with the receipt it
limits. That count is a filtered read the store does not validate, so two
admissions by the same actor for one Trigger running at once could each count
the other's receipt as absent (`count_by_scan_over_admits`). Each receipt
therefore takes `fire_sequence` one past the admitting actor's highest receipt
sequence its admission read (`nextMaxSequence`), and `(owner_did, trigger_id,
actor_did, fire_sequence)` is a unique index: an admission commits only on a
read of every receipt that actor committed before it
(`TransactionFence.uniqueIndex`, `commitActorBudgeted_admit_read_all`), and
concurrent admissions by that actor keep its rolling bound
(`commitActorBudgeted_preserves_bound`).

Design decision (ACP budget scope): under `children` ACP, an admitting Agent
reads every `TriggerFire` it created and cannot read unshared sibling Agents'
receipts; document ACP also gives that Agent no write on the Trigger
(`configuration.update` is its writers and its Node). Because admission decides
exhaustion natively as the admitting Agent, the rolling budget is enforced per
`(Trigger, admitting actor)` — across `k` distinct target actors within one
hour, aggregate admissions are bounded by `k * max_fires_per_hour`
(`aggregate_actor_window_bound`). Scoping the unique sequence by `actor_did`
matches ACP visibility: after re-targeting a Trigger from Agent A to Agent B,
an unscoped `(owner_did, trigger_id, fire_sequence)` index collides permanently
on sequence `0` (`global_sequence_collides_on_retarget`), whereas the
actor-scoped index lets Agent B admit new arrivals starting at sequence `0`,
then `1` (`actor_scoped_sequence_admits_after_retarget`). Note: `fire_key` is
session-scoped via `@index(fields: ["fire_key", "_filed_underID"], unique: true)`
so an unrelated author filing under its own session cannot squat another
session's `fire_key`, while the rolling fire budget fence remains the
cross-session actor-scoped unique index `(owner_did, trigger_id, actor_did,
fire_sequence)` so concurrent per-fire sessions by the same actor cannot bypass
`max_fires_per_hour`; `TriggerFire` carries only `filed_under: AgentSession`
(`children` ACP) and has no separate Agent/Trigger gated parent relation.
Manual task runs do not pass through `stage_budget` and use distinct
`manual:{task}:...` trigger identities.

Exhaustion stops the Trigger through `enabled`, the existing owner of "no
further delivery": the cursor keeps its position and re-enabling resumes
exactly the undelivered arrivals. A stop lost between the admitting Agent and
the runtime-field owner is decided again by the next fire, which admits nothing
either. Requests already admitted are not this budget's concern;
gents-ai/gents#3548 owns stopping an accepted backlog. -/
namespace Triggers.FireBudget

open Triggers.Durable

def windowSeconds : Nat := 3600

/-- One fire every 3.6 s sustained for an hour is more than a single normal
Trigger delivers, and well under the ~2,700 fires per Trigger that took a node
down. A pack that legitimately needs more declares `max_fires_per_hour`. -/
def defaultMaxPerHour : Nat := 1000

def effective (configured : Option Nat) : Nat := configured.getD defaultMaxPerHour

/-- The budget counts admissions, so it is valid only where a fire is counted:
an event source or a targeted schedule writes a receipt, and a command Task's
fire is counted by the engine that runs it. An untargeted schedule of an Agent's
Task is bound by its cadence and cannot amplify itself. A command Task's schedule
takes the same budget as an Agent's: its command runs as trusted Node code, so a
misfiring schedule there is more dangerous, not less (decided on
gents-ai/gents#3955). -/
def configValid (configured : Option Nat) (receipted command : Bool) : Bool :=
  configured.all (0 < ·) && (configured.isNone || receipted || command)

/-- A command Task's schedule may set its budget whether or not it is targeted. -/
theorem command_schedule_takes_a_budget (budget : Nat) (positive : 0 < budget)
    (receipted : Bool) : configValid (some budget) receipted true = true := by
  simp [configValid, positive]

def exhaustedStatus : String := "budget_exhausted"

inductive Decision where
  | admit
  | exhausted
  deriving DecidableEq, Repr

def decideFire (budget admittedInWindow : Nat) : Decision :=
  if admittedInWindow < budget then .admit else .exhausted

/-- A receipt at exactly `now - windowSeconds` is outside the window, matching
the strict `created_at > now - 1h` receipt query. -/
def windowCount (admittedAt : List Nat) (now : Nat) : Nat :=
  (admittedAt.filter fun time => now < time + windowSeconds).length

structure Trigger where
  enabled : Bool := true
  lastStatus : Option String := none
  lastError : Option String := none
  admittedAt : List Nat := []
  deriving DecidableEq, Repr

def stop (trigger : Trigger) (reason : String) : Trigger :=
  { trigger with enabled := false, lastStatus := some exhaustedStatus, lastError := some reason }

def admitBudgeted (state : State) (trigger : Trigger) (configured : Option Nat)
    (reason : String) (now : Nat) (fire : Fire) : State × Trigger :=
  if !trigger.enabled || admitted state fire.identity then (state, trigger)
  else
    match decideFire (effective configured) (windowCount trigger.admittedAt now) with
    | .admit => (admit state fire, { trigger with admittedAt := now :: trigger.admittedAt })
    | .exhausted => (state, stop trigger reason)

theorem replay_spends_no_budget (state : State) (trigger : Trigger) (configured : Option Nat)
    (reason : String) (now : Nat) (fire : Fire) (h : admitted state fire.identity = true) :
    admitBudgeted state trigger configured reason now fire = (state, trigger) := by
  simp [admitBudgeted, h]

theorem within_budget_admits (state : State) (trigger : Trigger) (configured : Option Nat)
    (reason : String) (now : Nat) (fire : Fire) (enabled : trigger.enabled = true)
    (fresh : admitted state fire.identity = false)
    (under : windowCount trigger.admittedAt now < effective configured) :
    (admitBudgeted state trigger configured reason now fire).1 = admit state fire := by
  simp [admitBudgeted, enabled, fresh, decideFire, under]

/-- A normal Trigger, well under its budget, is never stopped. -/
theorem under_budget_keeps_trigger_enabled (state : State) (trigger : Trigger)
    (configured : Option Nat) (reason : String) (now : Nat) (fire : Fire)
    (under : windowCount trigger.admittedAt now < effective configured) :
    (admitBudgeted state trigger configured reason now fire).2.enabled = trigger.enabled := by
  unfold admitBudgeted
  split
  · rfl
  · simp [decideFire, under]

theorem exhaustion_admits_nothing (state : State) (trigger : Trigger) (configured : Option Nat)
    (reason : String) (now : Nat) (fire : Fire)
    (over : effective configured ≤ windowCount trigger.admittedAt now) :
    (admitBudgeted state trigger configured reason now fire).1 = state := by
  unfold admitBudgeted
  split
  · rfl
  · simp [decideFire, Nat.not_lt.mpr over]

theorem exhaustion_records_why (state : State) (trigger : Trigger) (configured : Option Nat)
    (reason : String) (now : Nat) (fire : Fire) (enabled : trigger.enabled = true)
    (fresh : admitted state fire.identity = false)
    (over : effective configured ≤ windowCount trigger.admittedAt now) :
    (admitBudgeted state trigger configured reason now fire).2 =
      stop trigger reason := by
  simp [admitBudgeted, enabled, fresh, decideFire, Nat.not_lt.mpr over]

theorem stop_disables_with_reason (trigger : Trigger) (reason : String) :
    (stop trigger reason).enabled = false ∧
      (stop trigger reason).lastStatus = some exhaustedStatus ∧
      (stop trigger reason).lastError = some reason := ⟨rfl, rfl, rfl⟩

/-- A stopped Trigger receives no further arrivals; its cursor is unchanged. -/
theorem stopped_trigger_delivers_nothing (trigger : Trigger) (reason : String)
    (cursor : EventDelivery.Durable.Cursor) (source : List EventDelivery.Durable.Arrival) :
    EventDelivery.Durable.pending cursor source (stop trigger reason).enabled = [] := by
  simp [stop, EventDelivery.Durable.pending]

/-- Re-enabling delivers exactly what the stop left undelivered. -/
theorem reenable_after_stop_resumes_cursor (cursor : EventDelivery.Durable.Cursor)
    (source : List EventDelivery.Durable.Arrival) (seeded : cursor.seeded = true) :
    EventDelivery.Durable.pending cursor source true =
      source.filter fun entry => cursor.after < entry.position := by
  simp [EventDelivery.Durable.pending, seeded]

theorem windowCount_antitone (times : List Nat) {earlier later : Nat} (h : earlier ≤ later) :
    windowCount times later ≤ windowCount times earlier := by
  apply List.Sublist.length_le
  apply List.monotone_filter_right
  intro time hlater
  simp only [decide_eq_true_eq] at hlater ⊢
  omega

def Bounded (trigger : Trigger) (budget now : Nat) : Prop :=
  (∀ time ∈ trigger.admittedAt, time ≤ now) ∧ windowCount trigger.admittedAt now ≤ budget

theorem admission_preserves_bound (state : State) (trigger : Trigger) (configured : Option Nat)
    (reason : String) (earlier now : Nat) (fire : Fire)
    (bounded : Bounded trigger (effective configured) earlier) (forward : earlier ≤ now) :
    Bounded (admitBudgeted state trigger configured reason now fire).2 (effective configured) now := by
  obtain ⟨past, within⟩ := bounded
  have shifted : windowCount trigger.admittedAt now ≤ effective configured :=
    Nat.le_trans (windowCount_antitone _ forward) within
  have monotone : ∀ time ∈ trigger.admittedAt, time ≤ now :=
    fun time mem => Nat.le_trans (past time mem) forward
  unfold admitBudgeted
  split
  · exact ⟨monotone, shifted⟩
  · cases hdecide : decideFire (effective configured) (windowCount trigger.admittedAt now) with
    | admit =>
        have under : windowCount trigger.admittedAt now < effective configured := by
          by_contra over
          simp [decideFire, over] at hdecide
        refine ⟨?_, ?_⟩
        · intro time mem
          simp only [hdecide, List.mem_cons] at mem
          rcases mem with rfl | old
          · exact Nat.le_refl _
          · exact monotone time old
        · simp only [hdecide]
          have count : windowCount (now :: trigger.admittedAt) now =
              windowCount trigger.admittedAt now + 1 := by
            simp [windowCount, List.filter_cons, windowSeconds]
          simp only [count]
          omega
    | exhausted =>
        simp only [hdecide, stop]
        exact ⟨monotone, shifted⟩

def run (state : State) (trigger : Trigger) (configured : Option Nat) (reason : String) :
    List (Nat × Fire) → State × Trigger
  | [] => (state, trigger)
  | (now, fire) :: rest =>
      let next := admitBudgeted state trigger configured reason now fire
      run next.1 next.2 configured reason rest

/-- However many fires a runaway presents, in time order, a Trigger never holds
more admissions in a rolling window than its budget. -/
theorem trace_stays_within_budget (state : State) (trigger : Trigger) (configured : Option Nat)
    (reason : String) (start : Nat) (trace : List (Nat × Fire))
    (bounded : Bounded trigger (effective configured) start)
    (ordered : (start :: trace.map Prod.fst).Pairwise (· ≤ ·)) :
    let final := run state trigger configured reason trace
    ∀ now, (∀ entry ∈ trace, entry.1 ≤ now) → start ≤ now →
      windowCount final.2.admittedAt now ≤ effective configured := by
  induction trace generalizing state trigger start with
  | nil =>
      intro final now _ forward
      exact Nat.le_trans (windowCount_antitone _ forward) bounded.2
  | cons head tail ih =>
      obtain ⟨time, fire⟩ := head
      intro final now hall forward
      have hpair := List.pairwise_cons.mp ordered
      have step : start ≤ time := hpair.1 time (by simp)
      have next := admission_preserves_bound state trigger configured reason start time fire
        bounded step
      have rest : (time :: tail.map Prod.fst).Pairwise (· ≤ ·) := by
        simpa using hpair.2
      exact ih _ _ time next rest now
        (fun entry mem => hall entry (List.mem_cons_of_mem _ mem))
        (hall (time, fire) (by simp))

/-- The admission of one fire on the receipts `seen` it read. -/
def admitOn (trigger : Trigger) (configured : Option Nat) (reason : String) (now : Nat)
    (seen : List Nat) : Trigger :=
  match decideFire (effective configured) (windowCount seen now) with
  | .admit => { trigger with admittedAt := now :: trigger.admittedAt }
  | .exhausted => stop trigger reason

theorem admission_on_every_receipt_preserves_bound (trigger : Trigger)
    (configured : Option Nat) (reason : String) (earlier now : Nat)
    (bounded : Bounded trigger (effective configured) earlier) (forward : earlier ≤ now) :
    Bounded (admitOn trigger configured reason now trigger.admittedAt)
      (effective configured) now := by
  obtain ⟨past, within⟩ := bounded
  have shifted : windowCount trigger.admittedAt now ≤ effective configured :=
    Nat.le_trans (windowCount_antitone _ forward) within
  have monotone : ∀ time ∈ trigger.admittedAt, time ≤ now :=
    fun time mem => Nat.le_trans (past time mem) forward
  unfold admitOn
  cases hdecide : decideFire (effective configured) (windowCount trigger.admittedAt now) with
  | admit =>
      have under : windowCount trigger.admittedAt now < effective configured := by
        by_contra over
        simp [decideFire, over] at hdecide
      refine ⟨?_, ?_⟩
      · intro time mem
        simp only [List.mem_cons] at mem
        rcases mem with rfl | old
        · exact Nat.le_refl _
        · exact monotone time old
      · have count : windowCount (now :: trigger.admittedAt) now =
            windowCount trigger.admittedAt now + 1 := by
          simp [windowCount, List.filter_cons, windowSeconds]
        show windowCount (now :: trigger.admittedAt) now ≤ effective configured
        rw [count]
        omega
  | exhausted => exact ⟨monotone, shifted⟩

/-- An admission's commit when other admissions of the Trigger run at once.
It read `seen`, the receipts committed before its read, and inserts its
receipt at sequence `seen.length`; the receipts of a Trigger hold the dense
sequences below `trigger.admittedAt.length`, so the unique index admits that
sequence only when no receipt committed after the read. An aborted commit is
`none`: its owner runs the admission again on a fresh read. -/
def commitConcurrent (trigger : Trigger) (configured : Option Nat) (reason : String)
    (now : Nat) (seen : List Nat) : Option Trigger :=
  if seen.length = trigger.admittedAt.length then
    some (admitOn trigger configured reason now seen)
  else none

/-- What an admission reads is a suffix of what is committed when it commits:
receipts are only ever added at the front. A commit the unique sequence lets
through therefore decided on exactly the committed receipts. -/
theorem committed_admission_read_every_receipt (trigger : Trigger)
    (configured : Option Nat) (reason : String) (now : Nat) (seen : List Nat)
    (after : Trigger) (read : seen <:+ trigger.admittedAt)
    (h : commitConcurrent trigger configured reason now seen = some after) :
    seen = trigger.admittedAt := by
  unfold commitConcurrent at h
  split at h
  · exact read.eq_of_length (by assumption)
  · contradiction

/-- However admissions of one Trigger interleave, every commit keeps the
rolling window within the budget. -/
theorem concurrent_admission_preserves_bound (trigger : Trigger) (configured : Option Nat)
    (reason : String) (earlier now : Nat) (seen : List Nat) (after : Trigger)
    (bounded : Bounded trigger (effective configured) earlier) (forward : earlier ≤ now)
    (read : seen <:+ trigger.admittedAt)
    (h : commitConcurrent trigger configured reason now seen = some after) :
    Bounded after (effective configured) now := by
  have same := committed_admission_read_every_receipt trigger configured reason now seen after
    read h
  subst same
  simp only [commitConcurrent, if_true, Option.some.injEq] at h
  subst h
  exact admission_on_every_receipt_preserves_bound trigger configured reason earlier now
    bounded forward

/-- Without the unique sequence an admission commits on whatever it read: two
admissions that each read one receipt under a budget of two both commit, and
three receipts sit in the window. -/
theorem count_by_scan_over_admits :
    let seen := [10]
    let first := admitOn { admittedAt := seen } (some 2) "" 20 seen
    let second := admitOn first (some 2) "" 20 seen
    windowCount second.admittedAt 20 = 3 := by decide

theorem the_unique_sequence_aborts_the_stale_twin :
    let seen := [10]
    let first := commitConcurrent { admittedAt := seen } (some 2) "" 20 seen
    (first.bind fun trigger => commitConcurrent trigger (some 2) "" 20 seen) = none := by decide

/-- A committed `TriggerFire` receipt's sequence key and admission time,
annotated with its admitting actor. Under `children` ACP, each admitting actor
reads every receipt it created and cannot read receipts created by another
unshared agent. -/
structure ActorReceipt where
  actor : String
  sequence : Nat
  admittedAt : Nat
  deriving DecidableEq, Repr

def actorReceipts (actor : String) (receipts : List ActorReceipt) : List ActorReceipt :=
  receipts.filter fun receipt => receipt.actor == actor

/-- One past the highest `fire_sequence` among `actor`'s receipts, matching
Rust's `ORDER BY fire_sequence DESC LIMIT 1 -> highest + 1` (default `0`). -/
def nextMaxSequence (actor : String) (receipts : List ActorReceipt) : Nat :=
  (actorReceipts actor receipts).foldl (fun acc receipt => max acc (receipt.sequence + 1)) 0

private theorem foldl_max_ge (xs : List ActorReceipt) (init : Nat) :
    init ≤ xs.foldl (fun acc r => max acc (r.sequence + 1)) init := by
  induction xs generalizing init with
  | nil => exact Nat.le_refl _
  | cons h t ih =>
      exact Nat.le_trans (Nat.le_max_left _ _) (ih _)

private theorem foldl_max_mem (xs : List ActorReceipt) (init : Nat) {r : ActorReceipt}
    (hmem : r ∈ xs) :
    r.sequence + 1 ≤ xs.foldl (fun acc x => max acc (x.sequence + 1)) init := by
  induction xs generalizing init with
  | nil => cases hmem
  | cons h t ih =>
      simp only [List.mem_cons] at hmem
      rcases hmem with rfl | htail
      · exact Nat.le_trans (Nat.le_max_right _ _) (foldl_max_ge t _)
      · exact ih _ htail

private theorem foldl_max_le (xs : List ActorReceipt) (init bound : Nat)
    (hinit : init ≤ bound) (hall : ∀ r ∈ xs, r.sequence + 1 ≤ bound) :
    xs.foldl (fun acc r => max acc (r.sequence + 1)) init ≤ bound := by
  induction xs generalizing init with
  | nil => exact hinit
  | cons h t ih =>
      apply ih
      · exact Nat.max_le.mpr ⟨hinit, hall h (by simp)⟩
      · intro r hr
        exact hall r (List.mem_cons_of_mem _ hr)

/-- Dense per-actor sequence invariant: the receipts of `actor` hold the exact
sequences `0 .. n - 1` (stored newest-first with sequence `i` at reverse index). -/
def DenseActorSequences (actor : String) (receipts : List ActorReceipt) : Prop :=
  let own := actorReceipts actor receipts
  (∀ s < own.length, ∃ r ∈ own, r.sequence = s) ∧
  (∀ r ∈ own, r.sequence < own.length)

theorem dense_nextMaxSequence_eq_length (actor : String) (receipts : List ActorReceipt)
    (dense : DenseActorSequences actor receipts) :
    nextMaxSequence actor receipts = (actorReceipts actor receipts).length := by
  unfold nextMaxSequence
  obtain ⟨hcover, hbound⟩ := dense
  have hle : (actorReceipts actor receipts).foldl (fun acc r => max acc (r.sequence + 1)) 0 ≤
      (actorReceipts actor receipts).length :=
    foldl_max_le _ 0 _ (Nat.zero_le _) (fun r hr => hbound r hr)
  cases hlen : (actorReceipts actor receipts).length with
  | zero =>
      rw [hlen] at hle
      omega
  | succ k =>
      have ⟨r, hr, hseq⟩ := hcover k (by omega)
      have hge : k + 1 ≤ (actorReceipts actor receipts).foldl (fun acc r => max acc (r.sequence + 1)) 0 := by
        simpa [hseq] using foldl_max_mem (actorReceipts actor receipts) 0 hr
      omega

/-- Under a global `(owner_did, trigger_id, fire_sequence)` unique index, an
admission by `actor` reads only `actor`'s ACP-visible receipts, proposes
`nextMaxSequence actor receipts`, and collides if ANY actor already committed
that sequence. -/
def commitGlobalSequence (receipts : List ActorReceipt) (actor : String) (now : Nat) :
    Option (List ActorReceipt) :=
  let seq := nextMaxSequence actor receipts
  if receipts.any (fun receipt => receipt.sequence == seq) then none
  else some ({ actor, sequence := seq, admittedAt := now } :: receipts)

/-- Under the actor-scoped `(owner_did, trigger_id, actor_did, fire_sequence)`
unique index, an admission by `actor` reads `seen` (a suffix of `actor`'s
committed receipts): if `seen` exhausts the rolling window budget it admits
nothing (`exhausted = true`), otherwise it proposes `nextMaxSequence actor seen`
and commits iff no receipt of `actor` already holds that sequence. An aborted
commit returns `none` so its owner retries on a fresh read. -/
def commitActorBudgeted (receipts : List ActorReceipt) (actor : String)
    (configured : Option Nat) (now : Nat) (seen : List ActorReceipt) :
    Option (List ActorReceipt × Bool) :=
  match decideFire (effective configured) (windowCount (seen.map (·.admittedAt)) now) with
  | .exhausted => some (receipts, true)
  | .admit =>
      let seq := nextMaxSequence actor seen
      if receipts.any (fun receipt => receipt.actor == actor && receipt.sequence == seq) then
        none
      else
        some ({ actor, sequence := seq, admittedAt := now } :: receipts, false)

/-- Re-targeting a Trigger from `agent-a` to `agent-b` under a global sequence
index fails permanently: `agent-b` cannot read `agent-a`'s sequence `0` receipt
under ACP, so `agent-b` proposes `0` and collides on every retry. -/
theorem global_sequence_collides_on_retarget :
    let afterA : List ActorReceipt := [{ actor := "agent-a", sequence := 0, admittedAt := 10 }]
    commitGlobalSequence afterA "agent-b" 20 = none := by decide

/-- With the actor-scoped `(owner_did, trigger_id, actor_did, fire_sequence)`
index, re-targeting from `agent-a` to `agent-b` admits new arrivals cleanly at
`(agent-b, 0)` and `(agent-b, 1)` without touching `agent-a`'s receipt. -/
theorem actor_scoped_sequence_admits_after_retarget :
    let afterA : List ActorReceipt := [{ actor := "agent-a", sequence := 0, admittedAt := 10 }]
    let step1 := commitActorBudgeted afterA "agent-b" (some 10) 20 (actorReceipts "agent-b" afterA)
    let step2 := step1.bind fun (r, _) =>
      commitActorBudgeted r "agent-b" (some 10) 30 (actorReceipts "agent-b" r)
    step1 = some ([{ actor := "agent-b", sequence := 0, admittedAt := 20 },
                   { actor := "agent-a", sequence := 0, admittedAt := 10 }], false) ∧
    step2 = some ([{ actor := "agent-b", sequence := 1, admittedAt := 30 },
                   { actor := "agent-b", sequence := 0, admittedAt := 20 },
                   { actor := "agent-a", sequence := 0, admittedAt := 10 }], false) := by decide

/-- Every receipt in a suffix of `actorReceipts actor receipts` belongs to
`actor`, so `actorReceipts actor seen = seen`. -/
private theorem actorReceipts_of_suffix (actor : String) (receipts seen : List ActorReceipt)
    (hsuf : seen <:+ actorReceipts actor receipts) :
    actorReceipts actor seen = seen := by
  unfold actorReceipts
  apply List.filter_eq_self.mpr
  intro r hr
  have hmem : r ∈ actorReceipts actor receipts := hsuf.subset hr
  exact (List.mem_filter.mp hmem).2

/-- When `actor`'s receipts hold dense sequences `0 .. n-1`, a concurrent
admission that read suffix `seen <:+ actorReceipts actor receipts` and
committed through the `(owner_did, trigger_id, actor_did, fire_sequence)`
unique index must have read every committed receipt of `actor`. -/
theorem commitActorBudgeted_admit_read_all (receipts : List ActorReceipt) (actor : String)
    (configured : Option Nat) (now : Nat) (seen after : List ActorReceipt)
    (dense : DenseActorSequences actor receipts)
    (hsuf : seen <:+ actorReceipts actor receipts)
    (hseen_dense : DenseActorSequences actor seen)
    (hcommit : commitActorBudgeted receipts actor configured now seen = some (after, false)) :
    seen = actorReceipts actor receipts := by
  unfold commitActorBudgeted at hcommit
  cases hdec : decideFire (effective configured) (windowCount (seen.map (·.admittedAt)) now) with
  | exhausted => simp [hdec] at hcommit
  | admit =>
      simp only [hdec] at hcommit
      split at hcommit
      · contradiction
      · rename_i hno_conflict
        have hown : actorReceipts actor seen = seen := actorReceipts_of_suffix actor receipts seen hsuf
        have hseq : nextMaxSequence actor seen = seen.length := by
          simpa [hown] using dense_nextMaxSequence_eq_length actor seen hseen_dense
        have hlen_le : seen.length ≤ (actorReceipts actor receipts).length := hsuf.length_le
        have hnot_lt : ¬ seen.length < (actorReceipts actor receipts).length := by
          intro hlt
          obtain ⟨r, hr_own, hr_seq⟩ := dense.1 seen.length hlt
          have ⟨hr_mem, hr_act⟩ := List.mem_filter.mp hr_own
          have hany : receipts.any (fun x => x.actor == actor && x.sequence == nextMaxSequence actor seen) = true := by
            apply List.any_eq_true.mpr
            refine ⟨r, hr_mem, ?_⟩
            simp [hr_act, hr_seq, hseq]
          exact hno_conflict hany
        have hlen_eq : seen.length = (actorReceipts actor receipts).length := by omega
        exact hsuf.eq_of_length hlen_eq

/-- A committed admission preserves the dense sequence invariant for every actor. -/
theorem commitActorBudgeted_preserves_dense (receipts : List ActorReceipt) (actor other : String)
    (configured : Option Nat) (now : Nat) (seen after : List ActorReceipt) (exhausted : Bool)
    (dense_actor : DenseActorSequences actor receipts)
    (dense_other : DenseActorSequences other receipts)
    (hsuf : seen <:+ actorReceipts actor receipts)
    (hseen_dense : DenseActorSequences actor seen)
    (hcommit : commitActorBudgeted receipts actor configured now seen = some (after, exhausted)) :
    DenseActorSequences other after := by
  cases exhausted with
  | true =>
      unfold commitActorBudgeted at hcommit
      cases hdec : decideFire (effective configured) (windowCount (seen.map (·.admittedAt)) now) with
      | exhausted =>
          simp only [hdec, Option.some.injEq, Prod.mk.injEq] at hcommit
          simpa [hcommit.1] using dense_other
      | admit =>
          simp only [hdec] at hcommit
          split at hcommit <;> simp at hcommit
  | false =>
      have hsame := commitActorBudgeted_admit_read_all receipts actor configured now seen after
        dense_actor hsuf hseen_dense hcommit
      unfold commitActorBudgeted at hcommit
      cases hdec : decideFire (effective configured) (windowCount (seen.map (·.admittedAt)) now) with
      | exhausted => simp [hdec] at hcommit
      | admit =>
          simp only [hdec] at hcommit
          split at hcommit
          · contradiction
          · simp only [Option.some.injEq, Prod.mk.injEq] at hcommit
            obtain ⟨rfl, _⟩ := hcommit
            have hseq : nextMaxSequence actor seen = (actorReceipts actor receipts).length := by
              have hown : actorReceipts actor seen = seen := actorReceipts_of_suffix actor receipts seen hsuf
              have h := dense_nextMaxSequence_eq_length actor receipts dense_actor
              unfold nextMaxSequence at h ⊢
              rw [hown, hsame]
              exact h
            by_cases heq : actor = other
            · subst heq
              have hfilter : actorReceipts actor ({ actor, sequence := nextMaxSequence actor seen, admittedAt := now } :: receipts) =
                  { actor, sequence := (actorReceipts actor receipts).length, admittedAt := now } :: actorReceipts actor receipts := by
                simp [actorReceipts, List.filter_cons, hseq]
              unfold DenseActorSequences
              rw [hfilter]
              refine ⟨?_, ?_⟩
              · intro s hs
                simp only [List.length_cons] at hs
                by_cases htop : s = (actorReceipts actor receipts).length
                · exact ⟨{ actor, sequence := (actorReceipts actor receipts).length, admittedAt := now }, by simp, htop.symm⟩
                · obtain ⟨r, hr, hsr⟩ := dense_actor.1 s (by omega)
                  exact ⟨r, List.mem_cons_of_mem _ hr, hsr⟩
              · intro r hr
                simp only [List.mem_cons] at hr
                rcases hr with rfl | hold
                · simp
                · have := dense_actor.2 r hold
                  simp only [List.length_cons]
                  omega
            · have hne : (actor == other) = false := beq_false_of_ne heq
              have hfilter : actorReceipts other ({ actor, sequence := nextMaxSequence actor seen, admittedAt := now } :: receipts) =
                  actorReceipts other receipts := by
                simp [actorReceipts, List.filter_cons, hne]
              unfold DenseActorSequences
              rw [hfilter]
              exact dense_other

/-- Concurrent admissions by `actor` fenced by `(owner_did, trigger_id,
actor_did, fire_sequence)` preserve `actor`'s rolling window budget bound. -/
theorem commitActorBudgeted_preserves_bound (receipts : List ActorReceipt) (actor : String)
    (configured : Option Nat) (earlier now : Nat) (seen after : List ActorReceipt) (exhausted : Bool)
    (dense : DenseActorSequences actor receipts)
    (hsuf : seen <:+ actorReceipts actor receipts)
    (hseen_dense : DenseActorSequences actor seen)
    (bounded : Bounded { admittedAt := (actorReceipts actor receipts).map (·.admittedAt) }
      (effective configured) earlier)
    (forward : earlier ≤ now)
    (hcommit : commitActorBudgeted receipts actor configured now seen = some (after, exhausted)) :
    Bounded { admittedAt := (actorReceipts actor after).map (·.admittedAt) }
      (effective configured) now := by
  obtain ⟨past, within⟩ := bounded
  have shifted : windowCount ((actorReceipts actor receipts).map (·.admittedAt)) now ≤
      effective configured :=
    Nat.le_trans (windowCount_antitone _ forward) within
  have monotone : ∀ time ∈ (actorReceipts actor receipts).map (·.admittedAt), time ≤ now :=
    fun time mem => Nat.le_trans (past time mem) forward
  cases exhausted with
  | true =>
      unfold commitActorBudgeted at hcommit
      cases hdec : decideFire (effective configured) (windowCount (seen.map (·.admittedAt)) now) with
      | exhausted =>
          simp only [hdec, Option.some.injEq, Prod.mk.injEq] at hcommit
          obtain ⟨rfl, _⟩ := hcommit
          exact ⟨monotone, shifted⟩
      | admit =>
          simp only [hdec] at hcommit
          split at hcommit <;> simp at hcommit
  | false =>
      have hsame := commitActorBudgeted_admit_read_all receipts actor configured now seen after
        dense hsuf hseen_dense hcommit
      unfold commitActorBudgeted at hcommit
      cases hdec : decideFire (effective configured) (windowCount (seen.map (·.admittedAt)) now) with
      | exhausted => simp [hdec] at hcommit
      | admit =>
          simp only [hdec] at hcommit
          split at hcommit
          · contradiction
          · simp only [Option.some.injEq, Prod.mk.injEq] at hcommit
            obtain ⟨rfl, _⟩ := hcommit
            have under : windowCount ((actorReceipts actor receipts).map (·.admittedAt)) now <
                effective configured := by
              rw [← hsame]
              by_contra over
              simp [decideFire, over] at hdec
            have hmap : (actorReceipts actor ({ actor, sequence := nextMaxSequence actor seen, admittedAt := now } :: receipts)).map (·.admittedAt) =
                now :: (actorReceipts actor receipts).map (·.admittedAt) := by
              simp [actorReceipts, List.filter_cons]
            refine ⟨?_, ?_⟩
            · intro time mem
              rw [hmap] at mem
              simp only [List.mem_cons] at mem
              rcases mem with rfl | old
              · exact Nat.le_refl _
              · exact monotone time old
            · rw [hmap]
              have count : windowCount (now :: (actorReceipts actor receipts).map (·.admittedAt)) now =
                  windowCount ((actorReceipts actor receipts).map (·.admittedAt)) now + 1 := by
                simp [windowCount, List.filter_cons, windowSeconds]
              show windowCount (now :: (actorReceipts actor receipts).map (·.admittedAt)) now ≤ effective configured
              rw [count]
              omega

/-- Aggregate rolling-window bound across `actors`: if each admitting actor's
own receipts stay within `budget`, then the sum of their in-window counts is
bounded by `actors.length * budget`. -/
theorem aggregate_actor_window_bound (receipts : List ActorReceipt) (actors : List String)
    (budget now : Nat)
    (heach : ∀ a ∈ actors, windowCount ((actorReceipts a receipts).map (·.admittedAt)) now ≤ budget) :
    (actors.map fun a => windowCount ((actorReceipts a receipts).map (·.admittedAt)) now).sum ≤
      actors.length * budget := by
  induction actors with
  | nil => simp
  | cons a rest ih =>
      simp only [List.map_cons, List.sum_cons, List.length_cons, Nat.succ_mul]
      have ha := heach a (by simp)
      have hrest := ih (fun x hx => heach x (List.mem_cons_of_mem _ hx))
      omega

/-- Coarse classification of a Trigger's `last_status` for monotonic
runtime-field updates, shared with `ScheduleCadence.TriggerRuntimeStatus`. -/
abbrev RuntimeStatus := ScheduleCadence.TriggerRuntimeStatus

/-- Whether `update_trigger_runtime_fields` applies an incoming status/error
write or preserves a disabled Trigger's `budget_exhausted` stop. While
disabled after a budget stop, lagging detached writes (`fired`, `duplicate`,
`error`, `unacknowledged`) and queued post-stop dispatches (`skipped`) keep
`last_status = "budget_exhausted"` and `last_error` intact while still
applying any `fire_count` delta. Re-enabling (`enabled = true`) allows new
runtime statuses to replace it. -/
inductive RuntimeStatusAction where
  | apply
  | preserveBudgetStop
  deriving DecidableEq, Repr

def runtimeStatusAction (enabled : Bool) (current incoming : RuntimeStatus) :
    RuntimeStatusAction :=
  if !enabled && current == .budgetExhausted && incoming != .none && incoming != .budgetExhausted
  then .preserveBudgetStop
  else .apply

theorem budget_stop_status_is_preserved_while_disabled
    (incoming : RuntimeStatus) (h_some : incoming ≠ .none)
    (h_ne : incoming ≠ .budgetExhausted) :
    runtimeStatusAction false .budgetExhausted incoming = .preserveBudgetStop := by
  cases incoming <;> simp_all [runtimeStatusAction]

theorem reenabled_trigger_accepts_new_runtime_status
    (current incoming : RuntimeStatus) :
    runtimeStatusAction true current incoming = .apply := by
  cases current <;> cases incoming <;> rfl

end Triggers.FireBudget
