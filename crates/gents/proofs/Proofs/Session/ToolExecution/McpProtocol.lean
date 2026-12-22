import Proofs.Session.ToolExecution.State
import Proofs.Session.ToolExecution.McpRetry

/-!
Protocol-version negotiation, client era detection, `tools/call` wire
response handling, and SEP-2663 `io.modelcontextprotocol/tasks` lifecycle
mapping onto native `ToolCallState` for Streamable HTTP MCP under revision
`2026-07-28`.

Scope notes:
- Out-of-band / notification-driven `input_required` tasks keep the native
  `AgentToolCall` non-terminal (`.running`) and file one open core `Question`
  (its prompt is the `statusMessage`, or the `inputRequests` keys) to the
  person behind the request. The answer reaches the asking Agent as a new
  turn, not the task: interactive client-submitted `tasks/update`
  elicitation replies are not yet wired. New text withdraws the open
  `Question` and files another; leaving `input_required` withdraws it.
- Task polling lives in the native `BackgroundExecutionRegistry` without adding
  a durable `mcp_task_id` column on `AgentToolCall`; after a process crash,
  native background recovery settles the row and withdraws its open
  `Question`. A core `Question` carries no deadline, so withdrawal, not
  expiry, closes it.
-/

namespace ToolExecution
namespace McpProtocol

/-- Wire variant decoded from a `tools/call` JSON-RPC result under MCP `2026-07-28`. -/
inductive CallResponseKind where
  /-- Final `CallToolResult` (`resultType: "complete"`, or omitted by a pre-`2026-07-28` server). -/
  | complete
  /-- Multi Round-Trip Request interim result (`resultType: "input_required"`). -/
  | inputRequired
  /-- Tasks extension handle (`resultType: "task"`, `CreateTaskResult`). -/
  | task
  deriving DecidableEq, Repr

/-- Pure handling decision for a decoded `tools/call` wire response. -/
inductive CallResponseAction where
  | deliverResult
  | rejectInputRequiredUnsupported
  | rejectUnsolicitedTask
  | handleTask
  deriving DecidableEq, Repr

/-- Decide how to handle a decoded `tools/call` response given whether the
connection advertised `io.modelcontextprotocol/tasks` (`2026-07-28` modern
connections advertise it; legacy connections do not and fail closed on an
unsolicited task). -/
def decideMcpCallResponse
    (tasksAdvertised : Bool)
    (response : CallResponseKind) : CallResponseAction :=
  match response with
  | .complete => .deliverResult
  | .inputRequired => .rejectInputRequiredUnsupported
  | .task => if tasksAdvertised then .handleTask else .rejectUnsolicitedTask

theorem complete_response_always_delivered (tasksAdvertised : Bool) :
    decideMcpCallResponse tasksAdvertised .complete = .deliverResult := rfl

theorem input_required_rejected_fail_closed (tasksAdvertised : Bool) :
    decideMcpCallResponse tasksAdvertised .inputRequired = .rejectInputRequiredUnsupported := rfl

theorem unsolicited_task_rejected :
    decideMcpCallResponse false .task = .rejectUnsolicitedTask := rfl

theorem advertised_task_handled :
    decideMcpCallResponse true .task = .handleTask := rfl

theorem non_complete_never_delivered
    (tasksAdvertised : Bool)
    (response : CallResponseKind)
    (h_ne : response ≠ .complete) :
    decideMcpCallResponse tasksAdvertised response ≠ .deliverResult := by
  cases response <;> cases tasksAdvertised <;> simp [decideMcpCallResponse] at h_ne ⊢

/-- SEP-2663 task status carried by `CreateTaskResult`, `GetTaskResult`, and
`CancelTaskResult`. -/
inductive McpTaskStatus where
  | working
  | inputRequired
  | completed
  | failed
  | cancelled
  deriving DecidableEq, Repr

