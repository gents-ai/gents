import Proofs.Clients.ClientShell.SeenMerge
import Proofs.Conformance.Family

namespace Conformance.SeenMerge

open Lean

structure JoinInput where
  cap : Nat
  own : List String
  stored : List String
  deriving ToJson

structure JoinOutput where
  joined : List String
  deriving ToJson

/-- A copy and storage apart, overlapping, the same or one empty; a copy
behind storage or ahead of it; a cap that cuts storage's tail, what only the
copy holds, or both, including a join with what was just written back; and a
copy holding an item twice. -/
@[conformance_family]
def openedJoin : Conformance.Family JoinInput JoinOutput where
  inputs := [
    { cap := 5, own := ["a"], stored := ["b"] },
    { cap := 5, own := ["c", "a"], stored := ["b", "a"] },
    { cap := 5, own := ["b", "a"], stored := ["b", "a"] },
    { cap := 5, own := [], stored := ["b", "a"] },
    { cap := 5, own := ["a"], stored := [] },
    { cap := 5, own := ["a"], stored := ["b", "a"] },
    { cap := 5, own := ["a", "b"], stored := ["b", "a"] },
    { cap := 2, own := ["a", "b"], stored := ["c", "a", "b"] },
    { cap := 3, own := ["d", "e", "a"], stored := ["b", "a"] },
    { cap := 2, own := ["d", "e"], stored := ["b", "a"] },
    { cap := 3, own := ["a", "b", "c"], stored := ["x", "a", "b"] },
    { cap := 0, own := ["a"], stored := ["b"] },
    { cap := 5, own := ["c", "a", "c"], stored := ["a"] }
  ]
  model := fun i => { joined := _root_.SeenMerge.openedJoin i.cap i.own i.stored }

end Conformance.SeenMerge
