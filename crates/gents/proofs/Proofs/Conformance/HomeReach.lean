import Proofs.Store.HomeReach
import Proofs.Conformance.Family

namespace HomeReach

deriving instance Lean.ToJson for Port, Host, Reach, Kept

attribute [conformance_function] listenPort restartsFresh reach

end HomeReach

namespace Conformance.HomeReach

open Lean

structure FollowInput where
  stated : Option Nat
  bound : Nat
  listen : Option Nat
  listed : Nat
  deriving ToJson

structure WaitInput where
  attempt : Nat
  deriving ToJson

@[conformance_family]
def waitDelayMs : Conformance.Family WaitInput (Option Nat) where
  inputs := [0, 1, 2, 3, 4, 5, 40].map fun attempt => { attempt }
  model := fun i => _root_.HomeReach.waitDelayMs i.attempt

@[conformance_family]
def follow : Conformance.Family FollowInput _root_.HomeReach.Kept where
  inputs := [
    { stated := none, bound := 7001, listen := some 7001, listed := 7001 },
    { stated := none, bound := 7002, listen := some 7001, listed := 7001 },
    { stated := some 9000, bound := 7001, listen := some 7001, listed := 7001 },
    { stated := some 9000, bound := 7002, listen := some 7001, listed := 9000 },
    { stated := none, bound := 7001, listen := some 7001, listed := 9000 },
    { stated := none, bound := 7001, listen := none, listed := 7003 }]
  model := fun i => _root_.HomeReach.follow i.stated i.bound { listen := i.listen, listed := i.listed }

end Conformance.HomeReach
