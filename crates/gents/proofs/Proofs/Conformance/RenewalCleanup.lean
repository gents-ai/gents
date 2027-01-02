import Proofs.P2P.Enrollment.AutoRenewal
import Proofs.Conformance.Family

namespace Conformance.RenewalCleanup

open Lean

structure CleanupInput where
  owned : Bool
  verified : Bool
  expires : Nat
  now : Nat
  deriving ToJson

@[conformance_family]
def cleanup : Conformance.Family CleanupInput Bool where
  inputs :=
    [false, true].flatMap fun owned =>
      [false, true].flatMap fun verified =>
        ([0, 1, 2] : List Nat).map fun expires =>
          { owned, verified, expires, now := 1 }
  model := fun i => Enrollment.AutoRenewal.mayPruneRenewal i.owned i.verified i.expires i.now

end Conformance.RenewalCleanup
