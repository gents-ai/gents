/-! # Dispatch receipt and history stub ID retention

`agent new` and `agent message` answer with a dispatch receipt: a JSON object
carrying `session_id`, `request_id`, `tool_call_id` and `status` as top-level
strings within the 4096-byte size cap. When an older tool result is replaced by
a compact stub, the stub keeps validated `session_id` and `request_id` fields so
the caller can still address the session and request it started.

- `validReceiptId`: accepts 1..=128 UTF-8 bytes drawn exclusively from ASCII
  letters, digits, `-`, `_`, `.` and `:`. Such values contain no `,`, space or
  `]`, so they cannot inject or run into adjacent stub fields.
- `selectReceiptIds`: pure decision over `(withinSizeCap, hasReceiptShape,
  sessionIdValid, requestIdValid)`; bodies over the cap or without the receipt
  shape retain neither ID, and each ID is validated independently.
- `stubIdsAfterCallId`: extracts `(sessionId, requestId)` strictly from the
  fields immediately following the rightmost `, call_id: {callId}` anchor in a
  stub header, accepting only optional `, session_id: <id>` then optional
  `, request_id: <id>` and nothing else, validating each independently. -/

namespace Shared.ReceiptStubIds

def maxReceiptIdBytes : Nat := 128

def maxReceiptBytes : Nat := 4096

def isAllowedReceiptIdChar (c : Char) : Bool :=
  let n := c.toNat
  (48 ≤ n && n ≤ 57) ||
    (65 ≤ n && n ≤ 90) ||
    (97 ≤ n && n ≤ 122) ||
    c == '-' || c == '_' || c == '.' || c == ':'

/-- Whether `value` is a safe dispatch receipt identifier that may be embedded
in stub text and parsed back from it. -/
def validReceiptId (value : String) : Bool :=
  let bytes := value.utf8ByteSize
  1 ≤ bytes && bytes ≤ maxReceiptIdBytes && value.toList.all isAllowedReceiptIdChar

inductive RetainedIds
  | none
  | sessionOnly
  | requestOnly
  | both
  deriving DecidableEq, Repr

/-- Which receipt IDs are kept from a tool result body. -/
def selectReceiptIds
    (withinSizeCap : Bool)
    (hasReceiptShape : Bool)
    (sessionIdValid : Bool)
    (requestIdValid : Bool) : RetainedIds :=
  if !withinSizeCap || !hasReceiptShape then
    .none
  else
    match sessionIdValid, requestIdValid with
    | true, true => .both
    | true, false => .sessionOnly
    | false, true => .requestOnly
    | false, false => .none

structure StubIdPair where
  sessionId : Option String
  requestId : Option String
  deriving DecidableEq, Repr

private def stripPrefix? (s p : String) : Option String :=
  if s.startsWith p then some (s.drop p.length) else none

private def rsplitOnce? (s sep : String) : Option (String × String) :=
  if sep.isEmpty then
    none
  else
    match (s.splitOn sep).reverse with
    | [] | [_] => none
    | tail :: revHead =>
        some (sep.intercalate revHead.reverse, tail)

private def splitOnceChar? (s : String) (sep : Char) : Option (String × String) :=
  match s.splitOn (String.singleton sep) with
  | [] | [_] => none
  | head :: rest => some (head, (String.singleton sep).intercalate rest)

/-- Extracts `(sessionId, requestId)` strictly from the fields directly after
the rightmost `, call_id: {callId}` anchor in `head`, validating each
independently with `validReceiptId`. -/
def stubIdsAfterCallId (head callId : String) : StubIdPair :=
  match rsplitOnce? head (", call_id: " ++ callId) with
  | none => ⟨none, none⟩
  | some (_, fields) =>
      let (sessionRaw, rest) :=
        match stripPrefix? fields ", session_id: " with
        | some after =>
            match splitOnceChar? after ',' with
            | some (value, tail) => (some value, "," ++ tail)
            | none => (some after, "")
        | none => (none, fields)
      let requestRaw : Option (Option String) :=
        if rest.isEmpty then
          some none
        else
          match stripPrefix? rest ", request_id: " with
          | some value => some (some value)
          | none => none
      match requestRaw with
      | none => ⟨none, none⟩
      | some reqVal =>
          let check (v : Option String) : Option String :=
            match v with
            | some s => if validReceiptId s then some s else none
            | none => none
          ⟨check sessionRaw, check reqVal⟩

theorem validReceiptId_empty_false : validReceiptId "" = false := by
  decide

theorem allowed_chars_exclude_stub_delimiters :
    isAllowedReceiptIdChar ',' = false ∧
    isAllowedReceiptIdChar ' ' = false ∧
    isAllowedReceiptIdChar ']' = false := by
  decide

theorem selectReceiptIds_over_cap (shape sv rv : Bool) :
    selectReceiptIds false shape sv rv = .none := by
  cases shape <;> cases sv <;> cases rv <;> decide

theorem selectReceiptIds_non_receipt (cap sv rv : Bool) :
    selectReceiptIds cap false sv rv = .none := by
  cases cap <;> cases sv <;> cases rv <;> decide

theorem selectReceiptIds_independent (sv rv : Bool) :
    (selectReceiptIds true true sv rv = .both ↔ sv = true ∧ rv = true) ∧
    (selectReceiptIds true true sv rv = .sessionOnly ↔ sv = true ∧ rv = false) ∧
    (selectReceiptIds true true sv rv = .requestOnly ↔ sv = false ∧ rv = true) := by
  cases sv <;> cases rv <;> decide

theorem stubIdsAfterCallId_session_valid (head callId s : String)
    (h : (stubIdsAfterCallId head callId).sessionId = some s) :
    validReceiptId s = true := by
  unfold stubIdsAfterCallId at h
  cases hSplit : rsplitOnce? head (", call_id: " ++ callId) with
  | none => simp [hSplit] at h
  | some pair =>
      rcases pair with ⟨before, fields⟩
      simp only [hSplit] at h
      split at h
      · simp at h
      · next reqVal hReq =>
          simp only at h
          cases hSess :
              (match stripPrefix? fields ", session_id: " with
              | some after =>
                  match splitOnceChar? after ',' with
                  | some (value, tail) => (some value, "," ++ tail)
                  | none => (some after, "")
              | none => (none, fields)).1 with
          | none => simp [hSess] at h
          | some val =>
              simp only [hSess] at h
              by_cases hv : validReceiptId val = true
              · simp [hv] at h
                exact h ▸ hv
              · simp [hv] at h

theorem stubIdsAfterCallId_request_valid (head callId r : String)
    (h : (stubIdsAfterCallId head callId).requestId = some r) :
    validReceiptId r = true := by
  unfold stubIdsAfterCallId at h
  cases hSplit : rsplitOnce? head (", call_id: " ++ callId) with
  | none => simp [hSplit] at h
  | some pair =>
      rcases pair with ⟨before, fields⟩
      simp only [hSplit] at h
      split at h
      · simp at h
      · next reqVal hReq =>
          simp only at h
          cases reqVal with
          | none => simp at h
          | some val =>
              by_cases hv : validReceiptId val = true
              · simp [hv] at h
                exact h ▸ hv
              · simp [hv] at h

end Shared.ReceiptStubIds
