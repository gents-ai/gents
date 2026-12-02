import Proofs.Tools.EditMatch.Model

namespace Proofs.EditMatch.Batch

structure Span where
  start : Nat
  stop : Nat
  deriving DecidableEq, Repr

structure Patch where
  span : Span
  replacement : List Char
  deriving DecidableEq, Repr

inductive Failure
  | notFound
  | ambiguous
  | noop
  | overlap
  deriving DecidableEq, Repr

structure Rejection where
  index : Nat
  reason : Failure
  others : List Nat := []
  deriving DecidableEq, Repr

inductive Decision
  | apply (result : List Char)
  | refuse (failures : List Rejection)
  deriving DecidableEq, Repr

/-- Byte spans are half-open. Two insertions at the same point conflict, as does
an insertion inside a consumed span. Insertions at its boundaries can compose. -/
def overlaps (a b : Span) : Bool :=
  (a.start < b.stop && b.start < a.stop) ||
    (a.start == a.stop && b.start == b.stop && a.start == b.start)

abbrev Observation := Except Failure (List Patch)

def failures (observed : List Observation) : List Rejection :=
  let indexed := observed.zipIdx
  indexed.filterMap fun (observation, index) =>
    match observation with
    | .error reason => some ⟨index, reason, []⟩
    | .ok patches =>
      let others := indexed.filterMap fun (other, otherIndex) =>
        match other with
        | .ok candidates =>
          if index != otherIndex && patches.any (fun a =>
              candidates.any fun b => overlaps a.span b.span)
          then some otherIndex else none
        | .error _ => none
      if others.isEmpty then none else some ⟨index, .overlap, others⟩

def applyPatches (original : List Char) (patches : List Patch) : List Char :=
  let ordered := patches.mergeSort fun a b =>
    a.span.start > b.span.start ||
      (a.span.start == b.span.start && a.span.stop >= b.span.stop)
  ordered.foldl (fun doc patch =>
    doc.take patch.span.start ++ patch.replacement ++ doc.drop patch.span.stop) original

/-- Each observation is resolved against the same original file. A nonempty batch
can commit only when every edit resolved and all its ranges are independent. -/
def decide (original : List Char) (observed : List Observation) : Decision :=
  let rejected := failures observed
  if observed.isEmpty || !rejected.isEmpty then .refuse rejected
  else .apply (applyPatches original (observed.flatMap fun
    | .ok patches => patches
    | .error _ => []))

theorem failure_refuses (original : List Char) (observed : List Observation)
    (hasFailure : failures observed ≠ []) :
    decide original observed = .refuse (failures observed) := by
  have nonempty : (failures observed).isEmpty = false := by
    cases h : failures observed with
    | nil => exact (hasFailure h).elim
    | cons _ _ => rfl
  simp [decide, nonempty]

theorem adjacent_spans_can_compose {a b : Span} (h : a.stop ≤ b.start)
    (positive : a.start < a.stop) : overlaps a b = false := by
  have h1 : ¬ b.start < a.stop := Nat.not_lt_of_ge h
  have h2 : a.start ≠ a.stop := Nat.ne_of_lt positive
  simp [overlaps, h1, h2]

end Proofs.EditMatch.Batch