/-- Projection of an MCP task status onto Gents's six-state native
`ToolCallState`. Both `working` and `input_required` remain non-terminal
`.running` on the native `AgentToolCall` row; no new `ToolCallState` variant is
introduced. -/
def mcpTaskStatusToToolCallState : McpTaskStatus → ToolCallState
  | .working => .running
  | .inputRequired => .running
  | .completed => .completed
  | .failed => .failed
  | .cancelled => .cancelled

theorem input_required_maps_to_running :
    mcpTaskStatusToToolCallState .inputRequired = .running := rfl

theorem working_is_non_terminal :
    ¬ HasTerminal.isTerminal (mcpTaskStatusToToolCallState .working) := by
  simp [mcpTaskStatusToToolCallState, HasTerminal.isTerminal]

theorem input_required_is_non_terminal :
    ¬ HasTerminal.isTerminal (mcpTaskStatusToToolCallState .inputRequired) := by
  simp [mcpTaskStatusToToolCallState, HasTerminal.isTerminal]

theorem input_required_tool_call_is_cancellable
    (ctx : ToolCallContext)
    (h_state : ctx.state = mcpTaskStatusToToolCallState .inputRequired) :
    ctx.cancellable := by
  exact Or.inr h_state

theorem terminal_task_status_maps_to_terminal_tool_state
    (status : McpTaskStatus)
    (h_term : status = .completed ∨ status = .failed ∨ status = .cancelled) :
    HasTerminal.isTerminal (mcpTaskStatusToToolCallState status) := by
  rcases h_term with rfl | rfl | rfl <;>
    simp [mcpTaskStatusToToolCallState, HasTerminal.isTerminal]

/-- Initial handling of a `CreateTaskResult` once `decideMcpCallResponse`
admits `.handleTask`. Already-terminal creations settle inline without
promoting the `AgentToolCall` to background polling. An already-cancelled
synchronous `CreateTaskResult` settles as an inline tool failure
(`.settleInlineFailed`) rather than aborting the caller's foreground
`AgentRequest` turn; once a task is running in the background, a subsequent
remote or operator cancellation settles `.cancelled` via
`mcpTaskStatusToToolCallState`. -/
inductive McpTaskCreationAction where
  | runInBackground
  | runInBackgroundWithAttention
  | settleInlineCompleted
  | settleInlineFailed
  deriving DecidableEq, Repr

def decideMcpTaskCreation (status : McpTaskStatus) : McpTaskCreationAction :=
  match status with
  | .working => .runInBackground
  | .inputRequired => .runInBackgroundWithAttention
  | .completed => .settleInlineCompleted
  | .failed => .settleInlineFailed
  | .cancelled => .settleInlineFailed

theorem terminal_creation_never_runs_in_background
    (status : McpTaskStatus)
    (h_term : status = .completed ∨ status = .failed ∨ status = .cancelled) :
    decideMcpTaskCreation status ≠ .runInBackground ∧
    decideMcpTaskCreation status ≠ .runInBackgroundWithAttention := by
  rcases h_term with rfl | rfl | rfl <;> simp [decideMcpTaskCreation]

/-- Outcome observed by one poll iteration of a backgrounded MCP task. -/
inductive McpTaskPollObservation where
  | working
  | inputRequired
  | completed
  | failed
  | cancelled
  | pollTransientFailure
  | pollFatalFailure
  deriving DecidableEq, Repr

/-- Pure next-step decision for a backgrounded MCP task owned by a native
`AgentToolCall` row and an optional open core `Question` asking for its input. -/
inductive McpTaskPollAction where
  | continuePolling
  | openOrUpdateAttentionAndPoll
  | closeAttentionAndPoll
  | settleCompleted
  | settleFailed
  | settleCancelled
  | cancelRemoteAndSettleFailed
  | cancelRemoteAndSettleCancelled
  | cancelRemoteAndSettleTimedOut
  deriving DecidableEq, Repr

