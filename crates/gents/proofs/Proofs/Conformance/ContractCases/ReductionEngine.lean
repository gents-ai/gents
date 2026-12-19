import Proofs.Conformance.Family
import Proofs.Conformance.ContractCases.Types
import Proofs.Session.Compaction.ReductionEngine
import Proofs.Session.Compaction.WorkingState

namespace Conformance.ContractCases

open Compaction.ReductionEngine
open Compaction.WorkingState

deriving instance Lean.ToJson for ReductionMode, PreSplitAction, EmptyPrefixFallback, FileActivity

attribute [conformance_function]
  Compaction.ReductionEngine.preSplitAction

private def thresholdDecisionName : ThresholdDecision → String
  | .notNeeded => "not_needed"
  | .reduceEligible => "reduce_eligible"

private def decisionName : Decision → String
  | .notNeeded => "not_needed"
  | .cannotFit => "cannot_fit"
  | .reduce _ _ => "reduce"

private def outcomeName : Outcome → String
  | .notNeeded _ => "not_needed"
  | .cannotFit => "cannot_fit"
  | .reduced _ _ _ => "reduced"

private def notNeededMessages : Outcome → List Nat
  | .notNeeded messages => messages
  | _ => []

private def compactedPrefix : Outcome → List Nat
  | .reduced messages _ _ => messages
  | _ => []

private def retainedSuffix : Outcome → List Nat
  | .reduced _ messages _ => messages
  | _ => []

private def outcomeCheckpoint : Outcome → Option Nat
  | .reduced _ _ checkpoint => some checkpoint
  | _ => none

structure ReductionInput where
  name : String
  source : List Nat
  inputTokens : Nat
  effectiveInputBudget : Nat
  canFit : Bool
  prefixLength : Nat
  checkpoint : Nat
  deriving Lean.ToJson

structure ReductionOutput where
  thresholdDecision : String
  decision : String
  outcome : String
  notNeededMessages : List Nat
  compactedPrefix : List Nat
  retainedSuffix : List Nat
  outcomeCheckpoint : Option Nat
  exact : Bool
  deriving Lean.ToJson

private def reductionInputs : List ReductionInput :=
  [ { name := "below-threshold-is-not-needed", source := [10, 20, 30]
    , inputTokens := 4, effectiveInputBudget := 5, canFit := true
    , prefixLength := 1, checkpoint := 90 }
  , { name := "threshold-equality-is-not-needed", source := [10, 20, 30]
    , inputTokens := 5, effectiveInputBudget := 5, canFit := true
    , prefixLength := 1, checkpoint := 91 }
  , { name := "one-over-reduces-exact-prefix", source := [10, 20, 30, 40]
    , inputTokens := 6, effectiveInputBudget := 5, canFit := true
    , prefixLength := 2, checkpoint := 92 }
  , { name := "eligible-but-cannot-fit", source := [10, 20, 30, 40]
    , inputTokens := 6, effectiveInputBudget := 5, canFit := false
    , prefixLength := 2, checkpoint := 93 }
  , { name := "zero-prefix-cannot-fit", source := [10, 20, 30, 40]
    , inputTokens := 6, effectiveInputBudget := 5, canFit := true
    , prefixLength := 0, checkpoint := 94 }
  , { name := "overlong-prefix-cannot-fit", source := [10, 20, 30, 40]
    , inputTokens := 6, effectiveInputBudget := 5, canFit := true
    , prefixLength := 5, checkpoint := 95 }
  , { name := "full-prefix-is-exact", source := [10, 20, 30, 40]
    , inputTokens := 6, effectiveInputBudget := 5, canFit := true
    , prefixLength := 4, checkpoint := 96 }
  , { name := "empty-source-cannot-fit", source := []
    , inputTokens := 1, effectiveInputBudget := 0, canFit := true
    , prefixLength := 1, checkpoint := 97 }
  ]

@[conformance_family]
def reductionEngineOutcome : Conformance.Family ReductionInput ReductionOutput where
  inputs := reductionInputs
  model := fun i =>
    let threshold := decideThreshold i.inputTokens i.effectiveInputBudget
    let decision := reductionDecision i.inputTokens i.effectiveInputBudget
      i.canFit i.prefixLength i.checkpoint
    let result := applyDecision i.source decision
    { thresholdDecision := thresholdDecisionName threshold
    , decision := decisionName decision
    , outcome := outcomeName result
    , notNeededMessages := notNeededMessages result
    , compactedPrefix := compactedPrefix result
    , retainedSuffix := retainedSuffix result
    , outcomeCheckpoint := outcomeCheckpoint result
    , exact := decide (ExactOutcome i.source result)
    }

structure EmptyPrefixFallbackInput where
  strippedTokens : Nat
  originalTokens : Nat
  deriving Lean.ToJson

@[conformance_family]
def emptyPrefixFallbackCases :
    Conformance.Family EmptyPrefixFallbackInput EmptyPrefixFallback where
  inputs :=
    [ ⟨0, 0⟩
    , ⟨100, 100⟩
    , ⟨101, 100⟩
    , ⟨99, 100⟩
    , ⟨1200, 99000⟩
    ]
  model := fun i => emptyPrefixFallback i.strippedTokens i.originalTokens

structure WorkingStateMergeInput where
  name : String
  prior : FileActivity
  current : FileActivity
  deriving Lean.ToJson

@[conformance_family]
def workingStateMergeCases : Conformance.Family WorkingStateMergeInput FileActivity where
  inputs :=
    [ { name := "empty_prior_and_current"
        prior := { filesRead := [], filesModified := [] }
        current := { filesRead := [], filesModified := [] } }
    , { name := "carries_prior_checkpoint_files_when_current_has_none"
        prior := { filesRead := ["docs/brief.md", "src/main.rs"], filesModified := ["src/lib.rs"] }
        current := { filesRead := [], filesModified := [] } }
    , { name := "unions_and_deduplicates_across_repeated_compactions"
        prior := { filesRead := ["src/b.rs", "src/a.rs"], filesModified := ["src/x.rs"] }
        current := { filesRead := ["src/c.rs", "src/a.rs"], filesModified := ["src/y.rs", "src/x.rs"] } }
    , { name := "keeps_commands_in_run_order_each_at_its_newest_position"
        prior := { filesRead := [], filesModified := [], commandsRun := ["ls", "git status", "ls"] }
        current := { filesRead := [], filesModified := [], commandsRun := ["git status", "cargo test"] } }
    , { name := "keeps_only_the_newest_commands_within_the_limit"
        prior := { filesRead := [], filesModified := []
                   commandsRun := (List.range 45).map fun index => s!"cmd {index}" }
        current := { filesRead := [], filesModified := [], commandsRun := ["cmd 0"] } }
    ]
  model := fun i => mergeFileActivity i.prior i.current

structure FixedInputTokensInput where
  totalInputTokens : Nat
  compactableInputTokens : Nat
  deriving Lean.ToJson

@[conformance_family]
def fixedInputTokensCases : Conformance.Family FixedInputTokensInput Nat where
  inputs :=
    [ ⟨0, 0⟩
    , ⟨1000, 0⟩
    , ⟨99001, 96001⟩
    , ⟨99001, 10000⟩
    , ⟨500, 500⟩
    , ⟨500, 900⟩
    ]
  model := fun i => fixedInputTokens i.totalInputTokens i.compactableInputTokens

end Conformance.ContractCases
