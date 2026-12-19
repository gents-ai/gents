import Proofs.Conformance.Contracts.Json.Helpers
import Proofs.Conformance.Family
import Proofs.Conformance.Functions.Tools
import Proofs.Conformance.Functions.ToolCalls
import Proofs.Conformance.ContractCases
import Proofs.Session.ToolExecution
import Proofs.Session.ManagedExec.Composed
import Proofs.Session.ToolExecution.NativeFilesystemBoundary
import Proofs.Tools.MCPHealth.Executable
import Proofs.Runtime.BackendHealth.Executable
import Proofs.Conformance.Functions.Runtime

namespace Conformance.Contracts

open Conformance.ContractCases

deriving instance Lean.ToJson for NativeFilesystemBoundaryInput

structure NativeFilesystemBoundaryOutput where
  terminal : String
  queueAdvancesBeforeBlockerReturns : Bool
  deriving Lean.ToJson

/-- Each native filesystem tool driven past its request deadline while one
poll in its runner is blocked. -/
@[conformance_family]
def nativeFilesystemBoundary :
    Family NativeFilesystemBoundaryInput NativeFilesystemBoundaryOutput where
  inputs := nativeFilesystemBoundaryCases
  model := fun i =>
    { terminal := (ToolExecution.NativeFilesystemBoundary.terminal i.innerPollBlocks
        i.requestDeadlineMs i.blockerMs).toDefraDB
    , queueAdvancesBeforeBlockerReturns :=
        ToolExecution.NativeFilesystemBoundary.queueAdvancesBeforeBlockerReturns
          i.innerPollBlocks i.requestDeadlineMs i.blockerMs }

def managedExecLivenessRequest : RequestContext :=
  { state := .processing, origin := .interactive, backend := ⟨"managed-exec"⟩
  , admission := .executing, deadline := 1, claimTime := 0, currentTime := 2
  , retryCount := 0, maxRetries := 0, messageSeq := 0, persistence := .committed }

/-- A command started before the request deadline (1) and observed after it
(2), so only a `deadlineElapsed` trigger finds the deadline passed. -/
def managedExecLivenessPre (execState toolState : String) : ManagedExec.ManagedExecComposedState :=
  { request := managedExecLivenessRequest
  , tool := { callId := 0, requestId := 0
            , state := (ToolExecution.ToolCallState.fromDefraDB? toolState).getD .pending
            , operation := .nativeCommand, deadline := 1, currentTime := 2
            , persistence := .committed }
  , exec := { state := (ManagedExecState.fromDefraDB? execState).getD .pendingSpawn
            , deadline := 1, now := 2 }
  , now := 2 }

deriving instance Lean.ToJson for ManagedExec.Trigger, ManagedExecLivenessInput

def managedExecLivenessPost (i : ManagedExecLivenessInput) :
    ManagedExec.ManagedExecComposedState :=
  let pre := managedExecLivenessPre i.preExecState i.preToolState
  (ManagedExec.composedStep? pre i.trigger).getD pre

structure ManagedExecLivenessExecOutput where
  execState : String
  killSignalRequired : Bool
  deriving Lean.ToJson

/-- The managed command's own state after the trigger, and whether stopping
it needed a signal to its process tree. -/
@[conformance_family]
def managedExecLivenessExec : Family ManagedExecLivenessInput ManagedExecLivenessExecOutput where
  inputs := managedExecLivenessCases
  model := fun i =>
    let post := managedExecLivenessPost i
    { execState := post.exec.state.toDefraDB
    , killSignalRequired := post.exec.state == .killSignaled }

structure ManagedExecLivenessToolOutput where
  toolState : String
  deriving Lean.ToJson

/-- The tool call's terminal after the trigger. -/
@[conformance_family]
def managedExecLivenessTool : Family ManagedExecLivenessInput ManagedExecLivenessToolOutput where
  inputs := managedExecLivenessCases
  model := fun i => { toolState := (managedExecLivenessPost i).tool.state.toDefraDB }

deriving instance Lean.ToJson for ToolExecution.SchemaStatus, ToolExecution.ToolOperation,
  ToolExecution.RetryDisposition

structure ToolPreflightInput where
  name : String
  health : ToolExecution.Health
  schemaStatus : ToolExecution.SchemaStatus
  deriving Lean.ToJson

structure ToolPreflightOutput where
  decision : String
  failureClass : Option String
  deriving Lean.ToJson

