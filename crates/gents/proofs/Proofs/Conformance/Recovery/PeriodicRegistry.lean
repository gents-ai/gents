import Proofs.Runtime.Recovery.Sweeps.Registry
import Proofs.Conformance.Functions.Session
import Proofs.Conformance.Family

namespace Conformance.PeriodicRecovery

open Lean Recovery

deriving instance ToJson for PeriodicRecoveryLane, PeriodicSweepKind

attribute [conformance_function]
  Recovery.periodicSweepLane
  Recovery.recoveredRequestState

structure SweepInput where
  sweepId : String
  deriving ToJson

structure SweepOutput where
  position : Option Nat
  rustFunction : Option String
  runsAfterSessionMessage : Bool
  lane : Option String
  deriving ToJson

@[conformance_family]
def registry : Family SweepInput SweepOutput where
  inputs := registeredRecoverySweepIds.map fun sweepId => { sweepId }
  model := fun i =>
    { position := periodicRecoveryTickPosition i.sweepId
      rustFunction := periodicRecoveryTickFunction i.sweepId
      runsAfterSessionMessage := runsAfterSessionMessageSweep i.sweepId
      lane := (periodicRecoveryLane i.sweepId).map PeriodicRecoveryLane.toContract }

end Conformance.PeriodicRecovery
