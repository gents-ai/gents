import Proofs.Documents.Configuration
import Proofs.Conformance.Family

namespace Conformance.PackInstallVariables

open Lean Configuration

structure NestedValue where
  present : Bool
  value : Option String := none
  deriving ToJson

private def toNested : Option (Option String) → NestedValue
  | none => { present := false }
  | some inner => { present := true, value := inner }

private def fromNested (v : NestedValue) : Option (Option String) :=
  if v.present then some v.value else none

structure VariablesInput where
  dependency : Bool
  installed : Bool
  previous : NestedValue
  overrideValue : NestedValue
  ambient : Option String
  deriving ToJson

private def previousCases : List (Option (Option String)) :=
  [none, some none, some (some "previous")]

private def overrideCases : List (Option (Option String)) :=
  [none, some none, some (some "override")]

@[conformance_family]
def installVariables : Conformance.Family VariablesInput NestedValue where
  inputs :=
    [false, true].flatMap fun dependency =>
      [false, true].flatMap fun installed =>
        previousCases.flatMap fun previous =>
          overrideCases.flatMap fun overrideValue =>
            ([none, some "ambient"] : List (Option String)).map fun ambient =>
              {
                dependency
                installed
                previous := toNested previous
                overrideValue := toNested overrideValue
                ambient
              }
  model := fun i =>
    toNested (resolvePackInstallVariable i.dependency i.installed
      (fromNested i.previous) (fromNested i.overrideValue) i.ambient)

end Conformance.PackInstallVariables
