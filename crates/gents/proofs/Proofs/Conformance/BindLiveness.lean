import Proofs.Pack.BindLiveness
import Proofs.Conformance.Family

namespace Conformance.PackBindLiveness

open Lean Pack.BindLiveness

structure SweepInput where
  olderThanThreshold : Bool
  ownerAlive : Bool
  deriving ToJson

@[conformance_family]
def sweep : Family SweepInput String where
  inputs :=
    [ { olderThanThreshold := false, ownerAlive := false }
    , { olderThanThreshold := false, ownerAlive := true }
    , { olderThanThreshold := true, ownerAlive := false }
    , { olderThanThreshold := true, ownerAlive := true } ]
  model := fun i =>
    match sweepAction i.olderThanThreshold i.ownerAlive with
    | .keep => "keep"
    | .remove => "remove"

end Conformance.PackBindLiveness
