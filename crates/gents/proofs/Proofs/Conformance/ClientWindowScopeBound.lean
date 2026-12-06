import Proofs.Clients.ClientShell.ObservationScope
import Proofs.Conformance.Family

/-! `ClientWindowScope.delivers` over the bound TLA `WindowIndependence`
checks: a registered window selecting one of two nodes or none. -/
namespace ClientWindowScope.Bound

inductive Node where
  | n1 | n2
  deriving Lean.ToJson

/-- A registered window's selection; `none` selects no node. -/
inductive Selection where
  | none | n1 | n2
  deriving Lean.ToJson

def Node.index : Node → Nat
  | .n1 => 0
  | .n2 => 1

def Selection.node : Selection → Option Node
  | .none => Option.none
  | .n1 => some .n1
  | .n2 => some .n2

/-- Whether a delivery scoped to `node` reaches a registered window that
selects `selected`. -/
def delivers (selected : Selection) (node : Node) : Bool :=
  ClientWindowScope.delivers (fun _ => some (selected.node.map Node.index)) 0 node.index

/-- The installing and requested identities are compared in the same DID
namespace, represented here by the two bounded nodes. -/
def packNodeMatches (installing requested : Node) : Bool :=
  ClientWindowScope.packNodeMatches installing.index requested.index

attribute [conformance_function] delivers packNodeMatches

open ClientWindowScope in
attribute [conformance_function] startsUxWatch cancelsUxWatchOnSelect

end ClientWindowScope.Bound
