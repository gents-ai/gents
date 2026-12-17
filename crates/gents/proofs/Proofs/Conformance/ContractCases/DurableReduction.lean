import Proofs.Conformance.ContractCases.Types
import Proofs.Session.Compaction.DurableReduction
import Proofs.Conformance.Family

namespace Conformance.ContractCases

open Compaction.DurableReduction

structure DurableReductionCase where
  name : String
  requestDocId : Nat
  turnIndex : Nat
  ordinal : Nat
  checkpoint : Nat
  claimCommit : Nat
  priorCheckpoint : Option Nat
  priorClaimCommit : Option Nat
  pairClosed : Bool
  inferenceCites : Bool
  inferenceSupported : Bool
  titleCites : Bool
  consumed : Bool
  outcome : String
  durableAfter : Bool
  sendPermitted : Bool
  deriving Repr

private def key (requestDocId turnIndex ordinal : Nat) : ReductionKey :=
  { nodeDid := 7, sessionId := 11, requestDocId, turnIndex, ordinal }

private def fact (checkpoint claimCommit : Nat) (pairClosed : Bool) : Fact :=
  { claimCommit
  , sourceBoundary := { value := 41 }
  , sourceProjection := { value := 42 }
  , checkpoint := { value := checkpoint }
  , producerCall := some 99
  , parent := none
  , pairClosed
  }

private def reductionCase (name : String) (requestDocId turnIndex ordinal checkpoint claimCommit : Nat)
    (priorCheckpoint priorClaimCommit : Option Nat)
    (pairClosed inferenceCites inferenceSupported titleCites : Bool) :
    DurableReductionCase :=
  let reductionKey := key requestDocId turnIndex ordinal
  let scenario : Scenario :=
    { key := reductionKey
    , fact := fact checkpoint claimCommit pairClosed
    , prior := priorCheckpoint.map (fun prior => fact prior (priorClaimCommit.getD claimCommit) pairClosed)
    }
  let captures : List CaptureCitation :=
    (if inferenceCites then
      [{ kind := .inference, supported := inferenceSupported, reductionKeys := [reductionKey] }]
    else []) ++
    (if titleCites then
      [{ kind := .title, supported := true, reductionKeys := [reductionKey] }]
    else [])
  { name, requestDocId, turnIndex, ordinal, checkpoint, claimCommit, priorCheckpoint,
    priorClaimCommit, pairClosed, inferenceCites, inferenceSupported, titleCites
  , outcome := scenario.outcome.toContract
  , durableAfter := scenario.durableAfter
  , sendPermitted := scenario.sendPermitted
  , consumed := consumedBy reductionKey captures
  }

def durableReductionCases : List DurableReductionCase :=
  [ reductionCase "fresh_reduction_is_durable_before_send" 23 0 1 100 51 none none true false true false
  , reductionCase "identical_redelivery_is_idempotent" 23 0 1 100 51 (some 100) (some 51) true false true true
  , reductionCase "conflicting_rebinding_blocks_send" 23 0 1 100 51 (some 101) (some 51) true true true false
  , reductionCase "pair_open_checkpoint_blocks_send" 23 0 1 100 51 none none false false true false
  , reductionCase "later_claim_can_create_next_ordered_fact" 23 4 2 102 52 none none true false true false
  , reductionCase "concurrent_request_is_a_distinct_fact" 24 0 1 103 51 none none true false true false
  , reductionCase "unsupported_inference_is_not_consumption_evidence" 25 0 1 104 51 none none true true false false
  ]

theorem durableReductionCases_pinned :
    durableReductionCases.map
      (fun row => (row.name, row.outcome, row.durableAfter, row.sendPermitted)) =
      [ ("fresh_reduction_is_durable_before_send", "fresh", true, true)
      , ("identical_redelivery_is_idempotent", "idempotent", true, true)
      , ("conflicting_rebinding_blocks_send", "conflict", false, false)
      , ("pair_open_checkpoint_blocks_send", "pair_open", false, false)
      , ("later_claim_can_create_next_ordered_fact", "fresh", true, true)
      , ("concurrent_request_is_a_distinct_fact", "fresh", true, true)
      , ("unsupported_inference_is_not_consumption_evidence", "fresh", true, true)
      ] := by
  rfl

theorem durableReductionCases_no_fail_open :
    durableReductionCases.all
      (fun row => !row.sendPermitted || (row.durableAfter && row.pairClosed)) = true := by
  rfl

theorem durableReductionCases_consumption_is_inference_only :
    durableReductionCases.map (fun row => (row.name, row.consumed)) =
      [ ("fresh_reduction_is_durable_before_send", false)
      , ("identical_redelivery_is_idempotent", false)
      , ("conflicting_rebinding_blocks_send", true)
      , ("pair_open_checkpoint_blocks_send", false)
      , ("later_claim_can_create_next_ordered_fact", false)
      , ("concurrent_request_is_a_distinct_fact", false)
      , ("unsupported_inference_is_not_consumption_evidence", false)
      ] := by
  rfl

structure DurableReductionInput where
  name : String
  requestDocId : Nat
  turnIndex : Nat
  ordinal : Nat
  checkpoint : Nat
  claimCommit : Nat
  priorCheckpoint : Option Nat
  priorClaimCommit : Option Nat
  pairClosed : Bool
  inferenceCites : Bool
  inferenceSupported : Bool
  titleCites : Bool
  deriving Lean.ToJson

structure DurableReductionOutput where
  outcome : String
  durableAfter : Bool
  consumed : Bool
  deriving Lean.ToJson

@[conformance_family]
def durableReduction : Family DurableReductionInput DurableReductionOutput where
  inputs := durableReductionCases.map fun row =>
    { name := row.name, requestDocId := row.requestDocId, turnIndex := row.turnIndex
      ordinal := row.ordinal, checkpoint := row.checkpoint, claimCommit := row.claimCommit
      priorCheckpoint := row.priorCheckpoint, priorClaimCommit := row.priorClaimCommit
      pairClosed := row.pairClosed, inferenceCites := row.inferenceCites
      inferenceSupported := row.inferenceSupported, titleCites := row.titleCites }
  model := fun i =>
    let row := reductionCase i.name i.requestDocId i.turnIndex i.ordinal i.checkpoint i.claimCommit
      i.priorCheckpoint i.priorClaimCommit i.pairClosed i.inferenceCites i.inferenceSupported
      i.titleCites
    { outcome := row.outcome, durableAfter := row.durableAfter, consumed := row.consumed }

deriving instance Lean.ToJson for CompactionStage, CompactionPersistFailure,
  CompactionFallbackDecision

structure CompactionPersistFallbackInput where
  stage : CompactionStage
  failure : CompactionPersistFailure
  attempt : Nat
  inputFitsHardWindow : Bool
  deriving Lean.ToJson

@[conformance_family]
def compactionPersistFallback :
    Family CompactionPersistFallbackInput CompactionFallbackDecision where
  inputs :=
    [CompactionStage.compactor, .persist].flatMap fun stage =>
      [CompactionPersistFailure.transientUncommitted, .transientUnknownOutcome, .permanent].flatMap
        fun failure =>
          (List.range (defaultPersistRetries + 2)).flatMap fun attempt =>
            [false, true].map fun inputFitsHardWindow =>
              { stage, failure, attempt, inputFitsHardWindow }
  model := fun i =>
    decideCompactionPersistFallback i.stage i.failure i.attempt i.inputFitsHardWindow

end Conformance.ContractCases
