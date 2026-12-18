import Proofs.Runtime.CanonicalOutput.Execution.SessionComposition
import Proofs.Shared.ToolPolicy.CommandVerbs
import Mathlib.Data.Finset.Card

/-!
Local request-worker capacity, distinct from backend inference admission.
A worker is held only by running work: `agent_new`/`agent_message` never block
their caller, and capacity operations cannot mutate the request/lease/tool
owners' worlds.

A request leases its worker by its execution ticket. The lease holds a worker
while the request works and none while it only sits through a foreground
external process; the ticket stays bound across that wait, so the request
resumes as itself. Every other tool call does its work in the request's own
process, so the request keeps its worker for it. The request's end gives the
worker back, so a handle to the lease that another owner keeps past that end
holds nothing.

Backgrounding leaves this cap untouched: a call a parent hands to the
background is no wait of the parent, so it neither takes a wait slot nor lends
the parent's worker. What bounds backgrounded work is the background budget
`Background.maxBackgroundedPerParent`, which `Background.admitBackground` checks
against the parent's live backgrounded rows and the handoff reserves before it
commits (`reserve_background_slot_in_txn`). A level therefore never waits
workerless without bound, and never starts backgrounded work without a slot.
-/
namespace CanonicalOutput.Execution.WorkerCapacity

abbrev Ticket := DocId × Generation

structure State where
  activeLimit : Nat
  /-- The most requests of this level that may wait with their worker given
  back. -/
  waitCap : Nat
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

/-- A level waits at most as widely as it works: without a cap every waiting
request would start a daemon and a process of its own. -/
def initial (activeLimit : Nat) : State :=
  { activeLimit, waitCap := activeLimit }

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

theorem settle_safe {s : State} (hs : Safe s) : Safe (settle s) := by
  unfold Safe at hs ⊢
  rw [settle_activeLimit, settle_active_eq]
  have hcard := settle_grant_card_le s
  have hunion := Finset.card_union_le s.active
    (s.resuming.take (min s.resuming.length (s.activeLimit - s.active.card))).toFinset
  omega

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

/-- Decision: only a tool call the request sits through while a process outside
it runs gives its worker back: `bash` and `process wait` wait on a program, not
on the request's own work. `process help`, `list`, `read` and `cancel` run
inside the request's process, as a WASM plugin, the embedder, a file edit and a
database write do, so the request keeps its worker for them and only its own end
gives it back. -/
def releasesWhileWaiting (toolName : String) (argv : List String := []) : Bool :=
  toolName == "bash" ||
    (toolName == "process" && ToolPolicy.CommandVerbs.classifyProcessArgv argv == .wait)

/-- Decision: the calls of a lease that run inside the request's own process keep
its worker. A request lends that worker only while it has none in flight. -/
def inProcessCallsKeepTheWorker (inProcessCalls : Nat) : Bool :=
  decide (inProcessCalls = 0)

/-- The internal id of a tool call: the call's identity while it runs. -/
abbrev CallId := String

/-- The calls of a request that work in its own process. A call's mark holds the
request's worker from the call's keep to the call's end. -/
structure Marks where
  held : Finset CallId := ∅
  deriving DecidableEq

/-- How a call of a request settles: it returns a result, or the batch it ran in
settles it void because a sibling failed. -/
inductive Settlement where
  | result
  | void
  deriving DecidableEq

namespace Marks

/-- A call begins to work in the request's own process and marks the worker. -/
def keep (m : Marks) (call : CallId) : Marks := { held := insert call m.held }

/-- The call ends and clears its mark. Every settlement goes through this one
step, so no settlement leaves a mark behind. -/
def finish (m : Marks) (call : CallId) : Marks := { held := m.held.erase call }

def settle (m : Marks) (call : CallId) (_how : Settlement) : Marks := m.finish call

theorem finish_releases (m : Marks) (call : CallId) :
    (finish m call).held = m.held.erase call := rfl

theorem keep_marks_the_call (m : Marks) (call : CallId) : call ∈ (keep m call).held := by
  simp [keep]

/-- A call that ends holds no mark, whether it returned a result or the batch
settled it void: a voided call ends exactly as a returning one does. -/
theorem finish_releases_the_mark (m : Marks) (call : CallId) : call ∉ (finish m call).held := by
  simp [finish]

/-- A void settlement is an end, so the voided call's mark is gone. -/
theorem voided_call_ends_marked (m : Marks) (call : CallId) :
    call ∉ (settle m call .void).held := by
  simp [settle, finish]

