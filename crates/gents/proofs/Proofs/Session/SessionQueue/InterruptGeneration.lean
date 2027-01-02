import Proofs.Store.TransactionFence

/-!
# Interrupt generation

A session's interrupts are counted by a generation on one marker document per
session. The interrupt writes the marker and reads nothing it decides on; a
claim, a wake publication and a redrive each read the marker by id and record
the generation they saw on the row they write. A reader that saw a
generation an interrupt has since bumped conflicts at its commit and runs
again (`TransactionFence.pointRead`), so what each row records is the
generation current at its own commit.

What an interrupt covers is unchanged from `SessionQueue.latchInterrupt`: the
request active at its commit and the automated wakes pending at its commit;
pending user input survives as the next turn. Its cut-off is its commit, not
its scan: a wake committed after the scan and before the commit is drained.

A session interrupt reads its marker and nothing else: it finds the marker by
the session key the marker carries, not through the session document, so only
another interrupt of the session aborts it
(`only_another_interrupt_aborts_an_interrupt`), and that interrupt passes every
generation the lost attempt read (`an_interrupt_lost_to_another_is_passed_by_it`).
An interrupt by request id also reads that request by id: a request that settles
meanwhile aborts it, rather than its bump passing a request claimed after the
one it named. Every other write of that request, such as a lease renewal,
aborts it as well and it is rebuilt from fresh reads; it lands while fewer such
writes land in one series of attempts than it has attempts, the renewal
cadence premise `InterruptLatchContention.tla` checks (its `Exhausted`
configuration drops the premise and loses the interrupt).
-/

namespace SessionQueue.InterruptGeneration

abbrev Generation := Nat

/-- The interrupt's only write: one past the generation it read. -/
def bump (current : Generation) : Generation := current + 1

/-- A running request is interrupted once the marker passes the generation its
claim recorded. -/
def runningInterrupted (recorded current : Generation) : Bool :=
  decide (recorded < current)

/-- A feed event is a wakeup, never authority. Only a usable observation
of a generation past this claim can cancel work. A failed read needs its
own retry, even with a healthy but quiet feed. -/
inductive ObserverStep where
  | retry | signal | listen | poll
  deriving DecidableEq, Repr

def observerStep (readable passed subscribed : Bool) : ObserverStep :=
  if !readable then .retry
  else if passed then .signal
  else if subscribed then .listen else .poll

theorem unreadable_retries (passed subscribed : Bool) :
    observerStep false passed subscribed = .retry := rfl

theorem signal_iff_passed (readable passed subscribed : Bool) :
    observerStep readable passed subscribed = .signal ↔ readable ∧ passed := by
  cases readable <;> cases passed <;> cases subscribed <;> decide

/-- An interrupt does not erase a write or ownership failure. Report
the first lost write even when the final drain also failed. -/
inductive DrainOutcome where
  | writeFailure | drainFailure | interrupted
  deriving DecidableEq, Repr

def drainOutcome (writeFailed drainFailed : Bool) : DrainOutcome :=
  if writeFailed then .writeFailure else if drainFailed then .drainFailure else .interrupted

theorem interrupted_only_after_retention (writeFailed drainFailed : Bool) :
    drainOutcome writeFailed drainFailed = .interrupted ↔ ¬writeFailed ∧ ¬drainFailed := by
  cases writeFailed <;> cases drainFailed <;> decide

/-- How a request a reader observes has settled. -/
inductive Settlement where
  | unsettled
  | interrupted
  | otherwise
  deriving DecidableEq, Repr

/-- What a reader reports of a request. An unsettled request is interrupted
once the marker passes what its claim recorded. A request that settled as
interrupted was interrupted, whether a generation passed its claim or it was
interrupted before its claim. A request that settled otherwise was not active
at an interrupt that passes its record later: the marker counts the session's
interrupts, and only the request a generation covered at its commit is
interrupted by it. A running request's terminal reads the marker by id, so it
settles knowing every interrupt that committed first. -/
def observedInterrupted (settlement : Settlement) (recorded : Option Generation)
    (current : Generation) : Bool :=
  match settlement with
  | .unsettled => recorded.any (runningInterrupted · current)
  | .interrupted => true
  | .otherwise => false

/-- A request that completed before an interrupt is not reported interrupted
by it. -/
theorem settled_before_the_interrupt_is_not_interrupted (g : Generation) :
    observedInterrupted .otherwise (some g) (bump g) = false := rfl

/-- A request interrupted before its claim recorded no generation and is
reported interrupted. -/
theorem interrupted_before_claim_is_interrupted (current : Generation) :
    observedInterrupted .interrupted none current = true := rfl

/-- An unsettled request reads exactly as the running decision. -/
theorem unsettled_reads_the_running_decision (recorded current : Generation) :
    observedInterrupted .unsettled (some recorded) current =
      runningInterrupted recorded current := by
  simp [observedInterrupted]

inductive WakeAtClaim where
  | runs
  | drained
  deriving DecidableEq, Repr

