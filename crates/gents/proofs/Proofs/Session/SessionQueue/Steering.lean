import Proofs.Session.SessionQueue.State

namespace SessionQueue

/-- A steer passes readable queued turns and steers that do not fit the active
turn. Both keep their place. An input the runtime cannot read, a fitting steer
whose author is not admitted, or an input no user or agent wrote directly stops
the walk. -/
inductive BoundaryInputKind where
  | queued | userSteer | agentSteer | blocked | unreadable | passedSteer
  deriving DecidableEq, Repr

def boundaryCandidate : List (Nat × BoundaryInputKind) → Option Nat
  | [] => none
  | (_, .queued) :: rest => boundaryCandidate rest
  | (_, .passedSteer) :: rest => boundaryCandidate rest
  | (id, .agentSteer) :: _ => some id
  | (id, .userSteer) :: _ => some id
  | (_, .blocked) :: _ => none
  | (_, .unreadable) :: _ => none

/-- Nothing after an unreadable input is a candidate. -/
theorem boundaryCandidate_stops_at_unreadable (before after : List (Nat × BoundaryInputKind))
    (id : Nat) :
    boundaryCandidate (before ++ (id, .unreadable) :: after) = boundaryCandidate before := by
  induction before with
  | nil => rfl
  | cons first rest ih =>
      obtain ⟨_, kind⟩ := first
      cases kind <;> simp [boundaryCandidate, ih]

def steersInto (active candidate : QueueEntry) : Prop :=
  candidate.fresh = true ∧ candidate.delivery = .steer ∧ candidate.policy = .append ∧
  (candidate.source = .user ∨ candidate.source = .steering) ∧
  candidate.origin = .interactive ∧ candidate.requester = active.requester ∧
  candidate.turnContext = active.turnContext ∧
  candidate.goalAssignment = active.goalAssignment

instance (active candidate : QueueEntry) : Decidable (steersInto active candidate) := by
  unfold steersInto
  infer_instance

/-- A steer that names the active turn's shape (append, interactive, user or
steering) without fitting it is passed, not blocked. -/
def passedSteerEntry (active entry : QueueEntry) : Prop :=
  entry.delivery = .steer ∧ entry.policy = .append ∧ entry.origin = .interactive ∧
    (entry.source = .user ∨ entry.source = .steering) ∧ ¬ steersInto active entry

instance (active entry : QueueEntry) : Decidable (passedSteerEntry active entry) := by
  unfold passedSteerEntry steersInto
  infer_instance

/-- How the intake boundary of the active turn sees one pending entry: unreadable
stops the walk; a readable queued turn is passed; a steer that fits and is
admitted is a candidate; a steer that fits but is not admitted blocks; a steer
of the active turn's shape that does not fit is passed; anything else blocks. -/
def boundaryKind (active : QueueEntry) (admitted : List RequestId) (entry : QueueEntry) :
    BoundaryInputKind :=
  if entry.readable = false then .unreadable
  else if entry.delivery = .queue then .queued
  else if steersInto active entry then
    if entry.requestId ∈ admitted then
      if entry.source = .user then .userSteer else .agentSteer
    else .blocked
  else if entry.delivery = .steer ∧ entry.policy = .append ∧
      entry.origin = .interactive ∧
      (entry.source = .user ∨ entry.source = .steering) then .passedSteer
  else .blocked

/-- The entries intake selects, in created order: each is the boundary
candidate of the queue left once the earlier ones are removed
(`steeringRun_head_is_boundaryCandidate`). -/
def steeringRun (active : QueueEntry) (admitted : List RequestId) :
    List QueueEntry → List QueueEntry
  | [] => []
  | entry :: rest =>
      match boundaryKind active admitted entry with
      | .queued | .passedSteer => steeringRun active admitted rest
      | .blocked | .unreadable => []
      | .userSteer | .agentSteer => entry :: steeringRun active admitted rest

/-- The entries intake leaves pending, in their created order. -/
def steeringRest (active : QueueEntry) (admitted : List RequestId) :
    List QueueEntry → List QueueEntry
  | [] => []
  | entry :: rest =>
      match boundaryKind active admitted entry with
      | .queued | .passedSteer => entry :: steeringRest active admitted rest
      | .blocked | .unreadable => entry :: rest
      | .userSteer | .agentSteer => steeringRest active admitted rest

theorem steeringRun_head_is_boundaryCandidate (active : QueueEntry) (admitted : List RequestId)
    (entries : List QueueEntry) :
    (steeringRun active admitted entries).head?.map (·.requestId) =
      boundaryCandidate (entries.map fun entry => (entry.requestId, boundaryKind active admitted entry)) := by
  induction entries with
  | nil => rfl
  | cons entry rest ih =>
      cases h : boundaryKind active admitted entry <;>
        simp [steeringRun, boundaryCandidate, h, ih]

theorem boundaryKind_queued {active entry : QueueEntry} {admitted : List RequestId}
    (h : boundaryKind active admitted entry = .queued) : entry.delivery = .queue := by
  unfold boundaryKind at h
  split_ifs at h; simp_all

