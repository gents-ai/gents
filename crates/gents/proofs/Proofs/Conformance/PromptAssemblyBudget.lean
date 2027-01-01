import Proofs.Session.PromptAssembly.Budget
import Proofs.Conformance.Family

namespace Conformance.PromptAssemblyBudget

open Lean

structure RetentionInput where
  name : String
  configuredKeepRecent : Nat
  effectiveInputBudget : Nat
  fixedInput : Nat
  summaryMaxOutput : Nat
  /-- A bound, not an expectation: the retained tail never exceeds the input
  budget left after the fixed layers. -/
  availableInput : Nat
  deriving ToJson

structure RetentionOutput where
  effectiveSummaryOutput : Nat
  recoveryBand : Nat
  retentionTarget : Nat
  rollingSummaryInputBudget : Nat
  deriving ToJson

private def retentionInput
    (name : String) (configuredKeepRecent effectiveInputBudget fixedInput summaryMaxOutput : Nat) :
    RetentionInput :=
  { name, configuredKeepRecent, effectiveInputBudget, fixedInput, summaryMaxOutput
    availableInput := effectiveInputBudget - fixedInput }

@[conformance_family]
def retention : Family RetentionInput RetentionOutput where
  inputs :=
    [ retentionInput "zero-capacity" 0 0 0 0
    , retentionInput "one-token-capacity" 1 1 0 1
    , retentionInput "configured-cap-wins" 2 100 0 2
    , retentionInput "fifth-boundary-minus-one" 100 4 0 1
    , retentionInput "fifth-boundary-exact" 100 5 0 5
    , retentionInput "fifth-boundary-one-over" 100 6 0 6
    , retentionInput "fixed-input-leaves-one" 100 100 99 25
    , retentionInput "fixed-input-consumes-capacity" 100 100 100 100
    , retentionInput "fixed-input-exceeds-capacity" 100 100 101 101
    , retentionInput "large-uncapped-json-safe" 200000 200000 1 32768
    , retentionInput "large-configured-cap" 20000 200000 58000 200000
    , retentionInput "small-context-large-summary-ceiling" 20 2000 0 32768
    , retentionInput "summary-ceiling-smaller-than-fifth" 20 6000 0 512
    , retentionInput "recovery-band-750k-budget" 1000000 750000 50000 32000
    , retentionInput "summary-reserve-exhausts-band" 1000000 1000 500 300
    ]
  model := fun i =>
    let summaryOutput :=
      PromptAssembly.Budget.summaryOutputCeiling i.summaryMaxOutput i.effectiveInputBudget
    { effectiveSummaryOutput := summaryOutput
      recoveryBand := PromptAssembly.Budget.recoveryBandBudget i.effectiveInputBudget
      retentionTarget := PromptAssembly.Budget.compactionRetentionTarget
        i.configuredKeepRecent i.effectiveInputBudget i.fixedInput summaryOutput
      rollingSummaryInputBudget :=
        PromptAssembly.Budget.rollingSummaryInputBudget i.effectiveInputBudget summaryOutput }

structure ReserveInput where
  name : String
  summaryReserve : Nat
  keptReserve : Nat
  deriving ToJson

/-- The checkpoint's reserve covers both the summary call's output cap and the
kept user messages it carries over. -/
@[conformance_family]
def checkpointReserve : Family ReserveInput Nat where
  inputs :=
    [ { name := "no-reserve", summaryReserve := 0, keptReserve := 0 }
    , { name := "summary-only", summaryReserve := 512, keptReserve := 0 }
    , { name := "kept-only", summaryReserve := 0, keptReserve := 512 }
    , { name := "equal-halves", summaryReserve := 512, keptReserve := 512 }
    , { name := "summary-dominates", summaryReserve := 32768, keptReserve := 4096 }
    , { name := "kept-dominates", summaryReserve := 4096, keptReserve := 32768 }
    ]
  model := fun i =>
    PromptAssembly.Budget.checkpointReserve i.summaryReserve i.keptReserve

structure KeptCapInput where
  name : String
  effectiveInputBudget : Nat
  deriving ToJson

/-- A small context keeps its kept messages at a quarter of its input budget. -/
@[conformance_family]
def keptMessagesCap : Family KeptCapInput Nat where
  inputs :=
    [ { name := "zero-budget", effectiveInputBudget := 0 }
    , { name := "quarter-boundary-minus-one", effectiveInputBudget := 3 }
    , { name := "quarter-boundary-exact", effectiveInputBudget := 4 }
    , { name := "ceiling-boundary-minus-one", effectiveInputBudget := 79999 }
    , { name := "ceiling-boundary-exact", effectiveInputBudget := 80000 }
    , { name := "ceiling-boundary-one-over", effectiveInputBudget := 80001 }
    , { name := "uncapped-budget", effectiveInputBudget := 1000000 }
    ]
  model := fun i =>
    PromptAssembly.Budget.keptMessagesCap i.effectiveInputBudget

structure KeptRoomInput where
  name : String
  effectiveInputBudget : Nat
  fixedInput : Nat
  summaryReserve : Nat
  retainedTokens : Nat
  deriving ToJson

/-- Kept messages take only the room the rest of the checkpoint leaves inside
its recovery band, up to their own cap. -/
@[conformance_family]
def keptMessagesRoom : Family KeptRoomInput Nat where
  inputs :=
    [ { name := "plenty-of-room", effectiveInputBudget := 200000, fixedInput := 10000
        summaryReserve := 8000, retainedTokens := 20000 }
    , { name := "cap-decides", effectiveInputBudget := 100000, fixedInput := 5000
        summaryReserve := 4000, retainedTokens := 0 }
    , { name := "room-decides", effectiveInputBudget := 10000, fixedInput := 3000
        summaryReserve := 2048, retainedTokens := 2000 }
    , { name := "exactly-no-room", effectiveInputBudget := 10000, fixedInput := 4000
        summaryReserve := 2000, retainedTokens := 2000 }
    , { name := "more-than-no-room", effectiveInputBudget := 10000, fixedInput := 9000
        summaryReserve := 2048, retainedTokens := 4000 }
    , { name := "small-window", effectiveInputBudget := 6144, fixedInput := 2500
        summaryReserve := 2048, retainedTokens := 0 }
    , { name := "zero-budget", effectiveInputBudget := 0, fixedInput := 0
        summaryReserve := 0, retainedTokens := 0 }
    ]
  model := fun i =>
    PromptAssembly.Budget.keptMessagesRoom i.effectiveInputBudget i.fixedInput
      i.summaryReserve i.retainedTokens

end Conformance.PromptAssemblyBudget