/-- A wake whose publication recorded an older generation than the marker
holds when it is claimed was pending at an interrupt's commit: it is drained. -/
def wakeAtClaim (recorded current : Generation) : WakeAtClaim :=
  if recorded < current then .drained else .runs

/-- What a claim finds when it reads its session's marker. The session is the
one named by the request's node and session id, whoever requested it: an
auxiliary request the Agent requests in a User's session records that
session's generation like any other. -/
inductive MarkerRead where
  /-- The claim read the marker by id. -/
  | found (generation : Generation)
  /-- No session of the request is readable. -/
  | noSession
  /-- The session is readable and its marker is not. -/
  | unreadable
  deriving DecidableEq, Repr

/-- The generation a claim records, or `none` when it refuses the request. A
claim that creates its request's session in its own transaction creates the
marker at generation 0 there, and no interrupt can have passed a marker that
has not committed, so it records 0. Any other claim that finds no marker
refuses: a request that ran with no recorded generation could be interrupted
by nothing, since `runningInterrupted` compares only what a claim recorded. -/
def claimRecord (read : MarkerRead) (createsSession : Bool) : Option Generation :=
  match read with
  | .found generation => some generation
  | .noSession => if createsSession then some 0 else none
  | .unreadable => none

/-- A claim that runs records the generation it read, or, creating the
session, the generation its fresh marker holds; an interrupt committing after
it passes that record. -/
theorem a_claim_that_runs_is_covered (read : MarkerRead) (createsSession : Bool)
    (g : Generation) (h : claimRecord read createsSession = some g) :
    (read = .found g ∨ (read = .noSession ∧ createsSession = true ∧ g = 0)) ∧
      runningInterrupted g (bump g) = true := by
  refine ⟨?_, by simp [runningInterrupted, bump]⟩
  cases read with
  | found generation => simp [claimRecord] at h; subst h; exact Or.inl rfl
  | noSession =>
      cases createsSession <;> simp [claimRecord] at h
      exact Or.inr ⟨rfl, rfl, h.symm⟩
  | unreadable => simp [claimRecord] at h

/-- A session whose marker its claimant cannot read runs nothing. -/
theorem an_unreadable_marker_refuses_the_claim (createsSession : Bool) :
    claimRecord .unreadable createsSession = none := rfl

/-- Closes a marker before its session is removed. A closed marker holds a
negative number, and every closing has its own, so a later one replaces it.
Closing instead of deleting lets the session open again, because DefraDB never
creates a deleted document again. -/
def close (stored : Int) : Int := if 0 ≤ stored then -1 - stored else stored - 1

/-- Opens a marker again, for the run whose closing still stands. -/
def reopen (stored closing : Int) : Option Int :=
  if stored = closing ∧ stored < 0 then some (-stored) else none

/-- A closed marker reads like one the reader cannot read. -/
def storedRead (stored : Int) : MarkerRead :=
  if 0 ≤ stored then .found stored.toNat else .unreadable

theorem a_closing_closes (stored : Int) : close stored < 0 := by
  unfold close
  split <;> omega

theorem closing_a_closed_marker (stored : Int) (h : stored < 0) :
    close stored = stored - 1 := by
  unfold close
  rw [if_neg (by omega)]

/-- With `a_reopened_marker_closes_anew`: closings only count down, so none
ever stands again once it is replaced or opened. -/
theorem a_later_closing_replaces_it (stored : Int) :
    close (close stored) < close stored := by
  rw [closing_a_closed_marker _ (a_closing_closes stored)]
  omega

theorem a_reopened_marker_closes_anew (closing opened : Int)
    (h : reopen closing closing = some opened) : close opened < closing := by
  unfold reopen at h
  split at h
  · rename_i both
    have value : -closing = opened := Option.some.inj h
    subst value
    unfold close
    rw [if_pos (by omega)]
    omega
  · cases h

theorem only_the_standing_closing_reopens (stored closing : Int) (h : stored ≠ closing) :
    reopen stored closing = none := by
  unfold reopen
  rw [if_neg (fun both => h both.1)]

theorem an_open_marker_reads_its_generation (g : Generation) :
    storedRead (g : Int) = .found g := by
  simp [storedRead]

/-- Nothing runs in a closed session. -/
theorem a_closed_marker_refuses_the_claim (stored : Int) (createsSession : Bool) :
    claimRecord (storedRead (close stored)) createsSession = none := by
  have closed := a_closing_closes stored
  have h : ¬ (0 ≤ close stored) := by omega
  simp [storedRead, h, claimRecord]

/-- A request claimed before the interrupt committed was active at the commit,
so it is interrupted. -/
theorem claimed_then_interrupted (g : Generation) :
    runningInterrupted g (bump g) = true := by
  simp [runningInterrupted, bump]

/-- A claim that committed after the interrupt recorded the bumped generation:
the request was pending at the commit and runs as the next turn. -/
theorem interrupted_then_claimed (g : Generation) :
    runningInterrupted (bump g) (bump g) = false := by
  simp [runningInterrupted]

