import Proofs.Tools.EditMatch.Batch
import Proofs.Conformance.Family

namespace Conformance.BatchEdit

open Lean Proofs.EditMatch.Batch

structure Edit where
  oldText : String
  newText : String
  replaceAll : Bool := false
  deriving ToJson

structure BatchInput where
  original : String
  edits : List Edit
  deriving ToJson

structure RejectionWire where
  index : Nat
  reason : String
  others : List Nat
  deriving ToJson

structure BatchOutput where
  result : Option String
  failures : List RejectionWire
  deriving ToJson

private def failureWire : Failure → String
  | .notFound => "not_found"
  | .ambiguous => "ambiguous"
  | .noop => "noop"
  | .overlap => "overlap"

/-- The exact rung is modeled over character offsets here. The sampled inputs have
the same matching outcome before the tolerant rungs or a regex engine is needed. -/
private def exact (original : List Char) (edit : Edit) : Observation :=
  let pattern := edit.oldText.toList
  let starts := Proofs.EditMatch.selectDisjoint pattern.length <|
    (List.range (original.length + 1 - pattern.length)).filter fun start =>
      (original.drop start).take pattern.length == pattern
  if starts.isEmpty then .error .notFound
  else if starts.length > 1 && !edit.replaceAll then .error .ambiguous
  else if edit.oldText == edit.newText then .error .noop
  else .ok (starts.map fun start => ⟨⟨start, start + pattern.length⟩, edit.newText.toList⟩)

@[conformance_family]
def decision : Family BatchInput BatchOutput where
  inputs :=
    [ ⟨"a b", []⟩
    , ⟨"one two", [⟨"one", "two", false⟩, ⟨"two", "three", false⟩]⟩
    , ⟨"one two", [⟨"two", "many", false⟩, ⟨"one ", "", false⟩]⟩
    , ⟨"a b a", [⟨"a", "x", true⟩, ⟨"b", "y", false⟩]⟩
    , ⟨"abc abc", [⟨"abc", "x", true⟩, ⟨"bc abc", "y", false⟩]⟩
    , ⟨"abcde", [⟨"abc", "first", false⟩, ⟨"b", "second", false⟩,
        ⟨"cde", "third", false⟩, ⟨"missing", "x", false⟩]⟩
    , ⟨"abc a def", [⟨"absent", "x", false⟩, ⟨"a", "y", false⟩,
        ⟨"def", "def", false⟩, ⟨"bc", "z", false⟩]⟩
    , ⟨"x", [⟨"x", "y", false⟩, ⟨"y", "z", false⟩]⟩
    , ⟨"café 🐾", [⟨"café", "tea", false⟩, ⟨"🐾", "🐈", false⟩]⟩
    ]
  model := fun i =>
    match decide i.original.toList (i.edits.map (exact i.original.toList)) with
    | .apply result => ⟨some (String.mk result), []⟩
    | .refuse failed =>
      ⟨none, failed.map fun f => ⟨f.index, failureWire f.reason, f.others⟩⟩

end Conformance.BatchEdit
