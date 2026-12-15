import Proofs.Session.SessionQueue.Fold
import Proofs.Session.PromptAssembly.CurrentInput

namespace SessionQueue.FoldCases

inductive Event where
  | enqueue (entry : QueueEntry)
  | claim (admitted : List RequestId)
  | consume
  | finish
  deriving Repr

def queue : SessionQueueState :=
  { scope := ⟨1, 900, some 1⟩, active := none, pending := [], terminal := ∅ }

def user (id : RequestId) (queuedAfter : Option RequestId := none)
    (requester : Option Nat := some 1) (turnContext : Nat := 0) : QueueEntry :=
  { requestId := id, createdAt := id, source := .user, policy := .append
  , queueKey := none, queuedAfter, requester, turnContext }

def steering (id : RequestId) (queuedAfter : RequestId) : QueueEntry :=
  { user id (some queuedAfter) with source := .steering }

def steerUser (id : RequestId) (queuedAfter : RequestId)
    (requester : Option Nat := some 1) (turnContext : Nat := 0) : QueueEntry :=
  { user id (some queuedAfter) requester turnContext with delivery := .steer }

structure Observation where
  active : Option RequestId
  pending : List RequestId
  folding : List RequestId
  terminal : List RequestId
  claims : List (RequestId × List RequestId)
  deriving DecidableEq, Repr

private structure RunState where
  queue : SessionQueueState
  claims : List (RequestId × List RequestId)

def step (state : RunState) : Event → Option RunState
  | .enqueue entry => do
      let next ← scopedStep? queue.scope state.queue (.appendPending entry)
      pure { state with queue := next }
  | .claim admitted =>
      match state.queue.pending with
      | [] => none
      | head :: rest => do
          let next ← scopedStep? queue.scope state.queue (.claimFolding admitted)
          let folded := (foldRun head admitted rest).map QueueEntry.requestId
          pure ⟨next, state.claims ++ [(head.requestId, folded)]⟩
  | .consume => do
      let next ← scopedStep? queue.scope state.queue .consumeFolded
      pure { state with queue := next }
  | .finish => do
      let next ← scopedStep? queue.scope state.queue .finishActive
      pure { state with queue := next }

def observation (events : List Event) : Option Observation := do
  let state ← events.foldlM step (⟨queue, []⟩ : RunState)
  let ids := (events.filterMap fun event => match event with
    | .enqueue entry => some entry.requestId
    | _ => none).mergeSort (fun a b => a ≤ b)
  pure ⟨state.queue.active, state.queue.pending.map QueueEntry.requestId,
    state.queue.folding.map QueueEntry.requestId,
    ids.filter (fun id => decide (id ∈ state.queue.terminal)), state.claims⟩

def cases : List (String × List Event) :=
  [ ("steered_user_messages_fold_into_claim",
      [.enqueue (user 101), .enqueue (steerUser 102 101), .enqueue (steerUser 103 101),
        .claim [102, 103], .consume, .consume])
  , ("message_after_claim_waits_for_next_turn",
      [.enqueue (user 101), .enqueue (steerUser 102 101), .claim [102], .consume,
        .enqueue (user 103 (some 101)), .enqueue (steerUser 104 101), .finish,
        .claim [104]])
  , ("early_finish_returns_selection_to_queue",
      [.enqueue (user 101), .enqueue (steerUser 102 101), .enqueue (steerUser 103 101),
        .claim [102, 103], .finish, .claim [103]])
  , ("finish_after_partial_publication_returns_the_rest",
      [.enqueue (user 101), .enqueue (steerUser 102 101), .enqueue (steerUser 103 101),
        .claim [102, 103], .consume, .finish])
  , ("foreign_requester_stops_fold",
      [.enqueue (user 101), .enqueue (steerUser 102 101 (some 2)),
        .enqueue (steerUser 103 101), .claim [102, 103]])
  , ("agent_steering_stops_fold",
      [.enqueue (user 101), .enqueue (steering 102 101), .enqueue (user 103 (some 101)),
        .claim [102, 103]])
  , ("changed_settings_stop_fold",
      [.enqueue (user 101), .enqueue (steerUser 102 101 (turnContext := 1)),
        .claim [102]])
  , ("unverified_admission_stops_fold",
      [.enqueue (user 101), .enqueue (steerUser 102 101), .enqueue (steerUser 103 101),
        .claim [103]])
  , ("expired_candidate_stops_fold",
      [.enqueue (user 101), .enqueue { steerUser 102 101 with fresh := false },
        .enqueue (steerUser 103 101), .claim [102, 103]])
  , ("steering_head_folds_nothing",
      [.enqueue (steering 101 100), .enqueue (user 102 (some 100)), .claim [102]])
  , ("ordinary_queued_inputs_remain_separate",
      [.enqueue (user 101), .enqueue (user 102 (some 101)), .enqueue (user 103 (some 101)),
        .claim [102, 103]])
  , ("ordinary_queued_inputs_run_in_order",
      [.enqueue (user 101), .enqueue (user 102 (some 101)), .enqueue (user 103 (some 101)),
        .claim [102, 103], .finish, .claim [103], .finish, .claim []])
  , ("ordinary_queued_inputs_arrive_during_busy_turn",
      [.enqueue (user 101), .claim [], .enqueue (user 102 (some 101)),
        .enqueue (user 103 (some 101)), .finish, .claim [103], .finish, .claim []])
  , ("unreadable_entry_ends_the_run",
      [.enqueue (user 101), .enqueue (steerUser 102 101),
        .enqueue { steerUser 103 101 with readable := false }, .enqueue (steerUser 104 101),
        .claim [102, 103, 104], .consume]) ]

