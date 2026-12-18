import Proofs.Shared.ToolPolicy.WriteInput

/-! Decoding a host-captured runtime-filled source field from
`TriggerExecutionContext.source_fields` into the GraphQL scalar type declared
by a bounded write or bounded query tool. Caller-supplied arguments follow
`ToolPolicy.WriteInput` and are never coerced; only host-captured trigger
context strings are decoded here, using `ToolPolicy.WriteInput.compatible` as
the single kind-compatibility rule. -/

namespace Session.SourceFieldFill

/-- The target GraphQL scalar schema of a runtime-filled datastore field
(create/upsert field or bounded query filter). -/
inductive TargetSchema where
  | stringLike
  | int
  | float
  | boolean
  | unsupported
  deriving DecidableEq, Repr

def TargetSchema.kind : TargetSchema → Option ToolPolicy.WriteInput.Kind
  | .stringLike => some .text
  | .int => some .integer
  | .float => some .number
  | .boolean => some .boolean
  | .unsupported => none

/-- The lexical shape of a captured runtime-filled text value. `integer`
represents an `i64`-range integer spelling (DefraDB `Int` is 64-bit signed). -/
inductive CapturedText where
  | text
  | integer
  | decimalFloat
  | scientificFloat
  | nonFiniteFloat
  | boolean
  deriving DecidableEq, Repr

def CapturedText.kind : CapturedText → Option ToolPolicy.WriteInput.Kind
  | .text => some .text
  | .integer => some .integer
  | .decimalFloat | .scientificFloat => some .number
  | .nonFiniteFloat => none
  | .boolean => some .boolean

/-- Decides whether a runtime-filled canonical string is admitted for the
target GraphQL scalar schema. String targets accept any captured string; typed
scalar targets accept only values whose parsed kind satisfies
`ToolPolicy.WriteInput.compatible`. -/
def decodeAdmitted (schema : TargetSchema) (captured : CapturedText) : Bool :=
  match schema.kind with
  | some .text => true
  | some expected =>
    match captured.kind with
    | some actual => ToolPolicy.WriteInput.compatible expected actual
    | none => false
  | none => false

theorem string_target_accepts_every_captured_scalar (captured : CapturedText) :
    decodeAdmitted .stringLike captured = true := by
  cases captured <;> rfl

theorem int_target_rejects_floats_and_booleans :
    decodeAdmitted .int .decimalFloat = false ∧
    decodeAdmitted .int .scientificFloat = false ∧
    decodeAdmitted .int .boolean = false := by
  decide

theorem float_target_accepts_finite_numbers_and_rejects_non_finite :
    decodeAdmitted .float .integer = true ∧
    decodeAdmitted .float .decimalFloat = true ∧
    decodeAdmitted .float .scientificFloat = true ∧
    decodeAdmitted .float .nonFiniteFloat = false := by
  decide

theorem boolean_target_accepts_only_boolean (captured : CapturedText) :
    decodeAdmitted .boolean captured = true ↔ captured = .boolean := by
  cases captured <;> decide

theorem unsupported_target_always_refused (captured : CapturedText) :
    decodeAdmitted .unsupported captured = false := by
  cases captured <;> rfl

end Session.SourceFieldFill
