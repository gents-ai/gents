import Mathlib.Data.List.Forall2
import Proofs.Session.Request.State

/-! Stopping a backlog of automated requests: what a refusal leaves in the
session list, and what one bounded run of the operator's stop interrupts. -/

namespace RequestBacklog

/-- What a refused request does to the session it names. -/
inductive RefusedSession where
  | leave
  | advance
  | create
  deriving DecidableEq, Repr

/-- The session projection of a request refused before its claim.

Decision: a session that exists shows the refusal as its latest turn. One that
does not exist is created only for a request a person started, whose refused
first message must stay reachable. An automated request opens its session when
it is claimed, so a refused one never ran and leaves none: its outcome stays on
the request and its trigger fire. Without this a disabled Agent turns every
pending fire into a session, one per refusal, without bound.

Decision: a background wake continues a session and a client request is
committed with its own, so neither recreates a session that is gone. -/
def refusedSession (sessionExists backgroundWake clientRequest interactive : Bool) :
    RefusedSession :=
  if sessionExists then .advance
  else if interactive && !backgroundWake && !clientRequest then .create
  else .leave

theorem automated_refusal_creates_no_session (sessionExists wake client : Bool) :
    refusedSession sessionExists wake client false ≠ .create := by
  cases sessionExists <;> simp [refusedSession]

theorem refusal_advances_exactly_an_existing_session (sessionExists wake client person : Bool) :
    refusedSession sessionExists wake client person = .advance ↔ sessionExists = true := by
  cases sessionExists <;> cases wake <;> cases client <;> cases person <;> decide

/-- What the stop does to a selected request, decided from the state read in
the transaction that writes it. -/
inductive StopStep where
  | interrupt
  | leave
  deriving DecidableEq, Repr

/-- Decision: the stop ends only what has not started. A request claimed
between the selection and its own transaction is running work, stopped through
its session; a settled one keeps its terminal. A claim and this write both
write the request, so one of them aborts and rebuilds
(`tla/InterruptLatchContention.tla`). -/
def stopStep : RequestState → StopStep
  | .pending => .interrupt
  | _ => .leave

/-- A request as the selection reads it. `fired` is a request an event or a
schedule trigger caused; a person's message, a manual run, a Goal continuation
and a background wake are not. `refuses` is one whose stop the store does not
commit. -/
structure Row where
  state : RequestState
  fired : Bool
  trigger : Nat
  agent : Nat
  refuses : Bool
  deriving DecidableEq, Repr

structure Selection where
  trigger : Option Nat
  agent : Option Nat
  deriving DecidableEq, Repr

/-- Decision: a stop names a trigger, an Agent or both; naming neither is
refused, so no omission selects a whole node. -/
def Selection.named (s : Selection) : Bool := s.trigger.isSome || s.agent.isSome

def Selection.selects (s : Selection) (r : Row) : Bool :=
  r.fired && s.trigger.all (· == r.trigger) && s.agent.all (· == r.agent)

def waiting (s : Selection) (r : Row) : Bool :=
  s.named && s.selects r && stopStep r.state == .interrupt

def stoppable (s : Selection) (r : Row) : Bool := waiting s r && !r.refuses

def Row.stopped (r : Row) : Row := { r with state := .interrupted }

/-- One run over the backlog in arrival order: at most `limit` requests are
interrupted, each in its own transaction.

Decision: a refused request is passed over and does not use the limit. If it
did, a run whose oldest requests are all refused would stop nothing, and so
would every run after it. Nothing but the requests records
progress, so a run that is cancelled, or a runtime that restarts, continues by
running again. -/
def run (s : Selection) : Nat → List Row → List Row
  | 0, rows => rows
  | _ + 1, [] => []
  | n + 1, r :: rows =>
      if stoppable s r then r.stopped :: run s n rows else r :: run s (n + 1) rows

/-- The refused requests a run passes over before it reaches its limit. -/
def refused (s : Selection) : Nat → List Row → Nat
  | 0, _ => 0
  | _ + 1, [] => 0
  | n + 1, r :: rows =>
      if stoppable s r then refused s n rows
      else (if waiting s r then 1 else 0) + refused s (n + 1) rows

/-- Whether another run is worth making: requests wait that this one did not
reach. The ones it was refused do not count, so repeating a stop while there is
more comes to an end. -/
def more (s : Selection) (n : Nat) (rows : List Row) : Bool :=
  refused s n rows < (run s n rows).countP (waiting s)

def remaining (s : Selection) (rows : List Row) : Nat := rows.countP (stoppable s)

