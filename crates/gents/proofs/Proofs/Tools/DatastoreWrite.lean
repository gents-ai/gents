import Proofs.Shared.ToolPolicy.WriteInput
import Proofs.Documents.DatastoreProtection
import Proofs.Session.SourceFieldFill
import Proofs.Tools.DocumentSigner

/-! Model of `DatastoreToolSurface` entries (`create`, `update`, `delete`, and
`query` filter fills). Upsert target selection (`create` vs `update` by writer
provenance) lives in `Proofs.Tools.DatastoreUpsert`.

- Every entry shares `Documents.DatastoreProtection.protectedCollections`,
  `Fill`, `Field`, `fieldWellFormed`, `Request`, `Stored`, `stored`,
  `DocumentSigner.reservedField`, and `ToolPolicy.WriteInput.admits`.
- `requester_did` is node identity and may only be populated by a runtime fill
  (`.correlation` or `.sourceField`), never by the caller or a `.literal` fill.
- Runtime-filled (`correlation`, `sourceField`) and `literal` fields are hidden
  from the caller's schema, refused when supplied by the caller, and stamped at
  call time. An optional `sourceField` the trigger did not capture is omitted
  from a write, while a `literal` fill is always stamped/filtered regardless of
  request correlation or trigger context.
- `update` (`DatastoreWrite.Update`) modifies one existing document found by
  `_docID` (when `key_fields` is absent) or unique `key_fields` match, writes
  only declared non-key fields, never creates, and defers write authorization
  strictly to DefraDB ACP (no `signed_only_by` block).
- `delete` (`DatastoreWrite.Delete`) removes at most one existing document
  found by `_docID` (when `key_fields` is absent) or unique `key_fields` match
  (with optional runtime/literal fills on key fields), refuses protected or
  managed collections, and defers delete authorization strictly to DefraDB ACP.
- `query` filter fills bridge directly into
  `Session.SourceFieldFill.queryFilterDisposition`. -/

namespace DatastoreWrite

open ToolPolicy.WriteInput

/-- Evaluation, optimization and pending chat submissions belong to their own
owners; a datastore tool may never write them, even when the collection
exists on the node. -/
def protectedCollections : List String :=
  Documents.DatastoreProtection.protectedCollections

/-- Reserved target argument name for `_docID`-addressed update tools. -/
def docIdArg : String := "_docID"

/-- Reserved node-identity field that only runtime fills may populate. -/
def requesterDidField : String := "requester_did"

inductive Fill where
  | caller
  | correlation
  | sourceField
  | literal
  deriving DecidableEq, Repr

/-- Whether a fill is supplied by the runtime from the running request/trigger
context (rather than by the caller or a static declaration literal). -/
def Fill.isRuntime : Fill → Bool
  | .correlation | .sourceField => true
  | .caller | .literal => false

/-- Maps a `DatastoreToolSurface` field fill to the bounded query filter role
owned by `Session.SourceFieldFill`. -/
def Fill.toFilterRole (required : Bool) : Fill → Session.SourceFieldFill.FilterRole
  | .caller => if required then .requiredCaller else .optionalCaller
  | .correlation => .runtimeFilled
  | .sourceField => .runtimeFilled
  | .literal => .literalFilled

structure Field where
  name : String
  required : Bool
  fill : Fill
  deriving DecidableEq, Repr

/-- Field-level declaration rules shared by write and update declarations:
non-empty name, never `_docID` or `_signer`, `required: true` forbidden on
always-present fills (`.correlation` and `.literal`), and `requester_did`
restricted to runtime fills (never caller-supplied or `.literal`). -/
def fieldWellFormed (f : Field) : Bool :=
  !f.name.isEmpty &&
  f.name != docIdArg &&
  f.name != DocumentSigner.reservedField &&
  !((f.fill == .correlation || f.fill == .literal) && f.required) &&
  (f.name != requesterDidField || f.fill.isRuntime)

/-- A trigger field captured by the running request, together with whether its
value is non-empty after trimming whitespace. -/
structure Captured where
  name : String
  nonEmpty : Bool
  deriving DecidableEq, Repr

/-- What the running request carries: whether it has a non-empty correlation,
and which trigger fields it captured. -/
structure Request where
  correlation : Bool
  captured : List Captured
  deriving DecidableEq, Repr

def hasNonEmptySource (request : Request) (name : String) : Bool :=
  request.captured.any (fun c => c.name == name && c.nonEmpty)

