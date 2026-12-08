import Proofs.ToolCalls.ToolDispatch
import Proofs.Conformance.Family

namespace ToolDispatch

deriving instance Lean.ToJson for PersistenceFailure, PersistenceStage, PersistenceAction

attribute [conformance_function] persistenceFailureAction

end ToolDispatch

namespace Conformance.ToolDispatchPersistence

open Lean

structure StreakInput where
  streak : Nat
  deriving ToJson

@[conformance_family]
def refusalStreak : Family StreakInput Bool where
  inputs := (List.range 6).map fun streak => { streak }
  model := fun i => ToolDispatch.refusalsExhausted i.streak

end Conformance.ToolDispatchPersistence
