import Proofs.Shared.ToolPolicy.WriteInput
import Proofs.Session.SourceFieldFill
import Proofs.Tools.DocumentSigner
import Proofs.Tools.DatastoreUpsert

/-! Unified model of `DatastoreToolSurface` entries (`create`, `upsert`,
`update`, and `query` fills).

- Every surface kind shares `protectedCollections`, `Fill`, `Field`, `Request`,
  `Stored`, `stored`, `DocumentSigner.reservedField`, and
  `ToolPolicy.WriteInput.admits`.
- Runtime-filled (`correlation`, `sourceField`) and `literal` fields are hidden
  from the caller's schema, refused when supplied by the caller, and stamped at
  call time. An optional `sourceField` the trigger did not capture is omitted
  from a write, while a `literal` fill is always stamped/filtered regardless of
  request correlation or trigger context.
- `create` creates one document.
- `upsert` (`DatastoreUpsert`) creates when absent and updates only when the
  writer signed every version (`DocumentSigner.signedOnlyBy`).
- `update` (`DatastoreWrite.Update`) modifies one existing document found by
  `_docID` (when `key_fields` is absent) or unique `key_fields` match, writes
  only declared non-key fields, never creates, never deletes, and defers write
  authorization strictly to DefraDB ACP (no `signed_only_by` block).
- `query` filter fills bridge directly into
  `Session.SourceFieldFill.queryFilterDisposition`. -/

namespace DatastoreWrite

open ToolPolicy.WriteInput

/-- Evaluation, optimization and pending chat submissions belong to their own
owners; a datastore tool may never write them, even when the collection
exists on the node. -/
def protectedCollections : List String :=
  ["EvalDefinition", "EvalRun", "EvalTrial", "EvalVerdict", "OptimizationJob",
   "PendingChatSubmission", "ClientAuthoredSubmission", "ClientOutboxSequence"]

/-- Reserved target argument name for `_docID`-addressed update tools. -/
def docIdArg : String := "_docID"

inductive Fill where
  | caller
  | correlation
  | sourceField
  | literal
  deriving DecidableEq, Repr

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

/-- A declaration is well-formed when the collection is not protected, every
declared field is valid and distinct (never `_docID` or `_signer`), any declared
keys are distinct and never `_docID` or `_signer`, and at least one declared
field is writable (not a lookup key). -/
def wellFormedDeclaration (collection : String) (fields : List Field) (keys : List String) : Bool :=
  let fieldNames := fields.map (·.name)
  let validFields :=
    !fields.isEmpty &&
    fieldNames.eraseDups.length == fieldNames.length &&
    fields.all (fun f =>
      !f.name.isEmpty && f.name != docIdArg && f.name != DocumentSigner.reservedField)
  let validKeys :=
    keys.eraseDups.length == keys.length &&
    keys.all (fun k =>
      !k.isEmpty && k != docIdArg && k != DocumentSigner.reservedField)
  let hasWritable := fields.any (fun f => !keys.contains f.name)
  DatastoreWrite.wellFormed collection && validFields && validKeys && hasWritable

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

/-- Whether every target argument the caller must supply is present. -/
def targetSupplied (fields : List Field) (keys : List String) (supplied : List String) : Bool :=
  if keys.isEmpty then supplied.contains docIdArg
  else (keys.filter (keyIsCallerSupplied fields)).all (supplied.contains ·)

/-- Whether all caller-supplied arguments are permitted and required writable
fields are present. -/
def argsAdmitted (fields : List Field) (keys : List String) (supplied : List String) : Bool :=
  let allowed := exposed fields keys
  let noUndeclared := supplied.all (allowed.contains ·)
  let writableOk := (writableFields fields keys).all fun f =>
    admits .text true f.required (f.fill != .caller)
      (if supplied.contains f.name then some .text else none)
  noUndeclared && writableOk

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

/-- Decision for one bounded update call. DefraDB ACP (`acpAllowsUpdate`) is the
sole write authorization gate; signer provenance is never checked. -/
def call (collection : String) (fields : List Field) (keys : List String)
    (supplied : List String) (request : Request) (matchCount : MatchCount)
    (acpAllowsUpdate : Bool) : Outcome :=
  if !DatastoreWrite.wellFormed collection then .refusedProtected
  else if fields.any (fun f => f.fill != .caller && supplied.contains f.name) then
    .refusedRuntimeFilled
  else if !targetSupplied fields keys supplied then .refusedMissingTarget
  else if !argsAdmitted fields keys supplied then .refusedInvalid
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

theorem rejects_protected_collection (collection : String) (fields : List Field)
    (keys supplied : List String) (request : Request) (matchCount : MatchCount)
    (acpAllowsUpdate : Bool)
    (guarded : protectedCollections.contains collection = true) :
    wellFormedDeclaration collection fields keys = false ∧
      call collection fields keys supplied request matchCount acpAllowsUpdate = .refusedProtected := by
  refine ⟨?_, ?_⟩
  · simp only [wellFormedDeclaration, DatastoreWrite.wellFormed, guarded, Bool.not_true, Bool.false_and]
  · simp only [call, DatastoreWrite.wellFormed, guarded, Bool.not_true, Bool.not_false, ↓reduceIte]