theorem boundaryKind_steer {active entry : QueueEntry} {admitted : List RequestId}
    (h : boundaryKind active admitted entry = .userSteer ∨
      boundaryKind active admitted entry = .agentSteer) :
    steersInto active entry ∧ entry.requestId ∈ admitted := by
  unfold boundaryKind at h
  split_ifs at h <;> simp_all

theorem boundaryKind_passed {active entry : QueueEntry} {admitted : List RequestId}
    (h : boundaryKind active admitted entry = .passedSteer) :
    passedSteerEntry active entry := by
  unfold boundaryKind at h
  split_ifs at h; simp_all [passedSteerEntry]

theorem steeringRun_steers {active : QueueEntry} {admitted : List RequestId}
    {entries : List QueueEntry} {selected : QueueEntry}
    (h : selected ∈ steeringRun active admitted entries) :
    steersInto active selected ∧ selected.requestId ∈ admitted := by
  induction entries with
  | nil => simp [steeringRun] at h
  | cons entry rest ih =>
      cases hk : boundaryKind active admitted entry <;> simp only [steeringRun, hk] at h
      · exact ih h
      · rcases List.mem_cons.mp h with rfl | h
        · exact boundaryKind_steer (Or.inl hk)
        · exact ih h
      · rcases List.mem_cons.mp h with rfl | h
        · exact boundaryKind_steer (Or.inr hk)
        · exact ih h
      · simp at h
      · simp at h
      · exact ih h

theorem steeringRun_append_rest_perm (active : QueueEntry) (admitted : List RequestId)
    (entries : List QueueEntry) :
    (steeringRun active admitted entries ++ steeringRest active admitted entries).Perm entries := by
  induction entries with
  | nil => exact List.Perm.refl _
  | cons entry rest ih =>
      cases hk : boundaryKind active admitted entry <;>
        simp only [steeringRun, steeringRest, hk, List.cons_append, List.nil_append]
      · exact List.perm_middle.trans (ih.cons entry)
      · exact (ih.cons entry)
      · exact (ih.cons entry)
      · exact List.Perm.refl _
      · exact List.Perm.refl _
      · exact List.perm_middle.trans (ih.cons entry)

theorem steeringRun_sublist (active : QueueEntry) (admitted : List RequestId)
    (entries : List QueueEntry) : (steeringRun active admitted entries).Sublist entries := by
  induction entries with
  | nil => exact List.Sublist.slnil
  | cons entry rest ih =>
      cases hk : boundaryKind active admitted entry <;> simp only [steeringRun, hk]
      · exact ih.cons entry
      · exact ih.cons₂ entry
      · exact ih.cons₂ entry
      · exact List.nil_sublist _
      · exact List.nil_sublist _
      · exact ih.cons entry

theorem steeringRest_sublist (active : QueueEntry) (admitted : List RequestId)
    (entries : List QueueEntry) : (steeringRest active admitted entries).Sublist entries := by
  induction entries with
  | nil => exact List.Sublist.slnil
  | cons entry rest ih =>
      cases hk : boundaryKind active admitted entry <;> simp only [steeringRest, hk]
      · exact ih.cons₂ entry
      · exact ih.cons entry
      · exact ih.cons entry
      · exact List.Sublist.refl _
      · exact List.Sublist.refl _
      · exact ih.cons₂ entry

/-- Intake passes only queued turns and steers that do not fit the active turn:
whatever it leaves pending ahead of a selected entry is one of those. -/
theorem steeringRest_before_selected_is_passed (active : QueueEntry) (admitted : List RequestId)
    (entries : List QueueEntry) (h_order : CreatedOrdered entries) :
    ∀ kept ∈ steeringRest active admitted entries, ∀ selected ∈ steeringRun active admitted entries,
      kept.orderKey < selected.orderKey →
        kept.delivery = .queue ∨ passedSteerEntry active kept := by
  induction entries with
  | nil => intro kept hk; simp [steeringRest] at hk
  | cons entry rest ih =>
      simp only [CreatedOrdered] at h_order
      intro kept h_kept selected h_selected h_lt
      cases hk : boundaryKind active admitted entry <;>
        simp only [steeringRun, steeringRest, hk] at h_kept h_selected
      · rcases List.mem_cons.mp h_kept with rfl | h_kept
        · exact Or.inl (boundaryKind_queued hk)
        · exact ih h_order.2 kept h_kept selected h_selected h_lt
      · rcases List.mem_cons.mp h_selected with rfl | h_selected
        · exact absurd h_lt (Nat.not_lt.mpr
            (h_order.1 kept ((steeringRest_sublist active admitted rest).subset h_kept)))
        · exact ih h_order.2 kept h_kept selected h_selected h_lt
      · rcases List.mem_cons.mp h_selected with rfl | h_selected
        · exact absurd h_lt (Nat.not_lt.mpr
            (h_order.1 kept ((steeringRest_sublist active admitted rest).subset h_kept)))
        · exact ih h_order.2 kept h_kept selected h_selected h_lt
      · simp at h_selected
      · simp at h_selected
      · rcases List.mem_cons.mp h_kept with rfl | h_kept
        · exact Or.inr (boundaryKind_passed hk)
        · exact ih h_order.2 kept h_kept selected h_selected h_lt

end SessionQueue
