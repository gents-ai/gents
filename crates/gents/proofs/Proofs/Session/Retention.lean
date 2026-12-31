import Proofs.Session.Request.State

/-! Session retention: the pure decision whether one agent session may be
deleted. The decision reads only observed facts — no request is not terminal,
no background job, tool control or unanswered question is open, no Goal is active, no trigger,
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

/-! ## The retention plan for many sessions -/

/-- One session in the plan. -/
structure SessionFacts where
  id : Nat
  startedBy : Option Nat
  facts : Facts
  deriving DecidableEq, Repr

/-- The decision from the session's own facts; `keptParent` is the plan's to find. -/
def ownDecision (s : SessionFacts) : Decision :=
  retentionDecision { s.facts with keptParent := some false }

/-- A step of the plan: a session would be deleted while a kept session was started from it. -/
def planAt (sessions : List SessionFacts) : Nat → SessionFacts → Decision
  | 0, s => ownDecision s
  | k + 1, s =>
      if (planAt sessions k s).delete &&
        sessions.any (fun child =>
          child.startedBy == some s.id && !(planAt sessions k child).delete) then
        keep .keptParent
      else planAt sessions k s

/-- The plan for every session, in the order of the input. -/
def retentionPlan (sessions : List SessionFacts) : List (Nat × Decision) :=
  sessions.map fun s => (s.id, planAt sessions sessions.length s)

/-- A session kept at one step is unchanged at the next. -/
theorem planAt_stays (sessions : List SessionFacts) (k : Nat) (s : SessionFacts)
    (h : (planAt sessions k s).delete = false) :
    planAt sessions (k + 1) s = planAt sessions k s := by
  simp [planAt, h]

/-- Once kept, a session stays kept. -/
theorem planAt_monotone (sessions : List SessionFacts) (k : Nat) (s : SessionFacts)
    (h : (planAt sessions k s).delete = false) :
    (planAt sessions (k + 1) s).delete = false := by
  rw [planAt_stays sessions k s h]
  exact h

/-- A session deleted at a step has no kept child at the step before. -/
theorem planAt_step_delete (sessions : List SessionFacts) (k : Nat)
    (s : SessionFacts) (h : (planAt sessions (k + 1) s).delete = true) :
    (planAt sessions k s).delete = true ∧
      ∀ c ∈ sessions, c.startedBy = some s.id →
        (planAt sessions k c).delete = true := by
  by_cases hk : (planAt sessions k s).delete = true
  · by_cases hany : sessions.any (fun child =>
        child.startedBy == some s.id && !(planAt sessions k child).delete) = true
    · have hkeep : planAt sessions (k + 1) s = keep .keptParent := by
        simp [planAt, hk, hany]
      rw [hkeep] at h
      simp [keep] at h
    · refine ⟨hk, ?_⟩
      intro c hc hparent
      cases hdel : (planAt sessions k c).delete with
      | true => rfl
      | false =>
        exfalso
        apply hany
        exact List.any_eq_true.mpr ⟨c, hc, by simp [hparent, hdel]⟩
  · have hfalse : (planAt sessions k s).delete = false := by
      cases hd : (planAt sessions k s).delete with
      | false => rfl
      | true => exact absurd hd hk
    rw [planAt_stays sessions k s hfalse] at h
    exact absurd h hk

/-- A session whose own facts keep it is kept at every step, for that reason. -/
theorem planAt_own_kept (sessions : List SessionFacts) (s : SessionFacts)
    (h : (ownDecision s).delete = false) :
    ∀ k, planAt sessions k s = ownDecision s := by
  intro k
  induction k with
  | zero => rfl
  | succ k ih =>
    rw [← ih, planAt_stays sessions k s (by rw [ih]; exact h)]

/-- The plan lists every session once, in the order of the input. -/
theorem retentionPlan_ids (sessions : List SessionFacts) :
    (retentionPlan sessions).map (·.1) = sessions.map SessionFacts.id := by
  simp [retentionPlan]