theorem settlement_is_the_finish (m : Marks) (call : CallId) (how : Settlement) :
    m.settle call how = m.finish call := by
  cases how <;> rfl

end Marks

/-- The marks a level's request holds are exactly the calls it has in its own
process: the count reaches zero only when every marked call has ended. -/
theorem inProcessCallsKeepTheWorker_iff_marks_empty (m : Marks) :
    inProcessCallsKeepTheWorker m.held.card = true ↔ m.held = ∅ := by
  simp [inProcessCallsKeepTheWorker, Finset.card_eq_zero]

/-- Decision: a request's wait gives its worker back only while fewer than
`waitCap` requests of its level already wait without one. A level that waits
without bound starts a daemon and a process per waiting request, so at the cap a
request keeps its worker, as it does for a call that runs in its own process. -/
def mayWaitWorkerless (waiting waitCap : Nat) : Bool :=
  decide (waiting < waitCap)

/-- Decision: a request that sits through a tool call on an external process
gives its worker back while its level is under its cap of workerless waits, and
it has no call in its own process in flight. A parallel batch runs a call that
works in the request's process beside one that waits, and that call needs the
worker the wait would lend, so one of them in flight holds it. -/
def givesTheWorkerBackFor (toolName : String) (waiting waitCap : Nat)
    (argv : List String := []) (inProcessCalls : Nat := 0) : Bool :=
  releasesWhileWaiting toolName argv && inProcessCallsKeepTheWorker inProcessCalls
    && mayWaitWorkerless waiting waitCap

/-- Decision: the wait a level's pool decides on this way reads the cap, the
waits it already has, the verb the call runs and the calls it still has in its
own process. -/
def givesTheWorkerBack (s : State) (toolName : String) (argv : List String := [])
    (inProcessCalls : Nat := 0) : Bool :=
  givesTheWorkerBackFor toolName s.waiting.card s.waitCap argv inProcessCalls

/-- A wait decides on the level's cap, the call's verb and the request's own
calls alone: an external-process wait under the cap gives the worker back and
every other call keeps it. -/
theorem givesTheWorkerBack_iff (s : State) (toolName : String)
    (argv : List String := []) (inProcessCalls : Nat := 0) :
    givesTheWorkerBack s toolName argv inProcessCalls = true ↔
      releasesWhileWaiting toolName argv = true ∧ inProcessCalls = 0
        ∧ s.waiting.card < s.waitCap := by
  simp [givesTheWorkerBack, givesTheWorkerBackFor, mayWaitWorkerless,
    inProcessCallsKeepTheWorker, Bool.and_eq_true, decide_eq_true_eq, and_assoc]

/-- The request gives its worker back for the wait and keeps its ticket. A
request already queued for a worker gives up that claim too: it waits again, so
it must hold nothing until the wait ends. -/
private def lend (s : State) (ticket : Ticket) : State :=
  if ticket ∈ s.active ∨ ticket ∈ s.resuming then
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

/-- Decision: a request that sits through a tool call on an external process
does no work of its own, so it gives its worker back for the wait while its
level is under its cap of workerless waits. A request's waits share one lease:
it holds no worker while any of them runs. -/
def wait (s : State) (ticket : Ticket) (toolName : String) (argv : List String := [])
    (inProcessCalls : Nat := 0) : State :=
  if givesTheWorkerBack s toolName argv inProcessCalls then lend s ticket else s

/-- Decision: a level grows another daemon once every daemon it has holds a
request and a worker permit is free: a daemon runs one request at a time, so the
requests its queue holds need another one. Free permits bound growth, and
`givesTheWorkerBack` bounds them by the level's workers plus its cap. -/
def daemonNeeded (busy daemons freeWorkers : Nat) : Bool :=
  decide (daemons ≤ busy) && decide (0 < freeWorkers)

/-- The waits one lease has in flight. Their number decides which wait gives
the worker back and which takes it back. -/
structure Wait where
  depth : Nat := 0
  deriving DecidableEq, Repr

/-- Decision: a wait begins. Only the first wait of a lease gives the worker
back: a request with a wait already in flight holds none, so a nested wait adds
nothing. A tool call that works inside the request's own process is no wait at
all and leaves the request's worker where it was. -/
def beginWait (s : State) (w : Wait) (ticket : Ticket) (toolName : String)
    (argv : List String := []) (inProcessCalls : Nat := 0) : State × Wait :=
  match w with
  | ⟨0⟩ =>
      if inProcessCallsKeepTheWorker inProcessCalls then
        (wait s ticket toolName argv inProcessCalls, ⟨if releasesWhileWaiting toolName argv then 1 else 0⟩)
      else (s, ⟨0⟩)
  | ⟨n + 1⟩ => if releasesWhileWaiting toolName argv then (s, ⟨n + 2⟩) else (s, ⟨n + 1⟩)

