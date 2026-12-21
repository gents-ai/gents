import Proofs.Runtime.Recovery.CrashAwareness
import Proofs.Conformance.Family

namespace Recovery.CrashAwareness

deriving instance Lean.ToJson for PriorProcessState, PreviousRunExit, StartupRecoveryDecision

structure PriorExitInput where
  priorState : Option PriorProcessState
  deriving Lean.ToJson

/-- Exhaustive 6-case conformance family over `Option PriorProcessState` for
`Recovery.CrashAwareness.classifyPreviousExit`. -/
@[conformance_family]
def classifyPreviousExitCases : Conformance.Family PriorExitInput PreviousRunExit where
  inputs :=
    [ { priorState := none }
    , { priorState := some .uninitialized }
    , { priorState := some .recovering }
    , { priorState := some .ready }
    , { priorState := some .shuttingDown }
    , { priorState := some .shutdown } ]
  model := fun i => classifyPreviousExit i.priorState

/-- Exhaustive 16-case conformance function over the full domain of
`Recovery.CrashAwareness.decideStartupRecovery`. -/
@[conformance_function]
def decideStartupRecoveryCase
    (previousExit : PreviousRunExit) (recoveredAny recoveryFailed : Bool) :
    StartupRecoveryDecision :=
  decideStartupRecovery { previousExit, recoveredAny, recoveryFailed }

end Recovery.CrashAwareness
