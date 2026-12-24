import Lean
import Proofs.Shared.CompletionRetry.Executable
import Proofs.Session.PromptAssembly.AggregateBudget
import Proofs.Runtime.TurnProgress

namespace CompletionLoop
open Lean CompletionRetry

structure Usage where
  input : Nat
  output : Nat
  total : Nat
  deriving ToJson

def Usage.native (usage : Usage) : PromptAssembly.AggregateBudget.Usage :=
  ⟨usage.input, usage.output, usage.total⟩

structure Call where
  failure : Option String := none
  text : List String := []
  reasoning : List String := []
  tool : Bool := false
  firstPoll : Bool := false
  poison : Bool := true
  usage : Option Usage := none
  deriving ToJson

structure Input where
  calls : List Call
  transport : Nat := 3
  resample : Nat := 2
  repair : Bool := true
  deadlineFits : Bool := true
  /-- The bound counts provider turns: a dispatch is refused once `maxTurns` turns have run,
  so zero admits none and is never an absent limit. Retry attempts are not turns. -/
  maxTurns : Nat := 2
  /-- The provider turns a resumed request ran before this run. The limit counts them:
  the run starts its turn count here. -/
  priorTurns : Nat := 0
  context : Bool := false
  initialDirty : Bool := false
  missingCapture : Bool := false
  limit : Option Nat := none
  nestedUsage : Option Usage := none
  structured : Bool := false
  recoveredPair : Bool := false
  /-- The loop has a per-turn compactor for the forced reduction a provider
  context overflow asks for. -/
  compactor : Bool := false
  /-- The accepted tool turn whose tool call commits a change to the request's
  own Tools and stages the rebuilt toolset (`RuntimeReconcile.ToolRebinding`). -/
  rebindAt : Option Nat := none
  /-- The run spends its budget on one final turn with no tools, told to report
  what it did. Its reply is the run's text and the run ends as
  `summaryAtLimit`; the caller keeps what the run found instead of losing it. -/
  summaryAtLimit : Bool := false
  /-- The run ends when this many of its provider turns in a row make no
  progress (`TurnProgress`). -/
  noProgressStop : Bool := false
  deriving ToJson

structure Coordinate where
  turn : Nat
  attempt : Nat
  deriving ToJson

structure Retry where
  turn : Nat
  attempt : Nat
  retry : Bool
  delayed : Bool
  deriving ToJson

structure Capture where
  turn : Nat
  attempt : Nat
  path : String
  effective : Bool
  results : List String
  matchesTransport : Bool
  deriving ToJson

/-- Why a run ended without a final reply. Each kind is a distinct persisted
reason: readers of a failed request classify it by that reason, so a run that
fails for the wrong one is a different observation. -/
inductive Failure where
  | turnLimit | budgetExhausted | budgetOverrun | usageMissing | captureMissing
  | retryExhausted | refused
  /-- The provider rejected the input as over its context window and the loop
  has no compactor to reduce it. -/
  | contextOverflow
  /-- Every provider turn in the streak made no progress. -/
  | noProgress
  deriving BEq, Repr, ToJson

/-- Why a run that produced a reply still ended: a reader tells a request that
spent its whole budget from one that finished on its own. -/
inductive StopReason where
  /-- The budget's last turn was the wrap-up turn, whose reply is the run's. -/
  | turnBudget
  deriving BEq, Repr, ToJson

structure Observation where
  text : List String := []
  reasoning : List String := []
  tools : List String := []
  retractions : List Coordinate := []
  retries : List Retry := []
  finalText : Option String := none
  stopReason : Option StopReason := none
  failure : Option Failure := none
  dirtyInputs : List Bool := []
  contextInputs : List Bool := []
  captures : List Capture := []
  allowances : List Nat := []
  ledgerUsed : Option Nat := none
  /-- Whether each provider request offered the loop's toolset. -/
  offered : List Bool := []
  /-- Whether each provider request offered the toolset a tool call staged
  rather than the one the request was claimed with. -/
  rebound : List Bool := []
  deriving ToJson

