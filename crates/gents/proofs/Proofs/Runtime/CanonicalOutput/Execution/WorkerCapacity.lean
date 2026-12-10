import Proofs.Runtime.CanonicalOutput.Execution.SessionComposition
import Mathlib.Data.Finset.Card

/-!
Local request-worker capacity, distinct from backend inference admission.
A worker is held only by running work: `agent_new`/`agent_message` never block
their caller, and capacity operations cannot mutate the request/lease/tool
owners' worlds.

A request leases its worker by its execution ticket. The lease holds a worker
while the request works and none while it only waits; the ticket stays bound
across the wait, so the request resumes as itself. The request's end gives the
worker back, so a handle to the lease that another owner keeps past that end
holds nothing.
-/
namespace CanonicalOutput.Execution.WorkerCapacity

abbrev Ticket := DocId × Generation

structure State where
  activeLimit : Nat
  active : Finset Ticket := ∅
  /-- Leases whose request waits and holds no worker. -/
  waiting : Finset Ticket := ∅
  /-- Leases whose wait ended, in the order they ended, each queued for a
  worker. -/
  resuming : List Ticket := []
  deriving DecidableEq

/-- Busy workers never exceed the limit. -/
def Safe (s : State) : Prop :=
  s.active.card ≤ s.activeLimit

def initial (activeLimit : Nat) : State :=
  { activeLimit }

theorem initial_safe (a : Nat) : Safe (initial a) := by
  simp [Safe, initial]

/-- Hand free workers to the requests whose wait ended, first ended first. -/
def settle (s : State) : State :=
  { s with
    active := s.active ∪ (s.resuming.take (min s.resuming.length
      (s.activeLimit - s.active.card))).toFinset
    resuming := s.resuming.drop (min s.resuming.length
      (s.activeLimit - s.active.card)) }

theorem settle_activeLimit (s : State) : (settle s).activeLimit = s.activeLimit := rfl

theorem settle_active_eq (s : State) :
    (settle s).active = s.active ∪ (s.resuming.take (min s.resuming.length
      (s.activeLimit - s.active.card))).toFinset := rfl

/-- The workers a settle hands out fit in the room it had. -/
theorem settle_grant_card_le (s : State) :
    (s.resuming.take (min s.resuming.length (s.activeLimit - s.active.card))).toFinset.card
      ≤ s.activeLimit - s.active.card := by
  have h := List.toFinset_card_le
    (s.resuming.take (min s.resuming.length (s.activeLimit - s.active.card)))
  rw [List.length_take] at h
  exact le_trans h (le_trans (Nat.min_le_left _ _) (Nat.min_le_right _ _))

theorem settle_grants_nothing_when_owed (s : State) (h : s.activeLimit ≤ s.active.card) :
    (s.resuming.take (min s.resuming.length (s.activeLimit - s.active.card))).toFinset = ∅ := by
  have h0 : s.activeLimit - s.active.card = 0 := Nat.sub_eq_zero_of_le h
  rw [h0, Nat.min_zero, List.take_zero]
  rfl

theorem settle_safe {s : State} (hs : Safe s) : Safe (settle s) := by
  unfold Safe at hs ⊢
  rw [settle_activeLimit, settle_active_eq]
  have hcard := settle_grant_card_le s
  have hunion := Finset.card_union_le s.active
    (s.resuming.take (min s.resuming.length (s.activeLimit - s.active.card))).toFinset
  omega

theorem settle_keeps_active (s : State) (ticket : Ticket) (h : ticket ∈ s.active) :
    ticket ∈ (settle s).active := by
  simp only [settle]
  exact Finset.mem_union_left _ h

/-- Decision: a request takes a worker only when one is free and no request
whose wait ended is queued for one, so a request returning from a wait never
waits behind a request that has not started. -/
def acquire (s : State) (ticket : Ticket) : Option State :=
  if ticket ∉ s.active ∧ ticket ∉ s.waiting ∧ s.resuming = [] ∧
      s.active.card < s.activeLimit then
    some { s with active := insert ticket s.active }
  else none

/-- Decision: the request, not the last holder of a handle to it, ends and
gives back whatever its lease holds: a handle another owner keeps past the
request's end holds no worker. -/
def release (s : State) (ticket : Ticket) : State :=
  settle { s with
    active := s.active.erase ticket
    waiting := s.waiting.erase ticket
    resuming := s.resuming.filter (· ≠ ticket) }

