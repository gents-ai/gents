import Proofs.Store.Views
import Proofs.Session.ToolExecution.State

namespace TranscriptViews

open Lean

def visible (readable sameNode sameRequester sameSession sameRequest : Bool) : Bool :=
  readable && sameNode && sameRequester && sameSession && sameRequest

def rows {α : Type} (source : List α) (readable inScope : α → Bool) : List α :=
  source.filter fun row => readable row && inScope row

theorem rows_subset_readable {α : Type} (source : List α) (readable inScope : α → Bool)
    (row : α) (included : row ∈ rows source readable inScope) : readable row = true := by
  have selected := (List.mem_filter.mp included).2
  simp only [Bool.and_eq_true] at selected
  exact selected.1

inductive Window where
  | all
  | before
  | at
  | after
  deriving DecidableEq, Repr, ToJson

def within (window : Window) (sequence : Nat) : Bool :=
  match window with
  | .all => true
  | .before => sequence < 2
  | .at => sequence == 2
  | .after => sequence > 2

def window (selection : Window) : List Nat :=
  [1, 2, 3].filter (within selection)

inductive Source where
  | inference
  | title
  | tool
  | authored
  deriving DecidableEq, Repr, ToJson

/-- The database compares the indexed `source_key`. Source discrimination narrows
the read; canonical reconstruction still checks complete source equality. -/
def sourceVisible (source : Source) (sameSource liveOnly : Bool) : Bool :=
  sameSource && (!liveOnly || source == .inference)

inductive ObservedToolCallState where
  | absent
  | pending
  | running
  | completed
  | failed
  | timedOut
  | cancelled
  deriving DecidableEq, Repr, ToJson

def ObservedToolCallState.ofOption : Option ToolExecution.ToolCallState → ObservedToolCallState
  | none => .absent
  | some .pending => .pending
  | some .running => .running
  | some .completed => .completed
  | some .failed => .failed
  | some .timedOut => .timedOut
  | some .cancelled => .cancelled

inductive ToolResultPresentation where
  | inlineErrorPreview
  | compactStub
  | verbatim
  deriving DecidableEq, Repr, ToJson

/-- Whether a tool call represents a failure from its authoritative lifecycle
and diagnostic metadata: failed, timed-out, or cancelled lifecycle state,
failed status, or any recorded failure class, denial reason, or cancel cause. -/
def toolCallIsFailed
    (lifecycleState : ObservedToolCallState)
    (statusFailed hasFailureClass hasDenialReason hasCancelCause : Bool) : Bool :=
  let stateFailed := match lifecycleState with
    | .failed | .timedOut | .cancelled => true
    | .absent | .pending | .running | .completed => false
  stateFailed || statusFailed || hasFailureClass || hasDenialReason || hasCancelCause

/-- Transcript presentation for a tool result. Failed tool calls always surface
an inline error preview alongside recovery metadata rather than hiding behind
an opaque stub; successful large outputs stay compactly stubbed and small
outputs stay verbatim. -/
def toolResultPresentation
    (lifecycleState : ObservedToolCallState)
    (statusFailed hasFailureClass hasDenialReason hasCancelCause outputExceedsStub : Bool) :
    ToolResultPresentation :=
  if toolCallIsFailed lifecycleState statusFailed hasFailureClass hasDenialReason hasCancelCause then
    .inlineErrorPreview
  else if outputExceedsStub then
    .compactStub
  else
    .verbatim

theorem failed_tool_never_opaque_stub
    (lifecycleState : ObservedToolCallState)
    (statusFailed hasFailureClass hasDenialReason hasCancelCause outputExceedsStub : Bool)
    (hFailed : toolCallIsFailed lifecycleState statusFailed hasFailureClass hasDenialReason hasCancelCause = true) :
    toolResultPresentation lifecycleState statusFailed hasFailureClass hasDenialReason hasCancelCause outputExceedsStub =
      .inlineErrorPreview := by
  simp [toolResultPresentation, hFailed]

theorem succeeded_large_tool_is_compact_stub
    (lifecycleState : ObservedToolCallState)
    (statusFailed hasFailureClass hasDenialReason hasCancelCause : Bool)
    (hOk : toolCallIsFailed lifecycleState statusFailed hasFailureClass hasDenialReason hasCancelCause = false) :
    toolResultPresentation lifecycleState statusFailed hasFailureClass hasDenialReason hasCancelCause true =
      .compactStub := by
  simp [toolResultPresentation, hOk]

theorem succeeded_small_tool_is_verbatim
    (lifecycleState : ObservedToolCallState)
    (statusFailed hasFailureClass hasDenialReason hasCancelCause : Bool)
    (hOk : toolCallIsFailed lifecycleState statusFailed hasFailureClass hasDenialReason hasCancelCause = false) :
    toolResultPresentation lifecycleState statusFailed hasFailureClass hasDenialReason hasCancelCause false =
      .verbatim := by
  simp [toolResultPresentation, hOk]


end TranscriptViews
