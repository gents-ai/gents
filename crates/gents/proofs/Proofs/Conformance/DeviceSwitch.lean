import Proofs.Store.DeviceSwitch
import Proofs.Conformance.Family

namespace DeviceSwitch

deriving instance Lean.ToJson for Candidate, Leave, Delivery, AfterDelivery

attribute [conformance_function] onLeave activeGone tryFollow afterDelivery

end DeviceSwitch

namespace Conformance.DeviceSwitch

open Lean
open _root_.DeviceSwitch (Candidate)

structure ChosenInput where
  candidates : List Candidate
  deriving ToJson

structure LeadsInput where
  own : Candidate
  others : List Candidate
  deriving ToJson

private def c (key height : Nat) : Candidate := { key, height }

@[conformance_family]
def chosen : Conformance.Family ChosenInput (Option Candidate) where
  inputs := [[], [c 5 10], [c 5 10, c 3 12], [c 5 10, c 3 10], [c 3 10, c 5 10],
    [c 7 9, c 2 9, c 4 11, c 1 11]].map fun candidates => { candidates }
  model := fun i => _root_.DeviceSwitch.chosen i.candidates

@[conformance_family]
def leads : Conformance.Family LeadsInput Bool where
  inputs := [
    { own := c 5 10, others := [] },
    { own := c 5 10, others := [c 3 9] },
    { own := c 5 10, others := [c 3 10] },
    { own := c 3 10, others := [c 5 10] },
    { own := c 5 10, others := [c 3 11, c 9 2] }]
  model := fun i => _root_.DeviceSwitch.leads i.own i.others

end Conformance.DeviceSwitch