/-- The plan entry of a session in the input. -/
theorem retentionPlan_mem (sessions : List SessionFacts) (s : SessionFacts)
    (hs : s ∈ sessions) :
    (s.id, planAt sessions sessions.length s) ∈ retentionPlan sessions :=
  List.mem_map.mpr ⟨s, hs, rfl⟩

/-- A kept session stays kept through every later step. -/
theorem planAt_kept_le (sessions : List SessionFacts) (s : SessionFacts) :
    ∀ k j, k ≤ j → (planAt sessions k s).delete = false →
      (planAt sessions j s).delete = false := by
  intro k j hle hk
  induction j with
  | zero =>
    have hk0 : k = 0 := Nat.eq_zero_of_le_zero hle
    subst hk0
    exact hk
  | succ j ih =>
    by_cases hkj : k ≤ j
    · exact planAt_monotone sessions j s (ih hkj)
    · have hkeq : k = j + 1 := by simp at hkj; exact Nat.le_antisymm hle hkj
      subst hkeq
      exact hk

private theorem any_congr_bool {α : Type} (l : List α) (p q : α → Bool)
    (h : ∀ x ∈ l, p x = q x) : l.any p = l.any q := by
  induction l with
  | nil => rfl
  | cons a t ih =>
    have hhead := h a (List.mem_cons_self a t)
    have htail : ∀ x ∈ t, p x = q x := fun x hx => h x (List.mem_cons_of_mem a hx)
    simp [List.any_cons, hhead, ih htail]

