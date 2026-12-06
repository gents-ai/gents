import Proofs.Store.CustomCrdts
import Proofs.Conformance.Family

namespace CustomCrdts

deriving instance Lean.ToJson for Role, Registration, Outcome, Disposition, Observation

end CustomCrdts

namespace Conformance.CustomCrdts

open Lean

/-- A list as a composed binary carries it: distinct names, a repeated name,
and names that only look alike. -/
@[conformance_family]
def registrations : Family _root_.CustomCrdts.Registration _root_.CustomCrdts.Outcome where
  inputs :=
    [ ⟨[]⟩
    , ⟨["yrs"]⟩
    , ⟨["maxreg"]⟩
    , ⟨["maxreg", "ccounter"]⟩
    , ⟨["maxreg", "maxreg"]⟩
    , ⟨["maxreg", "ccounter", "maxreg"]⟩
    , ⟨["maxreg", "ccounter", "ccounter", "maxreg"]⟩
    , ⟨["maxreg", "max_reg", "maxreg2"]⟩
    ]
  model := _root_.CustomCrdts.accept

structure DispositionOutput where
  disposition : _root_.CustomCrdts.Disposition
  named : Option String
  offersFreshStart : Bool
  deriving ToJson

/-- A store this build can read opens; one holding a type it lacks is refused,
naming that type, and is never offered a fresh start. -/
@[conformance_family]
def disposition : Family _root_.CustomCrdts.Observation DispositionOutput where
  inputs := [⟨none⟩, ⟨some "yrs"⟩, ⟨some "maxreg"⟩]
  model := fun o =>
    ⟨_root_.CustomCrdts.disposition o, _root_.CustomCrdts.named o,
      _root_.CustomCrdts.offersFreshStart o⟩

end Conformance.CustomCrdts
