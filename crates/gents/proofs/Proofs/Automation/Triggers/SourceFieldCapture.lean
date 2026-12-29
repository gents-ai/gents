/-! Capturing a runtime-filled source field from a trigger document into
`TriggerExecutionContext.source_fields`. -/

namespace Triggers.SourceFieldCapture

/-- Whether a runtime-filled source field carries requester owner identity
(`requester_did`, which must be a non-blank string) or a general trigger
document scalar (`ambient`, `count`, `packet_id`, etc.). -/
inductive FieldRole where
  | general
  | requesterDid
  deriving DecidableEq, Repr

/-- The JSON shapes a DefraDB document field can present to trigger-context
capture. External premise: `serde_json` without `arbitrary_precision` cannot
construct a non-finite JSON `Number`, so every reachable JSON number is an
integer or a finite float. -/
inductive ValueKind where
  | absent
  | null
  | text
  | blankText
  | integer
  | finiteFloat
  | boolean
  | array
  | object
  deriving DecidableEq, Repr

inductive CaptureOutcome where
  | unset
  | captured
  | refused
  deriving DecidableEq, Repr

/-- Runtime-filled tool fields are never required, so an absent or null source
value leaves the fill unset and the fire proceeds. General source fields accept
any scalar (string, number, or boolean) in canonical JSON spelling;
`requester_did` accepts only a non-blank string. Non-scalar values refuse the
fire. -/
def capture (role : FieldRole) (kind : ValueKind) : CaptureOutcome :=
  match kind with
  | .absent | .null => .unset
  | .text => .captured
  | .blankText | .integer | .finiteFloat | .boolean =>
    match role with
    | .general => .captured
    | .requesterDid => .refused
  | .array | .object => .refused

theorem absent_and_null_leave_fill_unset (role : FieldRole) :
    capture role .absent = .unset ∧ capture role .null = .unset := by
  cases role <;> decide

theorem general_scalars_are_captured :
    capture .general .text = .captured ∧
    capture .general .blankText = .captured ∧
    capture .general .integer = .captured ∧
    capture .general .finiteFloat = .captured ∧
    capture .general .boolean = .captured := by
  decide

theorem non_scalars_are_refused (role : FieldRole) :
    capture role .array = .refused ∧ capture role .object = .refused := by
  cases role <;> decide

theorem requester_did_requires_non_blank_text (kind : ValueKind)
    (present : kind ≠ .absent ∧ kind ≠ .null) :
    capture .requesterDid kind = .captured ↔ kind = .text := by
  cases kind <;> simp_all [capture]

end Triggers.SourceFieldCapture
