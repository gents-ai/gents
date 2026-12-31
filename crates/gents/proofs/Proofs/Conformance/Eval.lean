import Proofs.Runtime.Eval
import Proofs.Conformance.ContractTypes
import Proofs.Conformance.Family

namespace Conformance.Eval

open Lean
open Conformance.Contracts
open _root_.Eval

deriving instance Lean.ToJson for OutcomeKind, ProviderReason, EvidenceClass

structure OutcomeInput where
  kind : OutcomeKind
  providerReason : Option ProviderReason
  deriving Lean.ToJson

def outcomeInputs : List OutcomeInput :=
  allKinds.flatMap fun kind =>
    ([none] ++ allReasons.map some).map fun providerReason => { kind, providerReason }

@[conformance_family]
def classification : Conformance.Family OutcomeInput EvidenceClass where
  inputs := outcomeInputs
  model := fun i => classify i.kind i.providerReason

@[conformance_family]
def subjectCausability : Conformance.Family OutcomeInput Bool where
  inputs := outcomeInputs
  model := fun i => subjectCausable i.kind i.providerReason

structure CaptureInput where
  collection : String
  fields : List String
  filterFields : List String
  /-- The capture filter as JSON text: one `{"_eq":"$trial"}` clause per filter field,
  wrapped in `_or` when nested. -/
  filter : String
  deriving Lean.ToJson

def captureFilter (filterFields : List String) (nested : Bool) : String :=
  let filter := "{" ++ String.intercalate "," (filterFields.map fun field =>
    jsonString field ++ ":{\"_eq\":\"$trial\"}") ++ "}"
  if nested then "{\"_or\":[" ++ filter ++ "]}" else filter

@[conformance_family]
def documentCapture : Conformance.Family CaptureInput Bool where
  inputs :=
    (["Task", "Agent"] ++ CollectionAdmission.credentialCollections).flatMap fun collection =>
      [[], ["backend_id"], ["backend_id", "endpoint", "enabled", "max_concurrent"],
        ["auth"], ["backend_id", "auth"], ["credential_id"], ["access_token"],
        ["refresh_token"], ["id_token"]].flatMap fun fields =>
          [[], ["node_did"], ["auth"], ["node_did", "auth"], ["access_token"],
            ["refresh_token"], ["id_token"]].flatMap fun filterFields =>
              [false, true].map fun nested =>
                { collection, fields, filterFields, filter := captureFilter filterFields nested }
  model := fun i => documentCaptureAllowed i.collection i.fields i.filterFields

deriving instance ToJson for ReasonRecord

structure StoredVerdictInput where
  kind : OutcomeKind
  providerReason : Option ProviderReason
  score : Option Nat
  deriving ToJson

structure StoredVerdictOutput where
  score : Option Nat
  reason : ReasonRecord
  deriving ToJson

@[conformance_family]
def storedVerdict : Family StoredVerdictInput StoredVerdictOutput where
  inputs := allKinds.flatMap fun kind =>
    ([none] ++ allReasons.map some).flatMap fun reason =>
      [none, some 0, some 10000].map fun score => { kind, providerReason := reason, score }
  model := fun i =>
    { score := storedScore i.kind i.providerReason i.score
      reason := recordedReason i.providerReason }

deriving instance ToJson for FireFailure, SeedObservation, SeedAction, SeedStep,
  FiredRun, RunSelector, StageFailure, OutageStep

def failureLists : List (List FireFailure) :=
  [[], [.error], [.budgetExhausted], [.unacknowledged], [.unacknowledged, .unacknowledged],
    [.unacknowledged, .error], [.error, .unacknowledged], [.budgetExhausted, .unacknowledged]]

structure StageOutcomeInput where
  harnessBackend : Bool
  endedByBackend : Bool
  request : Option OutcomeKind
  stated : Option ProviderReason
  triggersRead : Bool
  failures : List FireFailure
  deriving ToJson

private def reasons : List (Option ProviderReason) := [none] ++ allReasons.map some

@[conformance_family]
def stageOutcome : Family StageOutcomeInput (Option StageFailure) where
  inputs := [false, true].flatMap fun harnessBackend =>
    [false, true].flatMap fun endedByBackend =>
      ([none] ++ allKinds.map some).flatMap fun request =>
        reasons.flatMap fun stated =>
          [false, true].flatMap fun triggersRead =>
            failureLists.map fun failures =>
              { harnessBackend, endedByBackend, request, stated, triggersRead, failures }
  model := fun i =>
    _root_.Eval.stageOutcome i.harnessBackend i.endedByBackend i.request i.stated i.triggersRead
      i.failures

