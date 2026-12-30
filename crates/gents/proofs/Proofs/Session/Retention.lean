import Proofs.Session.Request.State

/-! Session retention: the pure decision whether one agent session may be
deleted. The decision reads only observed facts — no request is not terminal,
no background job or tool control is open, no Goal is active, no trigger,
task, callback or schedule still names the session, no kept session was started
from it, and its last activity is outside the retention window. A fact that
was not observed keeps the session: deletion requires every fact known and
clear. -/

namespace SessionRetention

open HasTerminal (isTerminal)

/-- Why a session is kept: the first fact that keeps it, `noLimit` when
retention is off, or `unknown` when a fact was not observed. -/
inductive KeepReason where
  | noLimit
  | unknown
  | liveRequest
  | openWork
  | activeGoal
  | namedBy
  | keptParent
  | recentActivity
  deriving DecidableEq, Repr

/-- The observed facts of one session. Each Boolean fact is `some true` when
the condition holds, `some false` when it is known not to hold, and `none`
when it was not observed. `limit` is the retention window in the units of
`now` and `lastActivity`; `none` is retention off. -/
structure Facts where
  limit : Option Nat
  liveRequest : Option Bool
  openWork : Option Bool
  activeGoal : Option Bool
  namedBy : Option Bool
  keptParent : Option Bool
  lastActivity : Option Nat
  now : Nat
  deriving DecidableEq, Repr

/-- The decision for one session. A kept session carries the reason that kept
it; `delete` is the only decision without a reason. -/
structure Decision where
  delete : Bool
  reason : Option KeepReason
  deriving DecidableEq, Repr

/-- The keep decision: the session is kept for `reason`. -/
def keep (reason : KeepReason) : Decision :=
  { delete := false, reason := some reason }

/-- The delete decision: every fact is known and clear. -/
def erase : Decision :=
  { delete := true, reason := none }

/-- The retention decision for one session, with a fixed precedence among the
facts that keep it. A session is deleted only when retention is on, every
observed fact is known and clear, and its last activity lies outside the
window. -/
def retentionDecision (f : Facts) : Decision :=
  match f.limit with
  | none => keep .noLimit
  | some limit =>
      match f.liveRequest with
      | none => keep .unknown
      | some live =>
          if live then keep .liveRequest else
          match f.openWork with
          | none => keep .unknown
          | some work =>
              if work then keep .openWork else
              match f.activeGoal with
              | none => keep .unknown
              | some goal =>
                  if goal then keep .activeGoal else
                  match f.namedBy with
                  | none => keep .unknown
                  | some named =>
                      if named then keep .namedBy else
                      match f.keptParent with
                      | none => keep .unknown
                      | some parent =>
                          if parent then keep .keptParent else
                          match f.lastActivity with
                          | none => keep .unknown
                          | some last =>
                              if f.now < last + limit then keep .recentActivity
                              else erase

/-- A request keeps its session while it is not terminal: the `liveRequest`
fact is read from the request states the session holds. -/
def requestKeeps (state : RequestState) : Bool :=
  decide (¬ isTerminal state)

theorem requestKeeps_iff (state : RequestState) :
    requestKeeps state = true ↔ ¬ isTerminal state := by
  unfold requestKeeps
  exact decide_eq_true_iff

/-- Retention off keeps every session, whatever else was observed. -/
theorem no_limit_keeps (f : Facts) (h : f.limit = none) :
    retentionDecision f = keep .noLimit := by
  unfold retentionDecision
  rw [h]

