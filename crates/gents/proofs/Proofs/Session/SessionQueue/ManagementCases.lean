import Proofs.Session.SessionQueue.Management
import Proofs.Session.SessionQueue.FoldCases

namespace SessionQueue.ManagementCases

open FoldCases

def active : QueueEntry := user 1

def pending (id : Nat) (delivery : QueueDelivery := .steer) : QueueEntry :=
  { user id (some 1) with delivery }

def initial (entries : List QueueEntry) : SessionQueueState :=
  { queue with active := some 1, pending := entries }

inductive Operation where
  | intake (active : QueueEntry) (admitted : List RequestId) (safeBoundary : Bool)
  | replace (caller : Option Nat) (expected : List RequestId) (offset count : Nat)
      (replacements : List QueueEntry)

def execute (before : SessionQueueState) : Operation → Option SessionQueueState
  | .intake active admitted safe => intakeSteering? queue.scope before active admitted safe
  | .replace caller expected offset count replacements =>
      replacePendingGroup? queue.scope before caller expected offset count replacements

structure Case where
  name : String
  before : SessionQueueState
  operation : Operation

instance : Inhabited Case := ⟨⟨"", initial [], .intake active [] false⟩⟩

def Case.after (c : Case) : Option SessionQueueState := execute c.before c.operation

def intakeCase (name : String) (entries : List QueueEntry) (admitted : List RequestId)
    (safe : Bool := true) (observed : QueueEntry := active) : Case :=
  ⟨name, initial entries, .intake observed admitted safe⟩

def replacement (id slot : Nat) : QueueEntry :=
  { user id (some 1) with orderKey := slot, delivery := .steer }

def managementCase (name : String) (entries : List QueueEntry) (expected : List RequestId)
    (offset count : Nat) (fresh : List QueueEntry) (caller : Option Nat := some 1) : Case :=
  let before := initial entries
  ⟨name, before, .replace caller expected offset count fresh⟩

theorem edited_skills_keep_slot_but_directory_change_is_refused :
    let before := initial [pending 2]
    let changedSkills := { replacement 4 2 with turnContext := 7, executionDirectory := some 0 }
    let changedDirectory := { replacement 4 2 with executionDirectory := some 7 }
    (replacePendingGroup? queue.scope before (some 1) [2] 0 1 [changedSkills]).isSome = true ∧
    (replacePendingGroup? queue.scope before (some 1) [2] 0 1 [changedDirectory]).isNone = true := by
  native_decide

def cases : List Case :=
  [ intakeCase "steer_contiguous_admitted" [pending 2, pending 3] [2,3]
  , intakeCase "queue_is_passed" [pending 2 .queue, pending 3] [2,3]
  , intakeCase "unadmitted_is_barrier" [pending 2, pending 3] [3]
  , intakeCase "unsafe_provider_boundary" [pending 2] [2] false
  , intakeCase "stale_active_observation" [pending 2] [2] true (user 9)
  , intakeCase "foreign_requester_is_passed"
      [{ pending 2 with requester := some 2 }, pending 3] [2,3]
  , intakeCase "agent_message_same_authority"
      [{ pending 2 with source := .steering }] [2]
  , managementCase "edit_fresh_same_slot" [pending 2, pending 3] [2,3] 0 1 [replacement 4 2]
  , managementCase "reorder_content_uses_original_slots" [pending 2, pending 3] [2,3] 0 2
      [replacement 5 2, replacement 4 3]
  , managementCase "cancel_pending_group" [pending 2, pending 3] [2,3] 0 1 []
  , managementCase "stale_pending_snapshot" [pending 2, pending 3] [2] 0 1 [replacement 4 2]
  , managementCase "reused_request_id" [pending 2] [2] 0 1 [replacement 2 2]
  , managementCase "changed_slot_rejected" [pending 2] [2] 0 1 [replacement 4 8]
  , managementCase "foreign_group_rejected" [{ pending 2 with requester := some 2 }]
      [2] 0 1 [replacement 4 2]
  , managementCase "context_barrier_rejected" [pending 2, { pending 3 with turnContext := 7 }]
      [2,3] 0 2 [replacement 4 2, replacement 5 3]
  , ⟨"cancel_selected_unpublished", { initial [pending 3] with folding := [pending 2] },
      .replace (some 1) [2,3] 0 1 []⟩
  , ⟨"edit_selected_unpublished", { initial [pending 3] with folding := [pending 2] },
      .replace (some 1) [2,3] 0 1 [replacement 4 2]⟩
  , intakeCase "expired_steering_is_passed" [{pending 2 with fresh := false}, pending 3] [2,3]
  , managementCase "expired_pending_edit_rejected" [{pending 2 with fresh := false}] [2] 0 1 [replacement 4 2]
  , managementCase "promote_queued_head" [pending 2 .queue, pending 3 .queue]
      [2,3] 0 1 [replacement 4 2]
  , managementCase "promote_and_reorder_prefix" [pending 2 .queue, pending 3 .queue]
      [2,3] 0 2 [replacement 5 2, { replacement 4 3 with delivery := .queue }]
  , managementCase "cannot_demote_steering" [pending 2] [2] 0 1
      [{ replacement 4 2 with delivery := .queue }]
  , managementCase "promote_foreign_author_rejected" [{ pending 2 .queue with requester := some 2 }]
      [2] 0 1 [replacement 4 2]
  , managementCase "promote_context_barrier_rejected" [pending 2 .queue, { pending 3 .queue with turnContext := 7 }]
      [2,3] 0 2 [replacement 4 2, { replacement 5 3 with delivery := .queue }]
  , ⟨"promote_claimed_selection_rejected", { initial [pending 3 .queue] with active := some 2 },
      .replace (some 1) [2,3] 0 1 [replacement 4 3]⟩
  , intakeCase "other_context_is_passed" [{ pending 2 with turnContext := 7 }, pending 3] [2,3]
  , intakeCase "other_assignment_is_passed"
      [{ pending 2 with goalAssignment := some ("goal", "opening") }, pending 3] [2,3]
  ]