/-- Decision: the request's wait ends, whether it returned from it or dropped it
mid-flight. The last wait to end queues the request for a worker; every earlier
one only lowers the count, so no wait leaves the count stuck. -/
def endWait (s : State) (w : Wait) (ticket : Ticket) : State × Wait :=
  match w with
  | ⟨0⟩ => (s, ⟨0⟩)
  | ⟨1⟩ => (wake s ticket, ⟨0⟩)
  | ⟨n + 2⟩ => (s, ⟨n + 1⟩)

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

theorem lend_safe {s : State} (hs : Safe s) (ticket : Ticket) : Safe (lend s ticket) := by
  unfold lend
  split
  · exact settle_safe (le_trans Finset.card_erase_le hs)
  · exact hs

theorem lend_activeLimit (s : State) (ticket : Ticket) :
    (lend s ticket).activeLimit = s.activeLimit := by
  unfold lend
  split
  · exact settle_activeLimit _
  · rfl

theorem wait_safe {s : State} (hs : Safe s) (ticket : Ticket) (toolName : String) :
    Safe (wait s ticket toolName) := by
  unfold wait
  split
  · exact lend_safe hs ticket
  · exact hs

theorem wait_activeLimit (s : State) (ticket : Ticket) (toolName : String) :
    (wait s ticket toolName).activeLimit = s.activeLimit := by
  unfold wait
  split
  · exact lend_activeLimit _ _
  · rfl

/-- A request that waits on an external process under its level's cap holds no
worker, whether it held one or was queued for one. -/
theorem waiting_holds_no_worker (s : State) {ticket : Ticket} (toolName : String)
    (hrelease : givesTheWorkerBack s toolName = true)
    (h : ticket ∈ s.active ∨ ticket ∈ s.resuming) :
    ticket ∉ (wait s ticket toolName).active := by
  unfold wait
  rw [if_pos hrelease]
  unfold lend
  rw [if_pos h, settle_active_eq]
  refine Finset.not_mem_union.mpr ⟨Finset.not_mem_erase ticket _, ?_⟩
  intro hmem
  have hlist : ticket ∈ (s.resuming.filter (· ≠ ticket)).take
      (min (s.resuming.filter (· ≠ ticket)).length
        (s.activeLimit - (s.active.erase ticket).card)) :=
    List.mem_toFinset.mp hmem
  exact absurd (List.mem_of_mem_take hlist) (by simp)

/-- A tool call that does its work in the request's own process leaves the
request's worker where it was: only the request's end gives it back. -/
theorem in_process_calls_keep_the_worker (s : State) (ticket : Ticket) (toolName : String)
    (hkeep : releasesWhileWaiting toolName = false) :
    wait s ticket toolName = s := by
  unfold wait givesTheWorkerBack givesTheWorkerBackFor
  rw [if_neg (by simp [hkeep])]

/-- A call that runs in the request's process, or a wait that runs beside one,
keeps the worker: a parallel batch lends nothing while any call of the batch
works inside the request. -/
theorem in_process_calls_hold_the_worker (s : State) (ticket : Ticket) (toolName : String)
    (argv : List String) (inProcessCalls : Nat) (h : inProcessCalls ≠ 0) :
    wait s ticket toolName argv inProcessCalls = s := by
  unfold wait givesTheWorkerBack givesTheWorkerBackFor inProcessCallsKeepTheWorker
  have hkeep : (decide (inProcessCalls = 0)) = false := by
    rw [decide_eq_false (by simp [h])]
  simp [hkeep]

/-- A `process` call whose verb is not `wait` runs in the request's process, so
the request keeps its worker for it. -/
theorem process_read_verbs_keep_the_worker (s : State) (ticket : Ticket) (argv : List String)
    (h : ToolPolicy.CommandVerbs.classifyProcessArgv argv ≠ .wait) :
    wait s ticket "process" argv = s := by
  unfold wait givesTheWorkerBack givesTheWorkerBackFor releasesWhileWaiting
  simp [h]