def failureClass : String → FailureClass
  | "parse" => .parseBadRequest
  | "reasoning" => .reasoningRejected
  | "permanent" => .permanent
  | "overflow" => .contextOverflow
  | "capture_store" => .captureStoreTransient
  | _ => .transport

def structuredValid (text : List String) : Bool :=
  match Json.parse (String.join text) with
  | .ok value => (value.getObjValAs? String "answer").isOk
  | .error _ => false

/-- A transient failure ends the run as its exhausted retry budget. A rejection
the provider would repeat ends it as that rejection, also after its one repair. -/
def terminalFailure : FailureClass → Failure
  | .transport | .emptySample | .captureStoreTransient => .retryExhausted
  | _ => .refused

def transition (state : State) (action : Action) : State :=
  (step? state action).getD state

/-- A provider failure before output uses the classified retry policy. Once
preview bytes or an unaccepted tool intent exist, transport recovery first
retracts that attempt. Only accepted tool turns enter the next request. A
context overflow is retried at once on the compacted input, at most once per
turn, and the compacted input no longer threads the tool results it replaced;
without a compactor it ends the run as that overflow. A toolset staged by a
tool call is taken at the next turn boundary: every attempt of a later turn
offers it, and no attempt of the turn that staged it does. A run that spends
its last turn on the wrap-up offers no tool there and runs none a reply
requests, so a reply is text and the run reports `turnBudget` beside it; a
wrap-up turn without a reply ends as the budget's `turnLimit`, and a streak of
turns without progress ends the run as `noProgress`. -/
def run (input : Input) : Observation := Id.run do
  let budget : Budget :=
    { transportRetries := input.transport
      resampleRetries := input.resample
      emptyRetries := 1
      allowRepair := input.repair
      accountHops := 0
      maxWait := none }
  let mut state := { baseState with phase := .issuing, turn := input.priorTurns, now := 0, budget := budget, deadline := if input.deadlineFits then none else some 0 }
  let mut result : Observation := {}
  let mut dirty := input.initialDirty
  let mut repaired := input.nestedUsage.isSome
  let mut repairAttempt := false
  let mut bound := false
  let mut threaded : List String :=
    if input.initialDirty then ["ok"] else if input.recoveredPair then ["restored"] else []
  let mut ledger := input.limit.map fun limit =>
    (⟨limit, (input.nestedUsage.map fun usage => usage.input + usage.output).getD 0⟩ : PromptAssembly.AggregateBudget.Ledger)
  result := { result with ledgerUsed := ledger.map (·.used) }
  let mut streak : _root_.Runtime.TurnProgress.Streak := _root_.Runtime.TurnProgress.Streak.start
  let mut wrapUp : Option Nat := none
  for call in input.calls do
    if result.failure.isSome || result.finalText.isSome then break
    -- The budget counts dispatches, so a run whose turns have all run dispatches
    -- nothing more; it never spends a turn it was not admitted under.
    if state.turn ≥ input.maxTurns then
      result := { result with failure := some .turnLimit }
      break
    -- The wrap-up is the budget's *last* turn: deciding it once the budget was
    -- already spent made the run dispatch `maxTurns + 1` provider turns, so a
    -- request pinned at the ceiling exceeded the budget it was admitted under.
    -- It is offered once: a second attempt at it is the budget already spent.
    if input.summaryAtLimit && state.turn + 1 ≥ input.maxTurns then
      if wrapUp.isSome then
        result := { result with failure := some .turnLimit }
        break
      wrapUp := some state.turn
    if input.noProgressStop && streak.stopped then
      result := { result with failure := some .noProgress }
      break
    if ledger.isSome && (ledger.map (·.remaining)).getD 0 == 0 then
      result := { result with failure := some .budgetExhausted }
      break
    let offered := wrapUp != some state.turn
    result := { result with allowances := result.allowances ++ (ledger.map (·.remaining)).toList }
    result := { result with dirtyInputs := result.dirtyInputs ++ [dirty], contextInputs := result.contextInputs ++ [input.context], offered := result.offered ++ [offered], rebound := result.rebound ++ [bound], text := result.text ++ call.text, reasoning := result.reasoning ++ call.reasoning }
    result := { result with captures := result.captures ++ [⟨state.turn, state.attempt, if repairAttempt then "repair" else "budgeted", input.context || repaired, threaded, true⟩] }
    if input.missingCapture then
      result := { result with failure := some .captureMissing, text := [], reasoning := [] }
      break
    state := transition state .issue
    let preview := !call.text.isEmpty || !call.reasoning.isEmpty || call.tool
    if input.limit.isSome && (call.failure.isNone || preview) then
      let charged := ledger.map fun before => PromptAssembly.AggregateBudget.chargeReported before
        (if call.failure.isNone then call.usage.map Usage.native else none)
      ledger := PromptAssembly.AggregateBudget.sharedCharge ledger
        (if call.failure.isNone then call.usage.map Usage.native else none)
      result := { result with ledgerUsed := ledger.map (·.used) }
      let terminal := !call.tool && !call.text.isEmpty && (!input.structured || structuredValid call.text)
      let failure := charged.bind fun charged =>
        if PromptAssembly.AggregateBudget.postChargeAction charged terminal == .fail then
          some (match charged with
            | .missing => Failure.usageMissing
            | .overrun _ => .budgetOverrun
            | _ => .budgetExhausted)
        else none
      if failure.isSome then
        result := { result with failure }
        break
    if call.failure.isNone && call.tool && wrapUp == some state.turn then
      result := { result with failure := some .turnLimit }
      break
    if call.failure.isNone && call.tool then
      result := { result with tools := result.tools ++ ["ECHOED"] }
      threaded := threaded ++ ["ECHOED"]
      let rebind := input.rebindAt == some state.turn
      bound := bound || rebind
      dirty := dirty || call.poison
      streak := streak.record none [{ tool := "echo", arguments := "note", result := "ECHOED" }] (rebind || repairAttempt) 0
      repairAttempt := false
      state := { state with
        phase := .issuing
        turn := state.turn + 1
        attempt := 0
        emptyUsed := 0
        emptyWithoutFinishUsed := 0
        storeTransientUsed := 0
        compactUsed := false }
    else if call.failure.isNone && !call.text.isEmpty && (!input.structured || structuredValid call.text) then
      result := { result with finalText := some (String.join call.text) }
      if wrapUp == some state.turn then result := { result with stopReason := some .turnBudget }
      streak := streak.record none [] (repairAttempt || wrapUp == some state.turn) 0
    else
      let preview := !call.text.isEmpty || !call.reasoning.isEmpty || call.tool
      let empty := call.failure.isNone && !input.structured
      let failure := if empty then FailureClass.emptySample else
        if preview then .transport else failureClass (call.failure.getD "transport")
      let before := state
      state := transition state (.observeFailure failure (call.failure.getD "empty") (state.now + 1))
      state := transition state (.confirmRetraction true)
      state := transition state .schedule
      let compacting := match state.phase with | .compacting => true | _ => false
      if compacting then
        result := { result with retries := result.retries ++ [⟨before.turn, before.attempt, input.compactor, false⟩] }
        if input.compactor then
          state := transition state .compactIssue
          threaded := []
          repaired := true
          repairAttempt := false
          continue
        else
          result := { result with failure := some .contextOverflow }
          break
      let retry := match state.phase with
        | .backingOff _ | .repairing => true
        | _ => false
      let delayed := match state.phase with | .backingOff _ => true | _ => false
      if !preview && !empty then
        result := { result with retries := result.retries ++ [⟨before.turn, before.attempt, retry, delayed⟩] }
      if retry then
        if preview || empty then result := { result with retractions := result.retractions ++ [⟨before.turn, before.attempt⟩] }
        let repairing := match state.phase with | .repairing => true | _ => false
        state := match state.phase with
          | .backingOff wake => transition state (.wake wake)
          | .repairing => transition state .repairIssue
          | _ => state
        if repairing then
          dirty := false
          repaired := true
          repairAttempt := true
      else
        streak := streak.record none [] repairAttempt 0
        result := { result with failure := some (terminalFailure failure) }
  return result

structure TextObservation where
  text : Option String
  failed : Bool
  deriving ToJson

def toText (input : Input) : TextObservation :=
  let result := run input
  ⟨result.finalText, result.failure.isSome⟩

end CompletionLoop