def toolPreflightOf (i : ToolPreflightInput) : ToolPreflightOutput :=
  let decision := ToolExecution.preflight i.health i.schemaStatus
  { decision := decision.toContract
  , failureClass := decision.failureClass.map ToolExecution.FailureClass.toDefraDB }

def toolPreflightInputs : List ToolPreflightInput :=
  ToolExecution.preflightCases.map fun c =>
    { name := c.name, health := c.health, schemaStatus := c.schema }

@[conformance_family]
def toolPreflight : Family ToolPreflightInput ToolPreflightOutput where
  inputs := toolPreflightInputs
  model := toolPreflightOf

/-- Discovery validates no arguments: only its unchecked-schema cases have a
discovery counterpart, where dispatch is the endpoint contact and discovery
reports no failure class. -/
@[conformance_family]
def toolPreflightDiscover : Family ToolPreflightInput String where
  inputs := toolPreflightInputs.filter fun i => i.schemaStatus == .unchecked
  model := fun i => (ToolExecution.preflight i.health i.schemaStatus).toContract

structure ToolRetryInput where
  name : String
  operation : ToolExecution.ToolOperation
  deriving Lean.ToJson

def toolRetryInputs (operation : ToolExecution.ToolOperation) : List ToolRetryInput :=
  (ToolExecution.retryCases.filter (·.operation == operation)).map fun c =>
    { name := c.name, operation := c.operation }

/-- The MCP pool's `list_tools` path. -/
@[conformance_family]
def toolRetryListTools : Family ToolRetryInput ToolExecution.RetryDisposition where
  inputs := toolRetryInputs .mcpListTools
  model := fun i => ToolExecution.retryDisposition i.operation

/-- The MCP pool's `call_tool` path without per-tool retry metadata. -/
@[conformance_family]
def toolRetryCall : Family ToolRetryInput ToolExecution.RetryDisposition where
  inputs := toolRetryInputs .mcpCall
  model := fun i => ToolExecution.retryDisposition i.operation

deriving instance Lean.ToJson for ToolExecution.FailureClass, ToolExecution.McpRetry.HintValue,
  ToolExecution.McpRetry.RetryMetadata, ToolExecution.McpRetry.CallFailure,
  ToolExecution.McpRetry.McpCallRetryDecision, ToolExecution.McpRetry.CallPhase,
  ToolExecution.McpRetry.McpTaskOperation,
  ToolExecution.McpProtocol.CallResponseKind, ToolExecution.McpProtocol.CallResponseAction,
  ToolExecution.McpProtocol.McpTaskStatus, ToolExecution.McpProtocol.McpTaskCreationAction,
  ToolExecution.McpProtocol.McpTaskPollObservation, ToolExecution.McpProtocol.McpTaskPollAction,
  ToolExecution.McpProtocol.LegacyProtocolVersion,
  ToolExecution.McpProtocol.RequestedProtocolVersion,
  ToolExecution.McpProtocol.ModernProbeOutcome, ToolExecution.McpProtocol.ClientEraDecision

attribute [conformance_function] ToolExecution.McpRetry.classifyAnnotations
attribute [conformance_function] ToolExecution.McpRetry.decideMcpCallRetryStep
attribute [conformance_function] ToolExecution.McpRetry.decideMcpTaskOperationRetry
attribute [conformance_function] ToolExecution.McpProtocol.decideMcpCallResponse
attribute [conformance_function] ToolExecution.McpProtocol.mcpTaskStatusToToolCallState
attribute [conformance_function] ToolExecution.McpProtocol.decideMcpTaskCreation
attribute [conformance_function] ToolExecution.McpProtocol.decideMcpTaskPollStep
attribute [conformance_function] ToolExecution.McpProtocol.classifyPollFailure
attribute [conformance_function] ToolExecution.McpProtocol.pollFailureToFailureClass
attribute [conformance_function] ToolExecution.McpProtocol.negotiateLegacyInitializeVersion
attribute [conformance_function] ToolExecution.McpProtocol.decideClientEra

structure McpTaskPollIntervalInput where
  name : String
  serverPollMs : Option Nat
  deriving Lean.ToJson