/-- A wait keeps the worker where the level already holds as many workerless
waits as its cap allows, so a level starts no daemon per waiting request. -/
theorem wait_at_the_cap_keeps_the_worker (s : State) (ticket : Ticket) (toolName : String)
    (h : mayWaitWorkerless s.waiting.card s.waitCap = false) : wait s ticket toolName = s := by
  unfold wait givesTheWorkerBack givesTheWorkerBackFor
  rw [if_neg (by simp [h])]

/-- The first wait of a lease gives the worker back while the level is under its
cap. -/
theorem beginWait_gives_the_worker_back {s : State} {ticket : Ticket} (toolName : String)
    (hrelease : givesTheWorkerBack s toolName = true)
    (h : ticket ∈ s.active ∨ ticket ∈ s.resuming) :
    ticket ∉ (beginWait s ⟨0⟩ ticket toolName).1.active := by
  simp only [beginWait, givesTheWorkerBack, hrelease, if_true, ↓reduceIte]
  exact waiting_holds_no_worker s toolName hrelease h

/-- A wait that starts while one is already in flight changes nothing: the
request already gave its worker back for the wait in flight. -/
theorem beginWait_nested_adds_nothing (s : State) (n : Nat) (ticket : Ticket)
    (toolName : String) (hrelease : givesTheWorkerBack s toolName = true) :
    (beginWait s ⟨n + 1⟩ ticket toolName).1 = s := by
  have hrelease := ((givesTheWorkerBack_iff s toolName).mp hrelease).1
  simp [beginWait, hrelease]

/-- The last wait to end queues the request for a worker. -/
theorem endWait_last_queues_for_a_worker (s : State) (ticket : Ticket) :
    endWait s (⟨1⟩ : Wait) ticket = (wake s ticket, ⟨0⟩) := by
  simp [endWait]

/-- A wait that ends leaves the count lower by one, so no wait keeps a lease
counting a wait that is over. -/
theorem endWait_lowers_the_count (s : State) (ticket : Ticket) (n : Nat) :
    (endWait s ⟨n + 1⟩ ticket).2.depth = n := by
  cases n with
  | zero => simp [endWait]
  | succ k => simp [endWait]

/-- A wait that never began leaves the count and the state where they were. -/
theorem endWait_without_a_wait_changes_nothing (s : State) (ticket : Ticket) :
    endWait s (⟨0⟩ : Wait) ticket = (s, ⟨0⟩) := by
  simp [endWait]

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

theorem full_capacity_refuses (s : State) (ticket : Ticket)
    (h : s.activeLimit ≤ s.active.card) : acquire s ticket = none := by
  simp only [acquire]
  split
  · next guards => omega
  · rfl

theorem settle_waiting (s : State) : (settle s).waiting = s.waiting := rfl

theorem settle_waitCap (s : State) : (settle s).waitCap = s.waitCap := rfl

/-- A lend adds at most the one ticket to the waiting set. -/
theorem lend_waiting_card_le (s : State) (ticket : Ticket) :
    (lend s ticket).waiting.card ≤ s.waiting.card + 1 := by
  unfold lend
  split
  · rw [settle_waiting]
    exact Finset.card_insert_le _ _
  · exact Nat.le_succ _

/-- A wait adds at most the one ticket to the waiting set. -/
theorem wait_waiting_card_le (s : State) (ticket : Ticket) (toolName : String) :
    (wait s ticket toolName).waiting.card ≤ s.waiting.card + 1 := by
  unfold wait
  split
  · exact lend_waiting_card_le s ticket
  · exact Nat.le_succ _

/-- A level never lets more than its cap of requests wait without a worker. -/
theorem wait_respects_the_cap {s : State} (ticket : Ticket) (toolName : String)
    (h : s.waiting.card ≤ s.waitCap) : (wait s ticket toolName).waiting.card ≤ s.waitCap := by
  by_cases hgive : givesTheWorkerBack s toolName = true
  · have hunder := ((givesTheWorkerBack_iff s toolName).mp hgive).2
    have hwait : wait s ticket toolName = lend s ticket := by
      simp only [wait, hgive, if_true]
    rw [hwait]
    have := lend_waiting_card_le s ticket
    omega
  · have hwait : wait s ticket toolName = s := by
      unfold wait
      rw [if_neg hgive]
    rw [hwait]
    exact h

/-- A wait leaves its level's cap where it was. -/
theorem lend_waitCap (s : State) (ticket : Ticket) : (lend s ticket).waitCap = s.waitCap := by
  unfold lend
  split
  · exact settle_waitCap _
  · rfl