inductive Outcome where
  | written
  | refusedProtected
  | refusedRuntimeFilled
  | refusedInvalid
  | refusedUncorrelated
  deriving DecidableEq, Repr

/-- Which value a written field holds. -/
inductive Stored where
  | caller
  | correlation
  | sourceField
  | literal
  | absent
  deriving DecidableEq, Repr

def wellFormed (collection : String) : Bool :=
  !protectedCollections.contains collection

def exposed (fields : List Field) : List String :=
  (fields.filter (·.fill == .caller)).map (·.name)

def admitted (fields : List Field) (supplied : List String) : Bool :=
  fields.all fun f =>
    admits .text true f.required (f.fill != .caller)
      (if supplied.contains f.name then some .text else none)

def call (collection : String) (fields : List Field) (supplied : List String)
    (request : Request) : Outcome :=
  if !wellFormed collection then .refusedProtected
  else if fields.any (fun f => f.fill != .caller && supplied.contains f.name) then
    .refusedRuntimeFilled
  else if !admitted fields supplied then .refusedInvalid
  else if fields.any (·.fill == .correlation) && !request.correlation then .refusedUncorrelated
  else if fields.any (fun f =>
      f.fill == .sourceField && f.required && !hasNonEmptySource request f.name) then
    .refusedUncorrelated
  else .written

def stored (supplied : List String) (request : Request) (f : Field) : Stored :=
  match f.fill with
  | .caller => if supplied.contains f.name then .caller else .absent
  | .correlation => .correlation
  | .sourceField => if hasNonEmptySource request f.name then .sourceField else .absent
  | .literal => .literal

/-- The written document, field by field in declaration order; the receipt
shows the same document and its id. -/
def written (collection : String) (fields : List Field) (supplied : List String)
    (request : Request) : Option (List Stored) :=
  if call collection fields supplied request = .written then
    some (fields.map (stored supplied request))
  else none

theorem literal_cannot_forge_requester_did (f : Field)
    (hname : f.name = requesterDidField) (hlit : f.fill = .literal) :
    fieldWellFormed f = false := by
  simp [fieldWellFormed, hname, hlit, Fill.isRuntime]

theorem caller_cannot_forge_requester_did (f : Field)
    (hname : f.name = requesterDidField) (hcaller : f.fill = .caller) :
    fieldWellFormed f = false := by
  simp [fieldWellFormed, hname, hcaller, Fill.isRuntime]

theorem rejects_a_persisted_protected_collection_at_execution (collection : String)
    (fields : List Field) (supplied : List String) (request : Request)
    (guarded : protectedCollections.contains collection = true) :
    wellFormed collection = false ∧ call collection fields supplied request = .refusedProtected := by
  refine ⟨by simp only [wellFormed, guarded, Bool.not_true], ?_⟩
  simp only [call, wellFormed, guarded, Bool.not_true, Bool.not_false, ↓reduceIte]

theorem runtime_fills_are_hidden_rejected_from_model_input_and_stamped_at_call_time
    (fields : List Field) (supplied : List String) (request : Request) (name : String) (f : Field)
    (shown : name ∈ exposed fields) (correlated : f.fill = .correlation) :
    (∃ g ∈ fields, g.fill = .caller ∧ g.name = name) ∧
      stored supplied request f = .correlation := by
  refine ⟨?_, by simp [stored, correlated]⟩
  simp only [exposed, List.mem_map, List.mem_filter, beq_iff_eq] at shown
  obtain ⟨g, ⟨mem, caller⟩, same⟩ := shown
  exact ⟨g, mem, caller, same⟩

theorem uncaptured_optional_source_fill_is_omitted_from_the_write (supplied : List String)
    (request : Request) (f : Field) (source : f.fill = .sourceField)
    (missing : hasNonEmptySource request f.name = false) :
    stored supplied request f = .absent := by
  simp only [stored, source, missing, Bool.false_eq_true, ↓reduceIte]