/-- A deletable session has every fact known and clear: all facts observed,
none of them keeping the session, and its last activity outside the window. -/
theorem delete_requires_known_clear (f : Facts)
    (h : (retentionDecision f).delete = true) :
    ∃ limit last, f.limit = some limit ∧ f.liveRequest = some false ∧
      f.openWork = some false ∧ f.activeGoal = some false ∧
      f.namedBy = some false ∧ f.keptParent = some false ∧
      f.lastActivity = some last ∧ ¬ f.now < last + limit := by
  cases f with
  | mk limit live work goal named parent last now =>
  unfold retentionDecision at h
  cases limit with
  | none => simp [keep] at h
  | some limit =>
    cases live with
    | none => simp [keep] at h
    | some l =>
      cases l with
      | true => simp [keep] at h
      | false =>
        cases work with
        | none => simp [keep] at h
        | some w =>
          cases w with
          | true => simp [keep] at h
          | false =>
            cases goal with
            | none => simp [keep] at h
            | some g =>
              cases g with
              | true => simp [keep] at h
              | false =>
                cases named with
                | none => simp [keep] at h
                | some n =>
                  cases n with
                  | true => simp [keep] at h
                  | false =>
                    cases parent with
                    | none => simp [keep] at h
                    | some p =>
                      cases p with
                      | true => simp [keep] at h
                      | false =>
                        cases last with
                        | none => simp [keep] at h
                        | some last =>
                          by_cases hc : now < last + limit
                          · simp [hc, keep] at h
                          · exact ⟨limit, last, rfl, rfl, rfl, rfl, rfl, rfl, rfl, hc⟩

/-- An unobserved fact keeps the session: the sweep cannot tell whether the
condition is clear. -/
theorem unknown_keeps (f : Facts)
    (h : f.limit = none ∨ f.liveRequest = none ∨ f.openWork = none ∨
      f.activeGoal = none ∨ f.namedBy = none ∨ f.keptParent = none ∨
      f.lastActivity = none) :
    (retentionDecision f).delete = false := by
  have hdel : (retentionDecision f).delete = true →
      f.limit ≠ none ∧ f.liveRequest ≠ none ∧ f.openWork ≠ none ∧
        f.activeGoal ≠ none ∧ f.namedBy ≠ none ∧ f.keptParent ≠ none ∧
        f.lastActivity ≠ none := by
    intro htrue
    have hknown := delete_requires_known_clear f htrue
    rcases hknown with ⟨limit, last, hl, hlive, hwork, hgoal, hnamed, hparent, hlast, _⟩
    exact ⟨by rw [hl]; simp, by rw [hlive]; simp, by rw [hwork]; simp,
      by rw [hgoal]; simp, by rw [hnamed]; simp, by rw [hparent]; simp,
      by rw [hlast]; simp⟩
  cases del : (retentionDecision f).delete with
  | false => rfl
  | true =>
    have hclear := hdel del
    rcases h with h | h | h | h | h | h | h
    · exact absurd h hclear.1
    · exact absurd h hclear.2.1
    · exact absurd h hclear.2.2.1
    · exact absurd h hclear.2.2.2.1
    · exact absurd h hclear.2.2.2.2.1
    · exact absurd h hclear.2.2.2.2.2.1
    · exact absurd h hclear.2.2.2.2.2.2

/-- A request that is not terminal keeps its session. -/
theorem live_request_keeps (f : Facts) (limit : Nat) (hl : f.limit = some limit)
    (hlive : f.liveRequest = some true) :
    retentionDecision f = keep .liveRequest := by
  unfold retentionDecision
  rw [hl]
  simp [hlive]

/-- Open background work or an open tool control keeps its session. -/
theorem open_work_keeps (f : Facts) (limit : Nat) (hl : f.limit = some limit)
    (hlive : f.liveRequest = some false) (hwork : f.openWork = some true) :
    retentionDecision f = keep .openWork := by
  unfold retentionDecision
  rw [hl]
  simp [hlive, hwork]

/-- An active Goal keeps its session. -/
theorem active_goal_keeps (f : Facts) (limit : Nat) (hl : f.limit = some limit)
    (hlive : f.liveRequest = some false) (hwork : f.openWork = some false)
    (hgoal : f.activeGoal = some true) :
    retentionDecision f = keep .activeGoal := by
  unfold retentionDecision
  rw [hl]
  simp [hlive, hwork, hgoal]

