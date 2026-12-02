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
  | applied (result : List Char)
  | refused (refusals : List Refusal)
  deriving Repr, DecidableEq

def conflicts (a b : Splice) : Bool :=
  a.start == b.start || (a.start < b.stop && b.start < a.stop)

def isNoop (doc : List Char) (ss : List Splice) : Bool :=
  ss.all fun s => s.text == (doc.drop s.start).take (s.stop - s.start)

def spliceAll (doc : List Char) (ss : List Splice) : List Char :=
  (ss.mergeSort fun a b => a.start ≤ b.start).foldr
    (fun s acc => acc.take s.start ++ s.text ++ acc.drop s.stop) doc

def splicesOf : EditResult → List Splice
  | .matched ss => ss
  | .failed => []

def editRefusal (doc : List Char) : EditResult × Nat → List Refusal
  | (.failed, i) => [.failed i]
  | (.matched ss, i) => if isNoop doc ss then [.noop i] else []

def editsConflict : EditResult → EditResult → Bool
  | .matched ss, .matched tt => ss.any fun a => tt.any (conflicts a)
  | _, _ => false

def overlaps : List (EditResult × Nat) → List Refusal
  | [] => []
  | (e, i) :: rest =>
    rest.filterMap (fun (f, j) => if editsConflict e f then some (.overlap i j) else none)
      ++ overlaps rest

def refusals (doc : List Char) (edits : List EditResult) : List Refusal :=
  edits.zipIdx.flatMap (editRefusal doc) ++ overlaps edits.zipIdx

/-- Premises: the splices of one edit pairwise do not conflict, and every
splice has `start ≤ stop ≤ doc.length`; the matcher guarantees both. -/
def decideBatch (doc : List Char) (edits : List EditResult) : Outcome :=
  match refusals doc edits with
  | [] =>
    let result := spliceAll doc (edits.flatMap splicesOf)
    if result = doc then .refused [.unchanged] else .applied result
  | rs => .refused rs

def applyFs (doc : List Char) (edits : List EditResult) : List Char :=
  match decideBatch doc edits with
  | .applied r => r
  | .refused _ => doc

def dryRunFs (doc : List Char) (_ : List EditResult) : List Char := doc

/-- The matcher's premise on a batch: no two splices of one edit conflict. -/
def editsSelfDisjoint (edits : List EditResult) : Prop :=
  ∀ ss, EditResult.matched ss ∈ edits → ss.Pairwise fun a b => conflicts a b = false

variable {doc r : List Char} {es es' : List EditResult} {rs : List Refusal}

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

theorem editRefusal_eq_nil (p : EditResult × Nat) :
    editRefusal doc p = [] ↔ ∃ ss, p.1 = .matched ss ∧ isNoop doc ss = false := by
  obtain ⟨e, i⟩ := p
  cases e with
  | failed => simp [editRefusal]
  | matched ss => cases h : isNoop doc ss <;> simp [editRefusal, h]

theorem overlaps_eq_nil (l : List (EditResult × Nat)) :
    overlaps l = [] ↔ (l.map Prod.fst).Pairwise fun e f => editsConflict e f = false := by
  induction l with
  | nil => simp [overlaps]
  | cons p rest ih =>
    obtain ⟨e, i⟩ := p
    simp [overlaps, ih, List.pairwise_cons]

theorem refusals_eq_nil :
    refusals doc es = [] ↔
      (∀ e ∈ es, ∃ ss, e = .matched ss ∧ isNoop doc ss = false) ∧
        es.Pairwise fun e f => editsConflict e f = false := by
  have hfst := List.zipIdx_map_fst 0 es
  simp only [refusals, List.append_eq_nil_iff, List.flatMap_eq_nil_iff, editRefusal_eq_nil,
    overlaps_eq_nil, hfst]
  conv => rhs; lhs; rw [← hfst]
  rw [List.forall_mem_map]

theorem decideBatch_applied (h : decideBatch doc es = .applied r) :
    refusals doc es = [] ∧ spliceAll doc (es.flatMap splicesOf) = r ∧ r ≠ doc := by
  unfold decideBatch at h
  split at h
  · rename_i hr
    dsimp only at h
    split at h
    · cases h
    · cases h
      exact ⟨hr, rfl, ‹_›⟩
  · cases h

theorem applied_all_matched (h : decideBatch doc es = .applied r) :
    ∀ e ∈ es, ∃ ss, e = .matched ss ∧ isNoop doc ss = false :=
  (refusals_eq_nil.mp (decideBatch_applied h).1).1

theorem applied_no_conflict (h : decideBatch doc es = .applied r) :
    ∀ (i j : Nat) (ss tt : List Splice), i < j →
      es[i]? = some (.matched ss) → es[j]? = some (.matched tt) →
      ∀ a ∈ ss, ∀ b ∈ tt, conflicts a b = false := by
  intro i j ss tt hij hi hj a ha b hb
  have hpw := (refusals_eq_nil.mp (decideBatch_applied h).1).2
  obtain ⟨hi', hei⟩ := List.getElem?_eq_some_iff.mp hi
  obtain ⟨hj', hej⟩ := List.getElem?_eq_some_iff.mp hj
  have hpair := List.pairwise_iff_getElem.mp hpw i j hi' hj' hij
  rw [hei, hej] at hpair
  exact conflicts_of_editsConflict hpair ha hb

theorem applied_changes (h : decideBatch doc es = .applied r) : r ≠ doc :=
  (decideBatch_applied h).2.2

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

theorem applied_order_independent (hd : editsSelfDisjoint es) (hp : es.Perm es')
    (h : decideBatch doc es = .applied r) : decideBatch doc es' = .applied r := by
  obtain ⟨hr, hspliced, hne⟩ := decideBatch_applied h
  obtain ⟨hall, hpw⟩ := refusals_eq_nil.mp hr
  have hr' : refusals doc es' = [] := refusals_eq_nil.mpr
    ⟨fun e he => hall e (hp.mem_iff.mpr he),
      hpw.perm hp fun hef => by rwa [editsConflict_comm]⟩
  have hsame : spliceAll doc (es'.flatMap splicesOf) = r := by
    rw [← hspliced]
    unfold spliceAll
    rw [mergeSort_start_eq (hp.flatMap_right splicesOf) (starts_distinct hd hpw)]
  unfold decideBatch
  rw [hr']
  simp only [hsame, hne, if_false]

end Proofs.EditMatch.Batch