theorem uncaptured_required_source_fill_is_refused (collection : String)
    (fields : List Field) (supplied : List String) (request : Request)
    (f : Field) (mem : f ∈ fields) (source : f.fill = .sourceField) (req : f.required = true)
    (missing : hasNonEmptySource request f.name = false)
    (wf : wellFormed collection = true)
    (noRuntimeSupplied : fields.any (fun g => g.fill != .caller && supplied.contains g.name) = false)
    (adm : admitted fields supplied = true)
    (corrOk : (fields.any (·.fill == .correlation) && !request.correlation) = false) :
    call collection fields supplied request = .refusedUncorrelated ∧
      written collection fields supplied request = none := by
  have hmissing :
      fields.any (fun g => g.fill == .sourceField && g.required && !hasNonEmptySource request g.name) = true := by
    rw [List.any_eq_true]
    exact ⟨f, mem, by rw [source, req, missing]; decide⟩
  have hcall : call collection fields supplied request = .refusedUncorrelated := by
    simp only [call, wf, noRuntimeSupplied, adm, corrOk, hmissing,
      Bool.not_true, Bool.false_eq_true, ↓reduceIte]
  exact ⟨hcall, by simp only [written, hcall, ↓reduceIte, reduceCtorEq]⟩

theorem literal_fills_are_hidden_rejected_from_model_input_and_always_stamped
    (collection : String) (fields : List Field) (supplied : List String)
    (request : Request) (f : Field) (mem : f ∈ fields) (lit : f.fill = .literal)
    (wf : wellFormed collection = true) (callerSupplied : supplied.contains f.name = true) :
    stored supplied request f = .literal ∧
      call collection fields supplied request = .refusedRuntimeFilled := by
  refine ⟨by simp [stored, lit], ?_⟩
  have hany : fields.any (fun g => g.fill != .caller && supplied.contains g.name) = true := by
    rw [List.any_eq_true]
    exact ⟨f, mem, by rw [lit, callerSupplied]; decide⟩
  simp only [call, wf, hany, Bool.not_true, Bool.false_eq_true, ↓reduceIte]

theorem filled_query_filter_never_omits (f : Field) (filled : f.fill ≠ .caller)
    (presence : Session.SourceFieldFill.FilterPresence) :
    Session.SourceFieldFill.queryFilterDisposition (f.fill.toFilterRole f.required) presence ≠ .omit := by
  cases hf : f.fill with
  | caller => exact absurd hf filled
  | correlation =>
    simpa [Fill.toFilterRole] using Session.SourceFieldFill.runtime_filled_filter_never_omits presence
  | sourceField =>
    simpa [Fill.toFilterRole] using Session.SourceFieldFill.runtime_filled_filter_never_omits presence
  | literal =>
    rw [Fill.toFilterRole, Session.SourceFieldFill.literal_filled_filter_always_applies]
    decide

theorem literal_query_filter_always_applies (f : Field) (lit : f.fill = .literal)
    (presence : Session.SourceFieldFill.FilterPresence) :
    Session.SourceFieldFill.queryFilterDisposition (f.fill.toFilterRole f.required) presence = .apply := by
  rw [lit, Fill.toFilterRole]
  exact Session.SourceFieldFill.literal_filled_filter_always_applies presence

/-! ## Bounded ACP-governed update (`kind: "update"`) -/

namespace Update

/-- A declaration is well-formed when the collection is allowed for update
(never protected or managed), every declared field satisfies
`fieldWellFormed` and has a distinct name, any declared keys are distinct and
never `_docID` or `_signer`, and at least one declared field is writable (not a
lookup key). -/
def wellFormedDeclaration (collection : String) (managed : Bool)
    (fields : List Field) (keys : List String) : Bool :=
  let collectionAllowed :=
    !Documents.DatastoreProtection.writeDeclarationRefused
      (protectedCollections.contains collection) managed
  let fieldNames := fields.map (·.name)
  let validFields :=
    !fields.isEmpty &&
    fieldNames.eraseDups.length == fieldNames.length &&
    fields.all fieldWellFormed
  let validKeys :=
    keys.eraseDups.length == keys.length &&
    keys.all (fun k =>
      !k.isEmpty && k != docIdArg && k != DocumentSigner.reservedField)
  let hasWritable := fields.any (fun f => !keys.contains f.name)
  collectionAllowed && validFields && validKeys && hasWritable

/-- Writable (non-key) fields of an update declaration. Key fields are used for
lookup only and omitted from the mutation input so `@immutable` keys update
cleanly. -/
def writableFields (fields : List Field) (keys : List String) : List Field :=
  fields.filter (fun f => !keys.contains f.name)

/-- Whether `key` is supplied by the caller (not given a non-caller fill in
`fields`). -/
def keyIsCallerSupplied (fields : List Field) (key : String) : Bool :=
  match fields.find? (fun f => f.name == key) with
  | some f => f.fill == .caller
  | none => true

