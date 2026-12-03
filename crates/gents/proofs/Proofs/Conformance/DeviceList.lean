import Proofs.Store.DeviceList
import Proofs.Conformance.Family

namespace DeviceList

deriving instance Lean.ToJson for SetOutcome, Next, StateRecord, AdministerOutcome,
  AdministerNext, Earlier

attribute [conformance_function] afterSet counts afterAdminister removesEarlier

end DeviceList

namespace Conformance.DeviceList

open Lean

structure DelayInput where
  attempt : Nat
  deriving ToJson

@[conformance_family]
def retryDelayMs : Conformance.Family DelayInput Nat where
  inputs := [0, 1, 2, 6, 7, 8, 40].map fun attempt => { attempt }
  model := fun i => _root_.DeviceList.retryDelayMs i.attempt

end Conformance.DeviceList
