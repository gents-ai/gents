import Proofs.Tools.SourceInstall
import Proofs.Conformance.Functions.Pack
import Proofs.Conformance.Functions.Tools

/-! The hand-chosen family of the view slice: an install that binds lenses. -/

namespace Conformance.SourceInstallLenses

open Lean _root_.SourceInstall

deriving instance ToJson for LensRef, LensObserved

/-- What the plan publishes. -/
inductive PlanKind where
  | plugin
  | page
  | view
  | migration
  deriving DecidableEq, Repr, ToJson

/-- One install with the lenses its frozen plan binds and what the publishing
transaction observed of each lens workspace. A view binds at most the first
of `lenses`. -/
structure Input where
  name : String
  own : Step
  plan : PlanKind
  lenses : List LensRef
  observed : List LensObserved
  deriving ToJson

def planOf (input : Input) : Plan :=
  match input.plan with
  | .plugin => .plugin
  | .page => .page
  | .view => .view input.lenses.head?
  | .migration => .migration input.lenses

def rename : LensRef := ⟨"rename", "lens-a"⟩
def split : LensRef := ⟨"split", "lens-b"⟩

def cases : List Input :=
  [ ⟨"view_without_a_lens", .admit, .view, [], []⟩
  , ⟨"view_over_its_lens", .admit, .view, [rename], [⟨"rename", .admit, "lens-a", .view⟩]⟩
  , ⟨"view_with_its_lens_left_out", .admit, .view, [rename], []⟩
  , ⟨"view_over_another_build_of_its_lens", .admit, .view, [rename],
      [⟨"rename", .admit, "lens-z", .view⟩]⟩
  , ⟨"view_over_a_lens_built_for_a_migration", .admit, .view, [rename],
      [⟨"rename", .admit, "lens-a", .migration⟩]⟩
  , ⟨"view_over_a_stale_lens", .admit, .view, [rename],
      [⟨"rename", .refuseStale, "lens-a", .view⟩]⟩
  , ⟨"view_over_a_lens_another_node_attested", .admit, .view, [rename],
      [⟨"rename", .refuseForeignAttestor, "lens-a", .view⟩]⟩
  , ⟨"view_over_another_workspaces_lens", .admit, .view, [rename],
      [⟨"split", .admit, "lens-a", .view⟩]⟩
  , ⟨"view_refused_itself", .refuseStale, .view, [rename],
      [⟨"rename", .admit, "lens-a", .view⟩]⟩
  , ⟨"migration_over_both_lenses", .admit, .migration, [rename, split],
      [⟨"rename", .admit, "lens-a", .migration⟩, ⟨"split", .admit, "lens-b", .migration⟩]⟩
  , ⟨"migration_with_one_lens_left_out", .admit, .migration, [rename, split],
      [⟨"rename", .admit, "lens-a", .migration⟩]⟩
  , ⟨"migration_over_a_lens_built_for_a_view", .admit, .migration, [rename],
      [⟨"rename", .admit, "lens-a", .view⟩]⟩
  , ⟨"plugin_binds_nothing", .admit, .plugin, [], []⟩
  , ⟨"page_binds_nothing", .admit, .page, [], []⟩ ]

/-- `SourceInstall.admittedWith`: the lenses an install needs are read from
its frozen plan, and each must be admitted, be the build the plan pins and
have been built for the plan's use. -/
@[conformance_family]
def admission : Family Input Bool where
  inputs := cases
  model := fun input => admittedWith input.own (planOf input) input.observed

theorem admission_cases :
    cases.map admission.model =
    [true, true, false, false, false, false, false, false, false, true, false, false, true,
     true] := by decide

end Conformance.SourceInstallLenses