theorem stopped_is_settled (s : Selection) (r : Row) : stoppable s r.stopped = false := by
  simp [stoppable, waiting, Row.stopped, stopStep]

theorem stopped_is_not_waiting (s : Selection) (r : Row) : waiting s r.stopped = false := by
  simp [waiting, Row.stopped, stopStep]

/-- Only a selected pending request changes, and only to interrupted. -/
theorem run_changes_only_the_selection (s : Selection) (n : Nat) (rows : List Row) :
    List.Forall₂ (fun before after =>
      after = before ∨ (stoppable s before = true ∧ after = before.stopped))
      rows (run s n rows) := by
  induction rows generalizing n with
  | nil => cases n <;> exact .nil
  | cons r rows ih =>
      cases n with
      | zero => exact List.forall₂_same.mpr fun _ _ => .inl rfl
      | succ n =>
          by_cases h : stoppable s r = true
          · simpa [run, h] using ih n
          · simpa [run, h] using ih (n + 1)

/-- A run stops exactly its limit, or everything selected when that is less. -/
theorem run_is_bounded (s : Selection) (n : Nat) (rows : List Row) :
    remaining s (run s n rows) = remaining s rows - n := by
  induction rows generalizing n with
  | nil => cases n <;> simp [run, remaining]
  | cons r rows ih =>
      cases n with
      | zero => simp [run]
      | succ n =>
          by_cases h : stoppable s r = true
          · have := ih n
            simp only [remaining] at this ⊢
            simp [run, h, stopped_is_settled, this]
          · have := ih (n + 1)
            simp only [remaining] at this ⊢
            simp [run, h, this]

theorem refused_and_remaining_wait (s : Selection) (n : Nat) (rows : List Row) :
    refused s n rows + remaining s (run s n rows) ≤ (run s n rows).countP (waiting s) := by
  induction rows generalizing n with
  | nil => cases n <;> simp [run, refused, remaining]
  | cons r rows ih =>
      cases n with
      | zero =>
          simp only [refused, run, remaining, Nat.zero_add]
          exact List.countP_mono_left fun _ _ h => by
            simp only [stoppable, Bool.and_eq_true] at h
            exact h.1
      | succ n =>
          by_cases h : stoppable s r = true
          · have := ih n
            simp only [remaining] at this ⊢
            simpa [run, refused, h, stopped_is_settled, stopped_is_not_waiting] using this
          · have := ih (n + 1)
            simp only [remaining] at this ⊢
            by_cases w : waiting s r = true <;> simp [run, refused, h, w] <;> omega

/-- A run that reports nothing more left nothing it could have stopped. -/
theorem nothing_more_is_nothing_stoppable (s : Selection) (n : Nat) (rows : List Row)
    (done : more s n rows = false) : remaining s (run s n rows) = 0 := by
  have := refused_and_remaining_wait s n rows
  simp only [more, decide_eq_false_iff_not] at done
  omega

/-- A run with any limit makes progress whenever something can be stopped,
however many refused requests come first. -/
theorem refusals_do_not_hide_the_rest (s : Selection) (n : Nat) (rows : List Row)
    (limit : 0 < n) (left : 0 < remaining s rows) :
    remaining s (run s n rows) < remaining s rows := by
  rw [run_is_bounded]
  omega

/-- Interrupted after any prefix and run again, the stop ends where one longer
run would have. -/
theorem run_resumes (s : Selection) (m n : Nat) (rows : List Row) :
    run s m (run s n rows) = run s (n + m) rows := by
  induction rows generalizing m n with
  | nil => cases n <;> cases m <;> simp [run]
  | cons r rows ih =>
      cases n with
      | zero => simp [run]
      | succ n =>
          cases m with
          | zero => simp [run]
          | succ m =>
              have shift : n + 1 + (m + 1) = n + (m + 1) + 1 := by omega
              by_cases h : stoppable s r = true
              · rw [shift]
                simp only [run, h, stopped_is_settled, Bool.false_eq_true, ↓reduceIte, ih (m + 1) n]
              · have := ih (m + 1) (n + 1)
                rw [shift] at this ⊢
                simp only [run, h, Bool.false_eq_true, ↓reduceIte, this]

theorem an_unnamed_selection_stops_nothing (rows : List Row) (n : Nat) :
    run ⟨none, none⟩ n rows = rows := by
  induction rows generalizing n with
  | nil => cases n <;> rfl
  | cons r rows ih => cases n <;> simp [run, stoppable, waiting, Selection.named, ih]

end RequestBacklog
