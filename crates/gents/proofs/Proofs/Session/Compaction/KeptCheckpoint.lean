import Proofs.Session.Compaction.KeptUserMessages

namespace Compaction.KeptCheckpoint

open Compaction.KeptUserMessages

/-- A row names its user message by identity, never by text, so compaction finds its candidates there. -/
structure Row where
  id : Nat
  user : Option Nat
  tokens : Nat
  cut : Bool

/-- Only user rows are candidates for keeping; everything else stays behind in the summary's place. -/
def candidate? (r : Row) : Option Message :=
  match r.user with
  | none => none
  | some u => some { id := u, tokens := r.tokens }

/-- The candidates of a prefix are its user rows in order, carrying their user identity. -/
def candidates (rows : List Row) : List Message :=
  rows.filterMap candidate?

/-- Duplicate checking compares user identities only, since non-user rows carry none. -/
def userIds (rows : List Row) : List Nat :=
  rows.filterMap Row.user

/-- A kept row keeps its identity and cut, so a second reduction sees the same user message. -/
def rowOfKept (k : Kept) : Row :=
  { id := k.id, user := some k.id, tokens := k.tokens, cut := k.cut }

/-- The kept part of the checkpoint is the kept selection of the prefix's user rows. -/
def keptRows (cap : Nat) (rows : List Row) : List Row :=
  (keptUserMessages cap (candidates rows)).map rowOfKept

/-- The checkpoint is the summary, the kept user rows, then the untouched suffix. -/
def checkpoint (cap : Nat) (summary : Option Row) (compacted retained : List Row) : List Row :=
  match summary with
  | none => retained
  | some s => s :: (keptRows cap compacted ++ retained)

/-- What the kept messages may take of `room`. The checkpoint that closes a tool
loop, and the digest that stands in for a summary, end by restating the running
request. An older message after them would read as the newest instruction, so
nothing is kept. -/
def checkpointCap (closesLoop digest : Bool) (room : Nat) : Nat :=
  if closesLoop || digest then 0 else room

