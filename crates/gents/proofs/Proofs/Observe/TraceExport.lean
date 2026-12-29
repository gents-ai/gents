namespace Observe.TraceExport

/-- How many canonical timeline tool-call rows share the selected tool's physical `_docID`. -/
inductive MatchCardinality where
  | zero
  | one
  | multiple
  deriving DecidableEq, Repr

/-- Outcome of resolving one selected `AgentToolCall` row against its canonical timeline. -/
inductive LookupDecision where
  | emit
  | requestIdentityConflict
  | absentFromTimeline
  | duplicateInTimeline
  deriving DecidableEq, Repr

/-- Decides whether one selected `AgentToolCall` row can be emitted from its request's
loaded canonical timeline. Every validly selected call must match one exact canonical
row on the same physical request; absence is always an error so scope or integrity
defects are never silently dropped. That invariant holds on a running request only when
the canonical timeline is loaded strictly after selecting `AgentToolCall` rows
(modeled in `tla/TraceExportReadOrder.tla`). -/
def decideLookup
    (requestDocMatches : Bool)
    (matchesInTimeline : MatchCardinality) : LookupDecision :=
  if !requestDocMatches then
    .requestIdentityConflict
  else
    match matchesInTimeline with
    | .zero => .absentFromTimeline
    | .one => .emit
    | .multiple => .duplicateInTimeline

theorem conflict_never_emits (matchesInTimeline : MatchCardinality) :
    decideLookup false matchesInTimeline ≠ .emit := by
  cases matchesInTimeline <;> simp [decideLookup]

theorem absent_is_always_error (requestDocMatches : Bool) :
    decideLookup requestDocMatches .zero ≠ .emit := by
  cases requestDocMatches <;> simp [decideLookup]

theorem duplicate_is_always_error (requestDocMatches : Bool) :
    decideLookup requestDocMatches .multiple ≠ .emit := by
  cases requestDocMatches <;> simp [decideLookup]

theorem unique_matching_row_emits :
    decideLookup true .one = .emit := by rfl

end Observe.TraceExport
