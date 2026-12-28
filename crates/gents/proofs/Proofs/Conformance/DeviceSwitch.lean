import Proofs.Store.DeviceSwitch
import Proofs.Conformance.Family

namespace DeviceSwitch

deriving instance Lean.ToJson for Eligibility, Candidate, Leave, Delivery, AfterDelivery

attribute [conformance_function] onLeave activeGone tryFollow afterDelivery requestFollowRoute transportReady withTransport

end DeviceSwitch

namespace Conformance.DeviceSwitch

open Lean
open _root_.DeviceSwitch (Candidate Eligibility)

structure ChosenInput where
  candidates : List Candidate
  deriving ToJson

structure LeadsInput where
  own : Candidate
  others : List Candidate
  deriving ToJson

private def c (key height : Nat) (eligibility : Eligibility := .eligible) : Candidate := { key, height, eligibility }

@[conformance_family]
def chosen : Conformance.Family ChosenInput (Option Candidate) where
  inputs := [[], [c 5 10], [c 5 10, c 3 12], [c 5 10, c 3 10], [c 3 10, c 5 10],
    [c 7 9, c 2 9, c 4 11, c 1 11],
    [c 1 20 .unenrolled, c 2 19 .pending, c 9 5],
    [c 1 20 .unenrolled, c 2 19 .pending],
    [c 1 10 .pending, c 2 10]].map fun candidates => { candidates }
  model := fun i => _root_.DeviceSwitch.chosen i.candidates

@[conformance_family]
def leads : Conformance.Family LeadsInput Bool where
  inputs := [
    { own := c 5 10, others := [] },
    { own := c 5 10, others := [c 3 9] },
    { own := c 5 10, others := [c 3 10] },
    { own := c 3 10, others := [c 5 10] },
    { own := c 5 10, others := [c 3 11, c 9 2] },
    { own := c 5 10, others := [c 3 20 .pending, c 9 19 .unenrolled] },
    { own := c 5 10 .pending, others := [c 3 9] },
    { own := c 5 10 .unenrolled, others := [] }]
  model := fun i => _root_.DeviceSwitch.leads i.own i.others

end Conformance.DeviceSwitch
