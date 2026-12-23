import Proofs.Store.StoreHandoff
import Proofs.Conformance.Family
import Lean

namespace StoreHandoff

deriving instance Lean.ToJson for HolderKind, Decision, CliOfflineAction

attribute [conformance_function] decideHeld cliOfflineAction

end StoreHandoff

namespace Conformance.StoreHandoff
open Lean _root_.StoreHandoff

/-- `held` with `holder_kind` and `releasing` names the holder's declaration in
its lock file; `free` carries `holder_kind := .runtime` and `releasing := false`. -/
structure ObservationWire where
  held : Bool
  holder_kind : HolderKind
  releasing : Bool
  deriving ToJson

def ObservationWire.toObservation (wire : ObservationWire) : Observation :=
  if wire.held then .held wire.holder_kind wire.releasing else .free

@[conformance_family]
def decisions : Conformance.Family ObservationWire Decision where
  inputs := [
    { held := false, holder_kind := .runtime, releasing := false },
    { held := true, holder_kind := .runtime, releasing := false },
    { held := true, holder_kind := .runtime, releasing := true },
    { held := true, holder_kind := .cli, releasing := false },
    { held := true, holder_kind := .cli, releasing := true },
    { held := true, holder_kind := .unknown, releasing := false },
    { held := true, holder_kind := .unknown, releasing := true }
  ]
  model := fun i => decide i.toObservation

/-- `directory_held` names whether the engine's own lock on the data directory
is held when the holder releases; the output is whether the store lock is
then free. -/
structure ReleaseWire where
  directory_held : Bool
  deriving ToJson

@[conformance_family]
def release : Conformance.Family ReleaseWire Bool where
  inputs := [{ directory_held := false }, { directory_held := true }]
  model := fun i => mayRelease (if i.directory_held then .held else .free)

end Conformance.StoreHandoff