@[conformance_family]
def seedSteps : Family SeedObservation SeedStep where
  inputs := [true, false].flatMap fun expectFire =>
    [true, false].flatMap fun observable =>
      [false, true].flatMap fun fired =>
        failureLists.flatMap fun failures =>
          [false, true].flatMap fun quiet =>
            [false, true].map fun windowEnded =>
              { expectFire, observable, fired, failures, quiet, windowEnded }
  model := seedStep

structure RunAddressingInput where
  selector : RunSelector
  seed : Option String
  run : FiredRun
  deriving ToJson

@[conformance_family]
def runAddressing : Family RunAddressingInput Bool where
  inputs :=
    [⟨none, none, false⟩, ⟨some "pack-label", none, false⟩, ⟨none, some "PackedOrder", false⟩,
      ⟨none, none, true⟩, ⟨some "pack-label", some "PackedOrder", true⟩].flatMap fun selector =>
      [none, some "seed-1"].flatMap fun seed =>
        [none, some "pack-label", some "chain-start"].flatMap fun trigger =>
          [none, some "PackedOrder", some "Order"].flatMap fun watched =>
            [none, some "seed-1", some "row-7"].flatMap fun source =>
              [false, true].map fun priorToStage =>
                { selector, seed, run := { trigger, watched, source, priorToStage } }
  model := fun i => runAddressed i.selector i.seed i.run

structure StageInput where
  failureKind : Option OutcomeKind
  providerReason : Option ProviderReason
  deriving ToJson

def StageInput.failure (stage : StageInput) : Option StageFailure :=
  stage.failureKind.map fun kind => ⟨kind, stage.providerReason⟩

structure AttemptInput where
  stages : List StageInput
  deriving ToJson

private def stageInputs : List StageInput :=
  [{ failureKind := none, providerReason := none }] ++
    allKinds.flatMap fun kind =>
      reasons.map fun providerReason => { failureKind := some kind, providerReason }

@[conformance_family]
def attemptRetry : Family AttemptInput Bool where
  inputs := [{ stages := [] }] ++ stageInputs.map (fun stage => { stages := [stage] }) ++
    stageInputs.flatMap fun first => stageInputs.map fun second => { stages := [first, second] }
  model := fun i => attemptRetryable (i.stages.map StageInput.failure)

structure SlotInput where
  maxInfraRetries : Nat
  maxAbandoned : Nat
  latestRetryable : Option Bool
  retryable : Nat
  abandoned : Nat
  deriving ToJson

@[conformance_family]
def slotAttempt : Family SlotInput Bool where
  inputs := [0, 1, 2].flatMap fun maxInfraRetries =>
    [none, some true, some false].flatMap fun latestRetryable =>
      [0, 1, 2, 3].flatMap fun retryable =>
        [0, 9, 10, 11].map fun abandoned =>
          { maxInfraRetries, maxAbandoned := 10, latestRetryable, retryable, abandoned }
  model := fun i =>
    slotOwesAttempt i.maxInfraRetries i.maxAbandoned ⟨i.latestRetryable, i.retryable, i.abandoned⟩

structure OutageInput where
  providerAnswers : Bool
  waitedSecs : Nat
  limitSecs : Nat
  deriving ToJson

@[conformance_family]
def outage : Family OutageInput OutageStep where
  inputs := [false, true].flatMap fun providerAnswers =>
    [0, 1, 599, 600, 601].flatMap fun waitedSecs =>
      [0, 600].map fun limitSecs => { providerAnswers, waitedSecs, limitSecs }
  model := fun i => outageStep i.providerAnswers i.waitedSecs i.limitSecs

structure BreakerInput where
  consecutive : Nat
  retryable : Bool
  providerAnswers : Bool
  deriving ToJson

@[conformance_family]
def breaker : Family BreakerInput Nat where
  inputs := [0, 1, 4].flatMap fun consecutive =>
    [false, true].flatMap fun retryable =>
      [false, true].map fun providerAnswers => { consecutive, retryable, providerAnswers }
  model := fun i => breakerCount i.consecutive i.retryable i.providerAnswers

