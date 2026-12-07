namespace Observe.DatasetExport

/-- Outcome of the fail-closed privacy and secret gate for a single dataset row
after full-turn reconstruction. -/
inductive ExportRowDecision where
  | emitClean
  | emitRedacted
  | holdBack
  | refuseUnscanned
  deriving Repr, DecidableEq, BEq

/-- Whether a row decision permits writing the row to the output dataset. -/
def rowMayEmit : ExportRowDecision → Bool
  | .emitClean | .emitRedacted => true
  | .holdBack | .refuseUnscanned => false

/-- Fail-closed export gate evaluated over complete reconstructed turns.
If the secret/PII scanner cannot run (`scanAvailable = false`), the row is
refused unscanned. If detections are found, the row may emit only when
redaction ran and post-redaction verification confirmed zero residual
detections (`redactionValid = true`); otherwise the row is held back. -/
def decideExportRow
    (scanAvailable : Bool)
    (hasDetections : Bool)
    (redactionValid : Bool) : ExportRowDecision :=
  if !scanAvailable then
    .refuseUnscanned
  else if !hasDetections then
    .emitClean
  else if redactionValid then
    .emitRedacted
  else
    .holdBack

/-- Filter eligibility decision for a candidate session (native or imported). -/
inductive SessionEligibility where
  | eligible
  | skipSourceMismatch
  | skipArchived
  | skipTooFewTurns
  | skipUnverified
  deriving Repr, DecidableEq, BEq

/-- Deterministic session filter evaluation shared across native Gents sessions
and externally imported sessions. -/
def decideSessionEligibility
    (sourceMatches : Bool)
    (isArchived : Bool)
    (includeArchived : Bool)
    (meetsMinTurns : Bool)
    (onlyVerified : Bool)
    (isVerified : Bool) : SessionEligibility :=
  if !sourceMatches then
    .skipSourceMismatch
  else if isArchived && !includeArchived then
    .skipArchived
  else if !meetsMinTurns then
    .skipTooFewTurns
  else if onlyVerified && !isVerified then
    .skipUnverified
  else
    .eligible

theorem unscanned_never_emits (hasDetections redactionValid : Bool) :
    rowMayEmit (decideExportRow false hasDetections redactionValid) = false := by
  simp [decideExportRow, rowMayEmit]

theorem invalid_redaction_never_emits (scanAvailable : Bool) :
    rowMayEmit (decideExportRow scanAvailable true false) = false := by
  cases scanAvailable <;> simp [decideExportRow, rowMayEmit]

theorem detected_row_never_emits_clean (scanAvailable redactionValid : Bool) :
    decideExportRow scanAvailable true redactionValid ≠ .emitClean := by
  cases scanAvailable <;> cases redactionValid <;> simp [decideExportRow]

theorem clean_scanned_row_emits_clean (redactionValid : Bool) :
    decideExportRow true false redactionValid = .emitClean := by
  simp [decideExportRow]

theorem verified_redaction_emits_redacted :
    decideExportRow true true true = .emitRedacted := by
  rfl

theorem only_verified_excludes_unverified
    (sourceMatches isArchived includeArchived meetsMinTurns : Bool) :
    decideSessionEligibility sourceMatches isArchived includeArchived meetsMinTurns true false ≠
      .eligible := by
  cases sourceMatches <;> cases isArchived <;> cases includeArchived <;> cases meetsMinTurns <;>
    simp [decideSessionEligibility]

theorem archived_excluded_unless_included
    (sourceMatches meetsMinTurns onlyVerified isVerified : Bool) :
    decideSessionEligibility sourceMatches true false meetsMinTurns onlyVerified isVerified ≠
      .eligible := by
  cases sourceMatches <;> cases meetsMinTurns <;> cases onlyVerified <;> cases isVerified <;>
    simp [decideSessionEligibility]

end Observe.DatasetExport