theorem intake_and_management_decisions :
    (cases.map fun c => c.after.isSome) =
      [true,true,true,false,false,true,true,true,true,true,false,false,false,false,false,true,true,true,false,
       true,true,false,false,false,false,true,true] := by
  native_decide

theorem selected_exact_contiguous_prefix :
    ((cases[0]!).after.map fun s => (s.active, s.folding.map (·.requestId), s.pending.map (·.requestId))) =
      some (some 1, [2,3], []) := by native_decide

theorem queued_turn_is_passed_in_place :
    ((cases[1]!).after.map fun s => (s.folding.map (·.requestId), s.pending.map (·.requestId))) =
      some ([3], [2]) := by native_decide

theorem unadmitted_barrier_preserves_pending :
    ((cases[2]!).after.map fun s => (s.folding.map (·.requestId), s.pending.map (·.requestId))) =
      some ([], [2,3]) := by native_decide

theorem foreign_steer_is_passed_in_place :
    ((cases[5]!).after.map fun s => (s.folding.map (·.requestId), s.pending.map (·.requestId))) =
      some ([3], [2]) := by native_decide

/-- A steer selected past a queued turn and not published when the turn ends
returns to its created place: the earlier queued turn runs first. -/
theorem finished_turn_returns_unpublished_steer_to_its_created_place :
    ((cases[1]!).after.map fun s => (s.finishActive 1).pending.map (·.requestId)) =
      some [2, 3] := by native_decide

/-- Editing a steer selected past a queued turn invalidates the selection and
keeps the queue in created order. -/
theorem edit_of_passed_selection_keeps_created_order :
    ((cases[1]!).after.bind fun s =>
      replacePendingGroup? queue.scope s (some 1) [2, 3] 1 1 [replacement 4 3]).map
      (fun s => (s.folding.map (·.requestId), s.pending.map (·.requestId))) =
      some ([], [2, 4]) := by native_decide

theorem replacement_retains_slot_and_fresh_issuance :
    ((cases[8]!).after.map fun s => s.pending.map fun e =>
      (e.requestId, e.orderKey, e.createdAt)) = some [(5,2,5),(4,3,4)] := by native_decide

theorem selected_edit_invalidates_provisional_selection :
    ([cases[15]!, cases[16]!].map fun c => c.after.map fun s =>
      (s.active, s.folding.map (·.requestId), s.pending.map (·.requestId))) =
      [some (some 1, [], [3]), some (some 1, [], [4,3])] := by native_decide


theorem stale_steer_is_passed_in_place :
    ((cases[17]!).after.map fun s =>
      (s.folding.map (·.requestId),s.pending.map (·.requestId))) = some ([3],[2]) := by
  native_decide

theorem stale_pending_edit_is_rejected : (cases[18]!).after = none := by native_decide

theorem promoted_head_is_selected_at_the_next_safe_boundary :
    ((cases[19]!).after.bind fun state =>
      intakeSteering? queue.scope state active [4,3] true).map
      (fun state => (state.folding.map (·.requestId), state.pending.map (·.requestId))) =
      some ([4], [3]) := by native_decide

theorem promotion_preserves_remaining_queue_delivery :
    ((cases[20]!).after.map fun state => state.pending.map (·.delivery)) =
      some [.steer, .queue] := by native_decide

theorem promoting_the_last_of_three_retains_the_other_slots_and_active_request :
    let c := managementCase "promote_last_of_three"
      [pending 2 .queue, pending 3 .queue, pending 4 .queue] [2,3,4] 0 3
      [replacement 7 2, { replacement 5 3 with delivery := .queue },
        { replacement 6 4 with delivery := .queue }]
    (c.after.map fun state => (state.active, state.pending.map fun entry =>
      (entry.requestId, entry.orderKey, entry.delivery))) =
      some (some 1, [(7,2,.steer), (5,3,.queue), (6,4,.queue)]) := by
  native_decide

theorem passed_steer_is_left_pending_and_next_selected :
    ([cases[25]!, cases[26]!].map fun c => c.after.map fun s =>
      (s.folding.map (·.requestId), s.pending.map (·.requestId))) =
      [some ([3], [2]), some ([3], [2])] := by native_decide

end SessionQueue.ManagementCases
