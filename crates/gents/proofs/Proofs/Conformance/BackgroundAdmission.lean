import Proofs.ToolCalls.Background.Budget
import Proofs.Conformance.Family

namespace Conformance.BackgroundAdmission

open Lean

structure Input where
  name : String
  limit : Nat
  /-- Background rows already live under the parent request. -/
  live : Nat
  /-- Admissions that arrive together. -/
  attempts : Nat
  deriving ToJson

structure Output where
  admitted : Nat
  refused : Nat
  deriving ToJson

@[conformance_family]
def concurrentAdmissions : Family Input Output where
  inputs :=
    [ { name := "room_for_all", limit := 8, live := 0, attempts := 3 }
    , { name := "exactly_fills", limit := 4, live := 1, attempts := 3 }
    , { name := "more_than_room", limit := 3, live := 1, attempts := 5 }
    , { name := "full_refuses_all", limit := 2, live := 2, attempts := 3 } ]
  model := fun i =>
    let after := Background.admitSerially i.limit i.live i.attempts
    { admitted := after - i.live, refused := i.attempts - (after - i.live) }

end Conformance.BackgroundAdmission
