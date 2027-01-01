/-! The IDE Agent Client Protocol (ACP) adapter: an editor or IDE drives a
Gents runtime over newline-delimited JSON-RPC 2.0 on stdio using the local
client's enrolled identity. Gents's runtime and ACP policy remain the sole
authorization owners; this model decides protocol lifecycle admission, terminal
stop-reason mapping, tool-call update emission, append-only streaming delta
extraction, and fail-closed permission bridging. -/

namespace AcpAdapter

/-- Incoming JSON-RPC method recognized by the ACP adapter. -/
inductive Method where
  | initialize
  | sessionNew
  | sessionLoad
  | sessionPrompt
  | sessionCancel
  | other
  deriving DecidableEq, Repr

/-- Action the adapter takes on an incoming JSON-RPC frame. -/
inductive RequestAction where
  | dispatchInitialize
  | dispatchSessionNew
  | dispatchSessionLoad
  | dispatchPrompt
  | dispatchCancel
  | ignore
  | rejectNotInitialized
  | rejectAlreadyInitialized
  | rejectUnknownSession
  | rejectBusy
  | rejectMethodNotFound
  | rejectInvalidRequest
  deriving DecidableEq, Repr

/-- Method admission over connection readiness, whether the frame carries an
`id`, session presence, and whether that session currently has an active turn
or load. Notifications (`hasId = false`) never produce a JSON-RPC response, and
`session/cancel` with an `id` is refused rather than dispatched. -/
def admitRequest (initialized hasId : Bool) (method : Method)
    (sessionKnown turnActive : Bool) : RequestAction :=
  match initialized, hasId, method with
  | false, false, _ => .ignore
  | false, true, .initialize => .dispatchInitialize
  | false, true, _ => .rejectNotInitialized
  | true, false, .sessionCancel =>
      if sessionKnown && turnActive then .dispatchCancel else .ignore
  | true, false, _ => .ignore
  | true, true, .initialize => .rejectAlreadyInitialized
  | true, true, .sessionNew => .dispatchSessionNew
  | true, true, .sessionLoad => if turnActive then .rejectBusy else .dispatchSessionLoad
  | true, true, .sessionPrompt =>
      if !sessionKnown then .rejectUnknownSession
      else if turnActive then .rejectBusy
      else .dispatchPrompt
  | true, true, .sessionCancel => .rejectInvalidRequest
  | true, true, .other => .rejectMethodNotFound

theorem notifications_never_emit_responses (initialized : Bool) (method : Method)
    (sessionKnown turnActive : Bool) :
    admitRequest initialized false method sessionKnown turnActive = .dispatchCancel ∨
      admitRequest initialized false method sessionKnown turnActive = .ignore := by
  cases initialized <;> cases method <;> cases sessionKnown <;> cases turnActive <;>
    simp [admitRequest]

theorem no_session_method_runs_before_initialize (hasId : Bool) (method : Method)
    (sessionKnown turnActive : Bool) (h : method ≠ .initialize) :
    admitRequest false hasId method sessionKnown turnActive = .rejectNotInitialized ∨
      admitRequest false hasId method sessionKnown turnActive = .ignore := by
  cases hasId <;> cases method <;> simp_all [admitRequest]

theorem prompt_requires_known_idle_session (initialized hasId sessionKnown turnActive : Bool)
    (h : admitRequest initialized hasId .sessionPrompt sessionKnown turnActive = .dispatchPrompt) :
    initialized = true ∧ hasId = true ∧ sessionKnown = true ∧ turnActive = false := by
  cases initialized <;> cases hasId <;> cases sessionKnown <;> cases turnActive <;>
    simp_all [admitRequest]

theorem cancel_with_id_never_dispatches (initialized sessionKnown turnActive : Bool) :
    admitRequest initialized true .sessionCancel sessionKnown turnActive ≠ .dispatchCancel := by
  cases initialized <;> simp [admitRequest]

