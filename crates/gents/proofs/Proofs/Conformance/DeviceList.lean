import Proofs.Store.DeviceList
import Proofs.Conformance.Family

namespace DeviceList

deriving instance Lean.ToJson for SetOutcome, Next, StateRecord, AdministerOutcome,
  AdministerNext, Earlier, PairingGrant, GrantCleanup

attribute [conformance_function] afterSet counts afterAdminister removesEarlier acceptsRelayedAddress
  withdrawInterruptedPairing settleInterruptedGrant

end DeviceList

namespace Conformance.DeviceList

open Lean

structure AddressInput where
  listed : Bool
  bound : Bool
  written : Nat
  previous : Option Nat
  deriving ToJson

@[conformance_family]
def acceptsPeerAddress : Conformance.Family AddressInput Bool where
  inputs := [(true, true, 1000, none), (true, true, 1000, some 999),
    (true, true, 1000, some 1000), (true, true, 1000, some 1001),
    (false, true, 1000, none), (true, false, 1000, none)].map
    fun (listed, bound, written, previous) => { listed, bound, written, previous }
  model := fun i => _root_.DeviceList.acceptsPeerAddress i.listed i.bound i.written i.previous

structure DelayInput where
  attempt : Nat
  deriving ToJson

@[conformance_family]
def retryDelayMs : Conformance.Family DelayInput Nat where
  inputs := [0, 1, 2, 6, 7, 8, 40].map fun attempt => { attempt }
  model := fun i => _root_.DeviceList.retryDelayMs i.attempt

structure AdmitInput where
  currentCount : Nat
  alreadyListed : Bool
  deriving ToJson

@[conformance_family]
def canAdmitDevice : Conformance.Family AdmitInput Bool where
  inputs := [(0, false), (1, false), (2, false), (3, false), (4, false), (3, true), (4, true)].map
    fun (currentCount, alreadyListed) => { currentCount, alreadyListed }
  model := fun i => _root_.DeviceList.canAdmitDevice i.currentCount i.alreadyListed

end Conformance.DeviceList