def decideMcpTaskPollStep
    (localCancelled : Bool)
    (deadlineExceeded : Bool)
    (observation : McpTaskPollObservation)
    (attentionOpen : Bool)
    (failureBudgetExhausted : Bool) : McpTaskPollAction :=
  if localCancelled then
    .cancelRemoteAndSettleCancelled
  else if deadlineExceeded then
    .cancelRemoteAndSettleTimedOut
  else
    match observation with
    | .completed => .settleCompleted
    | .failed => .settleFailed
    | .cancelled => .settleCancelled
    | .pollFatalFailure => .cancelRemoteAndSettleFailed
    | .pollTransientFailure =>
        if failureBudgetExhausted then .cancelRemoteAndSettleFailed else .continuePolling
    | .inputRequired => .openOrUpdateAttentionAndPoll
    | .working =>
        if attentionOpen then .closeAttentionAndPoll else .continuePolling

/-- Classify a `tasks/get` poll failure into a transient or fatal poll
observation. Single-attempt transport eviction remains governed by
`McpRetry.decideMcpTaskOperationRetry` (`transportDropped` only), while the
outer poll loop tolerates transient transport, connect, and single-poll timeout
glitches up to `maxConsecutivePollFailures`. -/
def classifyPollFailure : McpRetry.CallFailure → McpTaskPollObservation
  | .transportDropped => .pollTransientFailure
  | .timedOut => .pollTransientFailure
  | .connectFailed => .pollTransientFailure
  | .authRefused => .pollFatalFailure
  | .protocolOrToolError => .pollFatalFailure
  | .cancelled => .pollFatalFailure

/-- Map a fatal or budget-exhausted `tasks/get` failure onto Gents's native
`FailureClass`. -/
def pollFailureToFailureClass : McpRetry.CallFailure → FailureClass
  | .transportDropped => .transport
  | .connectFailed => .transport
  | .authRefused => .policyDenied
  | .timedOut => .external
  | .protocolOrToolError => .external
  | .cancelled => .external

theorem auth_refusal_poll_is_fatal :
    classifyPollFailure .authRefused = .pollFatalFailure := rfl

theorem protocol_error_poll_is_fatal :
    classifyPollFailure .protocolOrToolError = .pollFatalFailure := rfl

theorem local_cancel_always_cancels_remote
    (deadlineExceeded : Bool)
    (observation : McpTaskPollObservation)
    (attentionOpen : Bool)
    (failureBudgetExhausted : Bool) :
    decideMcpTaskPollStep true deadlineExceeded observation attentionOpen failureBudgetExhausted =
      .cancelRemoteAndSettleCancelled := rfl

theorem deadline_exceeded_cancels_remote_and_times_out
    (observation : McpTaskPollObservation)
    (attentionOpen : Bool)
    (failureBudgetExhausted : Bool) :
    decideMcpTaskPollStep false true observation attentionOpen failureBudgetExhausted =
      .cancelRemoteAndSettleTimedOut := rfl

theorem leaving_input_required_for_working_closes_attention
    (failureBudgetExhausted : Bool) :
    decideMcpTaskPollStep false false .working true failureBudgetExhausted =
      .closeAttentionAndPoll := rfl

theorem input_required_opens_or_updates_attention
    (attentionOpen : Bool)
    (failureBudgetExhausted : Bool) :
    decideMcpTaskPollStep false false .inputRequired attentionOpen failureBudgetExhausted =
      .openOrUpdateAttentionAndPoll := rfl

theorem exhausted_poll_failures_cancel_remote_and_settle_failed
    (attentionOpen : Bool) :
    decideMcpTaskPollStep false false .pollTransientFailure attentionOpen true =
      .cancelRemoteAndSettleFailed := rfl

theorem fatal_poll_failure_cancels_remote_and_settles_failed
    (attentionOpen failureBudgetExhausted : Bool) :
    decideMcpTaskPollStep false false .pollFatalFailure attentionOpen failureBudgetExhausted =
      .cancelRemoteAndSettleFailed := rfl

