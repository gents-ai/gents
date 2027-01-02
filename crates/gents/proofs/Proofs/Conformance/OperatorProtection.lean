import Proofs.Tools.ToolPolicy.OperatorPaths
import Proofs.Conformance.Family

namespace Conformance.OperatorProtection

open Lean
open ToolPolicy.OperatorPaths

deriving instance ToJson for Guard, MountEntry, MountVerdict
deriving instance ToJson for ProtectionStep, ProtectionOutcome
deriving instance ToJson for Spelled, LinkTarget, LinkRefusals, CommandAccess

attribute [conformance_function] linkedRefusals commandAccess

structure MountInput where
  rootExists : Bool
  guard : Guard
  entries : List MountEntry
  deriving ToJson

structure CommandTrace where
  steps : List ProtectionStep
  deriving ToJson

structure MissingNameInput where
  guarded : List Spelled
  stored : List Spelled
  missing : List Spelled
  deriving ToJson

@[conformance_family]
def mount : Family MountInput MountVerdict where
  inputs :=
    [ ⟨true, .outside, [.ordinary]⟩
    , ⟨true, .outside, [.ordinary, .sharesOperatorObject]⟩
    , ⟨true, .namedWithin, []⟩
    , ⟨true, .uninspectable, []⟩
    , ⟨false, .unguarded, []⟩
    , ⟨true, .unguarded, [.sharesOperatorObject]⟩ ]
  model := fun input => mountVerdict input.rootExists input.guard input.entries

@[conformance_family]
def command : Family CommandTrace (List ProtectionOutcome) where
  inputs :=
    [ ⟨[.capture, .addAlias, .revalidate, .capture, .removeAlias, .revalidate]⟩
    , ⟨[.addAlias, .capture, .removeAlias, .capture]⟩ ]
  model := fun trace => runProtection false trace.steps

/-- The two spellings of two names. -/
private def spellings : List Spelled := [⟨0, 0⟩, ⟨0, 1⟩, ⟨1, 0⟩, ⟨1, 1⟩]

/-- One guarded path two names deep, asked for below an ancestor that is the
base itself, its first name, that name spelled otherwise, or another one, with
one or two names missing. -/
@[conformance_family]
def missingName : Family MissingNameInput Bool where
  inputs :=
    [[], [⟨0, 0⟩], [⟨0, 1⟩], [⟨2, 0⟩]].flatMap fun stored =>
      (spellings.map ([·]) ++ spellings.flatMap fun first => spellings.map ([first, ·])).map
        fun missing => { guarded := [⟨0, 0⟩, ⟨1, 0⟩], stored, missing }
  model := fun i => missingNamed i.guarded i.stored i.missing

end Conformance.OperatorProtection