def mcpTaskPollIntervalInputs : List McpTaskPollIntervalInput :=
  [ { name := "default_when_omitted", serverPollMs := none }
  , { name := "zero_clamped_to_min", serverPollMs := some 0 }
  , { name := "below_min_clamped", serverPollMs := some 50 }
  , { name := "exact_min", serverPollMs := some ToolExecution.McpProtocol.minPollIntervalMs }
  , { name := "nominal_one_second", serverPollMs := some 1000 }
  , { name := "exact_max", serverPollMs := some ToolExecution.McpProtocol.maxPollIntervalMs }
  , { name := "above_max_clamped", serverPollMs := some 120000 }
  ]

@[conformance_family]
def mcpTaskPollInterval : Family McpTaskPollIntervalInput Nat where
  inputs := mcpTaskPollIntervalInputs
  model := fun i => ToolExecution.McpProtocol.clampPollIntervalMs i.serverPollMs

structure McpTaskEffectiveLifetimeInput where
  name : String
  backgroundLifetimeMs : Nat
  taskTtlMs : Option Nat
  deriving Lean.ToJson

def mcpTaskEffectiveLifetimeInputs : List McpTaskEffectiveLifetimeInput :=
  [ { name := "unlimited_ttl_keeps_background", backgroundLifetimeMs := 300000, taskTtlMs := none }
  , { name := "zero_ttl_keeps_background", backgroundLifetimeMs := 300000, taskTtlMs := some 0 }
  , { name := "shorter_ttl_tightens_deadline", backgroundLifetimeMs := 300000, taskTtlMs := some 45000 }
  , { name := "equal_ttl_matches_background", backgroundLifetimeMs := 300000, taskTtlMs := some 300000 }
  , { name := "longer_ttl_capped_by_background", backgroundLifetimeMs := 300000, taskTtlMs := some 900000 }
  ]

@[conformance_family]
def mcpTaskEffectiveLifetime : Family McpTaskEffectiveLifetimeInput Nat where
  inputs := mcpTaskEffectiveLifetimeInputs
  model := fun i =>
    ToolExecution.McpProtocol.effectiveTaskLifetimeMs i.backgroundLifetimeMs i.taskTtlMs

structure McpCallRetryInput where
  name : String
  metadata : ToolExecution.McpRetry.RetryMetadata
  failure : ToolExecution.McpRetry.CallFailure
  maxRetries : Nat
  deriving Lean.ToJson

structure McpCallRetryOutput where
  firstDecision : ToolExecution.McpRetry.McpCallRetryDecision
  retriesPerformed : Nat
  evictedConnection : Bool
  deriving Lean.ToJson

def mcpCallRetryBudgets : List Nat :=
  [ 0, 1, 2, 4 ]

def mcpCallRetryInputs : List McpCallRetryInput :=
  ToolExecution.McpRetry.RetryMetadata.all.flatMap fun metadata =>
    ToolExecution.McpRetry.CallFailure.all.flatMap fun failure =>
      mcpCallRetryBudgets.map fun maxRetries =>
        { name := "mcp_call_retry_" ++ metadata.toContract ++ "_" ++ failure.toContract ++
            "_budget_" ++ toString maxRetries
        , metadata := metadata
        , failure := failure
        , maxRetries := maxRetries
        }

/-- Metadata-, failure-, and budget-gated MCP `call_tool` retry execution. -/
@[conformance_family]
def mcpCallRetry : Family McpCallRetryInput McpCallRetryOutput where
  inputs := mcpCallRetryInputs
  model := fun i =>
    { firstDecision := ToolExecution.McpRetry.decideMcpCallRetry i.metadata i.failure 0 i.maxRetries
    , retriesPerformed := ToolExecution.McpRetry.runRetries i.metadata i.failure i.maxRetries
    , evictedConnection := ToolExecution.McpRetry.evictsConnection i.metadata i.failure i.maxRetries
    }

structure McpHealthInput where
  name : String
  startState : Proofs.MCPHealth.HealthState
  startCount : Nat
  event : String
  thresholdK : Nat
  deriving Lean.ToJson

structure McpHealthOutput where
  nextState : Option Proofs.MCPHealth.HealthState
  nextCount : Option Nat
  rustProjection : Option ToolExecution.Health
  deriving Lean.ToJson

def mcpHealthStep (i : McpHealthInput) : McpHealthOutput :=
  let next := if h : i.thresholdK ≥ 1 then
      (Proofs.MCPHealth.Event.all.find? (·.toDefraDB == i.event)).bind fun e =>
        Proofs.MCPHealth.step? { state := i.startState, failureCount := i.startCount } e
          (Proofs.MCPHealth.Threshold.ofNat i.thresholdK h)
    else none
  { nextState := next.map (·.state)
  , nextCount := next.map (·.failureCount)
  , rustProjection := next.map fun sm => Proofs.MCPHealth.healthProjection sm.state }

