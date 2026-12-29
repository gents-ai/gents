import Proofs.Store.Identity.Household
import Proofs.Conformance.Family

namespace Conformance.CreateGates

open Lean Identity.Household

structure Input where
  resource : String
  deriving ToJson

/-- The relation every collection of a resource binds, over every resource of
every built-in policy. -/
@[conformance_family]
def binds : Family Input (Option String) where
  inputs := (policy.map (·.name) ++ separatelyGoverned.map (·.1)).map (⟨·⟩)
  model := fun i => boundRelation i.resource

end Conformance.CreateGates
