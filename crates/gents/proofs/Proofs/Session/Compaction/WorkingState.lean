namespace Compaction.WorkingState

/-- Insert a path into a strictly ascending, duplicate-free list. -/
def insertSortedUnique (path : String) : List String → List String
  | [] => [path]
  | head :: tail =>
      if path == head then head :: tail
      else if path < head then path :: head :: tail
      else head :: insertSortedUnique path tail

def normalizePaths (paths : List String) : List String :=
  paths.foldl (fun acc path => insertSortedUnique path acc) []

/-- Working-state file inventory carried across compactions: every file read or
modified in earlier checkpoints plus every file read or modified in the newly
compacted prefix, sorted and deduplicated. -/
structure FileActivity where
  filesRead : List String
  filesModified : List String
  deriving DecidableEq, Repr

/-- Merge file activity from prior continuation checkpoints with newly observed
tool calls in the compacted prefix so repeated compactions never drop previously
read or modified files. -/
def mergeFileActivity (prior current : FileActivity) : FileActivity :=
  { filesRead := normalizePaths (prior.filesRead ++ current.filesRead)
  , filesModified := normalizePaths (prior.filesModified ++ current.filesModified) }

private theorem mem_insertSortedUnique (x y : String) (l : List String) :
    x ∈ insertSortedUnique y l ↔ x = y ∨ x ∈ l := by
  induction l with
  | nil =>
      simp [insertSortedUnique]
  | cons head tail ih =>
      unfold insertSortedUnique
      by_cases heq : y == head
      · have hy : y = head := beq_iff_eq.mp heq
        simp [heq, hy]
      · simp only [heq, Bool.false_eq_true, ↓reduceIte]
        by_cases hlt : y < head
        · simp [hlt]
        · simp only [hlt, ↓reduceIte, List.mem_cons, ih]
          constructor
          · rintro (rfl | rfl | hx)
            · exact Or.inr (Or.inl rfl)
            · exact Or.inl rfl
            · exact Or.inr (Or.inr hx)
          · rintro (rfl | rfl | hx)
            · exact Or.inr (Or.inl rfl)
            · exact Or.inl rfl
            · exact Or.inr (Or.inr hx)

private theorem mem_foldl_insertSortedUnique (x : String) (paths acc : List String) :
    x ∈ paths.foldl (fun s p => insertSortedUnique p s) acc ↔ x ∈ paths ∨ x ∈ acc := by
  induction paths generalizing acc with
  | nil => simp
  | cons head tail ih =>
      simp only [List.foldl_cons, List.mem_cons, ih, mem_insertSortedUnique]
      constructor
      · rintro (hx | rfl | hx)
        · exact Or.inl (Or.inr hx)
        · exact Or.inl (Or.inl rfl)
        · exact Or.inr hx
      · rintro ((rfl | hx) | hx)
        · exact Or.inr (Or.inl rfl)
        · exact Or.inl hx
        · exact Or.inr (Or.inr hx)

theorem mem_normalizePaths (x : String) (paths : List String) :
    x ∈ normalizePaths paths ↔ x ∈ paths := by
  unfold normalizePaths
  simp [mem_foldl_insertSortedUnique]

private theorem string_lt_irrefl (s : String) : ¬ (s < s) := by
  intro h
  exact (List.lt_irrefl s.data) h

private theorem string_lt_trans {a b c : String} (hab : a < b) (hbc : b < c) : a < c := by
  exact List.lt_trans hab hbc

private theorem list_char_lt_trichotomy : ∀ (a b : List Char),
    a < b ∨ a = b ∨ b < a
  | [], [] => Or.inr (Or.inl rfl)
  | [], _ :: _ => Or.inl List.Lex.nil
  | _ :: _, [] => Or.inr (Or.inr List.Lex.nil)
  | x :: xs, y :: ys => by
      rcases Nat.lt_trichotomy x.toNat y.toNat with h | h | h
      · exact Or.inl (List.Lex.rel (UInt32.lt_iff_toNat_lt.mpr h))
      · have hxeq : x = y := Char.ext (UInt32.toNat_inj.mp h)
        subst hxeq
        rcases list_char_lt_trichotomy xs ys with htail | rfl | htail
        · exact Or.inl (List.Lex.cons htail)
        · exact Or.inr (Or.inl rfl)
        · exact Or.inr (Or.inr (List.Lex.cons htail))
      · exact Or.inr (Or.inr (List.Lex.rel (UInt32.lt_iff_toNat_lt.mpr h)))