@[conformance_family]
def mcpHealthTransition : Family McpHealthInput McpHealthOutput where
  inputs := Proofs.MCPHealth.transitionCases.map fun c =>
    { name := c.name, startState := c.startState, startCount := c.startCount
      event := c.event.toDefraDB, thresholdK := c.thresholdK }
  model := mcpHealthStep

structure McpHealthViewInput where
  name : String
  nextState : Proofs.MCPHealth.HealthState
  nextCount : Nat
  thresholdK : Nat
  deriving Lean.ToJson

/-- The operator view projects only a surviving service model: a removed
service has no row. -/
@[conformance_family]
def mcpHealthView : Family McpHealthViewInput ToolExecution.Health where
  inputs := Proofs.MCPHealth.transitionCases.filterMap fun c =>
    match c.nextState, c.nextCount with
    | some s, some n => some { name := c.name, nextState := s, nextCount := n, thresholdK := c.thresholdK }
    | _, _ => none
  model := fun i => Proofs.MCPHealth.healthProjection i.nextState

example : Proofs.MCPHealth.transitionCases.all (fun c =>
    c.thresholdK ≥ 1 &&
    (c.nextState != some .evicted || c.event == .probeFail) &&
    c.nextState.isSome == c.nextCount.isSome &&
    c.rustProjection.isSome == c.nextState.isSome) = true := by
  native_decide

example :
    Proofs.MCPHealth.transitionCases.any (·.thresholdK == 3) = true ∧
    Proofs.MCPHealth.transitionCases.any (·.thresholdK ≥ 2) = true ∧
    Proofs.MCPHealth.transitionCases.any (fun c => c.thresholdK == 1 &&
      c.startState == .healthy && c.event == .probeFail && c.nextState == some .evicted) = true ∧
    [Proofs.MCPHealth.HealthState.healthy, .degraded, .evicted].all (fun s =>
      Proofs.MCPHealth.transitionCases.any (·.nextState == some s)) = true ∧
    Proofs.MCPHealth.transitionCases.any (fun c => c.nextState.isSome && c.thresholdK == 1) = true ∧
    Proofs.MCPHealth.transitionCases.any (fun c => c.nextState.isSome && c.thresholdK ≥ 2) = true := by
  native_decide

namespace BackendHealthTransition

open Lean

deriving instance ToJson for Proofs.BackendHealth.Event

structure Input where
  startState : Proofs.BackendHealth.HealthState
  startCount : Nat
  event : Proofs.BackendHealth.Event
  thresholdK : Nat
  deriving ToJson

structure Output where
  nextState : Proofs.BackendHealth.HealthState
  nextCount : Nat
  blocksRouting : Bool
  readinessReason : Option String
  deriving ToJson

/-- Production clamps a configured threshold below one to one; every modeled
input carries a threshold of at least one. -/
def threshold (k : Nat) : Proofs.BackendHealth.Threshold :=
  ⟨max k 1, Nat.le_max_right k 1⟩

example : [1, 2, 3].all fun k => Proofs.BackendHealth.transitionCases.any (·.thresholdK == k) := by native_decide

example : Proofs.BackendHealth.HealthState.all.all fun s => Proofs.BackendHealth.transitionCases.any (·.startState == s) := by native_decide

example :
    (Proofs.BackendHealth.step { state := .degraded, failureCount := 2 } .probeFail (threshold 3)).state = .unhealthy := by
  decide

end BackendHealthTransition

@[conformance_family]
def backendHealthTransition :
    Family BackendHealthTransition.Input BackendHealthTransition.Output where
  inputs := Proofs.BackendHealth.transitionCases.map fun c =>
    { startState := c.startState, startCount := c.startCount, event := c.event
      thresholdK := c.thresholdK }
  model := fun i =>
    let next := Proofs.BackendHealth.step
      { state := i.startState, failureCount := i.startCount } i.event
      (BackendHealthTransition.threshold i.thresholdK)
    { nextState := next.state
      nextCount := next.failureCount
      blocksRouting := next.state.blocksRouting
      readinessReason := next.state.readinessReason.map
        RuntimeState.AgentUnavailableReason.code }

end Conformance.Contracts
