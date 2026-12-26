import Proofs.P2P.DeviceChannel
import Proofs.Conformance.Family

namespace DeviceChannel

deriving instance Lean.ToJson for Ask, Verdict

attribute [conformance_function] admit takesAnswer approvalNames

end DeviceChannel

namespace Conformance.DeviceChannel

open Lean

structure TimesInput where
  first : Nat
  now : Nat
  deriving ToJson

@[conformance_family]
def fresh : Conformance.Family TimesInput Bool where
  inputs := [(1000, 1000), (1000, 1060), (1000, 1061), (1060, 1000), (1061, 1000),
    (0, 0), (0, 61)].map fun (first, now) => { first, now }
  model := fun i => _root_.DeviceChannel.fresh i.first i.now

@[conformance_family]
def remembered : Conformance.Family TimesInput Bool where
  inputs := [(1000, 1000), (1000, 1120), (1000, 1121), (0, 500)].map
    fun (first, now) => { first, now }
  model := fun i => _root_.DeviceChannel.remembered i.first i.now

end Conformance.DeviceChannel