theorem nodup_append_iff {α : Type} : ∀ (a b : List α),
    (a ++ b).Nodup ↔ a.Nodup ∧ b.Nodup ∧ ∀ x, x ∈ a → x ∈ b → False
  | [], b => by simp
  | x :: xs, b => by
    rw [List.cons_append, List.nodup_cons, nodup_append_iff xs b, List.nodup_cons]
    constructor
    · rintro ⟨hx, hnd, hb, hdisj⟩
      refine ⟨⟨?_, hnd⟩, hb, ?_⟩
      · intro hm
        exact hx (List.mem_append_left b hm)
      · intro y hy hb'
        rcases List.mem_cons.mp hy with rfl | hy'
        · exact hx (List.mem_append_right xs hb')
        · exact hdisj y hy' hb'
    · rintro ⟨⟨hx, hnd⟩, hb, hdisj⟩
      refine ⟨?_, hnd, hb, ?_⟩
      · intro hm
        rcases List.mem_append.mp hm with h' | h'
        · exact hx h'
        · exact hdisj x (List.mem_cons_self x xs) h'
      · intro y hy hb'
        exact hdisj y (List.mem_cons_of_mem x hy) hb'

theorem userIds_append (a b : List Row) :
    userIds (a ++ b) = userIds a ++ userIds b := by
  unfold userIds
  exact List.filterMap_append a b Row.user

theorem candidates_append (a b : List Row) :
    candidates (a ++ b) = candidates a ++ candidates b := by
  unfold candidates
  exact List.filterMap_append a b candidate?

theorem userIds_candidates (rows : List Row) :
    userIds rows = (candidates rows).map Message.id := by
  induction rows with
  | nil => rfl
  | cons r rest ih =>
    cases r with
    | mk id user tokens cut =>
      cases user with
      | none => simpa [userIds, candidates, candidate?] using ih
      | some u => simpa [userIds, candidates, candidate?] using ih

theorem userIds_map_rowOfKept (ks : List Kept) :
    (ks.map rowOfKept).filterMap Row.user = ks.map (fun k : Kept => k.id) := by
  induction ks with
  | nil => rfl
  | cons k rest ih =>
    simp [rowOfKept, ih]

theorem userIds_keptRows (cap : Nat) (rows : List Row) :
    userIds (keptRows cap rows) =
      (keptUserMessages cap (candidates rows)).map Kept.id := by
  unfold keptRows userIds
  exact userIds_map_rowOfKept _

theorem kept_ids_nodup (cap : Nat) (ms : List Message) (h : (ms.map Message.id).Nodup) :
    ((keptUserMessages cap ms).map Kept.id).Nodup := by
  obtain ⟨pre, hpre⟩ := ids_are_a_suffix cap ms
  rw [hpre] at h
  exact ((nodup_append_iff pre _).mp h).2.1

/-- The ids of the kept selection are exactly the user ids of the prefix, so a prefix of the same ids stays unique. -/
theorem kept_ids_nodup_of_userIds (cap : Nat) (rows : List Row)
    (h : (userIds rows).Nodup) :
    ((keptUserMessages cap (candidates rows)).map Kept.id).Nodup := by
  rw [userIds_candidates] at h
  exact kept_ids_nodup cap (candidates rows) h

/-- The reserve taken before the split is known is sound because kept tokens are monotone in the input. -/
theorem userIds_cons_none (s : Row) (rest : List Row) (hs : s.user = none) :
    userIds (s :: rest) = userIds rest := by
  simp [userIds, hs]

theorem min_cap_le_min_cap_add (c a b : Nat) : min c a ≤ min c (a + b) := by
  by_cases h : c ≤ a
  · have h2 : c ≤ a + b := by omega
    rw [Nat.min_eq_left h, Nat.min_eq_left h2]
    exact Nat.le_refl c
  · have h2 : a ≤ c := by omega
    rw [Nat.min_eq_right h2]
    by_cases h4 : c ≤ a + b
    · rw [Nat.min_eq_left h4]; omega
    · have h5 : a + b ≤ c := by omega
      rw [Nat.min_eq_right h5]; omega

/-- The reserve taken before the split is known is sound because kept tokens are monotone in the input. -/
theorem kept_tokens_prefix_le (cap : Nat) (compacted retained : List Row) :
    keptTokens (keptUserMessages cap (candidates compacted)) ≤
      keptTokens (keptUserMessages cap (candidates (compacted ++ retained))) := by
  rw [keptTokens_keptUserMessages, keptTokens_keptUserMessages]
  rw [candidates_append, tokensOf_append]
  exact min_cap_le_min_cap_add cap _ _

/-- Without user rows in the prefix there is nothing to keep, so the suffix alone follows the summary. -/
theorem checkpoint_of_no_users (cap : Nat) (s : Row) (compacted retained : List Row)
    (h : userIds compacted = []) :
    checkpoint cap (some s) compacted retained = s :: retained := by
  have hmap := userIds_candidates compacted
  rw [h] at hmap
  have hc : candidates compacted = [] := List.map_eq_nil_iff.mp hmap.symm
  simp [checkpoint, keptRows, hc, keptUserMessages, walk]

/-- Duplicate-free identities stay duplicate-free because the summary adds none and kept rows are a sublist. -/
theorem checkpoint_nodup (cap : Nat) (summary : Option Row) (compacted retained : List Row)
    (h : (userIds (compacted ++ retained)).Nodup)
    (hs : summary.bind Row.user = none) :
    (userIds (checkpoint cap summary compacted retained)).Nodup := by
  cases summary with
  | none =>
    rw [userIds_append] at h
    exact ((nodup_append_iff (userIds compacted) (userIds retained)).mp h).2.1
  | some s =>
    have hs : s.user = none := by simpa using hs
    rw [userIds_append] at h
    obtain ⟨hnd, hrd, hdisj⟩ := (nodup_append_iff (userIds compacted) (userIds retained)).mp h
    have hkept : ((keptUserMessages cap (candidates compacted)).map Kept.id).Nodup :=
      kept_ids_nodup_of_userIds cap compacted hnd
    have hsub : ∀ x ∈ (keptUserMessages cap (candidates compacted)).map Kept.id,
        x ∈ userIds compacted := by
      intro x hx
      rw [userIds_candidates]
      obtain ⟨pre, hpre⟩ := ids_are_a_suffix cap (candidates compacted)
      rw [hpre]
      exact List.mem_append_right pre hx
    have hck : userIds (checkpoint cap (some s) compacted retained) =
        ((keptUserMessages cap (candidates compacted)).map Kept.id) ++ userIds retained := by
      simp only [checkpoint]
      rw [userIds_cons_none s _ hs, userIds_append, userIds_keptRows]
    rw [hck]
    exact (nodup_append_iff _ _).mpr ⟨hkept, hrd, fun x hx hxr => hdisj x (hsub x hx) hxr⟩

/-- A second reduction over any split of a checkpoint cannot repeat an identity, so the split is free. -/
theorem checkpoint_split_nodup (cap cap' : Nat) (summary summary' : Option Row)
    (compacted retained left right : List Row)
    (hsplit : left ++ right = checkpoint cap summary compacted retained)
    (h : (userIds (compacted ++ retained)).Nodup)
    (hs : summary.bind Row.user = none)
    (hs' : summary'.bind Row.user = none) :
    (userIds (checkpoint cap' summary' left right)).Nodup := by
  have h1 : (userIds (left ++ right)).Nodup := by
    rw [hsplit]
    exact checkpoint_nodup cap summary compacted retained h hs
  exact checkpoint_nodup cap' summary' left right h1 hs'

theorem mem_of_getLast? {α : Type} : ∀ (l : List α) (x : α),
    l.getLast? = some x → x ∈ l
  | [], _, h => by simp at h
  | [y], x, h => by
    simp only [List.getLast?_singleton, Option.some.injEq] at h
    subst h
    simp
  | y :: z :: ys, x, h => by
    rw [getLast?_cons_of_ne_nil y (z :: ys) (by simp)] at h
    exact List.mem_cons_of_mem y (mem_of_getLast? (z :: ys) x h)

theorem exists_append_last {α : Type} : ∀ (l : List α), l ≠ [] →
    ∃ older m, l = older ++ [m] ∧ l.getLast? = some m
  | [], h => by contradiction
  | [y], _ => ⟨[], y, rfl, rfl⟩
  | y :: z :: ys, _ => by
    obtain ⟨older, m, hsplit, hlast⟩ :=
      exists_append_last (z :: ys) (by simp)
    refine ⟨y :: older, m, by simp [hsplit], ?_⟩
    rw [getLast?_cons_of_ne_nil y (z :: ys) (by simp)]
    exact hlast

theorem getLast?_append_of_ne_nil {α : Type} : ∀ (a b : List α), b ≠ [] →
    (a ++ b).getLast? = b.getLast?
  | [], _, _ => rfl
  | x :: xs, b, h => by
    rw [List.cons_append, getLast?_cons_of_ne_nil x (xs ++ b) (by simp [h])]
    exact getLast?_append_of_ne_nil xs b h

theorem getLast?_append_singleton {α : Type} : ∀ (l : List α) (x : α),
    (l ++ [x]).getLast? = some x
  | [], x => rfl
  | y :: ys, x => by
    rw [List.cons_append, getLast?_cons_of_ne_nil y (ys ++ [x]) (by simp)]
    exact getLast?_append_singleton ys x

theorem mem_userIds_cons (r : Row) (rs : List Row) {x : Nat} (h : x ∈ userIds rs) :
    x ∈ userIds (r :: rs) := by
  cases r with
  | mk id user tokens cut =>
    cases user with
    | none => exact h
    | some v => exact List.mem_cons_of_mem v h

/-- Reserving past the cap is still sound because the newest user row always survives the walk. -/
theorem checkpoint_keeps_newest (cap : Nat) (hcap : 0 < cap) (s : Row)
    (compacted retained : List Row) (u : Nat)
    (hnew : (userIds (compacted ++ retained)).getLast? = some u) :
    u ∈ userIds (checkpoint cap (some s) compacted retained) := by
  have hid : userIds (compacted ++ retained) = userIds compacted ++ userIds retained :=
    userIds_append compacted retained
  rw [hid] at hnew
  by_cases hret : userIds retained = []
  · rw [hret, List.append_nil] at hnew
    have hcnil : candidates compacted ≠ [] := by
      intro hnil
      rw [userIds_candidates, hnil] at hnew
      simp at hnew
    obtain ⟨older, m, hsplit, _⟩ := exists_append_last (candidates compacted) hcnil
    have hm : m.id = u := by
      have hmap : userIds compacted =
          (older.map Message.id) ++ [m.id] := by
        rw [userIds_candidates, hsplit, List.map_append]
        rfl
      rw [hmap, getLast?_append_singleton] at hnew
      exact Option.some.inj hnew
    obtain ⟨k, hk_last, hk_id, _, _⟩ := newest_kept cap older m hcap
    rw [← hsplit] at hk_last
    have hk_mem : k ∈ keptUserMessages cap (candidates compacted) :=
      mem_of_getLast? _ k hk_last
    have hmem : k.id ∈ userIds (keptRows cap compacted) := by
      rw [userIds_keptRows]
      exact List.mem_map.mpr ⟨k, hk_mem, rfl⟩
    have hgoal : u ∈ userIds (keptRows cap compacted) := by
      rw [← hm, ← hk_id]
      exact hmem
    have hmem' : u ∈ userIds (keptRows cap compacted ++ retained) := by
      rw [userIds_append]
      exact List.mem_append_left (userIds retained) hgoal
    simp only [checkpoint]
    exact mem_userIds_cons s _ hmem'
  · have hrn : (userIds retained).getLast? = some u := by
      rw [getLast?_append_of_ne_nil _ _ hret] at hnew
      exact hnew
    have hu : u ∈ userIds retained := mem_of_getLast? _ u hrn
    have hmem' : u ∈ userIds (keptRows cap compacted ++ retained) := by
      rw [userIds_append]
      exact List.mem_append_right (userIds (keptRows cap compacted)) hu
    simp only [checkpoint]
    exact mem_userIds_cons s _ hmem'

/-- Behind a restated request the kept messages take nothing. -/
theorem restated_request_keeps_no_tokens (closesLoop digest : Bool) (room : Nat)
    (messages : List Message) (restated : (closesLoop || digest) = true) :
    keptTokens (keptUserMessages (checkpointCap closesLoop digest room) messages) = 0 := by
  rw [keptTokens_keptUserMessages]
  simp [checkpointCap, restated]

end Compaction.KeptCheckpoint
