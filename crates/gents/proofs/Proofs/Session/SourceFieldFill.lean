import Proofs.Shared.ToolPolicy.WriteInput

/-! Decoding a host-captured runtime-filled source field from
`TriggerExecutionContext.source_fields` into the GraphQL scalar type declared
by a bounded write or bounded query tool. Caller-supplied arguments follow
`ToolPolicy.WriteInput` and are never coerced; `Correlation` fills keep their
string semantics; only host-captured `SourceField` strings are decoded here,
using `ToolPolicy.WriteInput.compatible` as the single kind-compatibility rule. -/

namespace Session.SourceFieldFill

/-- The target GraphQL scalar schema of a runtime-filled datastore field
(create/upsert field or bounded query filter). `Float32` is distinct from
`Float`/`Float64` because overflow, underflow and integer-precision bounds
depend on destination float width. -/
inductive TargetSchema where
  | stringLike
  | int
  | float32
  | float64
  | boolean
  | unsupported
  deriving DecidableEq, Repr

def TargetSchema.kind : TargetSchema → Option ToolPolicy.WriteInput.Kind
  | .stringLike => some .text
  | .int => some .integer
  | .float32 | .float64 => some .number
  | .boolean => some .boolean
  | .unsupported => none

/-- The lexical and numeric-width classification of a captured `SourceField`
text value. Non-JSON spellings (whitespace, leading `+` or zeros, bare `.5` or
`12.`) are refused for numeric targets; integer spellings must fit `i64` for
`Int` and round-trip without precision loss at the destination float width;
non-zero float spellings that overflow to infinity or underflow to zero at the
destination width are refused. -/
inductive CapturedText where
  | text
  | nonJsonNumber
  | integerExactFloat32
  | integerOnlyExactFloat64
  | integerLossyFloat64
  | integerOutOfI64
  | zeroFloat
  | decimalFloat32
  | float64OnlyOverflowFloat32
  | float64OnlyUnderflowFloat32
  | underflowFloat64
  | nonFiniteFloat
  | boolean
  deriving DecidableEq, Repr

def CapturedText.kindFor (schema : TargetSchema) :
    CapturedText → Option ToolPolicy.WriteInput.Kind
  | .text => some .text
  | .integerExactFloat32 => some .integer
  | .integerOnlyExactFloat64 =>
    if schema == .float32 then none else some .integer
  | .integerLossyFloat64 =>
    if schema == .int then some .integer else none
  | .integerOutOfI64 => none
  | .zeroFloat | .decimalFloat32 => some .number
  | .float64OnlyOverflowFloat32 | .float64OnlyUnderflowFloat32 =>
    if schema == .float64 then some .number else none
  | .underflowFloat64 | .nonFiniteFloat | .nonJsonNumber => none
  | .boolean => some .boolean

/-- Decides whether a runtime-filled canonical string is admitted for the
target GraphQL scalar schema. String targets accept any captured string; typed
scalar targets accept only values whose parsed kind at that width satisfies
`ToolPolicy.WriteInput.compatible`. -/
def decodeAdmitted (schema : TargetSchema) (captured : CapturedText) : Bool :=
  match schema.kind with
  | some .text => true
  | some expected =>
    match captured.kindFor schema with
    | some actual => ToolPolicy.WriteInput.compatible expected actual
    | none => false
  | none => false

/-- Role of a bounded query filter field. Declaration validation forbids
combining `required` with `fill`, so the four reachable roles are an optional
caller filter, a required caller filter, a runtime-filled filter (`correlation`
or `source_field`), and a constant `literal` filter. -/
inductive FilterRole where
  | optionalCaller
  | requiredCaller
  | runtimeFilled
  | literalFilled
  deriving DecidableEq, Repr

inductive FilterPresence where
  | missing
  | blank
  | nonBlank
  deriving DecidableEq, Repr

inductive FilterDisposition where
  | omit
  | apply
  | refuseMissing
  | refuseBlankFilled
  deriving DecidableEq, Repr

/-- Decides how a bounded query filter resolves missing, blank, or non-blank
text. Optional caller filters omit missing/blank values; required caller
filters refuse missing/blank as missing; runtime-filled filters fail closed on
both missing and blank values so a blank source field can never drop a scope
filter; literal-filled filters always apply their constant value regardless of
runtime/trigger presence. -/
def queryFilterDisposition (role : FilterRole) (value : FilterPresence) :
    FilterDisposition :=
  match role, value with
  | .optionalCaller, .missing => .omit
  | .optionalCaller, .blank => .omit
  | .optionalCaller, .nonBlank => .apply
  | .requiredCaller, .missing => .refuseMissing
  | .requiredCaller, .blank => .refuseMissing
  | .requiredCaller, .nonBlank => .apply
  | .runtimeFilled, .missing => .refuseMissing
  | .runtimeFilled, .blank => .refuseBlankFilled
  | .runtimeFilled, .nonBlank => .apply
  | .literalFilled, _ => .apply

theorem string_target_accepts_every_captured_scalar (captured : CapturedText) :
    decodeAdmitted .stringLike captured = true := by
  cases captured <;> rfl

theorem int_target_rejects_floats_non_json_and_out_of_range :
    decodeAdmitted .int .decimalFloat32 = false ∧
    decodeAdmitted .int .nonJsonNumber = false ∧
    decodeAdmitted .int .integerOutOfI64 = false ∧
    decodeAdmitted .int .boolean = false := by
  decide

theorem float32_enforces_f32_precision_overflow_and_underflow :
    decodeAdmitted .float32 .integerExactFloat32 = true ∧
    decodeAdmitted .float32 .zeroFloat = true ∧
    decodeAdmitted .float32 .decimalFloat32 = true ∧
    decodeAdmitted .float32 .integerOnlyExactFloat64 = false ∧
    decodeAdmitted .float32 .float64OnlyOverflowFloat32 = false ∧
    decodeAdmitted .float32 .float64OnlyUnderflowFloat32 = false ∧
    decodeAdmitted .float32 .underflowFloat64 = false ∧
    decodeAdmitted .float32 .nonFiniteFloat = false := by
  decide

theorem float64_enforces_f64_precision_and_underflow :
    decodeAdmitted .float64 .integerExactFloat32 = true ∧
    decodeAdmitted .float64 .integerOnlyExactFloat64 = true ∧
    decodeAdmitted .float64 .zeroFloat = true ∧
    decodeAdmitted .float64 .decimalFloat32 = true ∧
    decodeAdmitted .float64 .float64OnlyOverflowFloat32 = true ∧
    decodeAdmitted .float64 .float64OnlyUnderflowFloat32 = true ∧
    decodeAdmitted .float64 .integerLossyFloat64 = false ∧
    decodeAdmitted .float64 .integerOutOfI64 = false ∧
    decodeAdmitted .float64 .underflowFloat64 = false ∧
    decodeAdmitted .float64 .nonFiniteFloat = false := by
  decide

theorem boolean_target_accepts_only_boolean (captured : CapturedText) :
    decodeAdmitted .boolean captured = true ↔ captured = .boolean := by
  cases captured <;> decide

theorem unsupported_target_always_refused (captured : CapturedText) :
    decodeAdmitted .unsupported captured = false := by
  cases captured <;> rfl

theorem runtime_filled_filter_never_omits (value : FilterPresence) :
    queryFilterDisposition .runtimeFilled value ≠ .omit := by
  cases value <;> decide

theorem literal_filled_filter_always_applies (value : FilterPresence) :
    queryFilterDisposition .literalFilled value = .apply := by
  cases value <;> rfl

end Session.SourceFieldFill
