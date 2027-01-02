import Proofs.Documents.Configuration
import Proofs.Conformance.Family

namespace Conformance.PackInstallUpgrade

open Lean Configuration

structure UpgradeInput where
  previous : Option String
  supplied : Option String
  deriving ToJson

@[conformance_family]
def upgrade : Conformance.Family UpgradeInput (Option String) where
  inputs :=
    ([none, some "old"] : List (Option String)).flatMap fun previous =>
      ([none, some "new"] : List (Option String)).map fun supplied =>
        { previous, supplied }
  model := fun i => resolvePackUpgradeVariable i.previous i.supplied

end Conformance.PackInstallUpgrade
