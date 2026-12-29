import Mathlib.Data.List.Sort

namespace Proofs.EditMatch.Batch

structure Splice where
  start : Nat
  stop  : Nat
  text  : List Char
  deriving Repr, DecidableEq

inductive EditResult
  | matched (splices : List Splice)
  | failed
  deriving Repr, DecidableEq

inductive Refusal
  | failed (index : Nat)
  | noop (index : Nat)
  | overlap (first second : Nat)
  | unchanged
  deriving Repr, DecidableEq

inductive Outcome
  | applied (result : List Char) (skippedNoops : List Nat)
  | refused (refusals : List Refusal)
  deriving Repr, DecidableEq

def conflicts (a b : Splice) : Bool :=
  a.start == b.start || (a.start < b.stop && b.start < a.stop)

def isNoop (doc : List Char) (ss : List Splice) : Bool :=
  ss.all fun s => s.text == (doc.drop s.start).take (s.stop - s.start)

def isNoopEdit (doc : List Char) : EditResult → Bool
  | .matched ss => isNoop doc ss
  | .failed => false

def isActiveEdit (doc : List Char) : EditResult → Bool
  | .matched ss => !isNoop doc ss
  | .failed => false

def spliceAll (doc : List Char) (ss : List Splice) : List Char :=
  (ss.mergeSort fun a b => a.start ≤ b.start).foldr
    (fun s acc => acc.take s.start ++ s.text ++ acc.drop s.stop) doc

def splicesOf : EditResult → List Splice
  | .matched ss => ss
  | .failed => []

def failedRefusal : EditResult × Nat → List Refusal
  | (.failed, i) => [.failed i]
  | (.matched _, _) => []

def editsConflict : EditResult → EditResult → Bool
  | .matched ss, .matched tt => ss.any fun a => tt.any (conflicts a)
  | _, _ => false

def overlaps : List (EditResult × Nat) → List Refusal
  | [] => []
  | (e, i) :: rest =>
    rest.filterMap (fun (f, j) => if editsConflict e f then some (.overlap i j) else none)
      ++ overlaps rest

def activeIndexed (doc : List Char) (edits : List EditResult) : List (EditResult × Nat) :=
  edits.zipIdx.filter (fun p => isActiveEdit doc p.1)

def noopIndices (doc : List Char) (edits : List EditResult) : List Nat :=
  (edits.zipIdx.filter (fun p => isNoopEdit doc p.1)).map Prod.snd

/-- Hard refusals that abort the whole batch: any failed match or any overlap
between any two matched edits (active or no-op). Checking overlaps across all
matched edits guarantees that a skipped no-op hunk is never overwritten by an
overlapping active edit; non-overlapping no-op hunks in a mixed batch are
skipped with a warning while an all-no-op batch is refused. -/
def hardRefusals (_doc : List Char) (edits : List EditResult) : List Refusal :=
  edits.zipIdx.flatMap failedRefusal ++ overlaps edits.zipIdx

/-- Premises: the splices of one edit pairwise do not conflict, and every
splice has `start ≤ stop ≤ doc.length`; the matcher guarantees both. -/
def decideBatch (doc : List Char) (edits : List EditResult) : Outcome :=
  match hardRefusals doc edits with
  | [] =>
    let active := activeIndexed doc edits
    match active with
    | [] =>
      match noopIndices doc edits with
      | [] => .refused [.unchanged]
      | ns => .refused (ns.map Refusal.noop)
    | _ =>
      let result := spliceAll doc ((active.map Prod.fst).flatMap splicesOf)
      if result = doc then .refused [.unchanged] else .applied result (noopIndices doc edits)
  | rs => .refused rs

def applyFs (doc : List Char) (edits : List EditResult) : List Char :=
  match decideBatch doc edits with
  | .applied r _ => r
  | .refused _ => doc

def dryRunFs (doc : List Char) (_ : List EditResult) : List Char := doc

/-- The matcher's premise on a batch: no two splices of one edit conflict. -/
def editsSelfDisjoint (edits : List EditResult) : Prop :=
  ∀ ss, EditResult.matched ss ∈ edits → ss.Pairwise fun a b => conflicts a b = false

