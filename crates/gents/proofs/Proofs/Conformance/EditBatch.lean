import Proofs.Tools.EditMatch.Batch
import Proofs.Conformance.Family

open Proofs.EditMatch.Batch

namespace Conformance.EditBatch

structure SpliceCase where
  start : Nat
  stop : Nat
  text : String
  deriving Lean.ToJson

structure EditCase where
  matched : Bool
  splices : List SpliceCase
  deriving Lean.ToJson

structure BatchInput where
  doc : String
  edits : List EditCase
  deriving Lean.ToJson

inductive RefusalKind
  | failed
  | noop
  | overlap
  | unchanged
  deriving Lean.ToJson

structure RefusalCase where
  kind : RefusalKind
  first : Option Nat
  second : Option Nat
  deriving Lean.ToJson

structure BatchOutput where
  applied : Option String
  skippedNoops : List Nat
  refusals : List RefusalCase
  deriving Lean.ToJson

def EditCase.result (e : EditCase) : EditResult :=
  if e.matched then
    .matched (e.splices.map fun s => { start := s.start, stop := s.stop, text := s.text.toList })
  else .failed

def RefusalCase.of : Refusal → RefusalCase
  | .failed i => { kind := .failed, first := some i, second := none }
  | .noop i => { kind := .noop, first := some i, second := none }
  | .overlap i j => { kind := .overlap, first := some i, second := some j }
  | .unchanged => { kind := .unchanged, first := none, second := none }

def matchedEdit (splices : List (Nat × Nat × String)) : EditCase :=
  { matched := true, splices := splices.map fun (start, stop, text) => { start, stop, text } }

def failedEdit : EditCase := { matched := false, splices := [] }

/-- Case text is ASCII, so the model's character indices equal the byte
offsets production splices at. -/
@[conformance_family]
def decide : Conformance.Family BatchInput BatchOutput where
  inputs :=
    [ { doc := "hello world", edits := [matchedEdit [(0, 5, "howdy")]] }
    , { doc := "alpha beta gamma"
      , edits :=
          [ matchedEdit [(0, 5, "ALPHA")], matchedEdit [(6, 10, "BETA")]
          , matchedEdit [(11, 16, "GAMMA")] ] }
    , { doc := "alpha beta gamma"
      , edits :=
          [ matchedEdit [(11, 16, "GAMMA")], matchedEdit [(6, 10, "BETA")]
          , matchedEdit [(0, 5, "ALPHA")] ] }
    , { doc := "abcdef", edits := [matchedEdit [(0, 3, "X")], matchedEdit [(3, 6, "Y")]] }
    , { doc := "abcdef", edits := [matchedEdit [(0, 4, "X")], matchedEdit [(2, 6, "Y")]] }
    , { doc := "abcdef", edits := [matchedEdit [(0, 6, "X")], matchedEdit [(2, 3, "Y")]] }
    , { doc := "abcdef", edits := [matchedEdit [(3, 3, "X")], matchedEdit [(3, 3, "Y")]] }
    , { doc := "abcdef"
      , edits := [matchedEdit [(0, 1, "A")], failedEdit, matchedEdit [(5, 6, "F")]] }
    , { doc := "abcdef", edits := [matchedEdit [(0, 1, "A")], matchedEdit [(2, 4, "cd")]] }
    , { doc := "abcdef", edits := [matchedEdit [(0, 2, "ab")], matchedEdit [(1, 3, "X")]] }
    , { doc := "a-a-a", edits := [matchedEdit [(0, 1, "bb"), (2, 3, "bb"), (4, 5, "bb")]] }
    , { doc := "abcdef"
      , edits :=
          [ matchedEdit [(0, 2, "ab")], failedEdit, matchedEdit [(1, 3, "X")]
          , matchedEdit [(4, 6, "Z")], matchedEdit [(5, 6, "Q")] ] }
    , { doc := "foobar", edits := [matchedEdit [(0, 3, "foobar")], matchedEdit [(3, 6, "")]] }
    , { doc := "abcc", edits := [matchedEdit [(0, 2, "abc"), (3, 4, "")]] }
    , { doc := "abcdef", edits := [matchedEdit [(1, 3, "bc")]] }
    , { doc := "abcdef", edits := [matchedEdit [(0, 2, "ab")], matchedEdit [(4, 6, "ef")]] }
    , { doc := "abcdef", edits := [matchedEdit [(0, 3, "X")], matchedEdit [(3, 3, "Y")]] }
    , { doc := "abcdefghij"
      , edits :=
          [ matchedEdit [(0, 2, "X")], matchedEdit [(4, 6, "Y")], matchedEdit [(5, 7, "Z")]
          , matchedEdit [(1, 3, "W")], matchedEdit [(8, 9, "V")] ] } ]
  model := fun input =>
    match decideBatch input.doc.toList (input.edits.map EditCase.result) with
    | .applied result skippedNoops =>
        { applied := some (String.mk result), skippedNoops, refusals := [] }
    | .refused refusals =>
        { applied := none, skippedNoops := [], refusals := refusals.map RefusalCase.of }

end Conformance.EditBatch
