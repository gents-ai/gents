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

/-- Premise: a model needs the recent shell commands to avoid repeating them,
and forty is room enough for that without crowding the summary. -/
def commandLimit : Nat := 40

/-- Keep each command once, at its newest position. -/
def keepNewest : List String → List String
  | [] => []
  | command :: rest => if rest.contains command then keepNewest rest else command :: keepNewest rest

/-- The shell commands carried forward: each once, newest position, and only
the newest `commandLimit`. -/
def boundCommands (commands : List String) : List String :=
  let unique := keepNewest commands
  unique.drop (unique.length - commandLimit)

/-- Working-state inventory carried across compactions: every file read or
modified in earlier checkpoints plus every file read or modified in the newly
compacted prefix, sorted and deduplicated, and the shell commands run, oldest
first. -/
structure FileActivity where
  filesRead : List String
  filesModified : List String
  commandsRun : List String := []
  deriving DecidableEq, Repr

/-- Merge file activity from prior continuation checkpoints with newly observed
tool calls in the compacted prefix so repeated compactions never drop previously
read or modified files. -/
def mergeFileActivity (prior current : FileActivity) : FileActivity :=
  { filesRead := normalizePaths (prior.filesRead ++ current.filesRead)
  , filesModified := normalizePaths (prior.filesModified ++ current.filesModified)
  , commandsRun := boundCommands (prior.commandsRun ++ current.commandsRun) }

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

theorem length_boundCommands_le (commands : List String) :
    (boundCommands commands).length ≤ commandLimit := by
  simp [boundCommands]
  omega

theorem mem_keepNewest (x : String) (commands : List String) :
    x ∈ keepNewest commands ↔ x ∈ commands := by
  induction commands with
  | nil => simp [keepNewest]
  | cons head tail ih =>
      by_cases h : head ∈ tail
      · simp only [keepNewest, List.contains_iff_mem, h, if_true, ih, List.mem_cons]
        constructor
        · exact Or.inr
        · rintro (rfl | hx)
          · exact h
          · exact hx
      · simp [keepNewest, h, ih]

theorem keepNewest_nodup (commands : List String) : (keepNewest commands).Nodup := by
  induction commands with
  | nil => simp [keepNewest]
  | cons head tail ih =>
      by_cases h : head ∈ tail
      · simp [keepNewest, h, ih]
      · simp [keepNewest, h, ih, mem_keepNewest]

theorem boundCommands_nodup (commands : List String) : (boundCommands commands).Nodup :=
  (keepNewest_nodup commands).sublist (List.drop_sublist _ _)

theorem mergeFileActivity_nodup (prior current : FileActivity) :
    (mergeFileActivity prior current).filesRead.Nodup ∧
      (mergeFileActivity prior current).filesModified.Nodup ∧
      (mergeFileActivity prior current).commandsRun.Nodup ∧
      (mergeFileActivity prior current).commandsRun.length ≤ commandLimit :=
  ⟨normalizePaths_nodup _, normalizePaths_nodup _, boundCommands_nodup _,
    length_boundCommands_le _⟩

end Compaction.WorkingState
