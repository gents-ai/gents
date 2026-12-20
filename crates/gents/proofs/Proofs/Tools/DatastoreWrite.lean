import Proofs.Shared.ToolPolicy.WriteInput

/-! A bounded write tool creates one document in its declared collection.
Runtime-filled fields are hidden from the caller's schema, refused when the
caller supplies them, and stamped from the running request at call time; an
optional source fill the trigger did not capture is omitted from the write. -/

namespace DatastoreWrite

open ToolPolicy.WriteInput

/-- Evaluation, optimization and pending chat submissions belong to their own
owners; a datastore tool may never write them, even when the collection
exists on the node. -/
def protectedCollections : List String :=
  ["EvalDefinition", "EvalRun", "EvalTrial", "EvalVerdict", "OptimizationJob",
   "PendingChatSubmission", "ClientAuthoredSubmission", "ClientOutboxSequence"]

inductive Fill where
  | caller
  | correlation
  | sourceField
  deriving DecidableEq, Repr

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

end DatastoreWrite