/-- Argument names exposed to the caller: `_docID` when `keys` is empty,
otherwise caller-supplied key fields, followed by caller-supplied writable
fields. Filled fields are always hidden. -/
def exposed (fields : List Field) (keys : List String) : List String :=
  let targets :=
    if keys.isEmpty then [docIdArg]
    else keys.filter (keyIsCallerSupplied fields)
  let writable := ((writableFields fields keys).filter (·.fill == .caller)).map (·.name)
  targets ++ writable

/-- How many readable documents matched the target lookup. -/
inductive MatchCount where
  | none
  | one
  | several
  deriving DecidableEq, Repr

inductive Outcome where
  | updated
  | refusedProtected
  | refusedRuntimeFilled
  | refusedMissingTarget
  | refusedInvalid
  | refusedUncorrelated
  | refusedNoWriteFields
  | refusedNotFound
  | refusedAmbiguous
  | refusedAcp
  deriving DecidableEq, Repr

/-- Whether every caller-supplied argument is in `exposed`. -/
def noUndeclaredArgs (fields : List Field) (keys : List String) (supplied : List String) : Bool :=
  let allowed := exposed fields keys
  supplied.all (allowed.contains ·)

/-- Whether every target argument the caller must supply is present. -/
def targetSupplied (fields : List Field) (keys : List String) (supplied : List String) : Bool :=
  if keys.isEmpty then supplied.contains docIdArg
  else (keys.filter (keyIsCallerSupplied fields)).all (supplied.contains ·)

/-- Whether every required caller-supplied writable field is present. -/
def writableAdmitted (fields : List Field) (keys : List String) (supplied : List String) : Bool :=
  (writableFields fields keys).all fun f =>
    admits .text true f.required (f.fill != .caller)
      (if supplied.contains f.name then some .text else none)

/-- Whether any active correlation or required/key source-field fill is missing
from the running request. -/
def missingRuntimeContext (fields : List Field) (keys : List String) (request : Request) : Bool :=
  (fields.any (·.fill == .correlation) && !request.correlation) ||
  fields.any (fun f =>
    f.fill == .sourceField && (f.required || keys.contains f.name) &&
      !hasNonEmptySource request f.name)

/-- The resolved values for the writable (non-key) fields in declaration order. -/
def plannedWrites (fields : List Field) (keys : List String) (supplied : List String)
    (request : Request) : List Stored :=
  (writableFields fields keys).map (stored supplied request)

/-- Decision for one bounded update call. Check order matches the runtime
execution pipeline: collection/declaration validity, filled-field override
refusal, undeclared argument refusal, caller target presence, writable field
validation, runtime fill context resolution, non-empty write check, lookup,
and DefraDB ACP (`acpAllowsUpdate`, with no signer-provenance gate). -/
def call (collection : String) (fields : List Field) (keys : List String)
    (supplied : List String) (request : Request) (matchCount : MatchCount)
    (acpAllowsUpdate : Bool) : Outcome :=
  if !DatastoreWrite.wellFormed collection then .refusedProtected
  else if !wellFormedDeclaration collection false fields keys then .refusedInvalid
  else if fields.any (fun f => f.fill != .caller && supplied.contains f.name) then
    .refusedRuntimeFilled
  else if !noUndeclaredArgs fields keys supplied then .refusedInvalid
  else if !targetSupplied fields keys supplied then .refusedMissingTarget
  else if !writableAdmitted fields keys supplied then .refusedInvalid
  else if missingRuntimeContext fields keys request then .refusedUncorrelated
  else if (plannedWrites fields keys supplied request).all (· == .absent) then
    .refusedNoWriteFields
  else
    match matchCount with
    | .none => .refusedNotFound
    | .several => .refusedAmbiguous
    | .one => if acpAllowsUpdate then .updated else .refusedAcp

/-- The writable fields written by a successful update, in declaration order. -/
def written (collection : String) (fields : List Field) (keys : List String)
    (supplied : List String) (request : Request) (matchCount : MatchCount)
    (acpAllowsUpdate : Bool) : Option (List Stored) :=
  if call collection fields keys supplied request matchCount acpAllowsUpdate = .updated then
    some (plannedWrites fields keys supplied request)
  else none