variable {doc r : List Char} {es es' : List EditResult} {rs : List Refusal} {sk : List Nat}

theorem conflicts_comm (a b : Splice) : conflicts a b = conflicts b a := by
  apply Bool.eq_iff_iff.mpr
  simp only [conflicts, Bool.or_eq_true, Bool.and_eq_true, beq_iff_eq, decide_eq_true_eq]
  constructor <;> intro h <;> omega

theorem start_ne_of_not_conflicts {a b : Splice} (h : conflicts a b = false) :
    a.start ≠ b.start :=
  fun heq => by simp [conflicts, heq] at h

theorem editsConflict_comm (e f : EditResult) : editsConflict e f = editsConflict f e := by
  cases e <;> cases f <;> simp only [editsConflict]
  rename_i ss tt
  apply Bool.eq_iff_iff.mpr
  simp only [List.any_eq_true]
  constructor
  · rintro ⟨a, ha, b, hb, hab⟩
    exact ⟨b, hb, a, ha, by rwa [conflicts_comm]⟩
  · rintro ⟨b, hb, a, ha, hba⟩
    exact ⟨a, ha, b, hb, by rwa [conflicts_comm]⟩

theorem conflicts_of_editsConflict {ss tt : List Splice} {a b : Splice}
    (h : editsConflict (.matched ss) (.matched tt) = false) (ha : a ∈ ss) (hb : b ∈ tt) :
    conflicts a b = false := by
  simp only [editsConflict, List.any_eq_false, Bool.not_eq_true] at h
  simpa using h a ha b hb

theorem failedRefusal_eq_nil (p : EditResult × Nat) :
    failedRefusal p = [] ↔ ∃ ss, p.1 = .matched ss := by
  obtain ⟨e, i⟩ := p
  cases e with
  | failed => simp [failedRefusal]
  | matched ss => simp [failedRefusal]

theorem overlaps_eq_nil (l : List (EditResult × Nat)) :
    overlaps l = [] ↔ (l.map Prod.fst).Pairwise fun e f => editsConflict e f = false := by
  induction l with
  | nil => simp [overlaps]
  | cons p rest ih =>
    obtain ⟨e, i⟩ := p
    simp [overlaps, ih, List.pairwise_cons]

theorem activeIndexed_map_fst (doc : List Char) (es : List EditResult) :
    (activeIndexed doc es).map Prod.fst = es.filter (isActiveEdit doc) := by
  unfold activeIndexed
  change (es.zipIdx.filter (isActiveEdit doc ∘ Prod.fst)).map Prod.fst = _
  rw [← List.filter_map, List.zipIdx_map_fst]

theorem hardRefusals_eq_nil :
    hardRefusals doc es = [] ↔
      (∀ e ∈ es, ∃ ss, e = .matched ss) ∧
        es.Pairwise fun e f => editsConflict e f = false := by
  have hfst := List.zipIdx_map_fst 0 es
  simp only [hardRefusals, List.append_eq_nil_iff, List.flatMap_eq_nil_iff, failedRefusal_eq_nil,
    overlaps_eq_nil, hfst]
  conv => rhs; lhs; rw [← hfst]
  rw [List.forall_mem_map]

theorem decideBatch_applied (h : decideBatch doc es = .applied r sk) :
    hardRefusals doc es = [] ∧
      activeIndexed doc es ≠ [] ∧
      spliceAll doc ((es.filter (isActiveEdit doc)).flatMap splicesOf) = r ∧
      r ≠ doc ∧
      sk = noopIndices doc es := by
  unfold decideBatch at h
  split at h
  · rename_i hr
    dsimp only at h
    split at h
    · split at h <;> cases h
    · rename_i hne
      split at h
      · cases h
      · cases h
        refine ⟨hr, hne, ?_, ‹_›, rfl⟩
        rw [activeIndexed_map_fst]
  · cases h

theorem applied_all_matched (h : decideBatch doc es = .applied r sk) :
    ∀ e ∈ es, ∃ ss, e = .matched ss :=
  (hardRefusals_eq_nil.mp (decideBatch_applied h).1).1

theorem applied_no_conflict (h : decideBatch doc es = .applied r sk) :
    es.Pairwise fun e f => editsConflict e f = false :=
  (hardRefusals_eq_nil.mp (decideBatch_applied h).1).2

theorem applied_no_active_conflict (h : decideBatch doc es = .applied r sk) :
    (es.filter (isActiveEdit doc)).Pairwise fun e f => editsConflict e f = false :=
  (applied_no_conflict h).filter (isActiveEdit doc)

theorem applied_changes (h : decideBatch doc es = .applied r sk) : r ≠ doc :=
  (decideBatch_applied h).2.2.2.1

theorem refused_never_writes (h : decideBatch doc es = .refused rs) : applyFs doc es = doc := by
  simp [applyFs, h]

theorem dry_run_never_writes : dryRunFs doc es = doc := rfl

theorem mergeSort_start_eq {l l' : List Splice} (hp : l.Perm l')
    (hd : l.Pairwise fun a b => a.start ≠ b.start) :
    l.mergeSort (fun a b => a.start ≤ b.start) =
      l'.mergeSort (fun a b => a.start ≤ b.start) := by
  have increasing : ∀ m : List Splice, m.Perm l →
      (m.mergeSort fun a b => a.start ≤ b.start).Pairwise fun a b => a.start < b.start := by
    intro m hm
    have hs := List.sorted_mergeSort (le := fun a b : Splice => a.start ≤ b.start)
      (by intro a b c h₁ h₂; simp at *; omega) (by intro a b; simp; omega) m
    have hne :
        (m.mergeSort fun a b => a.start ≤ b.start).Pairwise fun a b => a.start ≠ b.start :=
      hd.perm ((List.mergeSort_perm _ _).trans hm).symm Ne.symm
    exact (hs.and hne).imp fun ⟨h₁, h₂⟩ => by simp at h₁; omega
  haveI : IsAntisymm Splice (fun a b => a.start < b.start) :=
    ⟨fun _ _ h h' => absurd (h.trans h') (Nat.lt_irrefl _)⟩
  exact List.eq_of_perm_of_sorted
    ((List.mergeSort_perm l _).trans (hp.trans (List.mergeSort_perm l' _).symm))
    (increasing l (List.Perm.refl l)) (increasing l' hp.symm)

theorem starts_distinct (hd : editsSelfDisjoint es)
    (hpw : es.Pairwise fun e f => editsConflict e f = false) :
    (es.flatMap splicesOf).Pairwise fun a b => a.start ≠ b.start := by
  rw [List.pairwise_flatMap]
  constructor
  · intro e he
    cases e with
    | failed => simp [splicesOf]
    | matched ss => exact (hd ss he).imp start_ne_of_not_conflicts
  · refine hpw.imp ?_
    intro e f hef a ha b hb
    cases e <;> cases f <;> simp only [splicesOf, List.not_mem_nil] at ha hb
    exact start_ne_of_not_conflicts (conflicts_of_editsConflict hef ha hb)

theorem editsSelfDisjoint_filter (hd : editsSelfDisjoint es) (p : EditResult → Bool) :
    editsSelfDisjoint (es.filter p) :=
  fun ss hmem => hd ss (List.mem_filter.mp hmem).1

theorem applied_order_independent (hd : editsSelfDisjoint es) (hp : es.Perm es')
    (h : decideBatch doc es = .applied r sk) :
    decideBatch doc es' = .applied r (noopIndices doc es') := by
  obtain ⟨hr, hact_ne, hspliced, hne, _⟩ := decideBatch_applied h
  obtain ⟨hall, hpw⟩ := hardRefusals_eq_nil.mp hr
  have hfp : (es.filter (isActiveEdit doc)).Perm (es'.filter (isActiveEdit doc)) :=
    hp.filter (isActiveEdit doc)
  have hr' : hardRefusals doc es' = [] := hardRefusals_eq_nil.mpr
    ⟨fun e he => hall e (hp.mem_iff.mpr he),
      hpw.perm hp fun hef => by rwa [editsConflict_comm]⟩
  have hact_ne' : activeIndexed doc es' ≠ [] := by
    intro hempty
    have hfilt' : es'.filter (isActiveEdit doc) = [] := by
      rw [← activeIndexed_map_fst, hempty]; rfl
    have hfilt : es.filter (isActiveEdit doc) = [] := by
      rw [hfilt'] at hfp
      exact hfp.eq_nil
    have : activeIndexed doc es = [] := by
      cases h : activeIndexed doc es with
      | nil => rfl
      | cons x xs =>
        have := activeIndexed_map_fst doc es
        rw [h, hfilt] at this
        simp at this
    exact hact_ne this
  have hsame : spliceAll doc (((activeIndexed doc es').map Prod.fst).flatMap splicesOf) = r := by
    rw [activeIndexed_map_fst, ← hspliced]
    unfold spliceAll
    rw [mergeSort_start_eq (hfp.flatMap_right splicesOf)
      (starts_distinct (editsSelfDisjoint_filter hd _) (hpw.filter (isActiveEdit doc)))]
  unfold decideBatch
  rw [hr']
  cases ha : activeIndexed doc es' with
  | nil => exact absurd ha hact_ne'
  | cons x xs =>
    rw [ha] at hsame
    simp only [hsame, hne, if_false]

end Proofs.EditMatch.Batch
