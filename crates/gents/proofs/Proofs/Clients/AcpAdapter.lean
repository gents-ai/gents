/-! The IDE Agent Client Protocol (ACP) adapter: an editor or IDE drives a
Gents runtime over newline-delimited JSON-RPC 2.0 on stdio using the local
client's enrolled identity. Gents's runtime and ACP policy remain the sole
authorization owners; this model decides protocol lifecycle admission, terminal
stop-reason mapping, tool-call update emission, streaming delta extraction, and
fail-closed permission bridging. -/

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
  deriving DecidableEq, Repr

/-- Method admission over connection readiness, session presence, and whether
that session currently has an active prompt turn. Notifications (`sessionCancel`)
never produce a JSON-RPC error response. -/
def admitRequest (initialized : Bool) (method : Method)
    (sessionKnown turnActive : Bool) : RequestAction :=
  match initialized, method with
  | false, .initialize => .dispatchInitialize
  | false, .sessionCancel => .ignore
  | false, _ => .rejectNotInitialized
  | true, .initialize => .rejectAlreadyInitialized
  | true, .sessionNew => .dispatchSessionNew
  | true, .sessionLoad => if turnActive then .rejectBusy else .dispatchSessionLoad
  | true, .sessionPrompt =>
      if !sessionKnown then .rejectUnknownSession
      else if turnActive then .rejectBusy
      else .dispatchPrompt
  | true, .sessionCancel =>
      if sessionKnown && turnActive then .dispatchCancel else .ignore
  | true, .other => .rejectMethodNotFound

theorem no_session_method_runs_before_initialize (method : Method)
    (sessionKnown turnActive : Bool) (h : method ≠ .initialize) :
    admitRequest false method sessionKnown turnActive = .rejectNotInitialized ∨
      admitRequest false method sessionKnown turnActive = .ignore := by
  cases method <;> simp_all [admitRequest]

theorem prompt_requires_known_idle_session (initialized sessionKnown turnActive : Bool)
    (h : admitRequest initialized .sessionPrompt sessionKnown turnActive = .dispatchPrompt) :
    initialized = true ∧ sessionKnown = true ∧ turnActive = false := by
  cases initialized <;> cases sessionKnown <;> cases turnActive <;> simp_all [admitRequest]

theorem cancel_never_rejects (initialized sessionKnown turnActive : Bool) :
    admitRequest initialized .sessionCancel sessionKnown turnActive = .dispatchCancel ∨
      admitRequest initialized .sessionCancel sessionKnown turnActive = .ignore := by
  cases initialized <;> cases sessionKnown <;> cases turnActive <;> simp [admitRequest]

theorem busy_session_refuses_concurrent_prompt (sessionKnown : Bool) :
    admitRequest true .sessionPrompt sessionKnown true ≠ .dispatchPrompt := by
  cases sessionKnown <;> simp [admitRequest]

/-- Terminal `RequestLifecycleState` observed for a prompt turn. -/
inductive TerminalState where
  | completed
  | interrupted
  | failed
  | dead
  | superseded
  deriving DecidableEq, Repr

/-- How `session/prompt` settles when the underlying Gents request terminates. -/
inductive PromptOutcome where
  | endTurn
  | cancelled
  | error
  deriving DecidableEq, Repr

/-- Maps a terminal Gents request state and whether `session/cancel` was
requested to the ACP `PromptResponse` stop reason or a JSON-RPC error. -/
def turnOutcome (state : TerminalState) (cancelRequested : Bool) : PromptOutcome :=
  if cancelRequested then .cancelled
  else
    match state with
    | .interrupted => .cancelled
    | .completed | .superseded => .endTurn
    | .failed | .dead => .error

theorem interrupted_always_reports_cancelled (cancelRequested : Bool) :
    turnOutcome .interrupted cancelRequested = .cancelled := by
  cases cancelRequested <;> rfl

theorem requested_cancel_always_reports_cancelled (state : TerminalState) :
    turnOutcome state true = .cancelled := rfl

theorem uninterrupted_completed_reports_end_turn :
    turnOutcome .completed false = .endTurn := rfl

theorem uncancelled_failure_reports_error (state : TerminalState)
    (h : state = .failed ∨ state = .dead) :
    turnOutcome state false = .error := by
  cases h <;> simp_all [turnOutcome]

/-- Tool-call status observed on an `AgentToolCall` row. -/
inductive GentsToolStatus where
  | pending
  | running
  | completed
  | error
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
  | .running => .inProgress
  | .completed => .completed
  | .error | .cancelled => .failed
  | .unknown => .inProgress

theorem error_and_cancelled_map_to_failed (s : GentsToolStatus)
    (h : s = .error ∨ s = .cancelled) :
    toolStatus s = .failed := by
  cases h <;> simp_all [toolStatus]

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

/-- How an incremental text stream (`agent_message_chunk` or
`agent_thought_chunk`) advances from `emittedLen` to `observedLen`. -/
inductive DeltaAction where
  | none
  | emitSuffix
  | resetAndEmit
  deriving DecidableEq, Repr

def streamDelta (prefixMatches : Bool) (emittedLen observedLen : Nat) : DeltaAction :=
  if observedLen = 0 then .none
  else if prefixMatches then
    if emittedLen < observedLen then .emitSuffix else .none
  else .resetAndEmit

theorem empty_observation_emits_nothing (prefixMatches : Bool) (emittedLen : Nat) :
    streamDelta prefixMatches emittedLen 0 = .none := rfl

theorem equal_matching_prefix_emits_nothing (n : Nat) :
    streamDelta true n n = .none := by
  unfold streamDelta
  split <;> simp

theorem strictly_longer_matching_prefix_emits_suffix (emittedLen observedLen : Nat)
    (h : emittedLen < observedLen) :
    streamDelta true emittedLen observedLen = .emitSuffix := by
  have hne : observedLen ≠ 0 := by omega
  simp [streamDelta, hne, h]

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

/-- Fail-closed permission bridge: only an option offered by Gents's own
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
