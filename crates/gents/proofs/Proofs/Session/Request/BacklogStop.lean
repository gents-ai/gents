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
  scheduled : Bool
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
  r.scheduled && r.fired && s.trigger.all (· == r.trigger) && s.agent.all (· == r.agent)

def waiting (s : Selection) (r : Row) : Bool :=
  s.named && s.selects r && stopStep r.state == .interrupt

def stoppable (s : Selection) (r : Row) : Bool := waiting s r && !r.refuses

def Row.stopped (r : Row) : Row := { r with state := .interrupted }

/-- Decision: each selected pending request uses one attempt, even if the
store refuses it. This bounds the work and the receipt even when every write
fails. A run reads one bounded batch in arrival order. -/
def run (s : Selection) : Nat → List Row → List Row
  | 0, rows => rows
  | _ + 1, [] => []
  | n + 1, r :: rows =>
      if waiting s r then
        (if r.refuses then r else r.stopped) :: run s n rows
      else r :: run s (n + 1) rows

def attempted (s : Selection) (n : Nat) (rows : List Row) : List Row :=
  (rows.filter (waiting s)).take n

def refused (s : Selection) (n : Nat) (rows : List Row) : Nat :=
  (attempted s n rows).countP Row.refuses

/-- A fresh read excludes the physical identities already refused. On a
stable backlog this is exactly the unattempted suffix of the selection. -/
def more (s : Selection) (n : Nat) (rows : List Row) : Bool :=
  n < rows.countP (waiting s)

def remaining (s : Selection) (rows : List Row) : Nat := rows.countP (stoppable s)

theorem attempts_bounded (s : Selection) (n : Nat) (rows : List Row) :
    (attempted s n rows).length ≤ n := by
  simp [attempted]
  exact Nat.min_le_left _ _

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
          by_cases w : waiting s r = true
          · cases h : r.refuses <;> simp only [run, w, h, ↓reduceIte]
            · exact .cons (.inr ⟨by simp [stoppable, w, h], rfl⟩) (ih n)
            · exact .cons (.inl rfl) (ih n)
          · simpa [run, w] using ih (n + 1)

theorem nothing_more_is_nothing_stoppable (s : Selection) (n : Nat) (rows : List Row)
    (done : more s n rows = false) : remaining s (run s n rows) = 0 := by
  have bound : rows.countP (waiting s) ≤ n := by simpa [more] using done
  clear done
  induction rows generalizing n with
  | nil => cases n <;> simp [run, remaining]
  | cons r rows ih =>
      by_cases w : waiting s r = true
      · simp [w] at bound
        cases n with
        | zero => omega
        | succ n =>
          have tail := ih n (by omega)
          have settled : stoppable s r.stopped = false := by
            simp [stoppable, waiting, Row.stopped, stopStep]
          cases h : r.refuses <;> simp only [run, w, h, ↓reduceIte, remaining] at tail ⊢
          · simpa [settled] using tail
          · simpa [stoppable, w, h] using tail
      · simp [w] at bound
        have tail := ih n bound
        have skip : stoppable s r = false := by simp [stoppable, w]
        cases n <;> simpa [run, w, remaining, skip] using tail

theorem an_unnamed_selection_stops_nothing (rows : List Row) (n : Nat) :
    run ⟨none, none⟩ n rows = rows := by
  induction rows generalizing n with
  | nil => cases n <;> rfl
  | cons r rows ih => cases n <;> simp [run, waiting, Selection.named, ih]

end RequestBacklog
