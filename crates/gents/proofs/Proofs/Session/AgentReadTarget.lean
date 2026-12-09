/-! # `agent read` argument validation and request-id target resolution

An agent may call `agent read` either with a named `session_id` or, for `last`
and `status` views without a cursor, with `options.request_id` alone.

- `validateArgs`: checks argument combinations in canonical order. Blank IDs
  are refused; at least one of `session_id` or `request_id` is required;
  `view=recent` and `cursor` require `session_id`; `limit` must lie in `1..=6`;
  `cursor` is valid only for `view=recent`.
- `resolveReadSession`: picks the target session. A named `session_id` always
  wins unchanged. Without one, `request_id` resolves among this node's requests
  whose requester is the caller: zero matches, an empty owner session, the
  caller's own session, or a session that fails send-target checks all collapse
  to the single `requestNotReadable` refusal so the answer never reveals whether
  a request exists. Multiple matches fail closed as `requestAmbiguous`. -/

namespace Session.AgentReadTarget

inductive OptionalId
  | absent
  | blank
  | present
  deriving DecidableEq, Repr

inductive ReadView
  | last
  | recent
  | status
  deriving DecidableEq, Repr

inductive ReadArgValidation
  | ok
  | blankSessionId
  | missingId
  | recentOrCursorRequiresSession
  | limitOutOfRange
  | cursorRequiresRecent
  | blankRequestId
  deriving DecidableEq, Repr

/-- Pure validation of `agent read` arguments before cursor JSON decoding. -/
def validateArgs
    (sessionId : OptionalId)
    (requestId : OptionalId)
    (view : ReadView)
    (hasCursor : Bool)
    (limitValid : Bool) : ReadArgValidation :=
  let hasSession := sessionId != .absent
  let hasRequest := requestId != .absent
  if sessionId == .blank then
    .blankSessionId
  else if !hasSession && !hasRequest then
    .missingId
  else if !hasSession && (view == .recent || hasCursor) then
    .recentOrCursorRequiresSession
  else if !limitValid then
    .limitOutOfRange
  else if view != .recent && hasCursor then
    .cursorRequiresRecent
  else if requestId == .blank then
    .blankRequestId
  else
    .ok

inductive OwnerMatch
  | zero
  | one
  | many
  deriving DecidableEq, Repr

inductive ReadSessionDecision
  | useNamedSession
  | useResolvedSession
  | requestNotReadable
  | requestAmbiguous
  deriving DecidableEq, Repr

/-- Pure target-session resolution for `agent read`. -/
def resolveReadSession
    (hasSessionId : Bool)
    (hasRequestId : Bool)
    (ownerMatch : OwnerMatch)
    (ownerEmpty : Bool)
    (ownerIsCaller : Bool)
    (targetMatches : Bool) : ReadSessionDecision :=
  if hasSessionId then
    .useNamedSession
  else if !hasRequestId then
    .requestNotReadable
  else
    match ownerMatch with
    | .zero => .requestNotReadable
    | .many => .requestAmbiguous
    | .one =>
        if ownerEmpty || ownerIsCaller || !targetMatches then
          .requestNotReadable
        else
          .useResolvedSession

theorem request_only_allows_last_and_status_only :
    validateArgs .absent .present .last false true = .ok ∧
    validateArgs .absent .present .status false true = .ok ∧
    validateArgs .absent .present .recent false true = .recentOrCursorRequiresSession := by
  decide

theorem request_only_rejects_cursor (req : OptionalId) (view : ReadView) (limitValid : Bool) :
    validateArgs .absent req view true limitValid ≠ .ok := by
  cases req <;> cases view <;> cases limitValid <;> decide

theorem blank_ids_always_rejected (other : OptionalId) (view : ReadView) (cursor limitValid : Bool) :
    validateArgs .blank other view cursor limitValid ≠ .ok ∧
    validateArgs other .blank view cursor limitValid ≠ .ok := by
  cases other <;> cases view <;> cases cursor <;> cases limitValid <;> decide

theorem named_session_always_wins (hr : Bool) (om : OwnerMatch) (oe oc tm : Bool) :
    resolveReadSession true hr om oe oc tm = .useNamedSession := by
  cases hr <;> cases om <;> cases oe <;> cases oc <;> cases tm <;> decide

theorem unreadable_request_cases_share_one_refusal (oe oc tm : Bool) :
    resolveReadSession false true .zero oe oc tm = .requestNotReadable ∧
    resolveReadSession false true .one true oc tm = .requestNotReadable ∧
    resolveReadSession false true .one oe true tm = .requestNotReadable ∧
    resolveReadSession false true .one oe oc false = .requestNotReadable := by
  cases oe <;> cases oc <;> cases tm <;> decide

theorem ambiguous_request_fails_closed (oe oc tm : Bool) :
    resolveReadSession false true .many oe oc tm = .requestAmbiguous := by
  cases oe <;> cases oc <;> cases tm <;> decide

theorem resolved_iff_unique_readable_other_session (hr : Bool) (om : OwnerMatch) (oe oc tm : Bool) :
    resolveReadSession false hr om oe oc tm = .useResolvedSession ↔
      (hr = true ∧ om = .one ∧ oe = false ∧ oc = false ∧ tm = true) := by
  cases hr <;> cases om <;> cases oe <;> cases oc <;> cases tm <;> decide

end Session.AgentReadTarget