theorem busy_session_refuses_concurrent_prompt (sessionKnown : Bool) :
    admitRequest true true .sessionPrompt sessionKnown true ≠ .dispatchPrompt := by
  cases sessionKnown <;> simp [admitRequest]

/-- Terminal `RequestLifecycleState` observed for a prompt turn. -/
inductive TerminalState where
  | completed
  | interrupted
  | failed
  | dead
  | superseded
  deriving DecidableEq, Repr

/-- Terminal `end_reason` classification on an `AgentRequest` row. -/
inductive TurnEndReason where
  | none
  | turnBudget
  | other
  deriving DecidableEq, Repr

/-- How `session/prompt` settles when the underlying Gents request terminates. -/
inductive PromptOutcome where
  | endTurn
  | maxTurnRequests
  | cancelled
  | error
  deriving DecidableEq, Repr

/-- Maps a terminal Gents request state, `end_reason`, and whether
`session/cancel` was requested to the ACP `PromptResponse` stop reason or a
JSON-RPC error. -/
def turnOutcome (state : TerminalState) (endReason : TurnEndReason)
    (cancelRequested : Bool) : PromptOutcome :=
  if cancelRequested then .cancelled
  else
    match state, endReason with
    | .interrupted, _ => .cancelled
    | _, .turnBudget => .maxTurnRequests
    | .completed, _ | .superseded, _ => .endTurn
    | .failed, _ | .dead, _ => .error

theorem interrupted_always_reports_cancelled (endReason : TurnEndReason) (cancelRequested : Bool) :
    turnOutcome .interrupted endReason cancelRequested = .cancelled := by
  cases cancelRequested <;> cases endReason <;> rfl

theorem requested_cancel_always_reports_cancelled (state : TerminalState)
    (endReason : TurnEndReason) :
    turnOutcome state endReason true = .cancelled := rfl

theorem turn_budget_reports_max_turn_requests (state : TerminalState)
    (h : state ≠ .interrupted) :
    turnOutcome state .turnBudget false = .maxTurnRequests := by
  cases state <;> simp_all [turnOutcome]

theorem uninterrupted_completed_reports_end_turn :
    turnOutcome .completed .none false = .endTurn := rfl

theorem uncancelled_failure_without_budget_reports_error (state : TerminalState)
    (endReason : TurnEndReason)
    (hs : state = .failed ∨ state = .dead) (he : endReason ≠ .turnBudget) :
    turnOutcome state endReason false = .error := by
  cases hs <;> cases endReason <;> simp_all [turnOutcome]

/-- Persisted `ToolCallState` observed on an `AgentToolCall` row. -/
inductive GentsToolStatus where
  | pending
  | running
  | completed
  | failed
  | timedOut
  | cancelled
  | unknown
  deriving DecidableEq, Repr

/-- ACP `ToolCallStatus` wire value. -/
inductive ToolStatus where
  | pending
  | inProgress
  | completed
  | failed
  deriving DecidableEq, Repr

def toolStatus : GentsToolStatus → ToolStatus
  | .pending => .pending
  | .running | .unknown => .inProgress
  | .completed => .completed
  | .failed | .timedOut | .cancelled => .failed

theorem failure_states_map_to_failed (s : GentsToolStatus)
    (h : s = .failed ∨ s = .timedOut ∨ s = .cancelled) :
    toolStatus s = .failed := by
  rcases h with rfl | rfl | rfl <;> rfl

/-- Notification emitted when observing one tool call during a turn. -/
inductive ToolEmission where
  | none
  | create
  | update
  deriving DecidableEq, Repr

/-- First observation of a tool call always emits `tool_call`; later polls emit
`tool_call_update` only when status or output changed. -/
def toolUpdate (seenBefore statusChanged outputChanged : Bool) : ToolEmission :=
  if !seenBefore then .create
  else if statusChanged || outputChanged then .update
  else .none

theorem unseen_tool_always_emits_create_first (statusChanged outputChanged : Bool) :
    toolUpdate false statusChanged outputChanged = .create := rfl

theorem unchanged_seen_tool_emits_nothing :
    toolUpdate true false false = .none := rfl