theorem never_creates (collection : String) (fields : List Field)
    (keys supplied : List String) (request : Request) (matchCount : MatchCount)
    (acpAllowsUpdate : Bool)
    (ok : call collection fields keys supplied request matchCount acpAllowsUpdate = .updated) :
    matchCount = .one := by
  unfold call at ok
  split at ok
  · exact absurd ok (by decide)
  · split at ok
    · exact absurd ok (by decide)
    · split at ok
      · exact absurd ok (by decide)
      · split at ok
        · exact absurd ok (by decide)
        · split at ok
          · exact absurd ok (by decide)
          · split at ok
            · exact absurd ok (by decide)
            · cases matchCount with
              | none => simp at ok
              | several => simp at ok
              | one => rfl

theorem never_updates_ambiguous (collection : String) (fields : List Field)
    (keys supplied : List String) (request : Request) (acpAllowsUpdate : Bool) :
    call collection fields keys supplied request .several acpAllowsUpdate ≠ .updated := by
  intro h
  have h1 := never_creates collection fields keys supplied request .several acpAllowsUpdate h
  exact absurd h1 (by decide)

theorem acp_denial_blocks_update (collection : String) (fields : List Field)
    (keys supplied : List String) (request : Request) (matchCount : MatchCount) :
    call collection fields keys supplied request matchCount false ≠ .updated := by
  intro ok
  unfold call at ok
  split at ok
  · exact absurd ok (by decide)
  · split at ok
    · exact absurd ok (by decide)
    · split at ok
      · exact absurd ok (by decide)
      · split at ok
        · exact absurd ok (by decide)
        · split at ok
          · exact absurd ok (by decide)
          · split at ok
            · exact absurd ok (by decide)
            · cases matchCount <;> simp at ok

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
    unfold call at hcall
    split at hcall; · exact absurd hcall (by decide)
    split at hcall; · exact absurd hcall (by decide)
    split at hcall; · exact absurd hcall (by decide)
    split at hcall; · exact absurd hcall (by decide)
    split at hcall; · exact absurd hcall (by decide)
    split at hcall
    · exact absurd hcall (by decide)
    · rename_i hnotall
      have hfalse : (plannedWrites fields keys supplied request).all (· == .absent) = false := by
        cases hall : (plannedWrites fields keys supplied request).all (· == .absent) with
        | false => rfl
        | true => exact absurd hall hnotall
      rw [List.all_eq_false] at hfalse
      obtain ⟨s, hsmem, hsne⟩ := hfalse
      exact ⟨s, hsmem, by simpa using hsne⟩
  next => cases h

end Update

/-! ## Unified `DatastoreToolSurface` capabilities across all four kinds -/

inductive SurfaceKind where
  | create
  | upsert
  | update
  | query
  deriving DecidableEq, Repr

def surfaceCreates : SurfaceKind → Bool
  | .create | .upsert => true
  | .update | .query => false

def surfaceDeletes : SurfaceKind → Bool := fun _ => false

def surfaceRequiresSignerMatch : SurfaceKind → Bool
  | .upsert => true
  | .create | .update | .query => false

theorem no_surface_kind_deletes (kind : SurfaceKind) :
    surfaceDeletes kind = false := rfl

theorem upsert_updates_only_writer_signed_while_update_defers_to_acp
    (keyed : Bool) (existing : DatastoreUpsert.Existing)
    (collection : String) (fields : List Field) (keys supplied : List String)
    (request : Request) (matchCount : Update.MatchCount) :
    (DatastoreUpsert.call keyed existing = .updated → existing = .mine) ∧
    (Update.call collection fields keys supplied request matchCount false ≠ .updated) ∧
    (surfaceRequiresSignerMatch .upsert = true ∧ surfaceRequiresSignerMatch .update = false) :=
  ⟨DatastoreUpsert.updates_only_what_the_writer_signed keyed existing,
   Update.acp_denial_blocks_update collection fields keys supplied request matchCount,
   ⟨rfl, rfl⟩⟩

theorem only_create_and_upsert_create_documents
    (keyed : Bool) (existing : DatastoreUpsert.Existing)
    (collection : String) (fields : List Field) (keys supplied : List String)
    (request : Request) (acpAllowsUpdate : Bool) :
    (DatastoreUpsert.call keyed existing = .created → existing = .none) ∧
    (Update.call collection fields keys supplied request .none acpAllowsUpdate ≠ .updated) ∧
    (surfaceCreates .create = true ∧ surfaceCreates .upsert = true ∧
      surfaceCreates .update = false ∧ surfaceCreates .query = false) :=
  ⟨DatastoreUpsert.creates_only_when_no_document_has_the_key keyed existing,
   fun h => absurd (Update.never_creates collection fields keys supplied request .none acpAllowsUpdate h) (by decide),
   ⟨rfl, rfl, rfl, rfl⟩⟩

end DatastoreWrite