theorem terminal_observations_always_settle
    (localCancelled deadlineExceeded attentionOpen failureBudgetExhausted : Bool)
    (observation : McpTaskPollObservation)
    (h_term : observation = .completed ∨ observation = .failed ∨
              observation = .cancelled ∨ observation = .pollFatalFailure) :
    decideMcpTaskPollStep localCancelled deadlineExceeded observation attentionOpen
        failureBudgetExhausted ≠ .continuePolling ∧
    decideMcpTaskPollStep localCancelled deadlineExceeded observation attentionOpen
        failureBudgetExhausted ≠ .openOrUpdateAttentionAndPoll ∧
    decideMcpTaskPollStep localCancelled deadlineExceeded observation attentionOpen
        failureBudgetExhausted ≠ .closeAttentionAndPoll := by
  cases localCancelled <;> cases deadlineExceeded <;>
    rcases h_term with rfl | rfl | rfl | rfl <;>
    simp [decideMcpTaskPollStep]

def defaultPollIntervalMs : Nat := 1000
def minPollIntervalMs : Nat := 100
def maxPollIntervalMs : Nat := 30000
def maxConsecutivePollFailures : Nat := 5

/-- Clamp a server-advertised `pollIntervalMs` into `[minPollIntervalMs, maxPollIntervalMs]`,
falling back to `defaultPollIntervalMs` when omitted. -/
def clampPollIntervalMs (serverPollMs : Option Nat) : Nat :=
  let raw := serverPollMs.getD defaultPollIntervalMs
  max minPollIntervalMs (min raw maxPollIntervalMs)

theorem clampPollIntervalMs_ge_min (serverPollMs : Option Nat) :
    minPollIntervalMs ≤ clampPollIntervalMs serverPollMs := by
  unfold clampPollIntervalMs
  exact Nat.le_max_left _ _

theorem clampPollIntervalMs_le_max (serverPollMs : Option Nat) :
    clampPollIntervalMs serverPollMs ≤ maxPollIntervalMs := by
  unfold clampPollIntervalMs
  exact Nat.max_le.mpr ⟨by decide, Nat.min_le_right _ _⟩

theorem clampPollIntervalMs_none :
    clampPollIntervalMs none = defaultPollIntervalMs := rfl

/-- Effective lifetime in milliseconds for a backgrounded MCP task: bounded above
by Gents's configured `backgroundLifetimeMs`, and tightened to `taskTtlMs` when
the server advertises a positive TTL shorter than the background lifetime. -/
def effectiveTaskLifetimeMs (backgroundLifetimeMs : Nat) (taskTtlMs : Option Nat) : Nat :=
  match taskTtlMs with
  | some ttl => if ttl > 0 then min backgroundLifetimeMs ttl else backgroundLifetimeMs
  | none => backgroundLifetimeMs

theorem effectiveTaskLifetimeMs_le_background
    (backgroundLifetimeMs : Nat)
    (taskTtlMs : Option Nat) :
    effectiveTaskLifetimeMs backgroundLifetimeMs taskTtlMs ≤ backgroundLifetimeMs := by
  cases taskTtlMs with
  | none => exact Nat.le_refl _
  | some ttl =>
      dsimp only [effectiveTaskLifetimeMs]
      split
      · exact Nat.min_le_left _ _
      · exact Nat.le_refl _

theorem effectiveTaskLifetimeMs_le_positive_ttl
    (backgroundLifetimeMs ttl : Nat)
    (h_pos : ttl > 0) :
    effectiveTaskLifetimeMs backgroundLifetimeMs (some ttl) ≤ ttl := by
  simp [effectiveTaskLifetimeMs, h_pos, Nat.min_le_right]

theorem effectiveTaskLifetimeMs_none (backgroundLifetimeMs : Nat) :
    effectiveTaskLifetimeMs backgroundLifetimeMs none = backgroundLifetimeMs := rfl

/-- Legacy MCP protocol revisions negotiated through `initialize`.