/-- Decision: a request that awaits a tool call (a foreground or background
tool, a person's approval or answer, a child agent) does no work of its own,
so it gives its worker back for the wait and keeps its ticket. A request's
waits share one lease: it holds no worker while any of them runs. -/
def wait (s : State) (ticket : Ticket) : State :=
  if ticket ∈ s.active then
    settle { s with
      active := s.active.erase ticket
      waiting := insert ticket s.waiting
      resuming := s.resuming.filter (· ≠ ticket) }
  else s

/-- The wait ended: the request queues for a worker behind the requests whose
wait ended before it. -/
def wake (s : State) (ticket : Ticket) : State :=
  if ticket ∈ s.waiting then
    settle { s with
      waiting := s.waiting.erase ticket
      resuming := s.resuming ++ [ticket] }
  else s

/-- Decision: an Agent's worker count changes in place. Growing hands the new
workers to queued resumers first; shrinking below the busy workers preempts
nothing: the difference is owed and paid as requests give workers back, and
nothing is admitted while any is owed. -/
def resize (s : State) (activeLimit : Nat) : State :=
  settle { s with activeLimit }

/-- Workers held beyond the limit after a shrink. -/
def owed (s : State) : Nat :=
  s.active.card - s.activeLimit

theorem safe_iff_nothing_owed (s : State) : Safe s ↔ owed s = 0 := by
  unfold Safe owed; omega

theorem acquire_safe {s t : State} {ticket : Ticket}
    (_hs : Safe s) (h : acquire s ticket = some t) : Safe t := by
  unfold acquire at h
  split at h
  next guards =>
    cases Option.some.inj h
    rcases guards with ⟨hout, _, _, room⟩
    simp only [Safe, Finset.card_insert_of_not_mem hout]
    omega
  next => contradiction

/-- Requests queued to return from a wait are served before new requests. -/
theorem resumers_go_first (s : State) (ticket : Ticket) (h : s.resuming ≠ []) :
    acquire s ticket = none := by
  simp [acquire, h]

theorem release_safe {s : State} (hs : Safe s) (ticket : Ticket) :
    Safe (release s ticket) := by
  refine settle_safe ?_
  exact le_trans Finset.card_erase_le hs

theorem release_activeLimit (s : State) (ticket : Ticket) :
    (release s ticket).activeLimit = s.activeLimit :=
  settle_activeLimit _

theorem release_pays_debt (s : State) (ticket : Ticket) (h : s.active.card ≤ s.activeLimit) :
    owed (release s ticket) = 0 := by
  have hsafe : Safe (release s ticket) := release_safe h ticket
  unfold Safe at hsafe
  unfold owed
  rw [release_activeLimit]
  exact Nat.sub_eq_zero_of_le hsafe

theorem wait_safe {s : State} (hs : Safe s) (ticket : Ticket) : Safe (wait s ticket) := by
  unfold wait
  split
  · exact settle_safe (le_trans Finset.card_erase_le hs)
  · exact hs

theorem wait_activeLimit (s : State) (ticket : Ticket) :
    (wait s ticket).activeLimit = s.activeLimit := by
  unfold wait
  split
  · exact settle_activeLimit _
  · rfl

/-- A request that waits on a tool call holds no worker. -/
theorem waiting_holds_no_worker (s : State) {ticket : Ticket} (h : ticket ∈ s.active) :
    ticket ∉ (wait s ticket).active := by
  unfold wait
  rw [if_pos h, settle_active_eq]
  refine Finset.not_mem_union.mpr ⟨Finset.not_mem_erase ticket _, ?_⟩
  intro hmem
  have hlist : ticket ∈ (s.resuming.filter (· ≠ ticket)).take
      (min (s.resuming.filter (· ≠ ticket)).length
        (s.activeLimit - (s.active.erase ticket).card)) :=
    List.mem_toFinset.mp hmem
  exact absurd (List.mem_of_mem_take hlist) (by simp)

theorem wake_safe {s : State} (hs : Safe s) (ticket : Ticket) : Safe (wake s ticket) := by
  unfold wake
  split
  · exact settle_safe hs
  · exact hs

theorem wake_activeLimit (s : State) (ticket : Ticket) :
    (wake s ticket).activeLimit = s.activeLimit := by
  unfold wake
  split
  · exact settle_activeLimit _
  · rfl

theorem resize_never_preempts (s : State) (activeLimit : Nat) (ticket : Ticket)
    (h : ticket ∈ s.active) : ticket ∈ (resize s activeLimit).active :=
  settle_keeps_active _ ticket h

theorem resize_activeLimit (s : State) (activeLimit : Nat) :
    (resize s activeLimit).activeLimit = activeLimit := by
  unfold resize
  rw [settle_activeLimit]

theorem owed_le_card (s : State) : owed s ≤ s.active.card := Nat.sub_le _ _

theorem resize_safe {s : State} (activeLimit : Nat) (h : s.active.card ≤ activeLimit) :
    Safe (resize s activeLimit) := by
  unfold resize
  have := settle_safe (s := { s with activeLimit }) h
  simpa using this

theorem resize_owes_the_difference (s : State) (activeLimit : Nat)
    (h : s.active.card ≤ activeLimit) : owed (resize s activeLimit) = 0 := by
  have hsafe := resize_safe activeLimit h
  unfold Safe at hsafe
  unfold owed
  rw [resize_activeLimit]
  exact Nat.sub_eq_zero_of_le hsafe

/-- While a shrink is owed nothing is admitted. -/
theorem owing_admits_nothing (s : State) (ticket : Ticket) (h : 0 < owed s) :
    acquire s ticket = none := by
  unfold owed at h
  simp only [acquire]
  split
  · next guards => omega
  · rfl

theorem full_capacity_refuses (s : State) (ticket : Ticket)
    (h : s.activeLimit ≤ s.active.card) : acquire s ticket = none := by
  simp only [acquire]
  split
  · next guards => omega
  · rfl

inductive SchedulerTrace : (World × State) → (World × State) → Prop where
  | application {before after : World} (capacity : State)
      (trace : SessionComposition.Trace before after) :
      SchedulerTrace (before, capacity) (after, capacity)
  | acquire {world : World} {before after : State} (ticket : Ticket)
      (h : WorkerCapacity.acquire before ticket = some after) :
      SchedulerTrace (world, before) (world, after)
  | release (world : World) (before : State) (ticket : Ticket) :
      SchedulerTrace (world, before) (world, WorkerCapacity.release before ticket)
  | wait (world : World) (before : State) (ticket : Ticket) :
      SchedulerTrace (world, before) (world, WorkerCapacity.wait before ticket)
  | wake (world : World) (before : State) (ticket : Ticket) :
      SchedulerTrace (world, before) (world, WorkerCapacity.wake before ticket)
  | trans {first second third : World × State} :
      SchedulerTrace first second → SchedulerTrace second third → SchedulerTrace first third

theorem SchedulerTrace.safe {before after : World × State}
    (trace : SchedulerTrace before after) (hs : Safe before.2) : Safe after.2 := by
  induction trace with
  | application _ _ => exact hs
  | acquire ticket h => exact acquire_safe hs h
  | release world before ticket => exact release_safe hs ticket
  | wait world before ticket => exact wait_safe hs ticket
  | wake world before ticket => exact wake_safe hs ticket
  | trans _ _ ih₁ ih₂ => exact ih₂ (ih₁ hs)

theorem SchedulerTrace.applicationTrace {before after : World × State}
    (trace : SchedulerTrace before after) :
    SessionComposition.Trace before.1 after.1 := by
  induction trace with
  | application _ application => exact application
  | acquire _ _ => exact .refl _
  | release _ _ _ => exact .refl _
  | wait _ _ _ => exact .refl _
  | wake _ _ _ => exact .refl _
  | trans _ _ ih₁ ih₂ => exact .trans ih₁ ih₂

def capacityOneRun : Option (Bool × Bool) := do
  let first ← acquire (initial 1) (10, 7)
  let blocked := (acquire first (11, 8)).isNone
  let second ← acquire (release first (10, 7)) (11, 8)
  pure (blocked, decide ((11, 8) ∈ second.active))

theorem capacity_one_second_request_waits_for_release :
    capacityOneRun = some (true, true) := by native_decide

/-- With one worker, a request waiting on a tool lets another run, and takes
the worker back before a third request starts. -/
def capacityOneWaitRun : Option (Bool × Bool × Bool) := do
  let first ← acquire (initial 1) (10, 7)
  let second ← acquire (wait first (10, 7)) (11, 8)
  let woken := wake second (10, 7)
  let third := (acquire woken (12, 9)).isNone
  let resumed := release woken (11, 8)
  pure (decide ((11, 8) ∈ second.active), third, decide ((10, 7) ∈ resumed.active))

theorem capacity_one_waiting_request_lends_its_worker :
    capacityOneWaitRun = some (true, true, true) := by native_decide

end CanonicalOutput.Execution.WorkerCapacity