private theorem filter_len_le_of_imp {α : Type} (l : List α) (p q : α → Bool)
    (h : ∀ x ∈ l, p x = true → q x = true) :
    (l.filter p).length ≤ (l.filter q).length := by
  induction l with
  | nil => simp
  | cons a t ih =>
    have hhead := h a (List.mem_cons_self a t)
    have htail : ∀ x ∈ t, p x = true → q x = true :=
      fun x hx => h x (List.mem_cons_of_mem a hx)
    have ih' := ih htail
    rw [List.filter_cons, List.filter_cons]
    cases hp : p a <;> cases hq : q a
    · simp [hp, hq, ih']
    · simp [hp, hq]
      omega
    · exact absurd (hhead hp) (by simp [hq])
    · simp [hp, hq]
      omega

private theorem filter_eq_of_imp {α : Type} (l : List α) (p q : α → Bool)
    (himp : ∀ x ∈ l, p x = true → q x = true)
    (hlen : (l.filter p).length = (l.filter q).length) :
    l.filter p = l.filter q := by
  induction l with
  | nil => rfl
  | cons a t ih =>
    have hhead := himp a (List.mem_cons_self a t)
    have htail : ∀ x ∈ t, p x = true → q x = true :=
      fun x hx => himp x (List.mem_cons_of_mem a hx)
    have hlen_t : (t.filter p).length ≤ (t.filter q).length := filter_len_le_of_imp t p q htail
    rw [List.filter_cons, List.filter_cons] at hlen ⊢
    cases hp : p a <;> cases hq : q a
    · simp [hp, hq] at hlen ⊢
      exact ih htail hlen
    · simp [hp, hq] at hlen
      omega
    · exact absurd (hhead hp) (by simp [hq])
    · simp [hp, hq] at hlen ⊢
      rw [ih htail hlen]

private def keptAt (sessions : List SessionFacts) (j : Nat) : List SessionFacts :=
  sessions.filter fun x => !(planAt sessions j x).delete

private theorem keptAt_length_mono (sessions : List SessionFacts) (j : Nat) :
    (keptAt sessions j).length ≤ (keptAt sessions (j + 1)).length := by
  apply filter_len_le_of_imp
  intro x _ h
  have h' : (planAt sessions j x).delete = false := by simpa using h
  have h'' : (planAt sessions (j + 1) x).delete = false := planAt_monotone sessions j x h'
  simpa using h''

private theorem keptAt_length_le (sessions : List SessionFacts) (j : Nat) :
    (keptAt sessions j).length ≤ sessions.length :=
  List.length_filter_le _ _

private theorem exists_fixed_step (f : Nat → Nat) (n : Nat)
    (hmono : ∀ j, f j ≤ f (j + 1)) (hbound : f (n + 1) ≤ n) :
    ∃ j, j ≤ n ∧ f j = f (j + 1) := by
  by_cases h : ∃ j, j ≤ n ∧ f j = f (j + 1)
  · exact h
  · exfalso
    have hlt : ∀ j ≤ n, f j < f (j + 1) := by
      intro j hj
      have hmono' := hmono j
      have hne : f j ≠ f (j + 1) := fun he => h ⟨j, hj, he⟩
      omega
    have hge : ∀ j, j ≤ n + 1 → f 0 + j ≤ f j := by
      intro j
      induction j with
      | zero => intro _; simp
      | succ j ih =>
        intro hj
        have hj' : j ≤ n := by omega
        have hstep := hlt j hj'
        have hprev := ih (by omega)
        omega
    have htop := hge (n + 1) (Nat.le_refl (n + 1))
    omega

private theorem planAt_succ (sessions : List SessionFacts) (k : Nat) (s : SessionFacts) :
    planAt sessions (k + 1) s =
      if ((planAt sessions k s).delete &&
        sessions.any (fun child => child.startedBy == some s.id &&
          !(planAt sessions k child).delete)) then keep .keptParent
      else planAt sessions k s :=
  rfl

private theorem delete_eq_of_length_eq (sessions : List SessionFacts) (j : Nat)
    (hlen : (keptAt sessions j).length = (keptAt sessions (j + 1)).length) :
    ∀ x ∈ sessions, (planAt sessions j x).delete = (planAt sessions (j + 1) x).delete := by
  intro x hx
  have himp : ∀ y ∈ sessions, (!(planAt sessions j y).delete) = true →
      (!(planAt sessions (j + 1) y).delete) = true := by
    intro y _ hy
    have hy' : (planAt sessions j y).delete = false := by simpa using hy
    have hy'' : (planAt sessions (j + 1) y).delete = false := planAt_monotone sessions j y hy'
    simpa using hy''
  have hlists : sessions.filter (fun y => !(planAt sessions j y).delete) =
      sessions.filter (fun y => !(planAt sessions (j + 1) y).delete) :=
    filter_eq_of_imp sessions _ _ himp hlen
  have hmem : (x ∈ sessions.filter (fun y => !(planAt sessions j y).delete)) ↔
      (x ∈ sessions.filter (fun y => !(planAt sessions (j + 1) y).delete)) := by
    rw [hlists]
  simp only [List.mem_filter, hx, true_and] at hmem
  cases h1 : (planAt sessions j x).delete <;> cases h2 : (planAt sessions (j + 1) x).delete
  · rfl
  · simp [h1, h2] at hmem
  · simp [h1, h2] at hmem
  · rfl

private theorem decision_eq_of_length_eq (sessions : List SessionFacts) (j : Nat)
    (hlen : (keptAt sessions j).length = (keptAt sessions (j + 1)).length) :
    ∀ x ∈ sessions, planAt sessions j x = planAt sessions (j + 1) x := by
  intro x hx
  have hdel := delete_eq_of_length_eq sessions j hlen x hx
  by_cases htrue : (planAt sessions j x).delete = true
  · have hq : (planAt sessions (j + 1) x).delete = true := by rw [← hdel]; exact htrue
    have hstep : planAt sessions (j + 1) x = planAt sessions j x := by
      by_cases hcond : ((planAt sessions j x).delete &&
          sessions.any (fun child => child.startedBy == some x.id &&
            !(planAt sessions j child).delete)) = true
      · exfalso
        have hk : planAt sessions (j + 1) x = keep .keptParent := by
          rw [planAt_succ]; simp [hcond]
        rw [hk] at hq
        simp [keep] at hq
      · rw [planAt_succ]; simp [hcond]
    exact hstep.symm
  · have hfalse : (planAt sessions j x).delete = false := by
      cases h : (planAt sessions j x).delete with
      | false => rfl
      | true => exact absurd h htrue
    exact (planAt_stays sessions j x hfalse).symm

private theorem step_congr (sessions : List SessionFacts) (j j' : Nat)
    (h : ∀ x ∈ sessions, planAt sessions j x = planAt sessions j' x) :
    ∀ x ∈ sessions, planAt sessions (j + 1) x = planAt sessions (j' + 1) x := by
  intro x hx
  have hany : sessions.any (fun child => child.startedBy == some x.id &&
      !(planAt sessions j child).delete) =
      sessions.any (fun child => child.startedBy == some x.id &&
      !(planAt sessions j' child).delete) := by
    apply any_congr_bool
    intro child hc
    rw [h child hc]
  rw [planAt_succ, planAt_succ, h x hx, hany]

private theorem decision_eq_add (sessions : List SessionFacts) :
    ∀ m (j : Nat), (∀ x ∈ sessions, planAt sessions j x = planAt sessions (j + 1) x) →
      ∀ x ∈ sessions, planAt sessions j x = planAt sessions (j + m) x := by
  intro m
  induction m with
  | zero =>
    intro j _ x _
    simp
  | succ m ih =>
    intro j h x hx
    have h' := step_congr sessions j (j + 1) h
    have h1 : planAt sessions j x = planAt sessions (j + 1) x := h x hx
    have h2 : planAt sessions (j + 1) x = planAt sessions ((j + 1) + m) x :=
      ih (j + 1) h' x hx
    have hadd : (j + 1) + m = j + (m + 1) := by omega
    rw [h1, h2, ← hadd]

/-- The plan does not change after as many steps as there are sessions. -/
theorem planAt_fixed_at_length (sessions : List SessionFacts) :
    ∀ x ∈ sessions, planAt sessions sessions.length x =
      planAt sessions (sessions.length + 1) x := by
  obtain ⟨j, hjle, hj⟩ := exists_fixed_step (fun j => (keptAt sessions j).length)
    sessions.length (fun j => keptAt_length_mono sessions j)
    (keptAt_length_le sessions (sessions.length + 1))
  have hbase := decision_eq_of_length_eq sessions j hj
  have e1 : j + (sessions.length - j) = sessions.length := by omega
  have e2 : j + (sessions.length - j + 1) = sessions.length + 1 := by omega
  intro x hx
  have h1 := decision_eq_add sessions (sessions.length - j) j hbase x hx
  have h2 := decision_eq_add sessions (sessions.length - j + 1) j hbase x hx
  rw [e1] at h1
  rw [e2] at h2
  exact h1.symm.trans h2

/-- In the plan no deleted session has a kept session that was started from it. -/
theorem retentionPlan_closed (sessions : List SessionFacts) (s c : SessionFacts)
    (hs : s ∈ sessions) (hc : c ∈ sessions) (hp : c.startedBy = some s.id)
    (hdel : (planAt sessions sessions.length s).delete = true) :
    (planAt sessions sessions.length c).delete = true := by
  cases hcDel : (planAt sessions sessions.length c).delete with
  | true => rfl
  | false =>
    exfalso
    have hany : sessions.any (fun child => child.startedBy == some s.id &&
        !(planAt sessions sessions.length child).delete) = true :=
      List.any_eq_true.mpr ⟨c, hc, by simp [hp, hcDel]⟩
    have hnext : planAt sessions (sessions.length + 1) s = keep .keptParent := by
      rw [planAt_succ]
      simp [hdel, hany]
    have hfix := planAt_fixed_at_length sessions s hs
    rw [← hfix] at hnext
    rw [hnext] at hdel
    simp [keep] at hdel

/-- Retention off keeps every session in the plan. -/
theorem retentionPlan_keeps_all (sessions : List SessionFacts)
    (h : ∀ s ∈ sessions, s.facts.limit = none) :
    ∀ pair ∈ retentionPlan sessions, pair.2 = keep .noLimit := by
  intro pair hp
  simp only [retentionPlan, List.mem_map] at hp
  obtain ⟨s, hs, rfl⟩ := hp
  have hown : ownDecision s = keep .noLimit := by
    unfold ownDecision
    exact no_limit_keeps _ (by simpa using h s hs)
  show planAt sessions sessions.length s = keep .noLimit
  rw [planAt_own_kept sessions s (by rw [hown]; simp [keep])]
  exact hown

end SessionRetention