/-- Append-only delta decision for `agent_message_chunk` and
`agent_thought_chunk`. Once text has been emitted, a non-extending rewrite
(such as `Live` to `Published` Markdown normalization) emits nothing rather
than duplicating already-streamed content. -/
inductive DeltaAction where
  | none
  | emitSuffix
  deriving DecidableEq, Repr

def streamDelta (prefixMatches : Bool) (emittedLen observedLen : Nat) : DeltaAction :=
  if observedLen = 0 then .none
  else if emittedLen = 0 then .emitSuffix
  else if prefixMatches && decide (emittedLen < observedLen) then .emitSuffix
  else .none

/-- Body and thought prefixes belong to one output source. A provider call
is identified by its request, scope, turn and attempt. A terminal message
identifies the same call by its publication or recovery key. A different
source resets both prefixes, while an absent source preserves them. -/
def startsStream (hasSource sameCall : Bool) : Bool := hasSource && !sameCall

theorem next_call_emits_its_whole_answer (n : Nat) :
    streamDelta false (if startsStream true false then 0 else n) (n+1) = .emitSuffix := rfl

theorem empty_observation_emits_nothing (prefixMatches : Bool) (emittedLen : Nat) :
    streamDelta prefixMatches emittedLen 0 = .none := rfl

theorem equal_matching_prefix_emits_nothing (n : Nat) :
    streamDelta true n n = .none := by
  cases n <;> simp [streamDelta]

theorem non_prefix_after_emit_never_duplicates (emittedLen observedLen : Nat)
    (h : 0 < emittedLen) :
    streamDelta false emittedLen observedLen = .none := by
  have hne : emittedLen ≠ 0 := by omega
  by_cases ho : observedLen = 0 <;> simp [streamDelta, hne, ho]

theorem strictly_longer_matching_prefix_emits_suffix (emittedLen observedLen : Nat)
    (h : emittedLen < observedLen) :
    streamDelta true emittedLen observedLen = .emitSuffix := by
  have hne : observedLen ≠ 0 := by omega
  by_cases he : emittedLen = 0 <;> simp [streamDelta, hne, he, h]

/-- Client response to an Agent→Client `session/request_permission` request. -/
inductive PermissionOutcome where
  | selectedOnce
  | selectedAlwaysPath
  | selectedAlwaysFolder
  | selectedAlwaysInvocation
  | selectedDeny
  | selectedUnknown
  | cancelled
  | transportError
  deriving DecidableEq, Repr

/-- Local `plugin_approval::Answer` written to the Gents home approval queue. -/
inductive ApprovalAnswer where
  | once
  | alwaysPath
  | alwaysFolder
  | alwaysInvocation
  | deny
  deriving DecidableEq, Repr

/-- Fail-closed permission bridge: only an option allowed by Gents's own
approval policy may grant access; cancellation, unknown options, unoffered
options, and transport failures always deny. -/
def resolvePermission (outcome : PermissionOutcome) (optionOffered : Bool) : ApprovalAnswer :=
  if !optionOffered then .deny
  else
    match outcome with
    | .selectedOnce => .once
    | .selectedAlwaysPath => .alwaysPath
    | .selectedAlwaysFolder => .alwaysFolder
    | .selectedAlwaysInvocation => .alwaysInvocation
    | .selectedDeny | .selectedUnknown | .cancelled | .transportError => .deny

theorem cancelled_permission_always_denies (optionOffered : Bool) :
    resolvePermission .cancelled optionOffered = .deny := by
  cases optionOffered <;> rfl

theorem transport_error_always_denies (optionOffered : Bool) :
    resolvePermission .transportError optionOffered = .deny := by
  cases optionOffered <;> rfl

theorem unoffered_option_always_denies (outcome : PermissionOutcome) :
    resolvePermission outcome false = .deny := rfl

theorem unknown_option_always_denies (optionOffered : Bool) :
    resolvePermission .selectedUnknown optionOffered = .deny := by
  cases optionOffered <;> rfl

end AcpAdapter