Per MCP `2026-07-28` versioning rules, `initialize` selects legacy
session-based semantics (`2025-11-25` and earlier) and never negotiates
`2026-07-28`. -/
inductive LegacyProtocolVersion where
  | v2025_11_25
  | v2025_06_18
  | v2025_03_26
  deriving DecidableEq, Repr

/-- Protocol version requested by a client on an `initialize` RPC. -/
inductive RequestedProtocolVersion where
  | v2026_07_28
  | v2025_11_25
  | v2025_06_18
  | v2025_03_26
  | other
  deriving DecidableEq, Repr

/-- Server version selection for an `initialize` handshake: honors a supported
legacy revision and falls back to the highest legacy revision (`2025-11-25`)
for any other requested value. -/
def negotiateLegacyInitializeVersion
    (requested : RequestedProtocolVersion) : LegacyProtocolVersion :=
  match requested with
  | .v2025_11_25 => .v2025_11_25
  | .v2025_06_18 => .v2025_06_18
  | .v2025_03_26 => .v2025_03_26
  | .v2026_07_28 => .v2025_11_25
  | .other => .v2025_11_25

theorem initialize_modern_request_falls_back_to_latest_legacy :
    negotiateLegacyInitializeVersion .v2026_07_28 = .v2025_11_25 := rfl

theorem initialize_unknown_request_falls_back_to_latest_legacy :
    negotiateLegacyInitializeVersion .other = .v2025_11_25 := rfl

/-- Observed outcome of a dual-era client's opening modern `2026-07-28`
`server/discover` probe over Streamable HTTP. -/
inductive ModernProbeOutcome where
  /-- `200 OK` with a valid `DiscoverResult` advertising `2026-07-28`. -/
  | discoveredModern
  /-- `200 OK` with a valid `DiscoverResult` advertising only legacy versions. -/
  | discoveredLegacyOnly
  /-- `200 OK` with a valid `DiscoverResult` advertising no supported version. -/
  | discoveredIncompatible
  /-- `400 Bad Request` carrying a recognized modern JSON-RPC error
  (`-32020`, `-32021`, or `-32022`). -/
  | modernProtocolError
  /-- HTTP `401`/`403` authorization challenge. -/
  | authRefused
  /-- HTTP `400`/`404`/`405` without a recognized modern JSON-RPC error, or a
  legacy `200 OK` non-`DiscoverResult` / JSON-RPC error response. -/
  | nonModernRejection
  /-- Network, timeout, or `5xx` server failure. -/
  | transportOrServerFailure
  deriving DecidableEq, Repr

/-- Action taken by a dual-era client after probing `server/discover`. -/
inductive ClientEraDecision where
  | useModern
  | fallbackToLegacyInitialize
  | failAuthRefused
  | failProtocol
  | failTransport
  deriving DecidableEq, Repr

/-- Pure dual-era Streamable HTTP client era-detection decision per MCP
`2026-07-28` versioning and backward-compatibility rules. -/
def decideClientEra (outcome : ModernProbeOutcome) : ClientEraDecision :=
  match outcome with
  | .discoveredModern => .useModern
  | .discoveredLegacyOnly => .fallbackToLegacyInitialize
  | .discoveredIncompatible => .failProtocol
  | .modernProtocolError => .failProtocol
  | .authRefused => .failAuthRefused
  | .nonModernRejection => .fallbackToLegacyInitialize
  | .transportOrServerFailure => .failTransport

theorem modern_error_never_falls_back :
    decideClientEra .modernProtocolError = .failProtocol := rfl

theorem auth_refusal_never_falls_back :
    decideClientEra .authRefused = .failAuthRefused := rfl

theorem legacy_only_discover_falls_back_to_initialize :
    decideClientEra .discoveredLegacyOnly = .fallbackToLegacyInitialize := rfl

theorem transport_failure_never_falls_back :
    decideClientEra .transportOrServerFailure = .failTransport := rfl

end McpProtocol
end ToolExecution