example : cases.map (fun c => observation c.2) =
    [ some ⟨some 101, [], [], [102, 103], [(101, [102, 103])]⟩
    , some ⟨some 103, [], [104], [101, 102], [(101, [102]), (103, [104])]⟩
    , some ⟨some 102, [], [103], [101], [(101, [102, 103]), (102, [103])]⟩
    , some ⟨none, [103], [], [101, 102], [(101, [102, 103])]⟩
    , some ⟨some 101, [102, 103], [], [], [(101, [])]⟩
    , some ⟨some 101, [102, 103], [], [], [(101, [])]⟩
    , some ⟨some 101, [102], [], [], [(101, [])]⟩
    , some ⟨some 101, [102, 103], [], [], [(101, [])]⟩
    , some ⟨some 101, [102, 103], [], [], [(101, [])]⟩
    , some ⟨some 101, [102], [], [], [(101, [])]⟩
    , some ⟨some 101, [102, 103], [], [], [(101, [])]⟩
    , some ⟨some 103, [], [], [101, 102], [(101, []), (102, []), (103, [])]⟩
    , some ⟨some 103, [], [], [101, 102], [(101, []), (102, []), (103, [])]⟩
    , some ⟨some 101, [103, 104], [], [102], [(101, [102])]⟩ ] := by native_decide

def turnInputCases : List (String × TurnInput String) :=
  [ ("head_then_folded_in_queue_order",
      ⟨none, "how are we looking", [(102, "we should move faster"), (103, "and ship")]⟩)
  , ("context_precedes_head_and_folded", ⟨some "request context", "first", [(102, "second")]⟩)
  , ("unfolded_turn", ⟨none, "only message", []⟩) ]

example : turnInputCases.all (fun (_, input) =>
    input.providerInput == input.authored.map Prod.snd) = true := by native_decide

structure RetrySelectionCase where
  name : String
  parentPublished : Bool
  selected : List RequestId
  arrived : List RequestId
  deriving Repr

def RetrySelectionCase.resume (value : RetrySelectionCase) : Bool :=
  (PromptAssembly.CurrentInput.admitResume true true true true value.parentPublished).getD false

def RetrySelectionCase.answered (value : RetrySelectionCase) : List RequestId :=
  PromptAssembly.CurrentInput.answersSelection value.resume value.selected

def RetrySelectionCase.answeredArrival (value : RetrySelectionCase) : List RequestId :=
  PromptAssembly.CurrentInput.answersSelection value.resume value.arrived

def retrySelectionCases : List RetrySelectionCase :=
  [ ⟨"resumed_retry_leaves_its_selection_queued", true, [104], [105]⟩
  , ⟨"fresh_retry_answers_its_selection", false, [104], [105]⟩ ]

example : retrySelectionCases.map (fun c => (c.resume, c.answered, c.answeredArrival)) =
    [(true, [], []), (false, [104], [105])] := by native_decide

end SessionQueue.FoldCases
