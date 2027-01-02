import Proofs.P2P.Enrollment.AutoRenewal
import Proofs.Conformance.Family

namespace Conformance.RenewalRetry

open Lean

structure RetryInput where
  remaining : Nat
  attempts : Nat
  deriving ToJson

@[conformance_family]
def retry : Conformance.Family RetryInput Nat where
  inputs :=
    ([1, 60, 3600, 86400, 604800] : List Nat).flatMap fun remaining =>
      ([0, 1, 2, 5, 9] : List Nat).map fun attempts =>
        { remaining, attempts }
  model := fun i => Enrollment.AutoRenewal.unansweredRetrySeconds i.remaining i.attempts

end Conformance.RenewalRetry
