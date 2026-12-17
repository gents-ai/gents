import Proofs.Pack.PinMigration
import Proofs.Conformance.Family

deriving instance Lean.ToJson for PackPinMigration.Pin, PackPinMigration.PinOutcome,
  PackPinMigration.PinObservation, PackPinMigration.Publication

attribute [conformance_function]
  PackPinMigration.stage PackPinMigration.stageDangling PackPinMigration.publish
  PackPinMigration.pinHandoff

namespace Conformance.PackPinMigration

open Lean _root_.PackPinMigration

structure PublicationInput where
  name : String
  admitted : Bool
  pins : List PinObservation
  deriving ToJson

/-- Every observation is one the publishing transaction can make: a pin of a
plugin it replaces (`replacing`) is the replaced digest or another, a named
Tools document is one whose previous pin was staged, and a first install
replaces nothing. -/
def publicationCases : List PublicationInput :=
  [ ⟨"admitted_without_tools", true, []⟩
  , ⟨"not_admitted", false, [⟨true, true, .previous, true, true⟩]⟩
  , ⟨"moves_its_pin", true, [⟨true, true, .previous, true, true⟩]⟩
  , ⟨"a_custom_pin_refuses", true, [⟨false, true, .different, true, true⟩]⟩
  , ⟨"an_unnamed_previous_pin_refuses", true, [⟨false, true, .previous, true, true⟩]⟩
  , ⟨"an_unpinned_tool_follows", true, [⟨false, true, .unpinned, true, true⟩]⟩
  , ⟨"pin_changed_since_it_was_prepared", true, [⟨true, true, .previous, false, true⟩]⟩
  , ⟨"signer_may_not_write_the_tools", true, [⟨true, true, .previous, true, false⟩]⟩
  , ⟨"one_of_two_cannot_move", true,
      [⟨true, true, .previous, true, true⟩, ⟨true, true, .previous, false, true⟩]⟩
  , ⟨"a_custom_pin_beside_a_moved_one", true,
      [⟨true, true, .previous, true, true⟩, ⟨false, true, .different, true, true⟩]⟩
  , ⟨"a_custom_pin_beside_one_that_cannot_move", true,
      [⟨true, true, .previous, false, true⟩, ⟨false, true, .different, true, true⟩]⟩
  , ⟨"a_first_install_under_a_pin", true, [⟨false, false, .different, true, true⟩]⟩ ]

/-- `PackPinMigration.publication`: the one transaction of a plugin install
publishes the artifact and moves every pin it staged, or publishes nothing. -/
@[conformance_family]
def publication : Family PublicationInput Publication where
  inputs := publicationCases
  model := fun input => _root_.PackPinMigration.publication input.admitted input.pins

theorem publication_cases :
    publicationCases.map publication.model =
    [.published, .refused, .published, .conflicted, .conflicted, .published, .aborted, .aborted,
     .aborted, .conflicted, .conflicted, .conflicted] := by decide

end Conformance.PackPinMigration