theorem call_eq_updated_iff (collection : String) (fields : List Field)
    (keys supplied : List String) (request : Request) (matchCount : MatchCount)
    (acpAllowsUpdate : Bool) :
    call collection fields keys supplied request matchCount acpAllowsUpdate = .updated ↔
      DatastoreWrite.wellFormed collection = true ∧
      wellFormedDeclaration collection false fields keys = true ∧
      fields.any (fun f => f.fill != .caller && supplied.contains f.name) = false ∧
      noUndeclaredArgs fields keys supplied = true ∧
      targetSupplied fields keys supplied = true ∧
      writableAdmitted fields keys supplied = true ∧
      missingRuntimeContext fields keys request = false ∧
      (plannedWrites fields keys supplied request).all (· == .absent) = false ∧
      matchCount = .one ∧
      acpAllowsUpdate = true := by
  unfold call
  cases DatastoreWrite.wellFormed collection <;>
    simp only [Bool.not_false, Bool.not_true, ↓reduceIte, Bool.false_eq_true, true_and, false_and, reduceCtorEq]
  cases wellFormedDeclaration collection false fields keys <;>
    simp only [Bool.not_false, Bool.not_true, ↓reduceIte, Bool.false_eq_true, true_and, false_and, reduceCtorEq]
  cases fields.any (fun f => f.fill != .caller && supplied.contains f.name) <;>
    simp only [↓reduceIte, Bool.false_eq_true, Bool.true_eq_false, true_and, false_and, reduceCtorEq]
  cases noUndeclaredArgs fields keys supplied <;>
    simp only [Bool.not_false, Bool.not_true, ↓reduceIte, Bool.false_eq_true, true_and, false_and, reduceCtorEq]
  cases targetSupplied fields keys supplied <;>
    simp only [Bool.not_false, Bool.not_true, ↓reduceIte, Bool.false_eq_true, true_and, false_and, reduceCtorEq]
  cases writableAdmitted fields keys supplied <;>
    simp only [Bool.not_false, Bool.not_true, ↓reduceIte, Bool.false_eq_true, true_and, false_and, reduceCtorEq]
  cases missingRuntimeContext fields keys request <;>
    simp only [↓reduceIte, Bool.false_eq_true, Bool.true_eq_false, true_and, false_and, reduceCtorEq]
  cases (plannedWrites fields keys supplied request).all (· == .absent) <;>
    simp only [↓reduceIte, Bool.false_eq_true, Bool.true_eq_false, true_and, false_and, reduceCtorEq]
  cases matchCount <;> cases acpAllowsUpdate <;> simp

theorem rejects_protected_collection (collection : String) (managed : Bool)
    (fields : List Field) (keys supplied : List String) (request : Request)
    (matchCount : MatchCount) (acpAllowsUpdate : Bool)
    (guarded : protectedCollections.contains collection = true) :
    wellFormedDeclaration collection managed fields keys = false ∧
      call collection fields keys supplied request matchCount acpAllowsUpdate = .refusedProtected := by
  refine ⟨?_, ?_⟩
  · simp only [wellFormedDeclaration, Documents.DatastoreProtection.writeDeclarationRefused,
      guarded, Bool.true_or, Bool.not_true, Bool.false_and]
  · simp only [call, DatastoreWrite.wellFormed, guarded, Bool.not_true, Bool.not_false, ↓reduceIte]

theorem never_creates (collection : String) (fields : List Field)
    (keys supplied : List String) (request : Request) (matchCount : MatchCount)
    (acpAllowsUpdate : Bool)
    (ok : call collection fields keys supplied request matchCount acpAllowsUpdate = .updated) :
    matchCount = .one :=
  ((call_eq_updated_iff ..).mp ok).2.2.2.2.2.2.2.2.1

theorem never_updates_ambiguous (collection : String) (fields : List Field)
    (keys supplied : List String) (request : Request) (acpAllowsUpdate : Bool) :
    call collection fields keys supplied request .several acpAllowsUpdate ≠ .updated := by
  intro h
  exact absurd (never_creates collection fields keys supplied request .several acpAllowsUpdate h) (by decide)

theorem acp_denial_blocks_update (collection : String) (fields : List Field)
    (keys supplied : List String) (request : Request) (matchCount : MatchCount) :
    call collection fields keys supplied request matchCount false ≠ .updated := by
  intro ok
  have hacp := ((call_eq_updated_iff ..).mp ok).2.2.2.2.2.2.2.2.2
  exact absurd hacp (by decide)

theorem target_by_doc_id_exposes_doc_id (fields : List Field) :
    docIdArg ∈ exposed fields [] := by
  simp [exposed]

