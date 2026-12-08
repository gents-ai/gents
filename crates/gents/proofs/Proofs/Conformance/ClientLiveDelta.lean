import Proofs.Clients.ClientShell.ObservationOrdering
import Proofs.Conformance.Family

namespace Conformance.ClientLiveDeltaContracts

open Lean

structure CursorInput where
  base : Option Nat
  current : Option Nat
  terminal : Bool
  deriving ToJson

structure CursorOutput where
  accepted : Bool
  deriving ToJson

@[conformance_family]
def cursor : Family CursorInput CursorOutput where
  inputs :=
    let cursors : List (Option Nat) := [none, some 0, some 1]
    cursors.flatMap fun base => cursors.flatMap fun current =>
      [false, true].map fun terminal => { base, current, terminal }
  model := fun i => { accepted := ClientLiveDelta.accepts i.base i.current i.terminal }

structure EmptyBaseInput where
  current : Option Nat
  terminal : Bool
  deriving ToJson

/-- Whether a follower with no prior live text adopts the cursor it is shown. -/
@[conformance_family]
def emptyBase : Family EmptyBaseInput Bool where
  inputs :=
    [none, some 0, some 1].flatMap fun current =>
      [false, true].map fun terminal => { current, terminal }
  model := fun i => ClientLiveDelta.startsFromEmpty true i.current i.terminal

end Conformance.ClientLiveDeltaContracts