theorem wait_keeps_the_cap (s : State) (ticket : Ticket) (toolName : String) :
    (wait s ticket toolName).waitCap = s.waitCap := by
  unfold wait
  split
  · exact lend_waitCap _ _
  · rfl

theorem daemonNeeded_iff (busy daemons freeWorkers : Nat) :
    daemonNeeded busy daemons freeWorkers = true ↔ daemons ≤ busy ∧ 0 < freeWorkers := by
  simp [daemonNeeded]

/-- A level with a daemon holding no request grows none: the request that
daemon takes needs no new one. -/
theorem an_idle_daemon_needs_no_other (busy daemons freeWorkers : Nat) (h : busy < daemons) :
    daemonNeeded busy daemons freeWorkers = false := by
  unfold daemonNeeded
  rw [decide_eq_false (Nat.not_le.mpr h), Bool.false_and]

/-- A level with no free worker permit grows no daemon: the next daemon would
have no request it could admit. -/
theorem no_free_worker_needs_no_daemon (busy daemons : Nat) :
    daemonNeeded busy daemons 0 = false := by
  unfold daemonNeeded
  simp

/-- A level's daemons stay within its workers plus the requests it may wait
without one: every daemon but one sits on a request, a request either holds a
worker (`Safe`) or waits without one (at most `waitCap`). -/
theorem daemons_within_workers_and_waits (levelWorkers waitCap daemons working waiting : Nat)
    (hdaemons : daemons ≤ working + waiting + 1) (hworking : working ≤ levelWorkers)
    (hwaiting : waiting ≤ waitCap) : daemons ≤ levelWorkers + waitCap + 1 := by
  omega

inductive SchedulerTrace : (World × State) → (World × State) → Prop where
  | application {before after : World} (capacity : State)
      (trace : SessionComposition.Trace before after) :
      SchedulerTrace (before, capacity) (after, capacity)
  | acquire {world : World} {before after : State} (ticket : Ticket)
      (h : WorkerCapacity.acquire before ticket = some after) :
      SchedulerTrace (world, before) (world, after)
  | release (world : World) (before : State) (ticket : Ticket) :
      SchedulerTrace (world, before) (world, WorkerCapacity.release before ticket)
  | wait (world : World) (before : State) (ticket : Ticket) (toolName : String) :
      SchedulerTrace (world, before) (world, WorkerCapacity.wait before ticket toolName)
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
  | wait world before ticket toolName => exact wait_safe hs ticket toolName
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

/-- With one worker, a request waiting on an external process lets another run,
and takes the worker back before a third request starts. -/
def capacityOneWaitRun : Option (Bool × Bool × Bool) := do
  let first ← acquire (initial 1) (10, 7)
  let second ← acquire (wait first (10, 7) "bash") (11, 8)
  let woken := wake second (10, 7)
  let third := (acquire woken (12, 9)).isNone
  let resumed := release woken (11, 8)
  pure (decide ((11, 8) ∈ second.active), third, decide ((10, 7) ∈ resumed.active))

theorem capacity_one_waiting_request_lends_its_worker :
    capacityOneWaitRun = some (true, true, true) := by native_decide

/-- With one worker, a request making a tool call inside its own process keeps
its worker, so the level admits no second request while it runs. -/
def capacityOneInProcessRun : Option (Bool × Bool) := do
  let first ← acquire (initial 1) (10, 7)
  let kept := wait first (10, 7) "edit"
  pure ((acquire kept (11, 8)).isNone, decide ((10, 7) ∈ kept.active))

theorem capacity_one_in_process_call_keeps_the_worker :
    capacityOneInProcessRun = some (true, true) := by native_decide

/-- With one worker and a cap of one workerless wait, the second request's wait
keeps its worker, so the level's one worker stays taken and no third request is
admitted. -/
def capacityOneWaitCapRun : Option (Bool × Bool × Bool) := do
  let first ← acquire (initial 1) (10, 7)
  let lent := wait first (10, 7) "bash"
  let second ← acquire lent (11, 8)
  let kept := wait second (11, 8) "bash"
  pure (decide ((10, 7) ∉ lent.active), decide ((11, 8) ∈ kept.active),
    (acquire kept (12, 9)).isNone)

theorem capacity_one_wait_at_the_cap_keeps_the_worker :
    capacityOneWaitCapRun = some (true, true, true) := by native_decide

end CanonicalOutput.Execution.WorkerCapacity