deriving instance ToJson for SeedDriftInput

@[conformance_family]
def seedDrift : Family SeedDriftInput (Option OutcomeKind) where
  inputs := [false, true].flatMap fun seenPromptStage =>
    [false, true].flatMap fun hasSeed =>
      [false, true].flatMap fun isHarnessAction =>
        [false, true].flatMap fun hasAcceptanceCheck =>
          [false, true].flatMap fun hasDevelopmentCheck =>
            [false, true].flatMap fun stageFailed =>
              [false, true].map fun developmentFailed =>
                { seenPromptStage, hasSeed, isHarnessAction, hasAcceptanceCheck,
                  hasDevelopmentCheck, stageFailed, developmentFailed }
  model := seedDriftOutcome

structure UnrunStageInput where
  observedNothing : Bool
  priorUnscoredNotEvidence : Option OutcomeKind
  deriving ToJson

@[conformance_family]
def unrunStage : Family UnrunStageInput OutcomeKind where
  inputs := [false, true].flatMap fun observedNothing =>
    ([none] ++ allKinds.map some).map fun priorUnscoredNotEvidence =>
      { observedNothing, priorUnscoredNotEvidence }
  model := fun i => unrunStageOutcome i.observedNothing i.priorUnscoredNotEvidence

@[conformance_family]
def seedSchemaIncompatible : Family Bool OutcomeKind where
  inputs := [false, true]
  model := seedSchemaIncompatibleOutcome

deriving instance ToJson for EvalRunLaunchSlotDecision

structure EvalRunLaunchSlotInput where
  activeRuns : Nat
  maxActiveRuns : Nat
  alreadyHeld : Bool
  deriving ToJson

@[conformance_family]
def evalRunLaunchSlot : Family EvalRunLaunchSlotInput EvalRunLaunchSlotDecision where
  inputs := [0, 1, 2, 4, 5].flatMap fun activeRuns =>
    [0, 1, 4].flatMap fun maxActiveRuns =>
      [false, true].map fun alreadyHeld =>
        { activeRuns, maxActiveRuns, alreadyHeld }
  model := fun i => evalRunLaunchSlotDecision i.activeRuns i.maxActiveRuns i.alreadyHeld

deriving instance ToJson for CaseTopologyDecision, TrialExecutorKind, MultiNodeAdmission

structure CaseTopologyInput where
  nodes : Option Nat
  reference : Option Nat
  deriving ToJson

structure CaseTopologyOutput where
  nodeCount : Nat
  decision : CaseTopologyDecision
  deriving ToJson

@[conformance_family]
def caseTopology : Family CaseTopologyInput CaseTopologyOutput where
  inputs := ([none] ++ [0, 1, 2, 3, 8, 9, 4294967295].map some).flatMap fun nodes =>
    ([none] ++ [0, 1, 2, 3, 7, 8, 4294967295].map some).map fun reference =>
      { nodes, reference }
  model := fun i =>
    { nodeCount := caseNodeCount i.nodes, decision := caseTopologyDecision i.nodes i.reference }

structure MultiNodeTrialInput where
  nodeCount : Nat
  executor : TrialExecutorKind
  containerized : Bool
  deriving ToJson

structure MultiNodeTrialOutput where
  multiNode : Bool
  admission : MultiNodeAdmission
  deriving ToJson

@[conformance_family]
def multiNodeTrial : Family MultiNodeTrialInput MultiNodeTrialOutput where
  inputs := [0, 1, 2, 3, 8].flatMap fun nodeCount =>
    allExecutorKinds.flatMap fun executor =>
      [false, true].map fun containerized => { nodeCount, executor, containerized }
  model := fun i =>
    { multiNode := multiNodeCase i.nodeCount,
      admission := multiNodeAdmission i.nodeCount i.executor i.containerized }

end Conformance.Eval

namespace Eval

deriving instance Lean.ToJson for TargetAgentAvailability, QuiescenceRequestState,
  QuiescenceWindow, TrialTerminationAction, BreakerDelta, NodeOauthFreezeDecision,
  EvalHostActionDecision, SettleNodeObservation

attribute [conformance_function] requestBlocksQuiescence settleQuietWindow trialTerminationAction
  breakerDelta nodeOauthFreezeDecision evalHostActionDecision settleNodeObservation

end Eval