theorem wake_before_the_interrupt_is_drained (g : Generation) :
    wakeAtClaim g (bump g) = .drained := by
  simp [wakeAtClaim, bump]

theorem wake_after_the_interrupt_runs (g : Generation) :
    wakeAtClaim (bump g) (bump g) = .runs := by
  simp [wakeAtClaim]

/-- Later interrupts never revive what an earlier one covered. -/
theorem covered_stays_covered (recorded current later : Generation)
    (h : runningInterrupted recorded current = true) (h_later : current ≤ later) :
    runningInterrupted recorded later = true := by
  unfold runningInterrupted at h ⊢
  have : recorded < current := of_decide_eq_true h
  exact decide_eq_true (Nat.lt_of_lt_of_le this h_later)

/-- Every reader of the marker is fenced against an interrupt that commits
first: the interrupt writes the marker the reader read by id. -/
theorem a_reader_of_the_marker_yields_to_the_interrupt
    (reader interrupt : TransactionFence.Footprint) (marker : TransactionFence.Doc)
    (h_read : marker ∈ reader.pointReads) (h_write : marker ∈ interrupt.writes) :
    TransactionFence.fencedAgainst reader interrupt = true :=
  TransactionFence.a_named_fence_fences reader interrupt (.pointRead marker)
    (by simp [TransactionFence.Fence.holds, List.contains_iff_mem, h_read, h_write])

/-- What a session interrupt's transaction does that the store validates: it
reads its marker by id and writes it. It finds the session by its immutable key
outside the transaction (`run_committed`), which nothing validates, and the
marker by the session it is filed under, and reads no session document; the
marker's access check reads relationships, which no document write changes. External premise
(`only_another_interrupt_aborts_a_session_interrupt`, gents-session): a write of
the session document or of its running request committed inside an
interrupt's attempt costs it no attempt; another interrupt of the session
aborts that attempt. -/
def interruptFootprint (marker : TransactionFence.Doc) : TransactionFence.Footprint :=
  { TransactionFence.Footprint.empty with pointReads := [marker], writes := [marker] }

/-- Only a writer of the marker, another interrupt of the session, aborts an
interrupt attempt: a claim, a terminal, a wake publication, a title, a stop or
any other write of the session's documents commits beside it. -/
theorem only_another_interrupt_aborts_an_interrupt
    (marker : TransactionFence.Doc) (other : TransactionFence.Footprint)
    (h_marker : marker ∉ other.writes) :
    TransactionFence.fencedAgainst (interruptFootprint marker) other = false := by
  simp [TransactionFence.fencedAgainst, TransactionFence.conflicts, interruptFootprint,
    TransactionFence.Footprint.empty, List.contains_iff_mem, h_marker]

/-- What a transaction checking a session's interrupt marker (such as dispatch
start `tool_call.start_running_canonical`, admission, or completion enqueue)
reads that the store validates: it finds the session by its immutable key
outside the transaction and the marker by the session it is filed under, and
reads the marker by id, without reading `AgentSession` in the transaction. External premise
(`only_an_interrupt_aborts_a_marker_read`, gents-session): a concurrent write
of `AgentSession` (such as a sibling background child's observation refresh)
commits beside the marker read and costs it no attempt; only an interrupt
writing the marker aborts it. -/
def markerReadFootprint (marker : TransactionFence.Doc) : TransactionFence.Footprint :=
  { TransactionFence.Footprint.empty with pointReads := [marker] }

/-- Only a writer of the marker aborts a marker read: sibling writes to
`AgentSession` commit beside dispatch start without spending its Standard retry
budget (`tla/SessionSiblingContention`). -/
theorem only_a_marker_write_aborts_a_marker_read
    (marker : TransactionFence.Doc) (other : TransactionFence.Footprint)
    (h_marker : marker ∉ other.writes) :
    TransactionFence.fencedAgainst (markerReadFootprint marker) other = false := by
  simp [TransactionFence.fencedAgainst, TransactionFence.conflicts, markerReadFootprint,
    TransactionFence.Footprint.empty, List.contains_iff_mem, h_marker]

/-- An interrupt that read generation `g` and lost its attempt lost it to an
interrupt that wrote the marker after it began, so the marker has passed `g`:
every request whose claim recorded at most `g`, all that the lost attempt could
interrupt, is interrupted, and later interrupts keep it so
(`covered_stays_covered`). -/
theorem an_interrupt_lost_to_another_is_passed_by_it (g recorded current : Generation)
    (h_recorded : recorded ≤ g) (h_passed : bump g ≤ current) :
    runningInterrupted recorded current = true := by
  unfold runningInterrupted
  unfold bump at h_passed
  exact decide_eq_true
    (Nat.lt_of_le_of_lt h_recorded (Nat.lt_of_lt_of_le (Nat.lt_succ_self g) h_passed))

end SessionQueue.InterruptGeneration