/-- A trigger, task, callback or schedule that names the session keeps it. -/
theorem named_keeps (f : Facts) (limit : Nat) (hl : f.limit = some limit)
    (hlive : f.liveRequest = some false) (hwork : f.openWork = some false)
    (hgoal : f.activeGoal = some false) (hnamed : f.namedBy = some true) :
    retentionDecision f = keep .namedBy := by
  unfold retentionDecision
  rw [hl]
  simp [hlive, hwork, hgoal, hnamed]

/-- A kept session that was started from this one keeps its parent or fork
source. -/
theorem kept_parent_keeps (f : Facts) (limit : Nat) (hl : f.limit = some limit)
    (hlive : f.liveRequest = some false) (hwork : f.openWork = some false)
    (hgoal : f.activeGoal = some false) (hnamed : f.namedBy = some false)
    (hparent : f.keptParent = some true) :
    retentionDecision f = keep .keptParent := by
  unfold retentionDecision
  rw [hl]
  simp [hlive, hwork, hgoal, hnamed, hparent]

/-- Activity inside the retention window keeps the session. -/
theorem recent_activity_keeps (f : Facts) (limit last : Nat)
    (hl : f.limit = some limit) (hlive : f.liveRequest = some false)
    (hwork : f.openWork = some false) (hgoal : f.activeGoal = some false)
    (hnamed : f.namedBy = some false) (hparent : f.keptParent = some false)
    (hlast : f.lastActivity = some last) (hrecent : f.now < last + limit) :
    retentionDecision f = keep .recentActivity := by
  unfold retentionDecision
  rw [hl]
  simp [hlive, hwork, hgoal, hnamed, hparent, hlast, hrecent]

/-- A session whose every fact is known and clear, whose last activity is
outside the window, is deleted. -/
theorem clear_outside_window_deletes (f : Facts) (limit last : Nat)
    (hl : f.limit = some limit) (hlive : f.liveRequest = some false)
    (hwork : f.openWork = some false) (hgoal : f.activeGoal = some false)
    (hnamed : f.namedBy = some false) (hparent : f.keptParent = some false)
    (hlast : f.lastActivity = some last) (hold : ¬ f.now < last + limit) :
    retentionDecision f = erase := by
  unfold retentionDecision
  rw [hl]
  simp [hlive, hwork, hgoal, hnamed, hparent, hlast, hold]

/-- Deletion is the unique decision without a reason: every keep carries its
reason and only the erase carries none. -/
theorem delete_iff_reason_none (f : Facts) :
    (retentionDecision f).delete = true ↔ (retentionDecision f).reason = none := by
  unfold retentionDecision
  repeat (first | simp [keep, erase] | split)

/-! ## Kept lineage

A session names at most one session it was started from: its parent, which is
also its fork source. A session that is kept keeps the parent it names, so a
lineage of kept sessions never loses its root. -/

namespace Lineage

/-- The parent a session names, if it names one. -/
abbrev Parent := Nat → Option Nat

/-- The kept lineage of a parent relation: a session is kept by its own facts,
or is the parent named by a kept session. Closed under `parent`, so a kept
session never loses its parent. -/
inductive Kept (parent : Parent) (fact : Nat → Prop) : Nat → Prop
  | own {i : Nat} : fact i → Kept parent fact i
  | ofChild {i p : Nat} : parent i = some p → Kept parent fact i → Kept parent fact p

/-- A kept session never loses the parent or fork source it names. -/
theorem kept_keeps_parent (parent : Parent) (fact : Nat → Prop)
    (i p : Nat) (hkept : Kept parent fact i) (hparent : parent i = some p) :
    Kept parent fact p :=
  Kept.ofChild hparent hkept

/-- A session kept by its own facts keeps its parent, which may be kept for no
fact of its own. -/
theorem child_keeps_parent (parent : Parent) (fact : Nat → Prop)
    (i p : Nat) (hparent : parent i = some p) (hown : fact i) :
    Kept parent fact p :=
  Kept.ofChild hparent (Kept.own hown)

end Lineage

end SessionRetention
