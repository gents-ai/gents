import Proofs.Documents.VoiceDictionary
import Proofs.Conformance.Family

/-! Hand-chosen conformance family for `VoiceDictionary.layerGlossaries`:
insertion order, case-insensitive ASCII replacement in place, Unicode whitespace
trimming, non-ASCII case preservation, multi-layer overrides, empty layers, and
within-layer replacement. -/

namespace Conformance.VoiceDictionary

open Lean _root_.VoiceDictionary

deriving instance ToJson for GlossaryTerm

structure LayeringInput where
  name : String
  layers : List (List GlossaryTerm)
  deriving ToJson

def layeringCases : List LayeringInput :=
  [ { name := "empty_layers"
      layers := [] }
  , { name := "single_empty_layer"
      layers := [[]] }
  , { name := "single_layer_preserves_order"
      layers :=
        [ [ { term := "sagax", heardAs := ["Saga X"] }
          , { term := "defradb" }
          , { term := "Gents", heardAs := ["Jans"], about := some "agent runtime" } ] ] }
  , { name := "overlay_replaces_in_place_case_insensitively_and_appends"
      layers :=
        [ [ { term := "sagax", heardAs := ["Saga X"] }
          , { term := "defradb" } ]
        , [ { term := "Sagax", heardAs := ["Saga X", "Sega X"], about := some "a project" }
          , { term := "Gents", heardAs := ["Jans"] } ] ] }
  , { name := "overlay_replaces_middle_and_last_entries_in_place"
      layers :=
        [ [ { term := "alpha" }
          , { term := "beta", about := some "first" }
          , { term := "gamma", heardAs := ["gam"] } ]
        , [ { term := "GAMMA", heardAs := [] }
          , { term := "BETA", about := none }
          , { term := "delta" } ] ] }
  , { name := "unicode_whitespace_trimmed_on_key_match"
      layers :=
        [ [ { term := "sagax", heardAs := ["Saga X"] }
          , { term := "herdr" } ]
        , [ { term := " \u00a0SAGAX\u2003", heardAs := ["Sega X"], about := some "trimmed" } ] ] }
  , { name := "non_ascii_case_stays_distinct"
      layers :=
        [ [ { term := "Élan", heardAs := ["Alan"] } ]
        , [ { term := "élan", heardAs := ["Ellen"] } ] ] }
  , { name := "three_layers_with_empty_middle_and_repeated_override"
      layers :=
        [ [ { term := "sagax", about := some "v1" }
          , { term := "vera" } ]
        , []
        , [ { term := "SAGAX", about := some "v2" }
          , { term := "nuclei" } ]
        , [ { term := "Sagax", heardAs := ["Saga X"], about := some "v3" } ] ] }
  , { name := "duplicate_key_within_same_layer_replaces_in_place"
      layers :=
        [ [ { term := "sagax", about := some "first" }
          , { term := "defradb" }
          , { term := "SAGAX", about := some "second" } ] ] }
  ]

@[conformance_family]
def glossaryLayering : Conformance.Family LayeringInput (List GlossaryTerm) where
  inputs := layeringCases
  model := fun i => layerGlossaries i.layers

end Conformance.VoiceDictionary
