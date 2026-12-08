import Proofs.Conformance.Family

namespace Conformance.ParkedUnassigned

open Lean

/-- The owning Agent may fail a parked request at once because the Agent is no
longer assigned. Mirrors `TerminalAuthority::ParkedUnassigned`: the row must
still be finalizable from waiting (`canFinalize`), unleased (admission released),
not interrupted, and fenced to the generation the owner holds. This decides the
Rust premise that the Lean edge `fail_backend_wait_agent_gone` carries
operationally. -/
structure AuthorizeInput where
  canFinalize : Bool
  leased : Bool
  interrupted : Bool
  generationMatches : Bool
  deriving ToJson

@[conformance_family]
def parkedUnassignedAuthorized : Family AuthorizeInput Bool where
  inputs :=
    [ ⟨true, false, false, true⟩, ⟨true, true, false, true⟩,
      ⟨true, false, true, true⟩, ⟨true, false, false, false⟩,
      ⟨false, false, false, true⟩, ⟨true, false, false, true⟩ ]
  model := fun i => i.canFinalize && !i.leased && !i.interrupted && i.generationMatches

end Conformance.ParkedUnassigned
