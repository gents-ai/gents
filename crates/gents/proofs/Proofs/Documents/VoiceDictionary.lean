import Proofs.Shared.TextNormalization

namespace VoiceDictionary

/-- A glossary entry naming a term the user speaks, with optional heard forms
and a short description. -/
structure GlossaryTerm where
  term : String
  heardAs : List String := []
  about : Option String := none
  deriving DecidableEq, Repr

/-- Comparison key for a glossary term.

Decision: leading and trailing Unicode whitespace is trimmed via
`TextNormalization.canonicalObjective` (matching Rust `str::trim`) and ASCII
letters are lowercased via `String.toLower` (matching Rust
`str::to_ascii_lowercase`). Non-ASCII letter case is left untouched, matching
`Voice.words` and `Experience.normalize`. -/
def termKey (term : String) : String :=
  (TextNormalization.canonicalObjective term).toLower

/-- Insert or replace one term in an accumulated glossary.

Decision: when an existing entry has the same `termKey`, the later entry
replaces it in place so the glossary preserves the order in which terms were
first named; otherwise the new entry appends at the end. -/
def upsertTerm : List GlossaryTerm → GlossaryTerm → List GlossaryTerm
  | [], entry => [entry]
  | head :: tail, entry =>
    if termKey head.term == termKey entry.term then
      entry :: tail
    else
      head :: upsertTerm tail entry

/-- Layer dictionaries' glossaries in order. Terms append in first-named order,
and a later entry with the same `termKey` replaces the earlier entry in place. -/
def layerGlossaries (layers : List (List GlossaryTerm)) : List GlossaryTerm :=
  layers.foldl (fun acc layer => layer.foldl upsertTerm acc) []

theorem upsertTerm_mem_self (acc : List GlossaryTerm) (entry : GlossaryTerm) :
    entry ∈ upsertTerm acc entry := by
  induction acc with
  | nil => simp [upsertTerm]
  | cons head tail ih =>
    unfold upsertTerm
    split
    · simp
    · exact List.mem_cons_of_mem head ih

theorem upsertTerm_appends_when_absent (acc : List GlossaryTerm) (entry : GlossaryTerm)
    (hAbsent : termKey entry.term ∉ acc.map (fun e => termKey e.term)) :
    upsertTerm acc entry = acc ++ [entry] := by
  induction acc with
  | nil => rfl
  | cons head tail ih =>
    simp only [List.map_cons, List.mem_cons, not_or] at hAbsent
    have hNe : (termKey head.term == termKey entry.term) = false := by
      simp [beq_eq_false_iff_ne, Ne.symm hAbsent.1]
    simp [upsertTerm, hNe, ih hAbsent.2]

theorem upsertTerm_keys_when_present (acc : List GlossaryTerm) (entry : GlossaryTerm)
    (hPresent : termKey entry.term ∈ acc.map (fun e => termKey e.term)) :
    (upsertTerm acc entry).map (fun e => termKey e.term) = acc.map (fun e => termKey e.term) := by
  induction acc with
  | nil => simp at hPresent
  | cons head tail ih =>
    unfold upsertTerm
    by_cases hEq : termKey head.term = termKey entry.term
    · simp [hEq]
    · have hBeq : (termKey head.term == termKey entry.term) = false := by
        simp [beq_eq_false_iff_ne, hEq]
      simp only [List.map_cons, List.mem_cons] at hPresent
      have hInTail : termKey entry.term ∈ tail.map (fun e => termKey e.term) := by
        cases hPresent with
        | inl h => exact absurd h.symm hEq
        | inr h => exact h
      simp [hBeq, ih hInTail]

theorem upsertTerm_nodup_keys (acc : List GlossaryTerm) (entry : GlossaryTerm)
    (hNodup : (acc.map (fun e => termKey e.term)).Nodup) :
    ((upsertTerm acc entry).map (fun e => termKey e.term)).Nodup := by
  by_cases hPresent : termKey entry.term ∈ acc.map (fun e => termKey e.term)
  · rw [upsertTerm_keys_when_present acc entry hPresent]
    exact hNodup
  · rw [upsertTerm_appends_when_absent acc entry hPresent]
    simp only [List.map_append, List.map_singleton, List.Nodup, List.pairwise_append]
    refine ⟨hNodup, List.pairwise_singleton _ _, ?_⟩
    intro a ha b hb
    simp only [List.mem_singleton] at hb
    subst hb
    intro hEq
    subst hEq
    exact hPresent ha

private theorem foldl_upsertTerm_nodup_keys (layer acc : List GlossaryTerm)
    (hNodup : (acc.map (fun e => termKey e.term)).Nodup) :
    ((layer.foldl upsertTerm acc).map (fun e => termKey e.term)).Nodup := by
  induction layer generalizing acc with
  | nil => exact hNodup
  | cons entry rest ih =>
    exact ih (upsertTerm acc entry) (upsertTerm_nodup_keys acc entry hNodup)

theorem layerGlossaries_nodup_keys (layers : List (List GlossaryTerm)) :
    ((layerGlossaries layers).map (fun e => termKey e.term)).Nodup := by
  suffices ∀ (ls : List (List GlossaryTerm)) (acc : List GlossaryTerm),
      (acc.map (fun e => termKey e.term)).Nodup →
      ((ls.foldl (fun a layer => layer.foldl upsertTerm a) acc).map (fun e => termKey e.term)).Nodup by
    exact this layers [] List.nodup_nil
  intro ls
  induction ls with
  | nil => intro acc h; exact h
  | cons layer rest ih =>
    intro acc h
    exact ih (layer.foldl upsertTerm acc) (foldl_upsertTerm_nodup_keys layer acc h)

end VoiceDictionary