theorem fills_are_never_exposed (fields : List Field) (keys : List String) (f : Field)
    (mem : f ∈ fields) (filled : f.fill ≠ .caller)
    (uniqueNames : ∀ g ∈ fields, g.name = f.name → g = f)
    (notDocId : f.name ≠ docIdArg) :
    f.name ∉ exposed fields keys := by
  intro hmem
  simp only [exposed, List.mem_append] at hmem
  cases hmem with
  | inl htarget =>
    split at htarget
    · simp only [List.mem_singleton] at htarget
      exact notDocId htarget
    · simp only [List.mem_filter, keyIsCallerSupplied] at htarget
      obtain ⟨_, hcond⟩ := htarget
      cases hfind : fields.find? (fun x => x.name == f.name) with
      | none =>
        have hnone := List.find?_eq_none.mp hfind f mem
        simp at hnone
      | some g =>
        have hg_mem := List.mem_of_find?_eq_some hfind
        have hg_eq : g.name = f.name := by
          simpa using List.find?_some hfind
        have hgf := uniqueNames g hg_mem hg_eq
        rw [hfind, hgf] at hcond
        simp [filled] at hcond
  | inr hwrite =>
    simp only [writableFields, List.mem_map, List.mem_filter, beq_iff_eq] at hwrite
    obtain ⟨g, ⟨⟨hg_mem, _⟩, hg_caller⟩, hg_name⟩ := hwrite
    have hgf := uniqueNames g hg_mem hg_name
    rw [hgf] at hg_caller
    exact filled hg_caller

theorem written_has_at_least_one_non_absent_field (collection : String) (fields : List Field)
    (keys supplied : List String) (request : Request) (matchCount : MatchCount)
    (acpAllowsUpdate : Bool) (out : List Stored)
    (h : written collection fields keys supplied request matchCount acpAllowsUpdate = some out) :
    ∃ s ∈ out, s ≠ .absent := by
  unfold written at h
  split at h
  next hcall =>
    injection h with hout
    rw [← hout]
    have hfalse := ((call_eq_updated_iff ..).mp hcall).2.2.2.2.2.2.2.1
    rw [List.all_eq_false] at hfalse
    obtain ⟨s, hsmem, hsne⟩ := hfalse
    exact ⟨s, hsmem, by simpa using hsne⟩
  next => cases h

end Update

/-! ## Bounded ACP-governed delete (`kind: "delete"`) -/

namespace Delete

/-- A delete declaration is well-formed when the collection is allowed for
write/delete (never protected or managed), any declared keys are distinct and
never `_docID` or `_signer`, and any declared `fields` (configuring fills on
key fields) have distinct well-formed names that each belong to `keys`. -/
def wellFormedDeclaration (collection : String) (managed : Bool)
    (fields : List Field) (keys : List String) : Bool :=
  let collectionAllowed :=
    !Documents.DatastoreProtection.writeDeclarationRefused
      (protectedCollections.contains collection) managed
  let fieldNames := fields.map (·.name)
  let validKeys :=
    keys.eraseDups.length == keys.length &&
    keys.all (fun k =>
      !k.isEmpty && k != docIdArg && k != DocumentSigner.reservedField)
  let validFields :=
    fieldNames.eraseDups.length == fieldNames.length &&
    fields.all fieldWellFormed &&
    fields.all (fun f => keys.contains f.name)
  collectionAllowed && validKeys && validFields

/-- Whether `key` is supplied by the caller (not given a non-caller fill in
`fields`). -/
def keyIsCallerSupplied (fields : List Field) (key : String) : Bool :=
  Update.keyIsCallerSupplied fields key

/-- Argument names exposed to the caller: `[_docID]` when `keys` is empty,
otherwise caller-supplied key fields. Filled key fields are always hidden. -/
def exposed (fields : List Field) (keys : List String) : List String :=
  if keys.isEmpty then [docIdArg]
  else keys.filter (keyIsCallerSupplied fields)

inductive Outcome where
  | deleted
  | refusedProtected
  | refusedRuntimeFilled
  | refusedMissingTarget
  | refusedInvalid
  | refusedUncorrelated
  | refusedNotFound
  | refusedAmbiguous
  | refusedAcp
  deriving DecidableEq, Repr

def noUndeclaredArgs (fields : List Field) (keys : List String) (supplied : List String) : Bool :=
  let allowed := exposed fields keys
  supplied.all (allowed.contains ·)

def targetSupplied (fields : List Field) (keys : List String) (supplied : List String) : Bool :=
  if keys.isEmpty then supplied.contains docIdArg
  else (keys.filter (keyIsCallerSupplied fields)).all (supplied.contains ·)

