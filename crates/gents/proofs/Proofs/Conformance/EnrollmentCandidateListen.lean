import Proofs.P2P.Enrollment.State
import Proofs.Conformance.Family

namespace Conformance.EnrollmentCandidateListen

open Lean

structure ListenInput where
  listen : Option String
  deriving ToJson

@[conformance_family]
def fields : Conformance.Family ListenInput (List String) where
  inputs := [{ listen := none }, { listen := some "192.0.2.1:7000" },
    { listen := some "[2001:db8::1]:7000" }]
  model := fun i => Enrollment.candidateListenFields i.listen

end Conformance.EnrollmentCandidateListen