private theorem string_lt_of_not_lt_of_ne {a b : String} (hne : a ≠ b) (hnlt : ¬ (a < b)) :
    b < a := by
  rcases list_char_lt_trichotomy a.data b.data with h | h | h
  · exact absurd h hnlt
  · exact absurd (String.ext h) hne
  · exact h

private theorem pairwise_lt_insertSortedUnique (y : String) (l : List String)
    (h : l.Pairwise (· < ·)) : (insertSortedUnique y l).Pairwise (· < ·) := by
  induction l with
  | nil => simp [insertSortedUnique]
  | cons head tail ih =>
      unfold insertSortedUnique
      by_cases heq : y == head
      · simp [heq, h]
      · simp only [heq, Bool.false_eq_true, ↓reduceIte]
        have hne : y ≠ head := fun he => heq (beq_iff_eq.mpr he)
        have hcons := List.pairwise_cons.mp h
        by_cases hlt : y < head
        · simp only [hlt, ↓reduceIte, List.pairwise_cons]
          refine ⟨?_, hcons⟩
          intro z hz
          rcases List.mem_cons.mp hz with rfl | htail
          · exact hlt
          · exact string_lt_trans hlt (hcons.1 z htail)
        · simp only [hlt, ↓reduceIte, List.pairwise_cons]
          refine ⟨?_, ih hcons.2⟩
          intro z hz
          rcases (mem_insertSortedUnique z y tail).mp hz with rfl | htail
          · exact string_lt_of_not_lt_of_ne hne hlt
          · exact hcons.1 z htail

private theorem pairwise_lt_foldl (paths acc : List String) (h : acc.Pairwise (· < ·)) :
    (paths.foldl (fun s p => insertSortedUnique p s) acc).Pairwise (· < ·) := by
  induction paths generalizing acc with
  | nil => exact h
  | cons head tail ih =>
      simp only [List.foldl_cons]
      exact ih (insertSortedUnique head acc) (pairwise_lt_insertSortedUnique head acc h)

theorem normalizePaths_sorted (paths : List String) :
    (normalizePaths paths).Pairwise (· < ·) :=
  pairwise_lt_foldl paths [] List.Pairwise.nil

theorem normalizePaths_nodup (paths : List String) :
    (normalizePaths paths).Nodup :=
  (normalizePaths_sorted paths).imp fun {a b} hlt heq => by
    subst heq
    exact string_lt_irrefl a hlt

theorem mergeFileActivity_preserves_prior_read (prior current : FileActivity)
    {path : String} (h : path ∈ prior.filesRead) :
    path ∈ (mergeFileActivity prior current).filesRead := by
  rw [mergeFileActivity, mem_normalizePaths]
  exact List.mem_append_left _ h

theorem mergeFileActivity_preserves_current_read (prior current : FileActivity)
    {path : String} (h : path ∈ current.filesRead) :
    path ∈ (mergeFileActivity prior current).filesRead := by
  rw [mergeFileActivity, mem_normalizePaths]
  exact List.mem_append_right _ h

theorem mergeFileActivity_preserves_prior_modified (prior current : FileActivity)
    {path : String} (h : path ∈ prior.filesModified) :
    path ∈ (mergeFileActivity prior current).filesModified := by
  rw [mergeFileActivity, mem_normalizePaths]
  exact List.mem_append_left _ h

theorem mergeFileActivity_preserves_current_modified (prior current : FileActivity)
    {path : String} (h : path ∈ current.filesModified) :
    path ∈ (mergeFileActivity prior current).filesModified := by
  rw [mergeFileActivity, mem_normalizePaths]
  exact List.mem_append_right _ h

theorem mergeFileActivity_nodup (prior current : FileActivity) :
    (mergeFileActivity prior current).filesRead.Nodup ∧
      (mergeFileActivity prior current).filesModified.Nodup :=
  ⟨normalizePaths_nodup _, normalizePaths_nodup _⟩

end Compaction.WorkingState