def missingRuntimeContext (fields : List Field) (keys : List String) (request : Request) : Bool :=
  (fields.any (·.fill == .correlation) && !request.correlation) ||
  fields.any (fun f =>
    f.fill == .sourceField && (f.required || keys.contains f.name) &&
      !hasNonEmptySource request f.name)

/-- Decision for one bounded delete call. Check order matches the runtime
execution pipeline: collection/declaration validity (including managed
collections), filled-key override refusal, undeclared argument refusal, caller
target presence, runtime fill context resolution, single-target lookup, and
DefraDB ACP (`acpAllowsDelete`). -/
def call (collection : String) (managed : Bool) (fields : List Field) (keys : List String)
    (supplied : List String) (request : Request) (matchCount : Update.MatchCount)
    (acpAllowsDelete : Bool) : Outcome :=
  if !DatastoreWrite.wellFormed collection then .refusedProtected
  else if !wellFormedDeclaration collection managed fields keys then .refusedInvalid
  else if fields.any (fun f => f.fill != .caller && supplied.contains f.name) then
    .refusedRuntimeFilled
  else if !noUndeclaredArgs fields keys supplied then .refusedInvalid
  else if !targetSupplied fields keys supplied then .refusedMissingTarget
  else if missingRuntimeContext fields keys request then .refusedUncorrelated
  else
    match matchCount with
    | .none => .refusedNotFound
    | .several => .refusedAmbiguous
    | .one => if acpAllowsDelete then .deleted else .refusedAcp

theorem call_eq_deleted_iff (collection : String) (managed : Bool) (fields : List Field)
    (keys supplied : List String) (request : Request) (matchCount : Update.MatchCount)
    (acpAllowsDelete : Bool) :
    call collection managed fields keys supplied request matchCount acpAllowsDelete = .deleted ↔
      DatastoreWrite.wellFormed collection = true ∧
      wellFormedDeclaration collection managed fields keys = true ∧
      fields.any (fun f => f.fill != .caller && supplied.contains f.name) = false ∧
      noUndeclaredArgs fields keys supplied = true ∧
      targetSupplied fields keys supplied = true ∧
      missingRuntimeContext fields keys request = false ∧
      matchCount = .one ∧
      acpAllowsDelete = true := by
  unfold call
  cases DatastoreWrite.wellFormed collection <;>
    simp only [Bool.not_false, Bool.not_true, ↓reduceIte, Bool.false_eq_true, true_and, false_and, reduceCtorEq]
  cases wellFormedDeclaration collection managed fields keys <;>
    simp only [Bool.not_false, Bool.not_true, ↓reduceIte, Bool.false_eq_true, true_and, false_and, reduceCtorEq]
  cases fields.any (fun f => f.fill != .caller && supplied.contains f.name) <;>
    simp only [↓reduceIte, Bool.false_eq_true, Bool.true_eq_false, true_and, false_and, reduceCtorEq]
  cases noUndeclaredArgs fields keys supplied <;>
    simp only [Bool.not_false, Bool.not_true, ↓reduceIte, Bool.false_eq_true, true_and, false_and, reduceCtorEq]
  cases targetSupplied fields keys supplied <;>
    simp only [Bool.not_false, Bool.not_true, ↓reduceIte, Bool.false_eq_true, true_and, false_and, reduceCtorEq]
  cases missingRuntimeContext fields keys request <;>
    simp only [↓reduceIte, Bool.false_eq_true, Bool.true_eq_false, true_and, false_and, reduceCtorEq]
  cases matchCount <;> cases acpAllowsDelete <;> simp

theorem rejects_protected_collection (collection : String) (managed : Bool)
    (fields : List Field) (keys supplied : List String) (request : Request)
    (matchCount : Update.MatchCount) (acpAllowsDelete : Bool)
    (guarded : protectedCollections.contains collection = true) :
    wellFormedDeclaration collection managed fields keys = false ∧
      call collection managed fields keys supplied request matchCount acpAllowsDelete = .refusedProtected := by
  refine ⟨?_, ?_⟩
  · simp only [wellFormedDeclaration, Documents.DatastoreProtection.writeDeclarationRefused,
      guarded, Bool.true_or, Bool.not_true, Bool.false_and]
  · simp only [call, DatastoreWrite.wellFormed, guarded, Bool.not_true, Bool.not_false, ↓reduceIte]

