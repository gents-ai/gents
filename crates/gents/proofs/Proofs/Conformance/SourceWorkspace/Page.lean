import Proofs.Pack.SourceBuild
import Proofs.Conformance.Family

/-! The hand-chosen family of the page slice: what the bundle check admits. -/

namespace Conformance.PageBundle

open Pack.PageBuild

deriving instance Lean.ToJson for Bundle

structure Input where
  moduleBlank : Bool
  moduleBytes : Nat
  cssBytes : Nat
  importsAllowed : Bool
  lintClean : Bool
  deriving Lean.ToJson

def cases : List Input :=
  [ ⟨false, 1, 0, true, true⟩, ⟨true, 0, 0, true, true⟩, ⟨true, 3, 0, true, true⟩
  , ⟨false, 1048576, 1048576, true, true⟩, ⟨false, 1048577, 0, true, true⟩
  , ⟨false, 1, 1048577, true, true⟩, ⟨false, 1048577, 1048577, true, true⟩
  , ⟨false, 1, 0, false, true⟩, ⟨false, 1, 0, true, false⟩, ⟨false, 1, 0, false, false⟩
  , ⟨false, 1048577, 0, false, false⟩ ]

/-- `Pack.PageBuild.bundleAdmitted`: a module that is not blank, each part at
and past its own limit, the import allowance and the lint, in the order the
refusals are reported. -/
@[conformance_family]
def admission : Family Input Bundle where
  inputs := cases
  model := fun input =>
    bundleAdmitted input.moduleBlank input.moduleBytes input.cssBytes input.importsAllowed
      input.lintClean

theorem admission_cases :
    cases.map admission.model =
    [.admitted, .emptyModule, .emptyModule, .admitted, .moduleTooLarge, .cssTooLarge,
     .moduleTooLarge, .foreignImport, .lintFailed, .foreignImport, .moduleTooLarge] := by decide

end Conformance.PageBundle
