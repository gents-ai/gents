import Proofs.P2P.Enrollment.State
import Proofs.Conformance.Family

namespace Conformance.EnrollmentCandidateSealingKey

open Lean

structure KeyInput where
  key : Option String
  deriving ToJson

@[conformance_family]
def fields : Conformance.Family KeyInput (List String) where
  inputs := [{ key := none },
    { key := some "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a" }]
  model := fun i => Enrollment.candidateSealingKeyFields i.key

end Conformance.EnrollmentCandidateSealingKey