theorem rejects_managed_collection (collection : String)
    (fields : List Field) (keys supplied : List String) (request : Request)
    (matchCount : Update.MatchCount) (acpAllowsDelete : Bool) :
    wellFormedDeclaration collection true fields keys = false ∧
      call collection true fields keys supplied request matchCount acpAllowsDelete ≠ .deleted := by
  have hwf : wellFormedDeclaration collection true fields keys = false := by
    simp [wellFormedDeclaration, Documents.DatastoreProtection.writeDeclarationRefused]
  refine ⟨hwf, ?_⟩
  intro hok
  have h := ((call_eq_deleted_iff ..).mp hok).2.1
  rw [hwf] at h
  cases h

theorem only_deletes_single_match (collection : String) (managed : Bool) (fields : List Field)
    (keys supplied : List String) (request : Request) (matchCount : Update.MatchCount)
    (acpAllowsDelete : Bool)
    (ok : call collection managed fields keys supplied request matchCount acpAllowsDelete = .deleted) :
    matchCount = .one :=
  ((call_eq_deleted_iff ..).mp ok).2.2.2.2.2.2.1

theorem never_deletes_missing (collection : String) (managed : Bool) (fields : List Field)
    (keys supplied : List String) (request : Request) (acpAllowsDelete : Bool) :
    call collection managed fields keys supplied request .none acpAllowsDelete ≠ .deleted := by
  intro h
  exact absurd (only_deletes_single_match collection managed fields keys supplied request .none acpAllowsDelete h) (by decide)

theorem never_deletes_ambiguous (collection : String) (managed : Bool) (fields : List Field)
    (keys supplied : List String) (request : Request) (acpAllowsDelete : Bool) :
    call collection managed fields keys supplied request .several acpAllowsDelete ≠ .deleted := by
  intro h
  exact absurd (only_deletes_single_match collection managed fields keys supplied request .several acpAllowsDelete h) (by decide)

theorem acp_denial_blocks_delete (collection : String) (managed : Bool) (fields : List Field)
    (keys supplied : List String) (request : Request) (matchCount : Update.MatchCount) :
    call collection managed fields keys supplied request matchCount false ≠ .deleted := by
  intro ok
  have hacp := ((call_eq_deleted_iff ..).mp ok).2.2.2.2.2.2.2
  exact absurd hacp (by decide)

theorem target_by_doc_id_exposes_doc_id (fields : List Field) :
    exposed fields [] = [docIdArg] := by
  simp [exposed]

theorem fills_are_never_exposed (fields : List Field) (keys : List String) (f : Field)
    (mem : f ∈ fields) (filled : f.fill ≠ .caller)
    (uniqueNames : ∀ g ∈ fields, g.name = f.name → g = f)
    (notDocId : f.name ≠ docIdArg) :
    f.name ∉ exposed fields keys := by
  intro hmem
  simp only [exposed] at hmem
  split at hmem
  · simp only [List.mem_singleton] at hmem
    exact notDocId hmem
  · simp only [List.mem_filter, keyIsCallerSupplied, Update.keyIsCallerSupplied] at hmem
    obtain ⟨_, hcond⟩ := hmem
    cases hfind : fields.find? (fun x => x.name == f.name) with
    | none =>
      have hnone := List.find?_eq_none.mp hfind f mem
      simp at hnone
    | some g =>
      have hg_mem := List.mem_of_find?_eq_some hfind
      have hg_eq : g.name = f.name := by
        simpa using List.find?_some hfind
      have hgf := uniqueNames g hg_mem hg_eq
      rw [hfind, hgf] at hcond
      simp [filled] at hcond

theorem caller_cannot_override_filled_key (collection : String) (managed : Bool) (fields : List Field)
    (keys supplied : List String) (request : Request) (matchCount : Update.MatchCount)
    (acpAllowsDelete : Bool) (f : Field) (mem : f ∈ fields) (filled : f.fill ≠ .caller)
    (wf : DatastoreWrite.wellFormed collection = true)
    (declWf : wellFormedDeclaration collection managed fields keys = true)
    (callerSupplied : supplied.contains f.name = true) :
    call collection managed fields keys supplied request matchCount acpAllowsDelete = .refusedRuntimeFilled := by
  have hne : (f.fill != .caller) = true := by
    cases hf : f.fill with
    | caller => exact absurd hf filled
    | correlation => rfl
    | sourceField => rfl
    | literal => rfl
  have hany : fields.any (fun g => g.fill != .caller && supplied.contains g.name) = true := by
    rw [List.any_eq_true]
    exact ⟨f, mem, by rw [hne, callerSupplied]; decide⟩
  simp only [call, wf, declWf, hany, Bool.not_true, Bool.false_eq_true, ↓reduceIte]

end Delete

end DatastoreWrite
